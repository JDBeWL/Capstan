//! 侧边栏，承载音乐来源切换、搜索入口、当前来源主导航与底部设置入口。
//! 宽、中窗口默认展开，窄窗口自动收为图标条。

use std::sync::Arc;

use capstan_core::TrackId;
use capstan_plugin_host::PluginHostManager;

use crate::components::search_box::SearchBox;
use crate::cover::{CoverCache, CoverCacheEvent, CoverKey};
use crate::entities::{LibraryEntity, Scope};
use crate::platform::*;
use crate::shell::{MusicSource, MusicSourceInfo, NavSection, ShellEntity, SidebarState};

mod card;
mod entries;
mod menu;
mod nav;

/// 侧栏品牌字标、折叠态品牌 C 标与音乐来源切换浮层锚点，分别由 `top_bar` 与 `source_switcher` 消费。
pub(crate) use card::{brand_badge, brand_row, source_popover_origin};
/// 保留旧配置反序列化兼容的类型，随 `Settings` 一并公开。
pub use entries::Listing;
/// 自建歌单右键菜单，供音乐库聚合页与搜索页复用。
pub(crate) use menu::collection_menu;

pub struct Sidebar {
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    covers: Entity<CoverCache>,
    search: Entity<SearchBox>,
    plugin_host: Option<Arc<PluginHostManager>>,
    /// 曲库计数悬停进入时递增，驱动数字重落动画。
    count_epoch: u64,
    _subs: Vec<Subscription>,
}

impl Sidebar {
    pub fn new(
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        covers: Entity<CoverCache>,
        search: Entity<SearchBox>,
        plugin_host: Option<Arc<PluginHostManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe_shell = cx.observe(&shell, |_, _, cx| cx.notify());
        let on_cover = cx.subscribe(&covers, |this, _, event: &CoverCacheEvent, cx| {
            let relevant = match event {
                CoverCacheEvent::Evicted(_) | CoverCacheEvent::Cleared => true,
                CoverCacheEvent::Ready(CoverKey::Remote(id, _)) => this
                    .shell
                    .read(cx)
                    .music_sources()
                    .iter()
                    .filter_map(|source| source.avatar_url.as_deref())
                    .any(|url| TrackId::from_remote(url) == *id),
                CoverCacheEvent::Ready(_) => false,
            };
            if relevant {
                cx.notify();
            }
        });
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);

        Self {
            shell,
            library,
            covers,
            search,
            plugin_host,
            count_epoch: 0,
            _subs: {
                let mut subs = vec![observe_shell, on_cover];
                subs.extend(change_subs);
                subs
            },
        }
    }
}

/// 一帧渲染从外壳与曲库采集的只读快照。
pub(super) struct SidebarFrame {
    pub(super) state: SidebarState,
    pub(super) window_width: f32,
    pub(super) nav: NavSection,
    pub(super) scope: Scope,
    pub(super) track_count: usize,
    pub(super) active_source: MusicSource,
    pub(super) source_info: Option<MusicSourceInfo>,
    pub(super) source_avatar: Option<Arc<RenderImage>>,
    pub(super) active_page_id: Option<String>,
    pub(super) switcher_open: bool,
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            state,
            window_width,
            nav,
            active_source,
            source_info,
            active_page_id,
            switcher_open,
            pending_avatars,
        ) = {
            let shell = self.shell.read(cx);
            let active_page_id = (shell.nav_section() == NavSection::PluginPage)
                .then(|| shell.plugin_page().map(|page| page.page_id.clone()))
                .flatten();
            let switcher_open = shell.source_switcher_open();
            let source_info = shell.active_source_info().cloned();
            let mut pending = Vec::new();
            if switcher_open {
                for source in shell.music_sources() {
                    if source.connected
                        && let Some(url) = &source.avatar_url
                    {
                        pending.push((source.plugin_id.clone(), url.clone()));
                    }
                }
            } else if let Some(source) = &source_info
                && source.connected
                && let Some(url) = &source.avatar_url
            {
                pending.push((source.plugin_id.clone(), url.clone()));
            }
            (
                shell.sidebar(),
                shell.width(),
                shell.nav_section(),
                shell.active_source().clone(),
                source_info,
                active_page_id,
                switcher_open,
                pending,
            )
        };

        let missing: Vec<(String, String)> = {
            let covers = self.covers.read(cx);
            pending_avatars
                .into_iter()
                .filter(|(_, url)| {
                    covers.ready_remote(url, 36.0).is_none()
                        && !covers.is_remote_loading(url, 36.0)
                        && !covers.is_remote_missing(url, 36.0)
                })
                .collect()
        };
        if !missing.is_empty() {
            self.covers.update(cx, |covers, cx| {
                for (plugin_id, url) in missing {
                    covers.request_remote(Some(plugin_id.as_str()), url, 36.0, cx);
                }
            });
        }

        let source_avatar = source_info
            .as_ref()
            .filter(|source| source.connected)
            .and_then(|source| source.avatar_url.as_deref())
            .and_then(|url| {
                let covers = self.covers.read(cx);
                covers
                    .ready_remote(url, 36.0)
                    .or_else(|| covers.fallback_ready_remote(url, 36.0))
            });

        let (scope, track_count) = {
            let library = self.library.read(cx);
            (library.scope().clone(), library.len())
        };

        let frame = SidebarFrame {
            state,
            window_width,
            nav,
            scope,
            track_count,
            active_source,
            source_info,
            source_avatar,
            active_page_id,
            switcher_open,
        };

        if frame.state.shows_labels() {
            self.render_expanded(&frame, window, cx)
        } else {
            self.render_icons(&frame, window, cx)
        }
    }
}
