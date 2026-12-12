//! 流媒体来源的原生歌单、专辑与艺术家详情页。
//! 复用本地详情页的头图框架、内联返回钮、列头与虚拟化行样式，保持全站一致的视觉语言。

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use capstan_core::{Track, format_duration};
use capstan_plugin_api::MediaItem;
use capstan_plugin_host::PluginHostManager;

use crate::common::thousands;
use crate::common::toast::ToastEntity;
use crate::components::detail::{
    HeroKind, album_inset, cover_size, eyebrow_row, framed_cover, hero_more_trigger,
    hero_play_button, inset_item,
};
use crate::components::plugin_page::{
    format_plugin_host_error, item_artist_links, open_plugin_artist, play_plugin_item_in_queue,
    remote_cover_thumb, sync_likes_from_plugin_items, sync_plugin_like,
};
use crate::cover::{CoverCache, CoverCacheEvent};
use crate::entities::{LibraryEntity, PlaybackEntity, UserDataEvent};
use crate::icon::Glyph;
use crate::platform::*;
use crate::shell::{Breakpoint, NavSection, PanelTab, PluginDetailRef, ShellEntity};
use crate::theme;

const INDEX_COL_W: f32 = 44.0;
const ALBUM_COL_W: f32 = 220.0;
const LIKE_COL_W: f32 = 52.0;

#[derive(Clone)]
struct CachedDetail {
    title: Option<String>,
    subtitle: Option<String>,
    cover: Option<String>,
    artist_links: Vec<(String, String)>,
    items: Rc<Vec<MediaItem>>,
}

/// 详情缓存的上限。每个条目都含整份曲目快照，长期浏览大量节点时必须有界。
const DETAIL_CACHE_LIMIT: usize = 128;

/// 详情缓存 + LRU 顺序。`get` 会刷新顺序，超过上限从最久未用的开始淘汰。
#[derive(Default)]
struct DetailCache {
    entries: HashMap<(String, String), CachedDetail>,
    order: VecDeque<(String, String)>,
}

impl DetailCache {
    /// 取一条缓存并刷新它的最近使用顺序。
    fn get(&mut self, key: &(String, String)) -> Option<CachedDetail> {
        let detail = self.entries.get(key)?.clone();
        self.touch(key);
        Some(detail)
    }

    /// 写入一条缓存；超过上限时淘汰最久未用的条目。
    fn insert(&mut self, key: &(String, String), detail: CachedDetail) {
        let key = key.to_owned();
        self.touch(&key);
        self.entries.insert(key, detail);
        while self.entries.len() > DETAIL_CACHE_LIMIT {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    fn touch(&mut self, key: &(String, String)) {
        if let Some(position) = self.order.iter().position(|existing| existing == key) {
            self.order.remove(position);
        }
        self.order.push_back(key.clone());
    }

    fn remove(&mut self, key: &(String, String)) {
        self.entries.remove(key);
        if let Some(position) = self.order.iter().position(|existing| existing == key) {
            self.order.remove(position);
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&(String, String)) -> bool) {
        self.entries.retain(|key, _| keep(key));
        self.order.retain(keep);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

pub struct PluginDetailView {
    host: Option<Arc<PluginHostManager>>,
    playback: Entity<PlaybackEntity>,
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    covers: Entity<CoverCache>,
    toast: Entity<ToastEntity>,
    loaded_key: Option<(String, String)>,
    detail_cache: DetailCache,
    last_catalog_revision: u64,
    resolved_title: Option<String>,
    resolved_subtitle: Option<String>,
    resolved_cover: Option<String>,
    resolved_artist_links: Vec<(String, String)>,
    items: Rc<Vec<MediaItem>>,
    loading: bool,
    error: Option<String>,
    task: Option<Task<()>>,
    page: ListState,
    page_key: Option<(String, String)>,
    page_rows: usize,
    page_row_height: f32,
    page_breakpoint: Breakpoint,
    page_loading: bool,
    page_has_error: bool,
    self_ref: WeakEntity<Self>,
    _subs: Vec<Subscription>,
}

impl PluginDetailView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host: Option<Arc<PluginHostManager>>,
        playback: Entity<PlaybackEntity>,
        library: Entity<LibraryEntity>,
        shell: Entity<ShellEntity>,
        covers: Entity<CoverCache>,
        toast: Entity<ToastEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        let shell_sub = cx.observe(&shell, |_, _, cx| cx.notify());
        let cover_sub = cx.subscribe(&covers, |_, _, _: &CoverCacheEvent, cx| cx.notify());
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        // 曲库自身不再 `notify`；红心、关注状态由 `UserDataEntity` 独立通知。
        let user_sub = library
            .read(cx)
            .user_data()
            .map(|signal| cx.subscribe(&signal, |_, _, _: &UserDataEvent, cx| cx.notify()));
        let row_height = shell.read(cx).row_height();
        let breakpoint = shell.read(cx).breakpoint();
        let catalog_revision = shell.read(cx).plugin_catalog_revision();
        Self {
            host,
            playback,
            library,
            shell,
            covers,
            toast,
            loaded_key: None,
            detail_cache: DetailCache::default(),
            last_catalog_revision: catalog_revision,
            resolved_title: None,
            resolved_subtitle: None,
            resolved_cover: None,
            resolved_artist_links: Vec::new(),
            items: Rc::new(Vec::new()),
            loading: false,
            error: None,
            task: None,
            page: ListState::new(1, ListAlignment::Top, px(row_height * 4.0))
                .with_uniform_item_height(px(row_height)),
            page_key: None,
            page_rows: 0,
            page_row_height: row_height,
            page_breakpoint: breakpoint,
            page_loading: false,
            page_has_error: false,
            self_ref: cx.entity().downgrade(),
            _subs: {
                let mut subs = vec![shell_sub, cover_sub];
                subs.extend(user_sub);
                subs.extend(change_subs);
                subs
            },
        }
    }

    pub fn invalidate_cache(&mut self, cx: &mut Context<Self>) {
        self.loaded_key = None;
        self.detail_cache.clear();
        self.last_catalog_revision = self.shell.read(cx).plugin_catalog_revision();
        self.error = None;
        if self.shell.read(cx).nav_section() == NavSection::PluginDetail {
            self.sync(cx);
        }
        cx.notify();
    }

    fn current(&self, cx: &App) -> Option<PluginDetailRef> {
        self.shell.read(cx).plugin_detail().cloned()
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let rev = self.shell.read(cx).plugin_catalog_revision();
        if rev != self.last_catalog_revision {
            self.last_catalog_revision = rev;
            self.detail_cache.retain(|key| !is_mutable_node(&key.1));
            if let Some(detail) = self.current(cx) {
                let key = (detail.plugin_id.clone(), detail.node_id.clone());
                if self.loaded_key.as_ref() == Some(&key) && is_mutable_node(&detail.node_id) {
                    let show_loading = self.items.is_empty();
                    self.fetch(detail.plugin_id, detail.node_id, false, show_loading, cx);
                    return;
                }
            }
        }
        let Some(detail) = self.current(cx) else {
            return;
        };
        let key = (detail.plugin_id.clone(), detail.node_id.clone());
        if self.loaded_key.as_ref() == Some(&key) {
            return;
        }
        self.loaded_key = Some(key.clone());
        if let Some(cached) = self.detail_cache.get(&key) {
            self.resolved_title = cached.title.or_else(|| Some(detail.title.clone()));
            self.resolved_subtitle = cached.subtitle.or_else(|| detail.subtitle.clone());
            self.resolved_cover = cached.cover.or_else(|| detail.cover_url.clone());
            self.resolved_artist_links = cached.artist_links;
            self.items = cached.items;
            self.loading = false;
            self.error = None;
            return;
        }
        self.resolved_title = Some(detail.title.clone());
        self.resolved_subtitle.clone_from(&detail.subtitle);
        self.resolved_cover.clone_from(&detail.cover_url);
        self.resolved_artist_links.clear();
        self.items = Rc::new(Vec::new());
        self.fetch(detail.plugin_id, detail.node_id, false, true, cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = self.current(cx) else {
            return;
        };
        let key = (detail.plugin_id.clone(), detail.node_id.clone());
        self.detail_cache.remove(&key);
        self.loaded_key = Some(key);
        self.fetch(detail.plugin_id, detail.node_id, true, true, cx);
    }

    fn fetch(
        &mut self,
        plugin_id: String,
        node_id: String,
        force_refresh: bool,
        show_loading: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host.clone() else {
            self.loading = false;
            self.error = Some("插件运行时未启用".to_owned());
            cx.notify();
            return;
        };
        if show_loading {
            self.loading = true;
            self.error = None;
        }
        let expected = (plugin_id.clone(), node_id.clone());
        let executor = cx.background_executor().clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    if force_refresh {
                        let _ = host.invoke_ui_action(&plugin_id, "refresh_node", &node_id);
                    }
                    let tracks = host.browse_items(&plugin_id, &node_id, 0);
                    let meta = host.get_item(&plugin_id, &node_id).ok().flatten();
                    (meta, tracks)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.loaded_key.as_ref() != Some(&expected) {
                    return;
                }
                this.loading = false;
                let (meta, tracks) = result;
                if let Some(meta) = meta {
                    let meta_links = item_artist_links(&meta);
                    if !meta.title.trim().is_empty() {
                        this.resolved_title = Some(meta.title);
                    }
                    if meta.subtitle.is_some() {
                        this.resolved_subtitle = meta.subtitle;
                    }
                    if meta.cover_url.is_some() {
                        this.resolved_cover = meta.cover_url;
                    }
                    if !meta_links.is_empty() {
                        this.resolved_artist_links = meta_links;
                    }
                }
                match tracks {
                    Ok(items) => {
                        sync_likes_from_plugin_items(&expected.0, &items, &this.library, cx);
                        if this.resolved_cover.is_none() {
                            this.resolved_cover =
                                items.first().and_then(|item| item.cover_url.clone());
                        }
                        if this.resolved_artist_links.is_empty()
                            && let Some(first) = items.first()
                        {
                            this.resolved_artist_links = item_artist_links(first);
                        }
                        let items = Rc::new(items);
                        this.detail_cache.insert(
                            &expected,
                            CachedDetail {
                                title: this.resolved_title.clone(),
                                subtitle: this.resolved_subtitle.clone(),
                                cover: this.resolved_cover.clone(),
                                artist_links: this.resolved_artist_links.clone(),
                                items: Rc::clone(&items),
                            },
                        );
                        this.items = items;
                        this.error = None;
                        let meta_changed = this.current(cx).is_some_and(|detail| {
                            (this.resolved_cover.is_some()
                                && detail.cover_url != this.resolved_cover)
                                || (this.resolved_subtitle.is_some()
                                    && detail.subtitle != this.resolved_subtitle)
                        });
                        if force_refresh || (is_mutable_node(&expected.1) && meta_changed) {
                            let rev = this.shell.update(cx, ShellEntity::bump_plugin_catalog);
                            this.last_catalog_revision = rev;
                        }
                    }
                    Err(error) => {
                        if show_loading {
                            this.items = Rc::new(Vec::new());
                        }
                        this.error = Some(format_plugin_host_error(&error));
                    }
                }
                cx.notify();
            });
        }));
        if show_loading {
            cx.notify();
        }
    }

    fn play_at(&mut self, plugin_id: String, index: usize, cx: &mut Context<Self>) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let Some(item) = self.items.get(index).cloned() else {
            return;
        };
        play_plugin_item_in_queue(
            host,
            plugin_id,
            &item,
            self.items.as_slice(),
            &self.library,
            self.playback.clone(),
            self.toast.clone(),
            cx,
        );
    }

    fn play_shuffled(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len();
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0usize, |d| d.subsec_nanos() as usize);
        let start_idx = seed % len;
        if !self.library.read(cx).is_shuffle() {
            self.library.update(cx, LibraryEntity::toggle_shuffle);
        }
        self.play_at(plugin_id, start_idx, cx);
    }

    fn toggle_like(
        &mut self,
        plugin_id: String,
        item_id: String,
        liked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let track_id =
            Track::remote_plugin(&plugin_id, &item_id, String::new(), String::new(), false).id;
        self.library
            .update(cx, |lib, cx| lib.set_remote_like(track_id, liked, cx));
        sync_plugin_like(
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

    fn sync_list_state(&mut self, key: &(String, String), row_height: f32, breakpoint: Breakpoint) {
        let count = self.items.len();
        let has_error = self.error.is_some();
        let overdraw = px(row_height * 4.0);
        if self.page_key.as_ref() == Some(key) {
            if count != self.page_rows {
                self.page.splice(1..self.page_rows + 1, count);
                self.page = self.page.clone().with_uniform_item_height(px(row_height));
                self.page_rows = count;
                self.page.remeasure_items(0..1);
            }
            if (row_height - self.page_row_height).abs() >= 0.5
                || breakpoint != self.page_breakpoint
                || self.loading != self.page_loading
                || has_error != self.page_has_error
            {
                self.page = self.page.clone().with_uniform_item_height(px(row_height));
                self.page.remeasure_items(0..1);
                self.page_row_height = row_height;
                self.page_breakpoint = breakpoint;
                self.page_loading = self.loading;
                self.page_has_error = has_error;
            }
        } else {
            self.page = ListState::new(count + 1, ListAlignment::Top, overdraw)
                .with_uniform_item_height(px(row_height));
            self.page_key = Some(key.clone());
            self.page_rows = count;
            self.page_row_height = row_height;
            self.page_breakpoint = breakpoint;
            self.page_loading = self.loading;
            self.page_has_error = has_error;
        }
    }
}

impl Render for PluginDetailView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(cx);
        let Some(detail) = self.current(cx) else {
            return div().into_any_element();
        };

        let key = (detail.plugin_id.clone(), detail.node_id.clone());
        let breakpoint = self.shell.read(cx).breakpoint();
        let row_height = self.shell.read(cx).row_height();
        let two_lines = self.shell.read(cx).density() == crate::shell::Density::Comfortable;
        self.sync_list_state(&key, row_height, breakpoint);

        let (hero_kind, kind_en, tag) = detail_kind(&detail);
        let show_album_col = breakpoint.shows_album_column() && hero_kind != HeroKind::Album;

        let title = self
            .resolved_title
            .clone()
            .unwrap_or_else(|| detail.title.clone());
        let raw_subtitle = self
            .resolved_subtitle
            .clone()
            .or_else(|| detail.subtitle.clone());
        let subtitle = clean_subtitle(hero_kind, raw_subtitle.as_deref(), &detail.plugin_name);
        let cover_url = self
            .resolved_cover
            .clone()
            .or_else(|| detail.cover_url.clone());
        let artist_links = Rc::new(self.resolved_artist_links.clone());

        let items = Rc::clone(&self.items);
        let album_detail = theme::aligned_track_table() && hero_kind == HeroKind::Album;
        let shared_art = album_detail && items.iter().all(|item| item.cover_url == cover_url);
        let thumb_size = (!shared_art).then_some(if two_lines { 40.0 } else { 32.0 });
        let inset = if album_detail {
            let width = self.shell.read(cx).center_width();
            let fixed = theme::ROW_PAD_LEFT
                + theme::GAP_MD
                + INDEX_COL_W
                + LIKE_COL_W
                + theme::COLUMN_TIME_W;
            album_inset(width - fixed)
        } else {
            0.
        };
        let loading = self.loading;
        let error = self.error.clone();
        let meta_text = format_meta(items.as_slice(), loading);

        let shell = self.shell.clone();
        let library = self.library.clone();
        let covers = self.covers.clone();
        let toast = self.toast.clone();
        let host = self.host.clone();
        let self_ref = self.self_ref.clone();
        let current_playing = self.library.read(cx).now_playing();
        let page = self.page.clone();

        let body = list(page.clone(), move |ix, window, cx| {
            if ix == 0 {
                return render_page_head(
                    &detail,
                    hero_kind,
                    kind_en,
                    tag,
                    &title,
                    subtitle.as_deref(),
                    artist_links.as_slice(),
                    cover_url.as_deref(),
                    &meta_text,
                    !items.is_empty(),
                    loading,
                    error.as_deref(),
                    show_album_col,
                    thumb_size,
                    inset,
                    &shell,
                    &library,
                    &covers,
                    &toast,
                    host.as_ref(),
                    &self_ref,
                    window,
                    cx,
                );
            }
            let index = ix - 1;
            let Some(item) = items.get(index) else {
                return div().into_any_element();
            };
            let row = render_track_row(
                index,
                item,
                &detail.plugin_id,
                &detail.plugin_name,
                hero_kind,
                current_playing,
                row_height,
                two_lines,
                thumb_size,
                show_album_col,
                &shell,
                &library,
                &covers,
                &toast,
                host.as_ref(),
                &self_ref,
                cx,
            );
            inset_item(row, inset)
        })
        .size_full();

        div()
            .relative()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .w_full()
                    .max_w(px(theme::CONTENT_MAX_W))
                    .h_full()
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .child(div().flex_1().min_h_0().child(body)),
            )
            .child(crate::common::scroll::scrollbar(
                &self.page,
                "plugin-detail-scrollbar",
            ))
            .into_any_element()
    }
}

fn is_mutable_node(node_id: &str) -> bool {
    node_id == "cloud" || node_id == "daily" || node_id.starts_with("pl:")
}

fn detail_kind(detail: &PluginDetailRef) -> (HeroKind, &'static str, &'static str) {
    if detail.node_id == "daily" || detail.kind_label == "每日推荐" {
        (HeroKind::DailyMix, "Daily Mix", "每日推荐")
    } else if detail.node_id == "cloud" || detail.kind_label == "音乐云盘" {
        (HeroKind::Collection, "Cloud Disk", "音乐云盘")
    } else if detail.node_id.starts_with("alb:") || detail.kind_label == "专辑" {
        (HeroKind::Album, "Album", "专辑")
    } else if detail.node_id.starts_with("art:") || detail.kind_label == "艺术家" {
        (HeroKind::Artist, "Artist", "艺术家")
    } else {
        (HeroKind::Collection, "Playlist", "歌单")
    }
}

/// 去掉与底部曲目数重复的纯「N 首」副标题，让歌单头图信息与本地歌单保持清爽层次。
fn clean_subtitle(kind: HeroKind, raw: Option<&str>, plugin_name: &str) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|text| !text.is_empty());
    match (kind, trimmed) {
        (HeroKind::Collection, Some(text)) if is_plain_count_label(text) => {
            Some(plugin_name.to_owned())
        }
        (HeroKind::Collection, None) => Some(plugin_name.to_owned()),
        (_, Some(text)) => Some(text.to_owned()),
        (_, None) => None,
    }
}

fn is_plain_count_label(text: &str) -> bool {
    text.strip_suffix("首云盘曲目")
        .or_else(|| text.strip_suffix("首"))
        .map(str::trim)
        .is_some_and(|digits| {
            !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit() || c == ',')
        })
}

fn format_meta(items: &[MediaItem], loading: bool) -> String {
    if loading && items.is_empty() {
        return "正在加载曲目…".to_owned();
    }
    if items.is_empty() {
        return "还没有曲目".to_owned();
    }
    let all_have_duration = items.iter().all(|item| item.duration_ms.is_some());
    if all_have_duration {
        let total_ms: u64 = items.iter().filter_map(|item| item.duration_ms).sum();
        format!(
            "{} 首 │ {}",
            thousands(items.len()),
            format_duration(Duration::from_millis(total_ms))
        )
    } else {
        format!("{} 首", thousands(items.len()))
    }
}

#[allow(clippy::too_many_arguments)]
fn render_page_head(
    detail: &PluginDetailRef,
    hero_kind: HeroKind,
    kind_en: &str,
    tag: &str,
    title: &str,
    subtitle: Option<&str>,
    artist_links: &[(String, String)],
    cover_url: Option<&str>,
    meta_text: &str,
    can_play: bool,
    loading: bool,
    error: Option<&str>,
    show_album_col: bool,
    thumb_size: Option<f32>,
    inset: f32,
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
    covers: &Entity<CoverCache>,
    toast: &Entity<ToastEntity>,
    host: Option<&Arc<PluginHostManager>>,
    self_ref: &WeakEntity<PluginDetailView>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let cover_px = cover_size();
    let cover_radius = if hero_kind == HeroKind::Artist && !theme::is_industrial() {
        cover_px / 2.0
    } else {
        theme::radius_lg()
    };
    let cover_fallback = if hero_kind == HeroKind::Artist {
        Glyph::Artist
    } else {
        Glyph::Music
    };
    let cover_inner = remote_cover_thumb(
        covers,
        Some(detail.plugin_id.as_str()),
        cover_url,
        cover_px,
        cover_radius,
        cover_fallback,
        cx,
    );

    let play_label = match hero_kind {
        HeroKind::Album => format!("从《{title}》的第一首开始播放"),
        HeroKind::Artist => format!("从 {title} 的热门歌曲开始播放"),
        HeroKind::Collection => format!("播放歌单「{title}」"),
        HeroKind::DailyMix => "播放今日推荐".to_owned(),
    };
    let shuffle_label = match hero_kind {
        HeroKind::Album => format!("随机播放《{title}》"),
        HeroKind::Artist => format!("随机播放 {title}"),
        HeroKind::Collection => format!("随机播放歌单「{title}」"),
        HeroKind::DailyMix => "随机播放今日推荐".to_owned(),
    };

    let play_entity = self_ref.clone();
    let play_plugin = detail.plugin_id.clone();
    let play_btn = hero_play_button("plugin-hero-play", play_label, can_play, move |_, _, cx| {
        let _ = play_entity.update(cx, |this, cx| {
            this.play_at(play_plugin.clone(), 0, cx);
        });
    });

    let shuffle_entity = self_ref.clone();
    let shuffle_plugin = detail.plugin_id.clone();
    let shuffle_btn = crate::common::button::toggle_chip(
        "plugin-hero-shuffle",
        Glyph::Shuffle,
        "随机播放",
        false,
    )
    .when(!can_play, |btn| btn.opacity(0.45))
    .tooltip(crate::common::tooltip::builder(shuffle_label))
    .on_click(move |_, _, cx| {
        if can_play {
            let _ = shuffle_entity.update(cx, |this, cx| {
                this.play_shuffled(shuffle_plugin.clone(), cx);
            });
        }
    });

    let more_shell = shell.clone();
    let more_entity = self_ref.clone();
    let more_plugin_id = detail.plugin_id.clone();
    let more_plugin_name = detail.plugin_name.clone();
    let more_btn = crate::common::menu::dropdown(
        hero_more_trigger("plugin-hero-more"),
        Anchor::TopLeft,
        move |menu, _, _| {
            let refresh_entity = more_entity.clone();
            let queue_shell = more_shell.clone();
            let now_shell = more_shell.clone();
            let custom_shell = more_shell.clone();
            let custom_id = more_plugin_id.clone();
            menu.item(
                PopupMenuItem::new("刷新曲目列表").on_click(move |_, _, cx| {
                    let _ = refresh_entity.update(cx, PluginDetailView::reload);
                }),
            )
            .separator()
            .item(
                PopupMenuItem::new("打开播放队列").on_click(move |_, _, cx| {
                    queue_shell.update(cx, |shell, cx| shell.toggle_panel(PanelTab::Queue, cx));
                }),
            )
            .item(
                PopupMenuItem::new("打开正在播放").on_click(move |_, _, cx| {
                    now_shell.update(cx, |shell, cx| shell.toggle_panel(PanelTab::NowPlaying, cx));
                }),
            )
            .separator()
            .item(
                PopupMenuItem::new(format!("「{more_plugin_name}」设置")).on_click(
                    move |_, _, cx| {
                        custom_shell.update(cx, |shell, cx| {
                            shell.open_plugin_settings(Some(custom_id.clone()), cx);
                        });
                    },
                ),
            )
        },
    );

    let subtitle_el = subtitle.map(|sub| {
        if hero_kind == HeroKind::Album
            && !crate::components::artist_links::clickable_artists(Some(sub)).is_empty()
        {
            let art_shell = shell.clone();
            let art_toast = toast.clone();
            let art_host = host.cloned();
            let art_plugin_id = detail.plugin_id.clone();
            let art_plugin_name = detail.plugin_name.clone();
            let links = artist_links.to_vec();
            crate::components::artist_links::artist_links(
                "plugin-hero-artist-links",
                Some(sub),
                " / ",
                move |name, _, _, cx| {
                    let known_id = links
                        .iter()
                        .find(|(label, _)| label.trim().eq_ignore_ascii_case(name.trim()))
                        .map(|(_, id)| id.clone())
                        .or_else(|| (links.len() == 1).then(|| links[0].1.clone()));
                    open_plugin_artist(
                        art_plugin_id.clone(),
                        art_plugin_name.clone(),
                        &name,
                        known_id,
                        None,
                        art_host.clone(),
                        art_shell.clone(),
                        Some(art_toast.clone()),
                        cx,
                    );
                },
            )
            .text_size(px(theme::FONT_SUBTITLE))
            .font_weight(theme::WEIGHT_BUTTON)
            .text_color(theme::text_muted())
            .into_any_element()
        } else {
            div()
                .text_size(px(theme::FONT_SUBTITLE))
                .font_weight(theme::WEIGHT_BUTTON)
                .text_color(theme::text_muted())
                .child(sub.to_owned())
                .into_any_element()
        }
    });

    let top_row = eyebrow_row(kind_en, tag, shell.clone(), library.clone(), window, cx);
    let hero = div()
        .flex_none()
        .flex()
        .flex_col()
        .px(px(theme::GAP_XL))
        .pt(px(crate::root::BACK_INSET_TOP))
        .pb(px(theme::GAP_LG))
        .when(theme::is_industrial(), |el| {
            el.border_b_1().border_color(theme::border())
        })
        .child(top_row)
        .child(
            div()
                .flex()
                .items_end()
                .gap(px(theme::GAP_XL))
                .mt(px(theme::GAP_MD))
                .child(framed_cover(cover_inner, hero_kind))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(theme::GAP_SM))
                        .justify_end()
                        .pb(px(6.0))
                        .child(crate::common::section::page_title(title.to_owned()))
                        .children(super::detail::hero_divider())
                        .when_some(subtitle_el, ParentElement::child)
                        .child(crate::common::section::field(meta_text.to_owned()))
                        .child(
                            div()
                                .mt(px(theme::GAP_XS))
                                .flex()
                                .items_center()
                                .min_w_0()
                                .gap(px(theme::GAP_MD))
                                .child(play_btn)
                                .child(shuffle_btn)
                                .child(more_btn),
                        ),
                ),
        );

    let mut head = div().flex_none().flex().flex_col().w_full().child(hero);

    if can_play {
        let header = render_column_header(show_album_col, thumb_size);
        head = head.child(inset_item(header.into_any_element(), inset));
    } else if let Some(err) = error {
        head = head.child(
            div()
                .px(px(theme::GAP_XL))
                .py(px(theme::GAP_XL))
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text_muted())
                .child(format!("加载失败：{err}")),
        );
    } else if loading {
        head = head.child(
            div()
                .px(px(theme::GAP_XL))
                .py(px(theme::GAP_XL))
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text_muted())
                .child("正在加载曲目列表…"),
        );
    } else {
        head = head.child(
            div()
                .px(px(theme::GAP_XL))
                .py(px(theme::GAP_XL))
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text_muted())
                .child("暂时没有可播放的曲目。"),
        );
    }

    head.into_any_element()
}

fn render_column_header(show_album_col: bool, thumb_size: Option<f32>) -> Div {
    let mut row = div()
        .flex_none()
        .h(px(theme::COLUMN_HEADER_H))
        .w_full()
        .flex()
        .items_center()
        .pl(px(theme::ROW_PAD_LEFT))
        .pr(px(theme::GAP_MD))
        .border_b_1()
        .border_color(theme::track_header_rule())
        .font(theme::ui_font())
        .text_size(px(theme::FONT_CAPTION))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(theme::text_muted())
        .when(theme::is_builtin_default(), |el| {
            el.font_weight(FontWeight::NORMAL)
                .text_color(theme::text_faint())
        })
        .child(
            div()
                .flex_none()
                .w(px(INDEX_COL_W))
                .flex()
                .items_center()
                .justify_end()
                .pr(px(theme::ROW_INDEX_GAP))
                .child("序号"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pl(px(thumb_size.map_or(0., |size| size + theme::GAP_MD)))
                .child("标题"),
        );

    if show_album_col {
        row = row.child(
            div()
                .flex_none()
                .w(px(ALBUM_COL_W))
                .pl(px(theme::GAP_MD))
                .child("专辑"),
        );
    }

    row.child(
        div()
            .flex_none()
            .w(px(LIKE_COL_W))
            .flex()
            .items_center()
            .justify_center()
            .child("喜欢"),
    )
    .child(
        div()
            .flex_none()
            .w(px(theme::COLUMN_TIME_W))
            .flex()
            .items_center()
            .justify_start()
            .when(theme::aligned_track_table(), Styled::justify_end)
            .child("时长"),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_track_row(
    index: usize,
    item: &MediaItem,
    plugin_id: &str,
    plugin_name: &str,
    hero_kind: HeroKind,
    current_playing: Option<capstan_core::TrackId>,
    row_height: f32,
    two_lines: bool,
    thumb_size: Option<f32>,
    show_album_col: bool,
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
    covers: &Entity<CoverCache>,
    toast: &Entity<ToastEntity>,
    host: Option<&Arc<PluginHostManager>>,
    self_ref: &WeakEntity<PluginDetailView>,
    cx: &mut App,
) -> AnyElement {
    let play_entity = self_ref.clone();
    let play_plugin = plugin_id.to_owned();
    let like_entity = self_ref.clone();
    let like_plugin = plugin_id.to_owned();
    let like_item = item.id.as_str().to_owned();
    let on_play: crate::components::remote_track::PlayAction = Rc::new(move |cx| {
        let _ = play_entity.update(cx, |this, cx| {
            this.play_at(play_plugin.clone(), index, cx);
        });
    });
    let on_like: crate::components::remote_track::LikeAction = Rc::new(move |liked, cx| {
        let _ = like_entity.update(cx, |this, cx| {
            this.toggle_like(like_plugin.clone(), like_item.clone(), liked, cx);
        });
    });

    crate::components::remote_track::render(
        crate::components::remote_track::RemoteTrackRow {
            index,
            item,
            plugin_id,
            plugin_name,
            current_playing,
            row_height,
            two_lines,
            thumb_size,
            show_album_col,
            show_artist: hero_kind != HeroKind::Artist,
            id_prefix: "plugin-detail",
            group_prefix: "plugin-detail",
            shell,
            library,
            covers,
            toast,
            host,
            on_play,
            on_like,
        },
        cx,
    )
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::{CachedDetail, DETAIL_CACHE_LIMIT, DetailCache};

    fn detail(tag: &str) -> CachedDetail {
        CachedDetail {
            title: Some(tag.to_owned()),
            subtitle: None,
            cover: None,
            artist_links: Vec::new(),
            items: Rc::new(Vec::new()),
        }
    }

    fn key(index: usize) -> (String, String) {
        (format!("plugin-{index}"), format!("node-{index}"))
    }

    #[test]
    fn detail_cache_is_bounded_and_evicts_least_recently_used() {
        let mut cache = DetailCache::default();
        for index in 0..DETAIL_CACHE_LIMIT {
            cache.insert(&key(index), detail("old"));
        }
        assert_eq!(cache.entries.len(), DETAIL_CACHE_LIMIT);

        // 访问 0 号，使它成为最近使用；随后插入新条目应当淘汰 1 号。
        assert!(cache.get(&key(0)).is_some());
        cache.insert(
            &(String::from("plugin-new"), String::from("node-new")),
            detail("new"),
        );

        assert_eq!(
            cache.entries.len(),
            DETAIL_CACHE_LIMIT,
            "缓存不得超过硬上限"
        );
        assert!(cache.get(&key(0)).is_some(), "刚访问过的条目不得淘汰");
        assert!(cache.get(&key(1)).is_none(), "最久未用的条目应被淘汰");
        assert!(
            cache
                .get(&(String::from("plugin-new"), String::from("node-new")))
                .is_some()
        );
    }

    #[test]
    fn removing_and_clearing_keeps_the_lru_order_in_sync() {
        let mut cache = DetailCache::default();
        cache.insert(&key(0), detail("a"));
        cache.insert(&key(1), detail("b"));
        cache.remove(&key(0));
        assert!(cache.get(&key(0)).is_none());
        cache.clear();
        assert!(cache.entries.is_empty() && cache.order.is_empty());
    }
}
