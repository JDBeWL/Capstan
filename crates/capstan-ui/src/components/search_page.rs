//! 搜索页。未输入时画探索网格（从专辑分组派生），输入中画「最佳结果」+「艺术家、专辑、歌单」区块。
//! 输入框只有顶栏那一份；曲目结果由 [`crate::components::TrackList`]（曲库可见投影）承载，这里不另建列表。

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use capstan_core::{AlbumGroup, ArtistGroup, Track, TrackId, format_duration};
use capstan_plugin_api::{MediaItem, MediaKind};
use capstan_plugin_host::{PluginHostManager, PluginSearchGroup};

use crate::common::thousands;
use crate::common::toast::ToastEntity;
use crate::components::SearchBox;
use crate::components::detail::{HeroInfo, hero_for};
use crate::components::plugin_page;
use crate::cover::{CoverCache, CoverCacheEvent};
use crate::entities::{LibraryEntity, PlaybackEntity, Scope, UserDataEvent, filter};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{Breakpoint, MusicSource, NavSection, PluginDetailRef, ShellEntity};
use crate::theme;

mod remote;
mod render;

/// 探索列表最多几项；两栏的行数由它切。
const BROWSE_MAX: usize = 12;
/// 探索列表排成两栏所需的最小宽度。再窄，专辑名只剩半行。
const BROWSE_TWO_COL_MIN_W: f32 = 560.0;
const BLOCK_MAX: usize = 4;
const TOP_W: f32 = 320.0;
const TOP_COVER: f32 = 120.0;
const ROW_THUMB: f32 = 36.0;
const REMOTE_INDEX_COL_W: f32 = 44.0;
const REMOTE_ALBUM_COL_W: f32 = 220.0;
const REMOTE_LIKE_COL_W: f32 = 52.0;
/// 一个分组栏的最小可读宽度。再窄，栏头「艺术家」本身就要折行。
const RESULT_COL_MIN_W: f32 = 150.0;
/// 三个分组栏并排所需最小宽度，三栏各 `RESULT_COL_MIN_W` + 栏间两条间距。
/// 达不到就退成单列。
const GROUPS_ROW_MIN_W: f32 = RESULT_COL_MIN_W * 3.0 + theme::GAP_XL * 2.0;

/// 探索列表排几栏。放得下两栏就两栏，否则一栏。
fn browse_columns(usable: f32) -> usize {
    if usable >= BROWSE_TWO_COL_MIN_W { 2 } else { 1 }
}

/// 分组栏一行放几栏。宽到能放下三栏才并排，否则单列。
fn group_columns(usable: f32, groups: usize) -> usize {
    if groups > 0 && usable >= GROUPS_ROW_MIN_W {
        groups
    } else {
        1
    }
}

/// 最佳结果与分组栏能否并排。按实际命中的分组数计算，空分组不占宽度，宽度不足时不合并且排。
fn results_side_by_side(usable: f32, groups: usize) -> bool {
    groups > 0
        && usable
            >= TOP_W
                + theme::GAP_XL
                + groups as f32 * RESULT_COL_MIN_W
                + (groups - 1) as f32 * theme::GAP_XL
}

/// 搜索页的结果来源范围。默认跟随当前激活的音乐来源，也可在页内一键切换本地或全部来源。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SearchScopeTab {
    #[default]
    ActiveSource,
    Local,
    AllSources,
}

impl SearchScopeTab {
    fn remote_target<'a>(
        self,
        active_plugin: Option<(&'a str, &'a str)>,
    ) -> (bool, Option<(&'a str, &'a str)>) {
        match self {
            Self::ActiveSource => (false, active_plugin),
            Self::Local => (false, None),
            Self::AllSources => (true, None),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct RemoteSearchKey {
    query: String,
    plugin_id: Option<String>,
    all_sources: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemoteGroupKind {
    Artist,
    Album,
    Playlist,
}

pub(super) struct PartitionedPluginResults {
    pub(super) best_match: Option<MediaItem>,
    pub(super) artists: Vec<MediaItem>,
    pub(super) albums: Vec<MediaItem>,
    pub(super) playlists: Vec<MediaItem>,
    pub(super) tracks: Vec<MediaItem>,
}

pub(super) fn partition_plugin_items(items: &[MediaItem], query: &str) -> PartitionedPluginResults {
    let mut artists = Vec::new();
    let mut albums = Vec::new();
    let mut playlists = Vec::new();
    let mut tracks = Vec::new();
    for item in items {
        match item.kind {
            MediaKind::Artist => artists.push(item.clone()),
            MediaKind::Album => albums.push(item.clone()),
            MediaKind::Playlist | MediaKind::Folder => playlists.push(item.clone()),
            MediaKind::Track | MediaKind::Radio | MediaKind::Unknown => tracks.push(item.clone()),
        }
    }
    let needle = query.trim();
    let best_match = if needle.is_empty() {
        tracks
            .first()
            .or_else(|| artists.first())
            .or_else(|| albums.first())
            .or_else(|| playlists.first())
            .cloned()
    } else {
        artists
            .iter()
            .find(|item| item.title.trim().eq_ignore_ascii_case(needle))
            .or_else(|| {
                albums
                    .iter()
                    .find(|item| item.title.trim().eq_ignore_ascii_case(needle))
            })
            .or_else(|| {
                tracks
                    .iter()
                    .find(|item| item.title.trim().eq_ignore_ascii_case(needle))
            })
            .or_else(|| tracks.first())
            .or_else(|| artists.first())
            .or_else(|| albums.first())
            .or_else(|| playlists.first())
            .cloned()
    };
    PartitionedPluginResults {
        best_match,
        artists,
        albums,
        playlists,
        tracks,
    }
}

fn is_playable_media(item: &MediaItem) -> bool {
    matches!(
        item.kind,
        MediaKind::Track | MediaKind::Radio | MediaKind::Unknown
    )
}

pub struct SearchPage {
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    covers: Entity<CoverCache>,
    playback: Entity<PlaybackEntity>,
    toast: Entity<ToastEntity>,
    /// 已启用插件的搜索聚合。`None` 时不发远程请求。
    plugin_host: Option<Arc<PluginHostManager>>,
    /// 顶栏放不下输入框时，这一页单独绘制一份；与顶栏共用同一个实例，查询状态只有一份。
    search: Entity<SearchBox>,
    scroll: ScrollHandle,
    scope_tab: SearchScopeTab,
    last_source: MusicSource,
    /// 搜索结果的缓存；查询词、可见投影或曲库数据没变就不重新匹配全部分组。
    results: Option<SearchCache>,
    remote_key: Option<RemoteSearchKey>,
    remote_results: Vec<PluginSearchGroup>,
    remote_cover_ids: HashSet<TrackId>,
    remote_loading: bool,
    remote_error: Option<String>,
    remote_task: Option<Task<()>>,
    expanded_artists: bool,
    expanded_albums: bool,
    expanded_playlists: bool,
    self_ref: WeakEntity<Self>,
    _subs: Vec<Subscription>,
}

#[derive(Clone, PartialEq, Eq)]
struct SearchKey {
    query: String,
    visible_generation: u64,
    content_revision: u64,
}

struct SearchCache {
    key: SearchKey,
    results: SearchResults,
    /// 当前结果里会用到封面的 id；封面完成事件据此过滤。
    cover_ids: HashSet<TrackId>,
}

/// 一帧搜索结果需要的全部数据，分组只保留要画的前几项。
struct SearchResults {
    total: usize,
    artist_total: usize,
    album_total: usize,
    list_total: usize,
    artists: Vec<ArtistGroup>,
    albums: Vec<AlbumGroup>,
    lists: Vec<(Scope, HeroInfo)>,
    top: Option<Track>,
}

impl SearchPage {
    pub fn new(
        library: Entity<LibraryEntity>,
        shell: Entity<ShellEntity>,
        covers: Entity<CoverCache>,
        search: Entity<SearchBox>,
        playback: Entity<PlaybackEntity>,
        toast: Entity<ToastEntity>,
        plugin_host: Option<Arc<PluginHostManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe_shell = cx.observe(&shell, |this, shell, cx| {
            let next_source = shell.read(cx).active_source().clone();
            if next_source != this.last_source {
                this.last_source = next_source;
                this.scope_tab = SearchScopeTab::ActiveSource;
                this.remote_key = None;
                this.remote_task = None;
                this.remote_results.clear();
                this.remote_error = None;
                this.expanded_artists = false;
                this.expanded_albums = false;
                this.expanded_playlists = false;
                this.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
        });
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        // 曲库自身不再 `notify`；搜索结果里的红心与关注由 `UserDataEntity` 独立通知。
        let user_sub = library
            .read(cx)
            .user_data()
            .map(|signal| cx.subscribe(&signal, |_, _, _: &UserDataEvent, cx| cx.notify()));
        // 只对当前结果中等待的封面重绘；整页 observe 会在每次解码时重算分组与 Hero。
        let on_cover = cx.subscribe(&covers, |this, _, event: &CoverCacheEvent, cx| {
            let relevant = match event {
                CoverCacheEvent::Ready(key) => {
                    let id = key.track_id();
                    this.results
                        .as_ref()
                        .is_some_and(|cache| cache.cover_ids.contains(&id))
                        || this.remote_cover_ids.contains(&id)
                }
                CoverCacheEvent::Evicted(_) | CoverCacheEvent::Cleared => true,
            };
            if relevant {
                cx.notify();
            }
        });

        let initial_source = shell.read(cx).active_source().clone();
        Self {
            library,
            shell,
            covers,
            playback,
            toast,
            plugin_host,
            search,
            scroll: ScrollHandle::new(),
            scope_tab: SearchScopeTab::ActiveSource,
            last_source: initial_source,
            results: None,
            remote_key: None,
            remote_results: Vec::new(),
            remote_cover_ids: HashSet::new(),
            remote_loading: false,
            remote_error: None,
            remote_task: None,
            expanded_artists: false,
            expanded_albums: false,
            expanded_playlists: false,
            self_ref: cx.entity().downgrade(),
            _subs: {
                let mut subs = vec![observe_shell, on_cover];
                subs.extend(user_sub);
                subs.extend(change_subs);
                subs
            },
        }
    }

    /// 搜索页当前是否应把曲目命中直接交给本地 `TrackList` 承载。
    /// 处于流媒体来源或「全部来源」模式时始终由 `SearchPage` 自行呈现。
    #[must_use]
    pub fn prefers_local_track_list(&self, cx: &App) -> bool {
        let local_mode = match self.scope_tab {
            SearchScopeTab::Local => true,
            SearchScopeTab::AllSources => false,
            SearchScopeTab::ActiveSource => self.shell.read(cx).is_local_source(),
        };
        if !local_mode {
            return false;
        }
        let library = self.library.read(cx);
        library.has_query() && library.visible_len() > 0
    }

    pub(super) fn effective_remote_target(&self, cx: &App) -> (bool, Option<(String, String)>) {
        let active_plugin = self
            .shell
            .read(cx)
            .active_source_info()
            .map(|info| (info.plugin_id.as_str(), info.name.as_str()));
        let (all_sources, target_plugin) = self.scope_tab.remote_target(active_plugin);
        (
            all_sources,
            target_plugin.map(|(id, name)| (id.to_owned(), name.to_owned())),
        )
    }

    pub(super) fn shows_local_results(&self, cx: &App) -> bool {
        match self.scope_tab {
            SearchScopeTab::Local | SearchScopeTab::AllSources => true,
            SearchScopeTab::ActiveSource => self.shell.read(cx).is_local_source(),
        }
    }

    pub(super) fn scope_tabs_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (has_sources, active_name) = {
            let shell = self.shell.read(cx);
            (
                !shell.music_sources().is_empty(),
                shell.active_source_info().map(|info| info.name.clone()),
            )
        };
        if !has_sources {
            return div().into_any_element();
        }
        let tabs: Vec<(SearchScopeTab, String)> = match active_name {
            Some(name) => vec![
                (SearchScopeTab::ActiveSource, name),
                (SearchScopeTab::Local, "本地音乐".to_owned()),
                (SearchScopeTab::AllSources, "全部来源".to_owned()),
            ],
            None => vec![
                (SearchScopeTab::ActiveSource, "本地音乐".to_owned()),
                (SearchScopeTab::AllSources, "全部来源".to_owned()),
            ],
        };
        let mut row = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM))
            .px(px(theme::PAGE_PAD))
            .pb(px(theme::GAP_MD));
        for (index, (tab, label)) in tabs.into_iter().enumerate() {
            let selected = self.scope_tab == tab;
            row = row.child(
                div()
                    .id(("search-scope-tab", index))
                    .px(px(12.))
                    .py(px(5.))
                    .rounded(px(theme::radius_sm()))
                    .cursor_pointer()
                    .text_size(px(theme::FONT_CAPTION))
                    .font_weight(if selected {
                        theme::WEIGHT_BUTTON
                    } else {
                        FontWeight::NORMAL
                    })
                    .bg(if selected {
                        theme::active_row_bg()
                    } else {
                        theme::elevated()
                    })
                    .text_color(if selected {
                        theme::active_row_fg()
                    } else {
                        theme::text_muted()
                    })
                    .hover(|style| {
                        if selected {
                            style.bg(theme::active_row_bg())
                        } else {
                            style.bg(theme::hover()).text_color(theme::text())
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.scope_tab != tab {
                            this.scope_tab = tab;
                            this.remote_key = None;
                            this.remote_error = None;
                            this.expanded_artists = false;
                            this.expanded_albums = false;
                            this.expanded_playlists = false;
                            this.scroll.set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        }
                    }))
                    .child(label),
            );
        }
        row.into_any_element()
    }

    fn sync_results(&mut self, query: &str, cx: &mut App) {
        let key = {
            let library = self.library.read(cx);
            SearchKey {
                query: query.to_owned(),
                visible_generation: library.visible_generation(),
                content_revision: library.content_revision(),
            }
        };
        if self.results.as_ref().is_some_and(|cache| cache.key == key) {
            return;
        }

        let terms = filter::parse_query(query);
        let (total, artist_total, album_total, list_total, artists, albums, lists, top) =
            App::update_entity(cx, &self.library, |library, app| {
                let total = library.visible_len();
                let all_artists = library.artists();
                let all_albums = library.albums();

                // 分组按名称匹配，与曲目匹配同口径（`filter::matches_name`）。
                // 分区块只画前 `BLOCK_MAX` 个，页头要的是命中总数，所以记命中下标而不是拷贝分组。
                let artist_hits: Vec<usize> = all_artists
                    .iter()
                    .enumerate()
                    .filter(|(_, group)| filter::matches_name(&group.name, &terms))
                    .map(|(index, _)| index)
                    .collect();
                let album_hits: Vec<usize> = all_albums
                    .iter()
                    .enumerate()
                    .filter(|(_, group)| filter::matches_name(&group.title, &terms))
                    .map(|(index, _)| index)
                    .collect();
                let artist_matches: Vec<ArtistGroup> = artist_hits
                    .iter()
                    .take(BLOCK_MAX)
                    .map(|&index| all_artists[index].clone())
                    .collect();
                let album_matches: Vec<AlbumGroup> = album_hits
                    .iter()
                    .take(BLOCK_MAX)
                    .map(|&index| all_albums[index].clone())
                    .collect();
                // 收藏是虚拟歌单，不在 `Collections` 里，匹配时必须先通过 `label_for` 取名字。
                let mut list_total = 0usize;
                let list_matches: Vec<(Scope, HeroInfo)> = library
                    .list_scopes()
                    .into_iter()
                    .filter_map(|scope| {
                        let name = library.label_for(&scope)?;
                        if !filter::matches_name(&name, &terms) {
                            return None;
                        }
                        let info = hero_for(library, &scope, app)?;
                        list_total += 1;
                        (list_total <= BLOCK_MAX).then_some((scope, info))
                    })
                    .collect();

                let top = if total > 0 {
                    library.visible_tracks(0..1).into_iter().next()
                } else {
                    None
                };

                (
                    total,
                    artist_hits.len(),
                    album_hits.len(),
                    list_total,
                    artist_matches,
                    album_matches,
                    list_matches,
                    top,
                )
            });

        let mut cover_ids = HashSet::new();
        for group in &artists {
            cover_ids.insert(group.representative);
        }
        for group in &albums {
            cover_ids.insert(group.representative);
        }
        for (_, info) in &lists {
            if let Some(id) = info.cover_id {
                cover_ids.insert(id);
            }
            if let Some(file) = &info.cover_file {
                cover_ids.insert(TrackId::from_path(file));
            }
        }
        if let Some(track) = &top {
            cover_ids.insert(track.id);
        }

        self.results = Some(SearchCache {
            key,
            results: SearchResults {
                total,
                artist_total,
                album_total,
                list_total,
                artists,
                albums,
                lists,
                top,
            },
            cover_ids,
        });
    }

    /// 查询或范围变化时向当前流媒体来源或全部已启用插件发起异步搜索。
    fn sync_remote(&mut self, query: &str, cx: &mut Context<Self>) {
        let (all_sources, target_plugin) = self.effective_remote_target(cx);
        let key = RemoteSearchKey {
            query: query.to_owned(),
            plugin_id: target_plugin.as_ref().map(|(id, _)| id.clone()),
            all_sources,
        };
        if self.remote_key.as_ref() == Some(&key) {
            return;
        }
        self.remote_task = None;
        self.remote_key = Some(key.clone());
        self.remote_results.clear();
        self.remote_cover_ids.clear();
        self.remote_loading = false;
        self.remote_error = None;
        self.expanded_artists = false;
        self.expanded_albums = false;
        self.expanded_playlists = false;
        self.scroll.set_offset(point(px(0.), px(0.)));
        if !all_sources && target_plugin.is_none() {
            return;
        }
        let Some(host) = self.plugin_host.clone() else {
            return;
        };
        let trimmed = query.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        self.remote_loading = true;
        let executor = cx.background_executor().clone();
        self.remote_task = Some(cx.spawn(async move |this, cx| {
            let outcome: Result<Vec<PluginSearchGroup>, String> = executor
                .spawn(async move {
                    if let Some((plugin_id, plugin_name)) = target_plugin {
                        host.search_plugin(&plugin_id, &trimmed, 30)
                            .map(|items| {
                                if items.is_empty() {
                                    Vec::new()
                                } else {
                                    vec![PluginSearchGroup {
                                        plugin_id,
                                        plugin_name,
                                        items,
                                    }]
                                }
                            })
                            .map_err(|error| error.to_string())
                    } else {
                        Ok(host.search_all(&trimmed, 16))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.remote_key.as_ref() != Some(&key) {
                    return;
                }
                this.remote_loading = false;
                this.remote_cover_ids.clear();
                match outcome {
                    Ok(groups) => {
                        for group in &groups {
                            super::plugin_page::sync_likes_from_plugin_items(
                                &group.plugin_id,
                                &group.items,
                                &this.library,
                                cx,
                            );
                            for item in &group.items {
                                if let Some(url) = item.cover_url.as_deref() {
                                    this.remote_cover_ids.insert(TrackId::from_remote(url));
                                }
                            }
                        }
                        this.remote_results = groups;
                        this.remote_error = None;
                    }
                    Err(error) => {
                        this.remote_results.clear();
                        this.remote_error = Some(error);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn play_remote(&mut self, plugin_id: String, item: &MediaItem, cx: &mut Context<Self>) {
        if !is_playable_media(item) {
            return;
        }
        let Some(host) = self.plugin_host.clone() else {
            return;
        };
        let queue_items: Vec<MediaItem> = self
            .remote_results
            .iter()
            .find(|group| group.plugin_id == plugin_id)
            .map(|group| {
                group
                    .items
                    .iter()
                    .filter(|entry| is_playable_media(entry))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .filter(|list| !list.is_empty())
            .unwrap_or_else(|| vec![item.clone()]);
        plugin_page::play_plugin_item_in_queue(
            host,
            plugin_id,
            item,
            &queue_items,
            &self.library,
            self.playback.clone(),
            self.toast.clone(),
            cx,
        );
    }

    fn sync_remote_like(
        &mut self,
        plugin_id: String,
        item_id: String,
        liked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host.clone() else {
            return;
        };
        let track_id = capstan_core::Track::remote_plugin(&plugin_id, &item_id, "", "", false).id;
        self.library
            .update(cx, |lib, cx| lib.set_remote_like(track_id, liked, cx));
        plugin_page::sync_plugin_like(
            host,
            plugin_id,
            item_id,
            liked,
            track_id,
            self.library.clone(),
            self.shell.clone(),
            self.toast.clone(),
            cx,
        );
    }

    fn summary(&self, cx: &App) -> String {
        let library = self.library.read(cx);
        let query = library.query();
        let query = query.trim();
        if query.is_empty() {
            if let Some(info) = self.shell.read(cx).active_source_info()
                && self.scope_tab == SearchScopeTab::ActiveSource
            {
                return format!("在 {} 中查找歌曲、歌手或专辑", info.name);
            }
            format!(
                "在 {} 首曲目里查找标题、艺术家或专辑",
                crate::common::thousands(library.len())
            )
        } else {
            format!("「{query}」的结果")
        }
    }
}

#[cfg(test)]
mod tests;
