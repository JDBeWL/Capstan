//! 主区导航，含区段、歌词遮罩与前进、后退历史栈。

use crate::entities::Scope;
use crate::platform::*;

use super::{MusicSource, NavSpot, ShellEntity};

/// 主区正在显示哪个区段。没有「专辑详情」区段。进入专辑只是把 `LibraryEntity` 的作用域收窄成那张专辑，主区仍是 `Tracks`。
/// `Home` / `Search` 由侧栏驱动、参与导航历史，但不带作用域渲染。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum NavSection {
    /// 最近播放 + 快捷入口。
    Home,
    /// 平铺曲目。
    #[default]
    Tracks,
    /// 按专辑分组的封面网格。
    Albums,
    /// 按艺术家分组的封面网格。
    Artists,
    /// 音乐库聚合页（喜欢的音乐、自建歌单与分类入口）。
    Library,
    /// 搜索页，一个大输入框加下方结果列表。
    Search,
    /// 设置页，顶栏齿轮与 `Ctrl + ,` 只通向这里，同时承载单插件二级设置页。
    Settings,
    /// 音乐来源或扩展插件声明的页面。具体插件与页面标识保存在 `ShellEntity::plugin_page`。
    PluginPage,
    /// 流媒体来源的原生合集、歌单或专辑详情页。具体定位保存在 `ShellEntity::plugin_detail`。
    PluginDetail,
}

impl NavSection {
    /// 出现在主区区段切换器里的那三个，不含 `Home` / `Library` / `Search`。
    pub const LIBRARY: [NavSection; 3] = [Self::Tracks, Self::Albums, Self::Artists];
    pub const DEFAULT_VIEWS: [NavSection; 5] = [
        Self::Home,
        Self::Tracks,
        Self::Albums,
        Self::Artists,
        Self::Library,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "首页",
            Self::Tracks => "曲目",
            Self::Albums => "专辑",
            Self::Artists => "艺术家",
            Self::Library => "音乐库",
            Self::Search => "搜索",
            Self::Settings => "设置",
            Self::PluginPage => "插件",
            Self::PluginDetail => "合集详情",
        }
    }

    /// 侧栏导航项用的图标。
    pub fn glyph(self) -> crate::icon::Glyph {
        match self {
            Self::Home => crate::icon::Glyph::Home,
            Self::Tracks => crate::icon::Glyph::List,
            Self::Albums => crate::icon::Glyph::Album,
            Self::Artists => crate::icon::Glyph::Artist,
            Self::Search => crate::icon::Glyph::Search,
            Self::Settings => crate::icon::Glyph::Settings,
            Self::Library | Self::PluginPage | Self::PluginDetail => crate::icon::Glyph::Music,
        }
    }

    /// 这个区段是不是「曲库的一个切面」（`Tracks` / `Albums` / `Artists`）。
    pub fn in_library(self) -> bool {
        matches!(self, Self::Tracks | Self::Albums | Self::Artists)
    }

    /// 存档里的默认视图可能来自手改的 JSON，落到选项之外时回到曲目。
    pub fn as_default_view(self) -> Self {
        if Self::DEFAULT_VIEWS.contains(&self) {
            self
        } else {
            Self::Tracks
        }
    }
}

impl ShellEntity {
    pub fn nav_section(&self) -> NavSection {
        self.nav
    }

    /// 歌词全屏遮罩是否展开。
    pub fn shows_lyrics(&self) -> bool {
        self.lyrics
    }

    /// 切换主区导航区段。重复选中当前区段时不重绘。
    pub fn set_nav(&mut self, nav: NavSection, cx: &mut Context<Self>) {
        if self.apply_nav(nav) {
            cx.notify();
        }
    }

    /// `set_nav` 的状态变更本体，不 notify。
    /// 换区段一并收起歌词遮罩。它盖住整块主区，保留会遮挡新区段。
    /// 保留最近打开的插件页标识，从插件页进设置或搜索后再后退回来时，仍能恢复原插件页。
    fn apply_nav(&mut self, mut nav: NavSection) -> bool {
        self.source_switcher_open = false;
        if nav == NavSection::PluginPage && self.plugin_page.is_none() {
            if let Some(first) = self
                .active_source_info()
                .and_then(|source| self.preferred_page_for(source))
                .or_else(|| self.plugin_pages.first().cloned())
            {
                self.plugin_page = Some(first);
            } else {
                nav = NavSection::Home;
            }
        }
        if nav == NavSection::PluginDetail && self.plugin_detail.is_none() {
            nav = NavSection::PluginPage;
        }
        if self.nav == nav {
            return false;
        }
        self.nav = nav;
        self.set_lyrics_visible(false);
        // 换区段也是一次导航，作废在途的插件补查，迟到的详情页不得抢回来。
        self.nav_epoch = self.nav_epoch.wrapping_add(1);
        true
    }

    pub fn toggle_lyrics(&mut self, cx: &mut Context<Self>) {
        self.set_lyrics_visible(!self.lyrics);
        cx.notify();
    }

    /// 收起歌词遮罩，已经收着就不重绘。主区换了内容都要调它（`apply_nav`、`LibraryEvent::ScopeChanged`）。
    pub fn close_lyrics(&mut self, cx: &mut Context<Self>) {
        if self.set_lyrics_visible(false) {
            cx.notify();
        }
    }

    pub(super) fn set_lyrics_visible(&mut self, visible: bool) -> bool {
        if self.lyrics == visible {
            return false;
        }
        self.lyrics = visible;
        // 已打开的右面板会在停靠与浮层之间切换，主区网格要同步更新。
        self.recompute_grid_columns();
        true
    }

    // 这组只维护栈本身；落点还原与作用域恢复由 `root::nav::navigate` 负责。

    /// 捕获当前完整导航落点，供后退与前进对称还原。
    #[must_use]
    pub fn capture_spot(&self, scope: Scope) -> NavSpot {
        NavSpot {
            source: self.active_source.clone(),
            section: self.nav,
            scope,
            plugin_page: self.plugin_page.clone(),
            plugin_detail: self.plugin_detail.clone(),
            settings_plugin_target: self.settings_plugin_target.clone(),
        }
    }

    /// 还原一条导航落点，同步激活音乐来源、插件页、详情与设置内单插件目标，不直接 notify。
    pub fn restore_spot(&mut self, spot: NavSpot) {
        self.source_switcher_open = false;
        self.set_lyrics_visible(false);
        self.nav_epoch = self.nav_epoch.wrapping_add(1);
        let prev_source = self.active_source.clone();
        self.active_source = match spot.source {
            MusicSource::Plugin { plugin_id }
                if self
                    .music_sources
                    .iter()
                    .any(|entry| entry.plugin_id == plugin_id) =>
            {
                MusicSource::Plugin { plugin_id }
            }
            MusicSource::Local | MusicSource::Plugin { .. } => MusicSource::Local,
        };
        if self.active_source != prev_source {
            self.pending_source_persist = Some(self.active_source.clone());
        }
        if let Some(page) = &spot.plugin_page {
            self.last_plugin_pages
                .insert(page.plugin_id.clone(), page.page_id.clone());
        }
        self.plugin_page = spot.plugin_page;
        self.plugin_detail = spot.plugin_detail;
        self.settings_plugin_target = spot.settings_plugin_target;
        self.apply_nav(spot.section);
    }

    pub(crate) fn push_spot(&mut self, spot: NavSpot) {
        self.nav_forward.clear();
        if self.nav_history.last() == Some(&spot) {
            return;
        }
        self.nav_history.push(spot);
    }

    /// 主区现在能不能往回退。
    pub fn can_go_back(&self) -> bool {
        !self.nav_history.is_empty()
    }

    /// 查看后退落点，不弹出。悬停提示要问这里而不是当前作用域，否则文案是反的。
    pub fn peek_history(&self) -> Option<&NavSpot> {
        self.nav_history.last()
    }

    /// 主区现在能不能往前走（曾经退过、且没被新导航作废）。
    pub fn can_go_forward(&self) -> bool {
        !self.nav_forward.is_empty()
    }

    /// 压入一个可返回的落点，相邻重复折叠，同时清空前进栈。
    /// 进入详情时调，返回时不要调。
    pub fn push_history(&mut self, section: NavSection, scope: Scope, cx: &mut Context<Self>) {
        let mut spot = self.capture_spot(scope);
        spot.section = section;
        self.push_spot(spot);
        cx.notify();
    }

    /// 弹出一个落点供「后退」使用；参数是当前位置，要记进前进栈。空栈返回 `None`。
    /// 刻意不 `cx.notify()`。重绘由 `RootView::go_back` 在曲库实体的上下文里触发，分两处会渲染两遍。
    pub fn pop_history(&mut self, current: NavSpot) -> Option<NavSpot> {
        let popped = self.nav_history.pop()?;
        self.nav_forward.push(current);
        Some(popped)
    }

    /// 退出设置总览时退回最近的非设置落点，避免停留在插件设置子页与总览之间打转。
    pub fn pop_history_outside_settings(&mut self, current: NavSpot) -> Option<NavSpot> {
        let index = self
            .nav_history
            .iter()
            .rposition(|spot| spot.section != NavSection::Settings)?;
        let popped = self.nav_history.remove(index);
        self.nav_history.truncate(index);
        self.nav_forward.push(current);
        Some(popped)
    }

    /// 弹出一个「前进」落点，并把当前落点压回后退栈；与 [`pop_history`](Self::pop_history) 严格对称。
    pub fn pop_forward(&mut self, current: NavSpot) -> Option<NavSpot> {
        let popped = self.nav_forward.pop()?;
        self.nav_history.push(current);
        Some(popped)
    }

    /// 清空两侧历史。点侧栏导航项是一次平级跳跃，两条栈都失效。
    pub fn clear_history(&mut self) {
        self.nav_history.clear();
        self.nav_forward.clear();
    }
}

/// 从任何入口进一个作用域。清搜索词 → 收窄 → 切到曲库页。搜索词属于离开的那一屏，带着它只会得到空结果。
/// 历史由调用方按入口性质决定 `push_history` 还是 `clear_history`；
/// 切页不能省，`AlbumGrid` 不读 `Scope`。
pub fn enter_scope(
    scope: Scope,
    shell: &Entity<ShellEntity>,
    library: &Entity<crate::entities::LibraryEntity>,
    cx: &mut App,
) {
    library.update(cx, |library, cx| {
        library.clear_query(cx);
        match scope {
            Scope::Album(title) => library.enter_album(title, cx),
            Scope::Artist(name) => library.enter_artist(name, cx),
            Scope::Collection(id) => library.enter_collection(id, cx),
            Scope::Favorites => library.enter_favorites(cx),
            Scope::DailyMix => library.enter_daily_mix(cx),
            // 「整个曲库」不是一个可进入的落点。那是退出，走 `exit_scope`。
            Scope::All => {}
        }
    });
    shell.update(cx, |shell, cx| {
        if !shell.active_source.is_local() {
            shell.active_source = MusicSource::Local;
            shell.pending_source_persist = Some(MusicSource::Local);
        }
        // 进入本地作用域同样算一次导航，作废在途的插件补查请求。
        shell.begin_nav_request();
        shell.set_nav(NavSection::Tracks, cx);
    });
}

/// 换页时是否一并清除搜索词。搜索框是搜索页的输入，离开那一屏它就作废；
/// 进搜索页当然不清，那里正要接着用框里这个词。
pub(crate) fn drops_query_on(section: NavSection) -> bool {
    section != NavSection::Search
}

/// 跳到某个区段（首页、曲库、专辑与艺术家）并退出作用域，先记下离开前的
/// (区段, 作用域) 供顶栏 ← 退回；退出后 `scope()` 已是 `All`，那时再记就错了。
/// 同时清掉搜索词，否则落点会先被上一次搜索过滤，看起来像「点了导航又被弹回搜索」。
pub fn go_to(
    section: NavSection,
    shell: &Entity<ShellEntity>,
    library: &Entity<crate::entities::LibraryEntity>,
    cx: &mut App,
) {
    let here = (
        shell.read(cx).nav_section(),
        library.read(cx).scope().clone(),
    );
    library.update(cx, |library, cx| {
        if drops_query_on(section) && library.has_query() {
            library.clear_query(cx);
        }
        if library.scope().is_scoped() {
            library.exit_scope(cx);
        }
    });
    shell.update(cx, |shell, cx| {
        shell.push_history(here.0, here.1, cx);
        shell.begin_nav_request();
        shell.set_nav(section, cx);
    });
}

/// 从别处进一个作用域。先记下当前位置供顶栏 ← 退回，再走 [`enter_scope`]。
pub fn enter_scope_from_here(
    scope: Scope,
    shell: &Entity<ShellEntity>,
    library: &Entity<crate::entities::LibraryEntity>,
    cx: &mut App,
) {
    let here = (
        shell.read(cx).nav_section(),
        library.read(cx).scope().clone(),
    );
    shell.update(cx, |shell, cx| shell.push_history(here.0, here.1, cx));
    enter_scope(scope, shell, library, cx);
}

#[cfg(test)]
mod tests {
    use super::{NavSection, ShellEntity, drops_query_on};
    use crate::entities::Scope;
    use crate::shell::{Breakpoint, Density, MusicSource, MusicSourceInfo, PluginPageRef};

    /// 搜索词只属于搜索页。带着它跳去别的页，落点会被上一次搜索过滤，看起来像被弹回搜索页。
    #[test]
    fn leaving_the_search_page_drops_the_query() {
        for section in [
            NavSection::Home,
            NavSection::Tracks,
            NavSection::Albums,
            NavSection::Artists,
            NavSection::Library,
            NavSection::Settings,
        ] {
            assert!(
                drops_query_on(section),
                "{} 不是搜索页，落点不该带着上一次的搜索词",
                section.label()
            );
        }
        assert!(
            !drops_query_on(NavSection::Search),
            "点搜索图标就是回去接着搜，框里的词要留着"
        );
    }

    /// 设置里的「默认视图」直接铺这张表，漏一个区段就是设置项少一格。
    #[test]
    fn default_views_cover_the_sections_you_can_land_on() {
        assert_eq!(NavSection::DEFAULT_VIEWS[0], NavSection::Home);
        for section in [
            NavSection::Home,
            NavSection::Tracks,
            NavSection::Albums,
            NavSection::Artists,
            NavSection::Library,
        ] {
            assert!(
                NavSection::DEFAULT_VIEWS.contains(&section),
                "{} 能当默认视图，却没出现在设置里",
                section.label()
            );
        }
        for section in [NavSection::Search, NavSection::Settings] {
            assert!(
                !NavSection::DEFAULT_VIEWS.contains(&section),
                "{} 由一次操作进入，不该出现在默认视图里",
                section.label()
            );
        }
    }

    #[test]
    fn plugin_pages_are_first_class_but_not_library_facets() {
        assert_eq!(NavSection::PluginPage.label(), "插件");
        assert!(!NavSection::PluginPage.in_library());
        assert_eq!(NavSection::PluginPage.as_default_view(), NavSection::Tracks);
    }

    #[test]
    fn a_default_view_outside_the_offered_list_falls_back_to_tracks() {
        assert_eq!(NavSection::Home.as_default_view(), NavSection::Home);
        assert_eq!(NavSection::Search.as_default_view(), NavSection::Tracks);
        assert_eq!(NavSection::Settings.as_default_view(), NavSection::Tracks);
    }

    /// 不启动窗口订阅的实例；`ShellEntity::new` 需要 `&mut Window`。
    fn shell_for_history() -> ShellEntity {
        use crate::platform::Subscription;
        ShellEntity {
            width: 1600.0,
            breakpoint: Breakpoint::for_width(1600.0),
            density: Density::Compact,
            sidebar_override: None,
            right_panel: None,
            lyrics: false,
            active_source: crate::shell::MusicSource::Local,
            pending_source: None,
            last_plugin_pages: std::collections::BTreeMap::new(),
            pending_source_persist: None,
            source_switcher_open: false,
            nav: NavSection::default(),
            plugin_page: None,
            plugin_detail: None,
            settings_plugin_target: None,
            plugin_pages: Vec::new(),
            music_sources: Vec::new(),
            plugin_catalog_revision: 0,
            nav_epoch: 0,
            pending_plugin_page_persist: None,
            nav_history: Vec::new(),
            nav_forward: Vec::new(),
            grid_columns: 4,
            grid_card_width: 200.0,
            _bounds: Subscription::new(|| {}),
        }
    }

    /// 复现 `push_history` 的两条规则，即新导航清空前进栈、栈顶相同就不压。
    /// 造 `Context` 需要 gpui 的 `test-support` feature，该 feature 对依赖项不生效，因此测试另写一份。
    fn push(shell: &mut ShellEntity, section: NavSection, scope: Scope) {
        shell.push_spot(here(section, scope));
    }

    /// 「当前位置」落点，供 `pop_history` / `pop_forward` 记进对面那条栈。
    fn here(section: NavSection, scope: Scope) -> crate::shell::NavSpot {
        crate::shell::NavSpot {
            source: crate::shell::MusicSource::Local,
            section,
            scope,
            plugin_page: None,
            plugin_detail: None,
            settings_plugin_target: None,
        }
    }

    #[test]
    fn changing_section_folds_the_lyrics_overlay() {
        let mut shell = shell_for_history();
        shell.apply_nav(NavSection::Home);
        shell.lyrics = true;

        assert!(shell.apply_nav(NavSection::Albums), "区段变了要重绘");
        assert!(!shell.shows_lyrics(), "换区段必须收起遮罩");
    }

    #[test]
    fn reselecting_the_current_section_needs_no_repaint() {
        let mut shell = shell_for_history();
        shell.apply_nav(NavSection::Albums);
        assert!(
            !shell.apply_nav(NavSection::Albums),
            "重复选中当前区段不该重绘"
        );
    }

    #[test]
    fn plugin_page_survives_visiting_settings_and_returning() {
        let mut shell = shell_for_history();
        let page = crate::shell::PluginPageRef {
            plugin_id: "community.netease".to_owned(),
            plugin_name: "网易云音乐".to_owned(),
            page_id: "discover".to_owned(),
            title: "网易云音乐".to_owned(),
            icon: None,
        };
        shell.plugin_pages = vec![page.clone()];
        shell.plugin_page = Some(page.clone());
        shell.apply_nav(NavSection::PluginPage);
        assert_eq!(shell.plugin_page(), Some(&page));

        shell.apply_nav(NavSection::Settings);
        assert_eq!(
            shell.plugin_page(),
            None,
            "在设置页时 plugin_page 视图应为空"
        );

        shell.apply_nav(NavSection::PluginPage);
        assert_eq!(
            shell.plugin_page(),
            Some(&page),
            "从设置页返回插件页后必须恢复原插件页，不能丢失 plugin_id"
        );
    }

    #[test]
    fn empty_history_means_no_back_button() {
        let shell = shell_for_history();
        assert!(!shell.can_go_back());
        assert!(!shell.can_go_forward());
    }

    #[test]
    fn history_pops_in_reverse_order() {
        let mut shell = shell_for_history();
        push(&mut shell, NavSection::Albums, Scope::All);
        push(
            &mut shell,
            NavSection::Tracks,
            Scope::Album("城市漫游".to_owned()),
        );
        assert!(shell.can_go_back());

        assert_eq!(
            shell.pop_history(here(NavSection::Artists, Scope::Album("某某".to_owned()))),
            Some(here(
                NavSection::Tracks,
                Scope::Album("城市漫游".to_owned())
            ))
        );
        assert_eq!(
            shell.pop_history(here(NavSection::Albums, Scope::All)),
            Some(here(NavSection::Albums, Scope::All))
        );
        assert_eq!(
            shell.pop_history(here(NavSection::Albums, Scope::All)),
            None
        );
        assert!(!shell.can_go_back());
    }

    #[test]
    fn clear_history_empties_the_stack() {
        let mut shell = shell_for_history();
        push(&mut shell, NavSection::Albums, Scope::All);
        push(
            &mut shell,
            NavSection::Tracks,
            Scope::Album("城市漫游".to_owned()),
        );
        shell.clear_history();
        assert!(!shell.can_go_back());
        assert_eq!(
            shell.pop_history(here(NavSection::Tracks, Scope::All)),
            None
        );
    }

    #[test]
    fn pushing_the_same_spot_twice_is_collapsed() {
        let mut shell = shell_for_history();
        push(&mut shell, NavSection::Albums, Scope::All);
        push(&mut shell, NavSection::Albums, Scope::All);
        assert_eq!(
            shell.pop_history(here(NavSection::Tracks, Scope::All)),
            Some(here(NavSection::Albums, Scope::All))
        );
        assert_eq!(
            shell.pop_history(here(NavSection::Tracks, Scope::All)),
            None,
            "重复的落点必须被折叠，栈里只该有一条"
        );
    }

    #[test]
    fn different_spots_are_both_kept() {
        // 去重只针对相邻重复。往返两处是两次独立导航，都要留着。
        let mut shell = shell_for_history();
        push(&mut shell, NavSection::Albums, Scope::All);
        push(&mut shell, NavSection::Tracks, Scope::Album("A".to_owned()));
        push(&mut shell, NavSection::Albums, Scope::All);
        assert_eq!(
            shell.pop_history(here(NavSection::Tracks, Scope::All)),
            Some(here(NavSection::Albums, Scope::All))
        );
        assert_eq!(
            shell.pop_history(here(NavSection::Tracks, Scope::All)),
            Some(here(NavSection::Tracks, Scope::Album("A".to_owned())))
        );
        assert_eq!(
            shell.pop_history(here(NavSection::Tracks, Scope::All)),
            Some(here(NavSection::Albums, Scope::All))
        );
    }

    #[test]
    fn backing_up_then_going_forward_returns_to_the_start() {
        let mut shell = shell_for_history();
        push(&mut shell, NavSection::Albums, Scope::All);

        let back = shell.pop_history(here(
            NavSection::Tracks,
            Scope::Album("城市漫游".to_owned()),
        ));
        assert_eq!(back, Some(here(NavSection::Albums, Scope::All)));
        assert!(shell.can_go_forward());
        assert!(!shell.can_go_back());

        let forward = shell.pop_forward(here(NavSection::Albums, Scope::All));
        assert_eq!(
            forward,
            Some(here(
                NavSection::Tracks,
                Scope::Album("城市漫游".to_owned())
            )),
            "前进必须回到后退前所在的那个详情页"
        );
        assert!(shell.can_go_back());
        assert!(!shell.can_go_forward());
    }

    #[test]
    fn two_backs_support_two_forwards() {
        let mut shell = shell_for_history();
        push(&mut shell, NavSection::Albums, Scope::All);
        push(&mut shell, NavSection::Tracks, Scope::Album("A".to_owned()));

        assert_eq!(
            shell.pop_history(here(NavSection::Tracks, Scope::Album("B".to_owned()))),
            Some(here(NavSection::Tracks, Scope::Album("A".to_owned())))
        );
        assert_eq!(
            shell.pop_history(here(NavSection::Tracks, Scope::Album("A".to_owned()))),
            Some(here(NavSection::Albums, Scope::All))
        );
        assert!(!shell.can_go_back());

        assert_eq!(
            shell.pop_forward(here(NavSection::Albums, Scope::All)),
            Some(here(NavSection::Tracks, Scope::Album("A".to_owned())))
        );
        assert_eq!(
            shell.pop_forward(here(NavSection::Tracks, Scope::Album("A".to_owned()))),
            Some(here(NavSection::Tracks, Scope::Album("B".to_owned())))
        );
        assert!(!shell.can_go_forward());
    }

    #[test]
    fn a_new_navigation_drops_the_forward_stack() {
        let mut shell = shell_for_history();
        push(&mut shell, NavSection::Albums, Scope::All);
        push(&mut shell, NavSection::Tracks, Scope::Album("A".to_owned()));

        shell.pop_history(here(NavSection::Tracks, Scope::Album("A".to_owned())));
        assert!(shell.can_go_forward());

        push(
            &mut shell,
            NavSection::Artists,
            Scope::Album("某某".to_owned()),
        );
        assert!(
            !shell.can_go_forward(),
            "新的导航必须清空前进栈，否则前进会跳到一个用户没去过的分支"
        );
    }

    #[test]
    fn forward_stack_is_also_cleared_by_an_explicit_jump() {
        let mut shell = shell_for_history();
        push(&mut shell, NavSection::Albums, Scope::All);
        shell.pop_history(here(NavSection::Tracks, Scope::Album("A".to_owned())));
        assert!(shell.can_go_forward());

        shell.clear_history();
        assert!(!shell.can_go_back());
        assert!(!shell.can_go_forward());
        assert_eq!(
            shell.pop_forward(here(NavSection::Albums, Scope::All)),
            None
        );
    }

    fn netease_pages() -> Vec<PluginPageRef> {
        vec![
            PluginPageRef {
                plugin_id: "community.netease".to_owned(),
                plugin_name: "网易云音乐".to_owned(),
                page_id: "home".to_owned(),
                title: "首页".to_owned(),
                icon: Some("home".to_owned()),
            },
            PluginPageRef {
                plugin_id: "community.netease".to_owned(),
                plugin_name: "网易云音乐".to_owned(),
                page_id: "library".to_owned(),
                title: "我的歌单".to_owned(),
                icon: Some("library".to_owned()),
            },
        ]
    }

    fn netease_source(pages: Vec<PluginPageRef>) -> MusicSourceInfo {
        MusicSourceInfo {
            plugin_id: "community.netease".to_owned(),
            name: "网易云音乐".to_owned(),
            description: Some("网易云音源".to_owned()),
            icon_path: None,
            accent_color: None,
            connected: true,
            supports_auth: true,
            status_summary: "已登录".to_owned(),
            account_name: Some("测试账号".to_owned()),
            avatar_url: None,
            pages,
        }
    }

    #[test]
    fn seeded_startup_lands_directly_on_remembered_plugin_subpage_without_local_flash() {
        let mut shell = shell_for_history();
        let settings = crate::settings::Settings {
            active_source: MusicSource::Plugin {
                plugin_id: "community.netease".to_owned(),
            },
            plugin_last_pages: std::collections::BTreeMap::from([(
                "community.netease".to_owned(),
                "library".to_owned(),
            )]),
            ..Default::default()
        };

        let pages = netease_pages();
        let sources = vec![netease_source(pages.clone())];

        shell.apply_settings_state(&settings, pages.clone(), sources.clone());
        assert_eq!(
            shell.active_source(),
            &MusicSource::Plugin {
                plugin_id: "community.netease".to_owned(),
            }
        );
        assert_eq!(shell.nav_section(), NavSection::PluginPage);
        assert_eq!(
            shell.active_plugin_page_key(),
            Some(("community.netease".to_owned(), "library".to_owned()))
        );
        assert_eq!(shell.take_source_persist_request(), None);

        // 后台刷新带回与播种一致的目录时，不产生冗余变更通知，也不切回第一页。
        let changed = shell.apply_plugin_catalog(pages, sources);
        assert!(!changed);
        assert_eq!(shell.nav_section(), NavSection::PluginPage);
        assert_eq!(
            shell.active_plugin_page_key(),
            Some(("community.netease".to_owned(), "library".to_owned()))
        );

        // 若随后处于安全模式或插件暂时停用，平滑回退到本地首页，但不把本地写回设置覆盖上次音源偏好。
        let fallback_changed = shell.apply_plugin_catalog(Vec::new(), Vec::new());
        assert!(fallback_changed);
        assert_eq!(shell.active_source(), &MusicSource::Local);
        assert_eq!(shell.nav_section(), NavSection::Home);
        assert_eq!(shell.take_source_persist_request(), None);
    }

    #[test]
    fn unseeded_startup_restores_remembered_subpage_when_catalog_arrives() {
        let mut shell = shell_for_history();
        let settings = crate::settings::Settings {
            active_source: MusicSource::Plugin {
                plugin_id: "community.netease".to_owned(),
            },
            plugin_last_pages: std::collections::BTreeMap::from([(
                "community.netease".to_owned(),
                "library".to_owned(),
            )]),
            ..Default::default()
        };

        // 首次升级尚无页面缓存时，先按 pending_source 暂留默认页，待真实目录到达后直落记住的子页。
        shell.apply_settings_state(&settings, Vec::new(), Vec::new());
        assert_eq!(shell.active_source(), &MusicSource::Local);
        assert_eq!(shell.nav_section(), settings.default_view);

        let pages = netease_pages();
        let sources = vec![netease_source(pages.clone())];
        let changed = shell.apply_plugin_catalog(pages, sources);
        assert!(changed);
        assert_eq!(
            shell.active_source(),
            &MusicSource::Plugin {
                plugin_id: "community.netease".to_owned(),
            }
        );
        assert_eq!(shell.nav_section(), NavSection::PluginPage);
        assert_eq!(
            shell.active_plugin_page_key(),
            Some(("community.netease".to_owned(), "library".to_owned()))
        );
    }

    #[test]
    fn settings_plugin_target_round_trips_through_history_spots() {
        let mut shell = shell_for_history();
        shell.apply_nav(NavSection::Settings);
        assert_eq!(shell.settings_plugin_target(), None);

        let overview_spot = shell.capture_spot(Scope::All);
        shell.push_spot(overview_spot.clone());
        shell.settings_plugin_target = Some("community.netease".to_owned());
        assert_eq!(shell.settings_plugin_target(), Some("community.netease"));

        let detail_spot = shell.capture_spot(Scope::All);
        let back = shell
            .pop_history(detail_spot.clone())
            .expect("应退回设置总览");
        shell.restore_spot(back);
        assert_eq!(shell.nav_section(), NavSection::Settings);
        assert_eq!(shell.settings_plugin_target(), None);

        let forward = shell
            .pop_forward(overview_spot)
            .expect("应前进回插件设置子页");
        shell.restore_spot(forward);
        assert_eq!(shell.nav_section(), NavSection::Settings);
        assert_eq!(shell.settings_plugin_target(), Some("community.netease"));
    }

    /// 只有用户主动进入插件子页才排队落盘；目录刷新回退默认子页不能覆盖记忆。
    #[test]
    fn plugin_page_memory_is_persisted_only_for_explicit_visits() {
        let mut shell = shell_for_history();
        let page = netease_pages()[0].clone();
        shell.remember_plugin_page(&page);
        assert_eq!(
            shell.take_plugin_page_persist_request(),
            Some(("community.netease".to_owned(), "home".to_owned()))
        );
        assert_eq!(
            shell.take_plugin_page_persist_request(),
            None,
            "请求只能取一次"
        );

        // 目录刷新把已失效的子页回退到默认页，不产生落盘请求。
        let pages = netease_pages();
        shell.plugin_pages = pages.clone();
        shell.music_sources = vec![netease_source(pages.clone())];
        shell.active_source = MusicSource::Plugin {
            plugin_id: "community.netease".to_owned(),
        };
        shell.plugin_page = Some(PluginPageRef {
            plugin_id: "community.netease".to_owned(),
            plugin_name: "网易云音乐".to_owned(),
            page_id: "removed".to_owned(),
            title: "已移除".to_owned(),
            icon: None,
        });
        shell.nav = NavSection::PluginPage;
        assert!(shell.apply_plugin_catalog(pages.clone(), vec![netease_source(pages)]));
        assert_eq!(
            shell.take_plugin_page_persist_request(),
            None,
            "回退默认子页不得覆盖用户记住的上次子页"
        );
    }

    /// 显式导航推进代次，在途的插件补查请求必须过期，迟到响应不得抢回页面。
    #[test]
    fn explicit_navigation_invalidates_in_flight_plugin_requests() {
        let mut shell = shell_for_history();
        let ticket = shell.begin_nav_request();
        assert!(shell.is_current_nav_request(ticket));
        assert!(shell.apply_nav(NavSection::Albums));
        assert!(
            !shell.is_current_nav_request(ticket),
            "换页后迟到的艺术家/专辑补查结果必须丢弃"
        );
    }
}
