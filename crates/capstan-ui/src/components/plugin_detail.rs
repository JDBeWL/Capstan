//! 流媒体来源的原生歌单、专辑与艺术家详情页。
//! 复用本地详情页的头图框架、内联返回钮、列头与虚拟化行样式，保持全站一致的视觉语言。

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use capstan_core::{Track, format_duration};
use capstan_plugin_api::MediaItem;
use capstan_plugin_host::PluginHostManager;

use crate::common::thousands;
use crate::common::toast::ToastEntity;
use crate::components::detail::{
    HeroKind, cover_size, eyebrow_row, framed_cover, hero_more_trigger, hero_play_button,
};
use crate::components::plugin_page::{
    format_plugin_host_error, item_album_id, item_artist_id_for, item_artist_links,
    open_plugin_album, open_plugin_artist, play_plugin_item_in_queue, remote_cover_thumb,
    sync_likes_from_plugin_items, sync_plugin_like, track_from_plugin_item,
};
use crate::cover::{CoverCache, CoverCacheEvent};
use crate::entities::{LibraryEntity, PlaybackEntity};
use crate::icon::{Glyph, icon, icon_inherit};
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

pub struct PluginDetailView {
    host: Option<Arc<PluginHostManager>>,
    playback: Entity<PlaybackEntity>,
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    covers: Entity<CoverCache>,
    toast: Entity<ToastEntity>,
    loaded_key: Option<(String, String)>,
    detail_cache: HashMap<(String, String), CachedDetail>,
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
        let lib_sub = cx.observe(&library, |_, _, cx| cx.notify());
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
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
            detail_cache: HashMap::new(),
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
                let mut subs = vec![shell_sub, cover_sub, lib_sub];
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
            self.detail_cache
                .retain(|(_, node_id), _| !is_mutable_node(node_id));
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
        if let Some(cached) = self.detail_cache.get(&key).cloned() {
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
                            expected.clone(),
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
        let thumb_size = if two_lines { 40.0 } else { 32.0 };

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
            render_track_row(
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
            )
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
    thumb_size: f32,
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
    covers: &Entity<CoverCache>,
    toast: &Entity<ToastEntity>,
    host: Option<&Arc<PluginHostManager>>,
    self_ref: &WeakEntity<PluginDetailView>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let plain = theme::is_plain();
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
                PopupMenuItem::new(format!("客制化「{more_plugin_name}」")).on_click(
                    move |_, _, cx| {
                        custom_shell.update(cx, |shell, cx| {
                            shell.open_plugin_center(Some(custom_id.clone()), cx);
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
        .when(!plain, |el| el.border_b_1().border_color(theme::border()))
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
                        .when(!plain, |col| {
                            col.child(
                                div()
                                    .w(px(160.))
                                    .child(crate::common::ornament::tri_strip()),
                            )
                        })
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
        head = head.child(render_column_header(show_album_col, thumb_size));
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

fn render_column_header(show_album_col: bool, thumb_size: f32) -> Div {
    let plain = theme::is_plain();
    let mut row = div()
        .flex_none()
        .h(px(theme::COLUMN_HEADER_H))
        .w_full()
        .flex()
        .items_center()
        .pl(px(theme::ROW_PAD_LEFT))
        .pr(px(theme::GAP_MD))
        .border_b_1()
        .border_color(if plain {
            theme::border_soft()
        } else {
            theme::text()
        })
        .font(theme::ui_font())
        .text_size(px(theme::FONT_CAPTION))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(theme::text_muted())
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
                .pl(px(thumb_size + theme::GAP_MD))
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
    thumb_size: f32,
    show_album_col: bool,
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
    covers: &Entity<CoverCache>,
    toast: &Entity<ToastEntity>,
    host: Option<&Arc<PluginHostManager>>,
    self_ref: &WeakEntity<PluginDetailView>,
    cx: &mut App,
) -> AnyElement {
    let plain = theme::is_plain();
    let industrial = theme::is_industrial();
    let track_id = track_from_plugin_item(plugin_id, item).id;
    let is_playing = current_playing == Some(track_id);
    let is_liked = library.read(cx).is_liked(cx, track_id);

    let item_id = item.id.as_str().to_owned();
    let title = item.title.clone();
    let artist = item.artist.clone().unwrap_or_default();
    let album = item.album.clone().unwrap_or_default();
    let album_id = item_album_id(item);
    let item_cover = item.cover_url.clone();
    let duration = item
        .duration_ms
        .map_or_else(String::new, |ms| format_duration(Duration::from_millis(ms)));

    let group: SharedString = format!("plugin-detail-row-{index}").into();
    let row_bg = if is_playing && !industrial {
        theme::active_row_bg()
    } else {
        theme::transparent()
    };
    let title_color = if is_playing && !industrial {
        theme::active_row_fg()
    } else {
        theme::text()
    };
    let title_weight = if is_playing {
        theme::WEIGHT_SUBTITLE
    } else {
        theme::WEIGHT_TRACK
    };

    let thumb = remote_cover_thumb(
        covers,
        item_cover.as_deref(),
        thumb_size,
        theme::radius_sm(),
        Glyph::Music,
        cx,
    );

    let index_cell: AnyElement = if is_playing {
        let badge = if plain {
            div()
                .font(theme::field_font())
                .text_size(px(theme::FONT_BODY))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::active_row_fg())
                .child(format!("{}", index + 1))
                .into_any_element()
        } else if theme::is_textured() {
            div()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .w(px(28.))
                .h(px(20.))
                .child(crate::common::shittim::skewed_plate(
                    crate::common::shittim::SkewPlateSpec {
                        top: theme::accent(),
                        bottom: theme::accent_hover(),
                        bevel: theme::border_strong(),
                        outline: None,
                        bevel_px: 0.0,
                        specular: false,
                    },
                ))
                .child(
                    div()
                        .relative()
                        .font(theme::field_font())
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_on_accent())
                        .child(format!("{}", index + 1)),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .justify_center()
                .w(px(24.))
                .h(px(18.))
                .bg(theme::accent())
                .relative()
                .child(crate::common::ornament::cut_br(theme::CUT_SM, theme::bg()))
                .child(
                    div()
                        .font(theme::field_font())
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_on_accent())
                        .child(format!("{}", index + 1)),
                )
                .into_any_element()
        };
        div()
            .flex_none()
            .w(px(INDEX_COL_W))
            .flex()
            .justify_end()
            .pr(px(theme::ROW_INDEX_GAP))
            .child(badge)
            .into_any_element()
    } else {
        div()
            .flex_none()
            .relative()
            .w(px(INDEX_COL_W))
            .flex()
            .items_center()
            .justify_end()
            .pr(px(theme::ROW_INDEX_GAP))
            .child(
                div()
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_BODY))
                    .text_color(theme::text_faint())
                    .group_hover(group.clone(), |style| style.opacity(0.0))
                    .child(format!("{}", index + 1)),
            )
            .child(
                div()
                    .absolute()
                    .right(px(theme::ROW_INDEX_GAP))
                    .top(relative(0.5))
                    .mt(px(-6.))
                    .size(px(12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(0.0)
                    .group_hover(group.clone(), |style| style.opacity(1.0))
                    .child(icon(Glyph::Play, 10., theme::text())),
            )
            .into_any_element()
    };

    let artist_el = (!artist.is_empty() && hero_kind != HeroKind::Artist).then(|| {
        let art_shell = shell.clone();
        let art_toast = toast.clone();
        let art_host = host.cloned();
        let art_plugin_id = plugin_id.to_owned();
        let art_plugin_name = plugin_name.to_owned();
        let art_item = item.clone();
        crate::components::artist_links::artist_links(
            format!("plugin-detail-artist-{index}"),
            Some(&artist),
            " / ",
            move |name, _, _, cx| {
                let known_id = item_artist_id_for(&art_item, &name);
                open_plugin_artist(
                    art_plugin_id.clone(),
                    art_plugin_name.clone(),
                    &name,
                    known_id,
                    Some(art_item.id.as_str().to_owned()),
                    art_host.clone(),
                    art_shell.clone(),
                    Some(art_toast.clone()),
                    cx,
                );
            },
        )
        .text_size(px(theme::FONT_CAPTION))
        .text_color(theme::text_muted())
        .into_any_element()
    });

    let title_block = if two_lines {
        div()
            .flex_1()
            .min_w_0()
            .pr(px(theme::GAP_MD))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_XS))
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::FONT_TRACK))
                            .font_weight(title_weight)
                            .text_color(title_color)
                            .child(title),
                    )
                    .when(item.is_live, |line| {
                        line.child(
                            div()
                                .flex_none()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(theme::radius_sm()))
                                .bg(theme::accent())
                                .text_color(theme::text_on_accent())
                                .text_size(px(theme::FONT_MICRO))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .child("LIVE"),
                        )
                    }),
            )
            .when_some(artist_el, ParentElement::child)
    } else {
        div()
            .flex_1()
            .min_w_0()
            .pr(px(theme::GAP_MD))
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.0)
                    .truncate()
                    .text_size(px(theme::FONT_TRACK))
                    .font_weight(title_weight)
                    .text_color(title_color)
                    .child(title),
            )
            .when_some(artist_el, |line, artist_node| {
                line.child(div().min_w_0().flex_shrink(2.0).child(artist_node))
            })
    };

    let album_cell = show_album_col.then(|| {
        let mut cell = div()
            .flex_none()
            .w(px(ALBUM_COL_W))
            .pl(px(theme::GAP_MD))
            .pr(px(theme::GAP_MD))
            .text_size(px(theme::FONT_CAPTION))
            .text_color(theme::text_muted());
        if album.is_empty() {
            cell = cell.child(div().min_w_0().truncate().child("—"));
        } else {
            let alb_shell = shell.clone();
            let alb_toast = toast.clone();
            let alb_host = host.cloned();
            let alb_plugin_id = plugin_id.to_owned();
            let alb_plugin_name = plugin_name.to_owned();
            let alb_title = album.clone();
            let alb_artist = (!artist.is_empty()).then(|| artist.clone());
            let alb_cover = item_cover.clone();
            let alb_known_id = album_id.clone();
            let alb_track_id = item_id.clone();
            cell = cell.child(
                div()
                    .id(("plugin-detail-album", index))
                    .min_w_0()
                    .truncate()
                    .cursor_pointer()
                    .hover(|style| style.text_color(theme::text()).underline())
                    .tooltip(crate::common::tooltip::builder(format!(
                        "打开专辑《{album}》"
                    )))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        open_plugin_album(
                            alb_plugin_id.clone(),
                            alb_plugin_name.clone(),
                            &alb_title,
                            alb_artist.clone(),
                            alb_cover.clone(),
                            alb_known_id.clone(),
                            Some(alb_track_id.clone()),
                            alb_host.clone(),
                            alb_shell.clone(),
                            Some(alb_toast.clone()),
                            cx,
                        );
                    })
                    .child(album.clone()),
            );
        }
        cell
    });

    let like_entity = self_ref.clone();
    let like_plugin = plugin_id.to_owned();
    let like_item_id = item_id.clone();
    let like_cell = div()
        .flex_none()
        .w(px(LIKE_COL_W))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id(("plugin-detail-like", index))
                .size(px(28.))
                .rounded(px(theme::radius_sm()))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(if is_liked {
                    theme::like_accent()
                } else {
                    theme::text_faint()
                })
                .hover(|style| {
                    style.bg(theme::elevated()).text_color(if is_liked {
                        theme::like_accent()
                    } else {
                        theme::text()
                    })
                })
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = like_entity.update(cx, |this, cx| {
                        this.toggle_like(like_plugin.clone(), like_item_id.clone(), !is_liked, cx);
                    });
                })
                .child(icon_inherit(
                    if is_liked {
                        Glyph::HeartFilled
                    } else {
                        Glyph::Heart
                    },
                    14.,
                )),
        );

    let play_entity = self_ref.clone();
    let play_plugin = plugin_id.to_owned();
    let menu_play_entity = self_ref.clone();
    let menu_play_plugin = plugin_id.to_owned();
    let menu_like_entity = self_ref.clone();
    let menu_like_plugin = plugin_id.to_owned();
    let menu_like_id = item_id.clone();
    let menu_shell = shell.clone();
    let menu_toast = toast.clone();
    let menu_host = host.cloned();
    let menu_plugin_id = plugin_id.to_owned();
    let menu_plugin_name = plugin_name.to_owned();
    let menu_album = (!album.is_empty()).then_some((album, album_id, item_cover));
    let first_artist = crate::components::artist_links::clickable_artists(Some(&artist))
        .into_iter()
        .next()
        .map(str::to_owned);
    let menu_artist = first_artist.map(|name| {
        let known_id = item_artist_id_for(item, &name);
        (name, known_id)
    });
    let menu_track_id = item_id;

    div()
        .id(("plugin-detail-row", index))
        .group(group)
        .relative()
        .h(px(row_height))
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .pl(px(theme::ROW_PAD_LEFT))
        .pr(px(theme::GAP_MD))
        .when(plain, |el| el.rounded(px(theme::radius_md())))
        .when(!plain, |el| {
            el.border_b_1().border_color(theme::border_soft())
        })
        .bg(row_bg)
        .cursor_pointer()
        .hover(move |style| {
            if is_playing && !industrial {
                style.bg(theme::active_row_bg())
            } else {
                style.bg(theme::hover())
            }
        })
        .on_click(move |_, _, cx| {
            let _ = play_entity.update(cx, |this, cx| {
                this.play_at(play_plugin.clone(), index, cx);
            });
        })
        .child(index_cell)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .child(thumb)
                .child(title_block),
        )
        .children(album_cell)
        .child(like_cell)
        .child(
            div()
                .flex_none()
                .w(px(theme::COLUMN_TIME_W))
                .font(theme::field_font())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(duration),
        )
        .context_menu(move |menu, _, _| {
            let play_e = menu_play_entity.clone();
            let play_p = menu_play_plugin.clone();
            let like_e = menu_like_entity.clone();
            let like_p = menu_like_plugin.clone();
            let like_i = menu_like_id.clone();
            let mut menu = menu
                .item(PopupMenuItem::new("播放").on_click(move |_, _, cx| {
                    let _ = play_e.update(cx, |this, cx| {
                        this.play_at(play_p.clone(), index, cx);
                    });
                }))
                .item(
                    PopupMenuItem::new(if is_liked { "取消喜欢" } else { "喜欢" }).on_click(
                        move |_, _, cx| {
                            let _ = like_e.update(cx, |this, cx| {
                                this.toggle_like(like_p.clone(), like_i.clone(), !is_liked, cx);
                            });
                        },
                    ),
                );

            if menu_album.is_some() || menu_artist.is_some() {
                menu = menu.separator();
            }
            if let Some((alb_title, al_id, alb_cover)) = menu_album.clone() {
                let alb_shell = menu_shell.clone();
                let alb_toast = menu_toast.clone();
                let alb_host = menu_host.clone();
                let pid = menu_plugin_id.clone();
                let pname = menu_plugin_name.clone();
                let subtitle = menu_artist.as_ref().map(|(name, _)| name.clone());
                let tid = menu_track_id.clone();
                menu = menu.item(
                    crate::common::menu::long_item(format!("查看专辑《{alb_title}》")).on_click(
                        move |_, _, cx| {
                            open_plugin_album(
                                pid.clone(),
                                pname.clone(),
                                &alb_title,
                                subtitle.clone(),
                                alb_cover.clone(),
                                al_id.clone(),
                                Some(tid.clone()),
                                alb_host.clone(),
                                alb_shell.clone(),
                                Some(alb_toast.clone()),
                                cx,
                            );
                        },
                    ),
                );
            }
            if let Some((art_title, aid)) = menu_artist.clone() {
                let art_shell = menu_shell.clone();
                let art_toast = menu_toast.clone();
                let art_host = menu_host.clone();
                let pid = menu_plugin_id.clone();
                let pname = menu_plugin_name.clone();
                let tid = menu_track_id.clone();
                menu = menu.item(
                    crate::common::menu::long_item(format!("查看艺术家 {art_title}")).on_click(
                        move |_, _, cx| {
                            open_plugin_artist(
                                pid.clone(),
                                pname.clone(),
                                &art_title,
                                aid.clone(),
                                Some(tid.clone()),
                                art_host.clone(),
                                art_shell.clone(),
                                Some(art_toast.clone()),
                                cx,
                            );
                        },
                    ),
                );
            }
            menu
        })
        .into_any_element()
}
