//! 侧边栏。本地来源时上卡片是首页与曲库导航，下卡片列本地曲库内容；
//! 切换至流媒体音乐来源时，上卡片联动显示该来源页面，下卡片展示该来源的歌单与合集目录。

use std::sync::Arc;

use capstan_plugin_api::MediaItem;
use capstan_plugin_host::PluginHostManager;

use crate::common::toast::ToastEntity;
use crate::components::SettingsEntity;
use crate::cover::CoverCache;
use crate::entities::{LibraryEntity, PlaybackEntity};
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};
use crate::theme;

mod card;
mod entries;
mod menu;
mod nav;
mod thumb;

/// 侧栏列表的粒度。它是 `Settings::library_listing` 的类型，随 `Settings` 一起公开。
pub use entries::Listing;
/// 歌单的右键菜单。
pub(crate) use menu::collection_menu;

pub struct Sidebar {
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    playback: Entity<PlaybackEntity>,
    covers: Entity<CoverCache>,
    toast: Entity<ToastEntity>,
    /// 手动粒度要写进设置才能跨启动保留。
    settings: Entity<SettingsEntity>,
    plugin_host: Option<Arc<PluginHostManager>>,
    /// Chip 手动筛选；`None` = 跟随主区区段（`entries::listing_for`）。
    /// 启动时取自 `Settings::library_listing`。
    listing_override: Option<Listing>,
    /// 上次渲染时的主区区段。切换到自带粒度的区段时改写筛选取值；
    /// 进详情、首页、搜索时保持不变，否则点开一行即撤销刚做的选择。
    /// 这类改写只是跟随当前区段，不写回设置。
    last_nav: NavSection,
    /// 曲库计数每次被悬停进入时加一。换元素的 id，乱码重新落定一次。
    count_epoch: u64,
    /// 下卡片的全量条目缓存；键只含粒度、分组代次与歌单内容代次。
    entries_cache: Option<entries::EntriesCache>,
    /// 当前已加载顶层目录的流媒体插件 ID。
    remote_loaded_plugin: Option<String>,
    remote_catalog_revision: u64,
    remote_roots: Vec<MediaItem>,
    remote_loading: bool,
    remote_error: Option<String>,
    remote_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl Sidebar {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        playback: Entity<PlaybackEntity>,
        covers: Entity<CoverCache>,
        toast: Entity<ToastEntity>,
        settings: Entity<SettingsEntity>,
        plugin_host: Option<Arc<PluginHostManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe_shell = cx.observe(&shell, |_, _, cx| cx.notify());
        let observe_library = cx.observe(&library, |_, _, cx| cx.notify());
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        // 封面解码完成时要重绘，否则缩略图一直停在占位图上。
        let observe_covers = cx.observe(&covers, |_, _, cx| cx.notify());

        // 起点取外壳当前的区段。留成别的值，首帧会把它当成一次切换，把刚恢复的粒度冲掉。
        let last_nav = shell.read(cx).nav_section();
        let remote_catalog_revision = shell.read(cx).plugin_catalog_revision();
        let listing_override = settings.read(cx).settings().library_listing;

        Self {
            shell,
            library,
            playback,
            covers,
            toast,
            settings,
            plugin_host,
            listing_override,
            last_nav,
            count_epoch: 0,
            entries_cache: None,
            remote_loaded_plugin: None,
            remote_catalog_revision,
            remote_roots: Vec::new(),
            remote_loading: false,
            remote_error: None,
            remote_task: None,
            _subs: {
                let mut subs = vec![observe_shell, observe_library, observe_covers];
                subs.extend(change_subs);
                subs
            },
        }
    }

    /// 插件登录、退出、启停或改完客制化设置后失效流媒体侧栏目录缓存。
    pub fn invalidate_remote(&mut self, cx: &mut Context<Self>) {
        self.remote_loaded_plugin = None;
        self.remote_error = None;
        self.remote_task = None;
        cx.notify();
    }

    /// 切换流媒体来源或目录代次推进时刷新顶层歌单目录；同代次重复渲染不重发请求。
    pub(super) fn sync_remote_roots(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        let revision = self.shell.read(cx).plugin_catalog_revision();
        let same_plugin = self.remote_loaded_plugin.as_deref() == Some(plugin_id);
        if same_plugin && self.remote_catalog_revision == revision {
            return;
        }
        if same_plugin && self.remote_loading {
            return;
        }
        self.remote_catalog_revision = revision;
        self.fetch_remote_roots(plugin_id.to_owned(), cx);
    }

    pub(super) fn fetch_remote_roots(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host.clone() else {
            self.remote_loaded_plugin = Some(plugin_id);
            self.remote_roots.clear();
            self.remote_loading = false;
            self.remote_error = Some("插件运行时未启用".to_owned());
            return;
        };
        let switching = self.remote_loaded_plugin.as_deref() != Some(plugin_id.as_str());
        self.remote_loaded_plugin = Some(plugin_id.clone());
        if switching {
            self.remote_roots.clear();
        }
        self.remote_loading = true;
        self.remote_error = None;
        let expected = plugin_id.clone();
        let executor = cx.background_executor().clone();
        self.remote_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { host.list_roots(&plugin_id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.remote_loaded_plugin.as_deref() != Some(expected.as_str()) {
                    return;
                }
                this.remote_loading = false;
                match result {
                    Ok(items) => {
                        this.remote_roots = items;
                        this.remote_error = None;
                    }
                    Err(error) => {
                        this.remote_error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 从侧栏悬停播放键直接播整个流媒体歌单或合集。
    pub(super) fn play_remote_collection(
        &mut self,
        plugin_id: String,
        node_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host.clone() else {
            return;
        };
        let executor = cx.background_executor().clone();
        let library = self.library.clone();
        let playback = self.playback.clone();
        let toast = self.toast.clone();
        let plugin_for_browse = plugin_id.clone();
        let host_for_browse = Arc::clone(&host);
        cx.spawn(async move |_, cx| {
            let result = executor
                .spawn(async move { host_for_browse.browse_items(&plugin_for_browse, &node_id, 0) })
                .await;
            cx.update(|cx| match result {
                Ok(items) if !items.is_empty() => {
                    let first = items[0].clone();
                    crate::components::plugin_page::play_plugin_item_in_queue_app(
                        host, plugin_id, &first, &items, &library, playback, toast, cx,
                    );
                }
                Ok(_) => {
                    toast.update(cx, |toast, cx| {
                        toast.show_plain("该合集暂时没有可播放的曲目", cx);
                    });
                }
                Err(error) => {
                    toast.update(cx, |toast, cx| {
                        toast.show_plain(format!("加载播放队列失败：{error}"), cx);
                    });
                }
            });
        })
        .detach();
    }

    fn effective_listing(&self, nav: NavSection) -> Listing {
        self.listing_override
            .unwrap_or_else(|| entries::listing_for(nav))
    }

    fn set_listing(&mut self, listing: Listing, cx: &mut Context<Self>) {
        if self.listing_override != Some(listing) {
            self.listing_override = Some(listing);
            // 手动点选既是本帧的筛选，也是下次启动的起点。
            self.settings.update(cx, |settings, cx| {
                settings.set_library_listing(Some(listing), cx);
            });
            cx.notify();
        }
    }

    /// 每个导航项右侧的计数。`albums()` / `artists()` 惰性分组，要用 `update` 才触发重算；
    /// `Entity::update` 不自动 `notify`，所以在 render 里这样用不会形成重绘循环。
    fn counts(&self, cx: &mut App) -> (usize, usize, usize) {
        App::update_entity(cx, &self.library, |library, _| {
            (
                library.len(),
                library.albums().len(),
                library.artists().len(),
            )
        })
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (state, nav, active_source) = {
            let shell = self.shell.read(cx);
            (
                shell.sidebar(),
                shell.nav_section(),
                shell.active_source().clone(),
            )
        };
        // 只有自带粒度的区段改写筛选取值。在 render 里改而不 notify，本帧即用上新值。
        if self.last_nav != nav {
            self.last_nav = nav;
            if let Some(listing) = entries::explicit_listing(nav) {
                self.listing_override = Some(listing);
            }
        }
        let counts = self.counts(cx);

        if !state.shows_labels() {
            return self.render_icons(state, counts, window, cx);
        }

        let (top_card, bottom_card) = match active_source.plugin_id() {
            Some(plugin_id) => {
                self.sync_remote_roots(plugin_id, cx);
                (
                    self.remote_nav_card(state, plugin_id, window, cx),
                    self.remote_library_card(plugin_id, cx),
                )
            }
            None => (
                self.home_card(state, counts, window, cx),
                self.library_card(state, window, cx),
            ),
        };

        div()
            .flex_none()
            .w(px(state.width()))
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::window_base())
            .border_r_1()
            .border_color(theme::border())
            .child(top_card)
            .child(if theme::is_textured() {
                div()
                    .flex_none()
                    .px(px(8.))
                    .child(crate::common::shittim_assets::title_divider(
                        theme::mode().is_dark(),
                    ))
                    .into_any_element()
            } else {
                div()
                    .flex_none()
                    .h(px(1.))
                    .w_full()
                    .bg(theme::border())
                    .into_any_element()
            })
            .child(bottom_card)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // 显式导入成员，避免 `crate::platform::*` 中的 gpui `test` 宏遮蔽内置 `#[test]`。
    use super::entries::{Listing, SideScope, listing_for};
    use super::nav::library_item_selected;
    use crate::shell::NavSection;

    /// 「新建歌单」那一行没有现成的作用域可进。它得先把歌单建出来。
    #[test]
    fn only_the_new_row_has_no_scope_to_enter() {
        use crate::entities::Scope;
        use capstan_core::CollectionId;

        assert_eq!(
            SideScope::Album.scope_of("某张专辑"),
            Some(Scope::Album("某张专辑".to_owned()))
        );
        assert_eq!(
            SideScope::Artist.scope_of("某人"),
            Some(Scope::Artist("某人".to_owned()))
        );
        assert_eq!(
            SideScope::Collection(CollectionId(3)).scope_of("随便什么标题"),
            Some(Scope::Collection(CollectionId(3))),
            "歌单进哪一个只看 id，行标题说了不算"
        );
        assert_eq!(
            SideScope::Favorites.scope_of("我喜欢的音乐"),
            Some(Scope::Favorites)
        );
        assert_eq!(SideScope::NewCollection.scope_of("新歌单 1"), None);
    }

    #[test]
    fn tracks_section_lists_artists_not_albums() {
        assert_eq!(
            listing_for(NavSection::Tracks),
            Listing::Artists,
            "曲目区段必须列艺术家，因为主区是平铺曲目，列专辑会让两边对不上"
        );
    }

    #[test]
    fn grid_sections_list_what_their_grid_shows() {
        assert_eq!(listing_for(NavSection::Albums), Listing::Albums);
        assert_eq!(listing_for(NavSection::Artists), Listing::Artists);
    }

    /// 进详情、回首页、搜索都不该改写用户手动点选的那一档，否则点开一行就等于撤销刚做的选择。
    #[test]
    fn only_sections_with_their_own_granularity_steer_the_listing() {
        use super::entries::explicit_listing;

        assert_eq!(explicit_listing(NavSection::Albums), Some(Listing::Albums));
        assert_eq!(
            explicit_listing(NavSection::Artists),
            Some(Listing::Artists)
        );
        for nav in [
            NavSection::Home,
            NavSection::Tracks,
            NavSection::Search,
            NavSection::Settings,
        ] {
            assert_eq!(explicit_listing(nav), None, "{nav:?} 不该把侧栏带走");
        }
    }

    #[test]
    fn every_section_has_a_listing() {
        let all = [
            NavSection::Home,
            NavSection::Tracks,
            NavSection::Albums,
            NavSection::Artists,
            NavSection::Search,
        ];
        for nav in all {
            let listing = listing_for(nav);
            assert!(
                matches!(listing, Listing::Albums | Listing::Artists),
                "区段 {nav:?} 应当能映射到某种列表"
            );
        }
    }

    #[test]
    fn library_item_lights_up_only_at_the_library_root() {
        for nav in [NavSection::Tracks, NavSection::Albums, NavSection::Artists] {
            assert!(
                library_item_selected(nav, false),
                "在{nav:?}区段（未进详情）时「曲库」应当点亮"
            );
        }

        assert!(
            !library_item_selected(NavSection::Tracks, true),
            "进了详情（有作用域）时「曲库」不该再亮；此时亮的是列表里那一行"
        );

        for nav in [NavSection::Home, NavSection::Search] {
            assert!(
                !library_item_selected(nav, false),
                "{nav:?} 不是曲库的切面，不该点亮「曲库」"
            );
        }
    }
}
