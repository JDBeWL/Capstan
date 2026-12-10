//! 窗口外壳状态，含主区区段、侧栏形态、右面板开合与网格列数。
//! 窗口尺寸变化走 `Context::observe_window_bounds` 重算。

mod layout;
mod nav;

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::entities::Scope;
use crate::platform::*;

pub use layout::{
    Breakpoint, CARD_MAX_W, CARD_MIN_W, COMPACT_BOTTOM_MIN, Density, MAX_GRID_COLUMNS, MEDIUM_MIN,
    SidebarState, WIDE_MIN,
};
pub(crate) use nav::drops_query_on;
pub use nav::{NavSection, enter_scope, enter_scope_from_here, go_to};

/// 当前激活的音乐来源。切换来源只改变界面与搜索范围，不打断正在播放的音频队列。
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MusicSource {
    #[default]
    Local,
    Plugin {
        plugin_id: String,
    },
}

impl MusicSource {
    #[must_use]
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    #[must_use]
    pub fn plugin_id(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::Plugin { plugin_id } => Some(plugin_id.as_str()),
        }
    }
}

/// 侧栏「音乐来源」切换器与导航消费的已启用音源插件描述。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MusicSourceInfo {
    pub plugin_id: String,
    pub name: String,
    pub description: Option<String>,
    pub icon_path: Option<PathBuf>,
    pub accent_color: Option<String>,
    pub connected: bool,
    pub supports_auth: bool,
    pub status_summary: String,
    pub account_name: Option<String>,
    pub avatar_url: Option<String>,
    pub pages: Vec<PluginPageRef>,
}

/// 插件导航页的稳定定位。`plugin_id` 来自清单，`page_id` 来自 WIT 的 `nav-page`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginPageRef {
    pub plugin_id: String,
    pub plugin_name: String,
    pub page_id: String,
    pub title: String,
    pub icon: Option<String>,
}

/// 流媒体合集、歌单或专辑详情页的原生定位。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginDetailRef {
    pub plugin_id: String,
    pub plugin_name: String,
    pub node_id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub cover_url: Option<String>,
    pub kind_label: String,
}

/// 导航历史栈里的一条完整落点，跨本地曲库、流媒体音源与设置保持对称回退。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavSpot {
    pub source: MusicSource,
    pub section: NavSection,
    pub scope: Scope,
    pub plugin_page: Option<PluginPageRef>,
    pub plugin_detail: Option<PluginDetailRef>,
    pub settings_plugin_target: Option<String>,
}

/// 右侧面板的页签。`None` 表示整个面板收起。
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum PanelTab {
    NowPlaying,
    Queue,
}

pub struct ShellEntity {
    width: f32,
    breakpoint: Breakpoint,
    density: Density,
    /// 用户手动调过的侧栏形态，`None` 表示从未调过（[`Self::toggle_sidebar`] 写它）。
    /// 生效形态取它与断点默认里更收起的那个（见 [`Self::sidebar`]），所以尺寸变化不改写它。
    sidebar_override: Option<SidebarState>,
    right_panel: Option<PanelTab>,
    /// 歌词全屏遮罩。主区换了内容必须收它，否则新内容被盖住。
    lyrics: bool,
    /// 当前激活的音乐来源。
    active_source: MusicSource,
    /// 启动时从 `settings.json` 读入的待恢复音源插件 ID；首次后台刷新音源列表后生效并清空。
    pending_source: Option<String>,
    /// 每个插件来源上次停留的子页 ID（例如 `"community.netease" -> "library"`）。
    last_plugin_pages: BTreeMap<String, String>,
    /// 由用户显式导航触发的来源落盘请求；安全模式或加载失败回退不设置，避免覆盖用户偏好。
    pending_source_persist: Option<MusicSource>,
    /// 侧栏「音乐来源」切换浮层是否展开。
    source_switcher_open: bool,
    /// 主区导航区段。
    nav: NavSection,
    /// 当前选中的插件页；`nav == PluginPage` 时有效。
    plugin_page: Option<PluginPageRef>,
    /// 当前打开的流媒体合集详情；`nav == PluginDetail` 时有效。
    plugin_detail: Option<PluginDetailRef>,
    /// 设置页内当前打开的单插件详情目标 ID；`None` 表示停留在设置总览。
    settings_plugin_target: Option<String>,
    /// 已启用插件声明的导航页。由根视图在后台刷新后写入。
    plugin_pages: Vec<PluginPageRef>,
    /// 已启用的音乐来源插件列表。由根视图在后台刷新后写入。
    music_sources: Vec<MusicSourceInfo>,
    /// 插件歌单封面、曲目数或红心同步后的目录代次；首页、详情与侧栏据此做无闪烁静默刷新。
    plugin_catalog_revision: u64,
    /// 导航代次。每次显式导航或新发起的插件导航请求都推进；异步补查迟到的结果据此丢弃。
    nav_epoch: u64,
    /// 由用户显式进入插件子页触发的子页记忆落盘请求；目录回退默认子页不设置，避免覆盖偏好。
    pending_plugin_page_persist: Option<(String, String)>,
    /// 导航历史栈，非空就画返回按钮。
    nav_history: Vec<NavSpot>,
    /// 「后退」弹出的落点，供「前进」取用；任何新导航都会清空它。
    nav_forward: Vec<NavSpot>,
    /// 专辑网格每行几列，按可用宽度反推。卡宽由 `flex_1` 平分、封面高度恒定，固定列数会压扁卡片。
    grid_columns: usize,
    /// 单卡宽度，与 `grid_columns` 同源算出（两者都出自 `grid_metrics`）。
    grid_card_width: f32,
    /// 窗口尺寸变化订阅。`observe_window_bounds` 不会立刻回调一次，
    /// 因此初值仍需由 `new()` 自行播种。
    _bounds: Subscription,
}

impl ShellEntity {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let width = f32::from(window.viewport_size().width);
        let breakpoint = Breakpoint::for_width(width);

        let bounds = cx.observe_window_bounds(window, |shell, window, cx| {
            shell.apply_viewport(f32::from(window.viewport_size().width), cx);
        });

        let right_panel = if breakpoint.right_panel_expanded() {
            Some(PanelTab::NowPlaying)
        } else {
            None
        };

        // 与 `recompute_grid_columns` 同一算式；此刻还没有 override，用断点默认的侧栏形态。
        let (grid_columns, grid_card_width) = {
            let panel = if right_panel.is_some() {
                crate::theme::RIGHT_PANEL_W
            } else {
                0.0
            };
            Self::grid_metrics(width - breakpoint.sidebar().width() - panel)
        };

        Self {
            width,
            breakpoint,
            density: Density::Compact,
            sidebar_override: None,
            right_panel,
            lyrics: false,
            active_source: MusicSource::Local,
            pending_source: None,
            last_plugin_pages: BTreeMap::new(),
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
            grid_columns,
            grid_card_width,
            _bounds: bounds,
        }
    }

    pub fn right_panel(&self) -> Option<PanelTab> {
        self.right_panel
    }

    #[must_use]
    pub fn active_source(&self) -> &MusicSource {
        &self.active_source
    }

    #[must_use]
    pub fn is_local_source(&self) -> bool {
        self.active_source.is_local()
    }

    #[must_use]
    pub fn music_sources(&self) -> &[MusicSourceInfo] {
        &self.music_sources
    }

    #[must_use]
    pub fn active_source_info(&self) -> Option<&MusicSourceInfo> {
        let plugin_id = self.active_source.plugin_id()?;
        self.music_sources
            .iter()
            .find(|source| source.plugin_id == plugin_id)
    }

    #[must_use]
    pub fn source_switcher_open(&self) -> bool {
        self.source_switcher_open
    }

    pub fn toggle_source_switcher(&mut self, cx: &mut Context<Self>) {
        self.source_switcher_open = !self.source_switcher_open;
        cx.notify();
    }

    pub fn close_source_switcher(&mut self, cx: &mut Context<Self>) {
        if self.source_switcher_open {
            self.source_switcher_open = false;
            cx.notify();
        }
    }

    /// 当前插件页定位；不在插件页时为 `None`。
    #[must_use]
    pub fn plugin_page(&self) -> Option<&PluginPageRef> {
        (self.nav == NavSection::PluginPage)
            .then_some(self.plugin_page.as_ref())
            .flatten()
    }

    /// 若当前停留在插件子页，返回 `(plugin_id, page_id)` 供设置层记住上次子页。
    #[must_use]
    pub fn active_plugin_page_key(&self) -> Option<(String, String)> {
        self.plugin_page()
            .map(|page| (page.plugin_id.clone(), page.page_id.clone()))
    }

    /// 取出由用户显式导航动作触发的来源持久化请求。
    pub fn take_source_persist_request(&mut self) -> Option<MusicSource> {
        self.pending_source_persist.take()
    }

    /// 当前导航代次。异步补查在发起时取票据，回写前用它核对是否已被新的导航顶掉。
    #[must_use]
    pub const fn nav_epoch(&self) -> u64 {
        self.nav_epoch
    }

    /// 开始一次导航请求并返回票据。任何显式导航也会推进同一代次，使在途请求过期。
    pub fn begin_nav_request(&mut self) -> u64 {
        self.nav_epoch = self.nav_epoch.wrapping_add(1);
        self.nav_epoch
    }

    /// 异步导航结果写回前核对票据，防止迟到响应抢占用户当前看到的页面。
    #[must_use]
    pub const fn is_current_nav_request(&self, ticket: u64) -> bool {
        self.nav_epoch == ticket
    }

    /// 取出「用户主动进入插件子页」的落盘请求。目录回退默认子页不设置它。
    pub fn take_plugin_page_persist_request(&mut self) -> Option<(String, String)> {
        self.pending_plugin_page_persist.take()
    }

    /// 记住用户显式进入的插件子页，并排队一次落盘请求。
    fn remember_plugin_page(&mut self, page: &PluginPageRef) {
        self.last_plugin_pages
            .insert(page.plugin_id.clone(), page.page_id.clone());
        self.pending_plugin_page_persist = Some((page.plugin_id.clone(), page.page_id.clone()));
    }

    /// 为指定插件来源挑选落点子页，优先上次停留的子页 ID，找不到再退回首页（第一页）。
    pub(crate) fn preferred_page_for(&self, source: &MusicSourceInfo) -> Option<PluginPageRef> {
        if let Some(wanted) = self.last_plugin_pages.get(&source.plugin_id)
            && let Some(found) = source.pages.iter().find(|page| page.page_id == *wanted)
        {
            return Some(found.clone());
        }
        source.pages.first().cloned()
    }

    /// 当前打开的流媒体合集详情；不在详情页时为 `None`。
    #[must_use]
    pub fn plugin_detail(&self) -> Option<&PluginDetailRef> {
        (self.nav == NavSection::PluginDetail)
            .then_some(self.plugin_detail.as_ref())
            .flatten()
    }

    /// 设置页内正在查看的单插件 ID；不在设置页或停留在设置总览时为 `None`。
    #[must_use]
    pub fn settings_plugin_target(&self) -> Option<&str> {
        (self.nav == NavSection::Settings)
            .then_some(self.settings_plugin_target.as_deref())
            .flatten()
    }

    /// 已启用插件声明的全部页面。
    #[must_use]
    pub fn plugin_pages(&self) -> &[PluginPageRef] {
        &self.plugin_pages
    }

    /// 插件歌单封面、曲目数与红心同步后的全局目录代次。
    #[must_use]
    pub fn plugin_catalog_revision(&self) -> u64 {
        self.plugin_catalog_revision
    }

    /// 推进插件目录代次，通知首页、详情页与侧栏静默刷新最新封面与计数。
    pub fn bump_plugin_catalog(&mut self, cx: &mut Context<Self>) -> u64 {
        self.plugin_catalog_revision = self.plugin_catalog_revision.wrapping_add(1);
        cx.notify();
        self.plugin_catalog_revision
    }

    /// 用后台刷新结果同步插件导航页与音乐来源列表。
    /// 若当前激活的音乐来源已被停用或卸载，自动平滑回退到本地音乐。
    pub fn set_plugin_catalog(
        &mut self,
        pages: Vec<PluginPageRef>,
        sources: Vec<MusicSourceInfo>,
        cx: &mut Context<Self>,
    ) {
        if self.apply_plugin_catalog(pages, sources) {
            cx.notify();
        }
    }

    /// `set_plugin_catalog` 的纯状态变更本体，便于不依赖窗口测试启动直落与降级回退。
    pub(crate) fn apply_plugin_catalog(
        &mut self,
        pages: Vec<PluginPageRef>,
        sources: Vec<MusicSourceInfo>,
    ) -> bool {
        let mut changed = self.plugin_pages != pages || self.music_sources != sources;
        self.plugin_pages = pages;
        self.music_sources = sources;

        if let Some(pending_id) = self.pending_source.take()
            && self.active_source.is_local()
            && let Some(source) = self
                .music_sources
                .iter()
                .find(|entry| entry.plugin_id == pending_id)
                .cloned()
        {
            self.active_source = MusicSource::Plugin {
                plugin_id: source.plugin_id.clone(),
            };
            if let Some(target_page) = self.preferred_page_for(&source)
                && self.nav != NavSection::Settings
            {
                self.plugin_page = Some(target_page);
                self.nav = NavSection::PluginPage;
            }
            changed = true;
        }

        if let Some(active_id) = self.active_source.plugin_id().map(str::to_owned)
            && !self
                .music_sources
                .iter()
                .any(|entry| entry.plugin_id == active_id)
        {
            self.active_source = MusicSource::Local;
            self.plugin_page = None;
            self.plugin_detail = None;
            if matches!(self.nav, NavSection::PluginPage | NavSection::PluginDetail) {
                self.nav = NavSection::Home;
                self.set_lyrics_visible(false);
            }
            changed = true;
        }

        if let Some(current) = &self.plugin_page
            && !self.plugin_pages.contains(current)
        {
            let replacement = self
                .plugin_pages
                .iter()
                .find(|page| page.plugin_id == current.plugin_id && page.page_id == current.page_id)
                .cloned()
                .or_else(|| {
                    self.active_source_info()
                        .and_then(|source| self.preferred_page_for(source))
                })
                .or_else(|| {
                    self.active_source.plugin_id().and_then(|id| {
                        self.plugin_pages
                            .iter()
                            .find(|page| page.plugin_id == id)
                            .cloned()
                    })
                });
            self.plugin_page = replacement;
            if self.plugin_page.is_none() && self.nav == NavSection::PluginPage {
                self.nav = NavSection::Home;
                self.set_lyrics_visible(false);
            }
            changed = true;
        }

        if changed {
            // 目录回退默认子页同样算一次导航，作废在途的插件补查请求，
            // 但不写 `pending_plugin_page_persist`，避免把回退页覆盖用户的上次子页。
            self.nav_epoch = self.nav_epoch.wrapping_add(1);
        }
        changed
    }

    /// 切换全局音乐来源并落到对应首页或上次停留的子页；不打断当前音频播放。
    pub fn select_source(&mut self, source: MusicSource, cx: &mut Context<Self>) {
        self.pending_source = None;
        self.source_switcher_open = false;
        self.nav_epoch = self.nav_epoch.wrapping_add(1);
        self.set_lyrics_visible(false);
        let spot = self.capture_spot(Scope::All);
        match source {
            MusicSource::Local => {
                let already_local_main = self.active_source.is_local()
                    && !matches!(
                        self.nav,
                        NavSection::Settings | NavSection::PluginPage | NavSection::PluginDetail
                    );
                self.active_source = MusicSource::Local;
                self.pending_source_persist = Some(MusicSource::Local);
                self.plugin_detail = None;
                if !already_local_main {
                    self.push_spot(spot);
                    self.nav = NavSection::Home;
                }
            }
            MusicSource::Plugin { plugin_id } => {
                let Some(info) = self
                    .music_sources
                    .iter()
                    .find(|entry| entry.plugin_id == plugin_id)
                    .cloned()
                else {
                    cx.notify();
                    return;
                };
                self.push_spot(spot);
                let next = MusicSource::Plugin {
                    plugin_id: info.plugin_id.clone(),
                };
                self.active_source = next.clone();
                self.pending_source_persist = Some(next);
                self.plugin_detail = None;
                if let Some(target_page) = self.preferred_page_for(&info) {
                    self.plugin_page = Some(target_page);
                    self.nav = NavSection::PluginPage;
                } else {
                    self.settings_plugin_target = Some(info.plugin_id);
                    self.nav = NavSection::Settings;
                }
            }
        }
        cx.notify();
    }

    /// 打开插件页；若该插件是已启用的音乐来源，同步更新当前激活音源并记住上次停留的子页。
    pub fn open_plugin_page(&mut self, page: PluginPageRef, cx: &mut Context<Self>) {
        self.source_switcher_open = false;
        self.nav_epoch = self.nav_epoch.wrapping_add(1);
        self.remember_plugin_page(&page);
        let is_music_source = self
            .music_sources
            .iter()
            .any(|entry| entry.plugin_id == page.plugin_id);
        if self.nav == NavSection::PluginPage && self.plugin_page.as_ref() == Some(&page) {
            self.set_lyrics_visible(false);
            cx.notify();
            return;
        }
        let spot = self.capture_spot(Scope::All);
        self.push_spot(spot);
        if is_music_source {
            let next = MusicSource::Plugin {
                plugin_id: page.plugin_id.clone(),
            };
            if self.active_source != next {
                self.active_source = next.clone();
                self.pending_source_persist = Some(next);
            }
        }
        self.plugin_page = Some(page);
        self.plugin_detail = None;
        self.nav = NavSection::PluginPage;
        self.set_lyrics_visible(false);
        cx.notify();
    }

    /// 打开流媒体来源的原生合集、歌单或专辑详情页，并压入导航历史。
    pub fn open_plugin_detail(&mut self, detail: PluginDetailRef, cx: &mut Context<Self>) {
        self.source_switcher_open = false;
        self.nav_epoch = self.nav_epoch.wrapping_add(1);
        if self.nav == NavSection::PluginDetail && self.plugin_detail.as_ref() == Some(&detail) {
            self.set_lyrics_visible(false);
            cx.notify();
            return;
        }
        let spot = self.capture_spot(Scope::All);
        self.push_spot(spot);
        if self
            .music_sources
            .iter()
            .any(|entry| entry.plugin_id == detail.plugin_id)
        {
            let next = MusicSource::Plugin {
                plugin_id: detail.plugin_id.clone(),
            };
            if self.active_source != next {
                self.active_source = next.clone();
                self.pending_source_persist = Some(next);
            }
        }
        self.plugin_detail = Some(detail);
        self.nav = NavSection::PluginDetail;
        self.set_lyrics_visible(false);
        cx.notify();
    }

    /// 进入设置总览，清空可能残留的单插件子目标；历史落点由调用方决定是否压栈。
    pub fn open_settings_overview(&mut self, cx: &mut Context<Self>) {
        self.source_switcher_open = false;
        self.nav_epoch = self.nav_epoch.wrapping_add(1);
        let changed = self.nav != NavSection::Settings
            || self.settings_plugin_target.is_some()
            || self.lyrics;
        self.settings_plugin_target = None;
        self.nav = NavSection::Settings;
        self.set_lyrics_visible(false);
        if changed {
            cx.notify();
        }
    }

    /// 打开设置页；传入 `Some(plugin_id)` 时直达该插件的设置详情子页。
    pub fn open_plugin_settings(&mut self, plugin_id: Option<String>, cx: &mut Context<Self>) {
        self.source_switcher_open = false;
        self.nav_epoch = self.nav_epoch.wrapping_add(1);
        if self.nav == NavSection::Settings && self.settings_plugin_target == plugin_id {
            self.set_lyrics_visible(false);
            cx.notify();
            return;
        }
        let spot = self.capture_spot(Scope::All);
        self.push_spot(spot);
        self.settings_plugin_target = plugin_id;
        self.nav = NavSection::Settings;
        self.set_lyrics_visible(false);
        cx.notify();
    }

    /// 在设置页内切换单插件详情目标，或返回设置总览。
    pub fn set_settings_plugin_target(
        &mut self,
        plugin_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.nav == NavSection::Settings && self.settings_plugin_target == plugin_id {
            return;
        }
        self.nav_epoch = self.nav_epoch.wrapping_add(1);
        let spot = self.capture_spot(Scope::All);
        self.push_spot(spot);
        self.settings_plugin_target = plugin_id;
        self.nav = NavSection::Settings;
        self.set_lyrics_visible(false);
        cx.notify();
    }

    /// 插件被卸载后清理历史与当前位置中指向该插件的设置子页引用。
    pub fn forget_plugin_settings_target(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        let mut changed = false;
        self.nav_history
            .retain(|spot| spot.settings_plugin_target.as_deref() != Some(plugin_id));
        self.nav_forward
            .retain(|spot| spot.settings_plugin_target.as_deref() != Some(plugin_id));
        if self.settings_plugin_target.as_deref() == Some(plugin_id) {
            self.settings_plugin_target = None;
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// 在展开态与图标态之间切换侧栏；窄档下无法展开，保持图标态不变。
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) -> SidebarState {
        let next = match self.sidebar() {
            SidebarState::Expanded => SidebarState::Icons,
            SidebarState::Icons | SidebarState::Hidden => SidebarState::Expanded,
        };
        self.sidebar_override = Some(next);
        self.source_switcher_open = false;
        // 侧栏宽度变化会改变网格可用宽度，列数必须同步重算。
        self.recompute_grid_columns();
        cx.notify();
        self.sidebar()
    }

    /// 切换右面板。传入当前已选中的页签表示「收起它」。
    pub fn toggle_panel(&mut self, tab: PanelTab, cx: &mut Context<Self>) {
        self.right_panel = if self.right_panel == Some(tab) {
            None
        } else {
            Some(tab)
        };
        self.recompute_grid_columns();
        cx.notify();
    }

    /// 收起当前打开的面板。浮层的关闭键与遮罩点击都走这里。
    pub fn close_panel(&mut self, cx: &mut Context<Self>) {
        if self.right_panel.take().is_some() {
            self.recompute_grid_columns();
            cx.notify();
        }
    }

    pub fn set_density(&mut self, density: Density, cx: &mut Context<Self>) {
        if self.density != density {
            self.density = density;
            cx.notify();
        }
    }

    /// 启动时应用落盘偏好，只在这一次生效。断点仍压过偏好，窄窗口不得强制展开。
    pub fn apply_settings(&mut self, settings: &crate::settings::Settings, cx: &mut Context<Self>) {
        self.apply_settings_with_seed(settings, Vec::new(), Vec::new(), cx);
    }

    /// 启动时应用落盘偏好并结合注册表或缓存播种音源与上次插件子页：
    /// 若上次音源仍在启用且已有页面缓存，首帧直接落到目标插件子页，不先渲染本地首页也不触发二次切页动画。
    pub fn apply_settings_with_seed(
        &mut self,
        settings: &crate::settings::Settings,
        seeded_pages: Vec<PluginPageRef>,
        seeded_sources: Vec<MusicSourceInfo>,
        cx: &mut Context<Self>,
    ) {
        self.apply_settings_state(settings, seeded_pages, seeded_sources);
        cx.notify();
    }

    /// `apply_settings_with_seed` 的纯状态变更本体，供单测直接验证启动直落逻辑。
    pub(crate) fn apply_settings_state(
        &mut self,
        settings: &crate::settings::Settings,
        seeded_pages: Vec<PluginPageRef>,
        seeded_sources: Vec<MusicSourceInfo>,
    ) {
        self.density = settings.density;
        self.last_plugin_pages = settings.plugin_last_pages.clone();
        self.plugin_pages = seeded_pages;
        self.music_sources = seeded_sources;
        self.pending_source_persist = None;

        if let Some(plugin_id) = settings.active_source.plugin_id() {
            if let Some(source) = self
                .music_sources
                .iter()
                .find(|entry| entry.plugin_id == plugin_id)
                .cloned()
                && let Some(target_page) = self.preferred_page_for(&source)
            {
                self.active_source = MusicSource::Plugin {
                    plugin_id: source.plugin_id,
                };
                self.plugin_page = Some(target_page);
                self.nav = NavSection::PluginPage;
                self.pending_source = None;
            } else {
                self.nav = settings.default_view;
                self.pending_source = Some(plugin_id.to_owned());
            }
        } else {
            self.nav = settings.default_view;
            self.pending_source = None;
        }

        // 侧栏承担主导航与来源切换，忽略旧配置里可能残留的 Hidden 值。
        if matches!(
            settings.default_sidebar,
            Some(SidebarState::Expanded | SidebarState::Icons)
        ) {
            self.sidebar_override = settings.default_sidebar;
        }

        if self.breakpoint != Breakpoint::Narrow {
            self.right_panel = settings.default_panel;
        }

        self.recompute_grid_columns();
    }

    pub fn toggle_density(&mut self, cx: &mut Context<Self>) {
        let next = self.density.toggle();
        self.set_density(next, cx);
    }
}
