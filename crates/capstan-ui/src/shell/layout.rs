//! 窗口几何，含断点档位、侧栏宽度、行密度，以及专辑网格的列数与卡宽。
//! 都是「给定宽度算出布局参数」的纯计算，入口是 [`ShellEntity::apply_viewport`]。

use crate::platform::*;

use super::{PanelTab, ShellEntity};

/// 布局断点，宽、中、窄三档。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Breakpoint {
    /// 宽度 ≥ 1180px 时三栏齐全。
    Wide,
    /// 宽度 860–1179px 时右面板收起为图标条。
    Medium,
    /// < 860px 时侧栏收起为图标条、列表隐藏专辑列。
    Narrow,
}

/// 网格卡片的宽度区间，列数由它反推。
pub const CARD_MIN_W: f32 = 132.0;
pub const CARD_MAX_W: f32 = 200.0;
/// 列数硬上限；1760px 容器下排满 8 列时单卡略高于 `CARD_MAX_W`，超宽屏由卡片上限截断。
pub const MAX_GRID_COLUMNS: usize = 8;
/// 网格四周外边距，必须与 `album_grid` 的 `PAD` 一致。
const GRID_PAD: f32 = crate::theme::PAGE_PAD;
/// 卡片间距，必须与 `album_grid` 的 `GAP` 一致。
const GRID_GAP: f32 = crate::theme::GAP_MD;

pub const WIDE_MIN: f32 = 1180.0;
pub const MEDIUM_MIN: f32 = 860.0;
/// 底栏改为两行的阈值，此时传输区独占一行。
pub const COMPACT_BOTTOM_MIN: f32 = 760.0;
/// 必须低于 `MEDIUM_MIN`，否则「是否堆叠底栏」按档位和按宽度会算出两种结果。
const _: () = assert!(COMPACT_BOTTOM_MIN < MEDIUM_MIN);

impl Breakpoint {
    pub fn for_width(width: f32) -> Self {
        if width >= WIDE_MIN {
            Self::Wide
        } else if width >= MEDIUM_MIN {
            Self::Medium
        } else {
            Self::Narrow
        }
    }

    /// 宽档与中档默认展开侧栏，窄档自动收为图标条。
    pub fn sidebar(self) -> SidebarState {
        match self {
            Self::Wide | Self::Medium => SidebarState::Expanded,
            Self::Narrow => SidebarState::Icons,
        }
    }

    /// 右侧面板默认收起，用户从底栏按需打开。中档仍占一列，窄档改为浮层。
    pub fn right_panel_expanded(self) -> bool {
        let _ = self;
        false
    }

    /// 打开着的右面板是否盖在主区上。窄档才浮层，中档仍按列排布。
    pub fn right_panel_overlays(self) -> bool {
        matches!(self, Self::Narrow)
    }

    /// 列表是否显示「专辑」列。
    pub fn shows_album_column(self) -> bool {
        !matches!(self, Self::Narrow)
    }

    pub fn stacks_bottom_bar(self) -> bool {
        // 按档位只是近似，真实阈值看实际宽度，见 `ShellEntity::compact_bottom_bar`。
        matches!(self, Self::Narrow)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum SidebarState {
    /// 图标 + 文字。
    Expanded,
    /// 只有图标。
    Icons,
    /// 完全隐藏。
    Hidden,
}

impl SidebarState {
    pub fn width(self) -> f32 {
        match self {
            Self::Expanded => crate::theme::SIDEBAR_W,
            Self::Icons => crate::theme::SIDEBAR_ICON_W,
            Self::Hidden => 0.0,
        }
    }

    pub fn shows_labels(self) -> bool {
        matches!(self, Self::Expanded)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Density {
    /// 40px 行高，默认。
    Compact,
    /// 52px 行高。
    Comfortable,
}

impl Density {
    pub fn row_height(self) -> f32 {
        match self {
            Self::Compact => crate::theme::ROW_H_COMPACT,
            Self::Comfortable => crate::theme::ROW_H_COMFORTABLE,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Compact => Self::Comfortable,
            Self::Comfortable => Self::Compact,
        }
    }
}

impl ShellEntity {
    pub fn width(&self) -> f32 {
        self.width
    }

    pub fn breakpoint(&self) -> Breakpoint {
        self.breakpoint
    }

    /// 窄档或歌词页中的右面板以浮层展示。
    pub fn right_panel_overlays(&self) -> bool {
        self.right_panel.is_some()
            && (self.breakpoint.right_panel_overlays() || self.shows_lyrics())
    }

    /// 右面板是否作为同级列占宽度。
    fn panel_docks(&self) -> bool {
        self.right_panel.is_some() && !self.right_panel_overlays()
    }

    /// 歌词层右缘到窗口右缘的距离，与主区中停靠面板的左边界对齐。
    pub(crate) fn lyrics_right_inset(&self) -> f32 {
        if !self.panel_docks() {
            return 0.0;
        }
        let gutter = if crate::theme::is_plain() {
            crate::theme::GUTTER
        } else {
            0.0
        };
        crate::theme::RIGHT_PANEL_W + gutter
    }

    /// 生效形态取手动值 `sidebar_override` 与断点控制；窄档禁止展开态。
    pub fn sidebar(&self) -> SidebarState {
        let by_breakpoint = self.breakpoint.sidebar();
        match self.sidebar_override {
            Some(SidebarState::Expanded) if self.breakpoint == Breakpoint::Narrow => {
                SidebarState::Icons
            }
            Some(over) => over,
            None => by_breakpoint,
        }
    }

    /// 中间卡片的宽度，不含自身内边距；必须与 `root/render.rs::main_content` 的排布一致。
    pub fn center_width(&self) -> f32 {
        Self::center_width_for(self.width, self.sidebar(), self.panel_docks())
    }

    /// [`Self::center_width`] 的纯函数版，不依赖实体状态。
    pub fn center_width_for(width: f32, sidebar: SidebarState, has_right_panel: bool) -> f32 {
        let gutter = crate::theme::GUTTER;
        // 主区左右外边距；每多一个兄弟卡片，中间就多一条缝。
        let mut taken = gutter * 2.0;
        if sidebar != SidebarState::Hidden {
            taken += sidebar.width() + gutter;
        }
        // 浮层不占布局宽度。窄档面板盖在主区上，主区仍按整宽排。
        if has_right_panel && !Breakpoint::for_width(width).right_panel_overlays() {
            taken += crate::theme::RIGHT_PANEL_W + gutter;
        }
        (width - taken).max(0.0)
    }

    pub fn density(&self) -> Density {
        self.density
    }

    /// 专辑网格当前每行几列。`album_grid` 直接读它。
    pub fn grid_columns(&self) -> usize {
        self.grid_columns.max(1)
    }

    /// 专辑网格单张卡片的预测宽度，`album_grid` 用它决定封面高度。
    /// `uniform_list` 要求行等高，封面不能自适应。
    /// 返回 0.0 表示宽度尚不可用，即窗口极窄，调用方应退回 `COVER_H_MIN`。
    pub fn grid_card_width(&self) -> f32 {
        self.grid_card_width
    }

    pub fn row_height(&self) -> f32 {
        self.density.row_height()
    }

    /// 底栏是否用精简版排布，按实际宽度而非档位。760 落在 `Narrow` 档内部：
    /// 精简版把低频控件收进「更多」菜单，只留曲目信息、三个播控与队列。
    pub fn compact_bottom_bar(&self) -> bool {
        self.width < COMPACT_BOTTOM_MIN
    }

    /// 专辑网格每行几列。按该宽度下的默认布局推导，即三栏、两栏或侧栏收成图标条；供测试与首次开窗使用。
    /// 运行期真实列数走 `ShellEntity::recompute_grid_columns`，它按实际的侧栏形态和右面板开合来算。
    pub fn grid_columns_for(width: f32) -> usize {
        Self::grid_metrics_for(width).0
    }

    /// 公开版的 `grid_metrics`，按宽度的默认布局返回 `(列数, 单卡宽度)`。
    pub fn grid_metrics_for(width: f32) -> (usize, f32) {
        let breakpoint = Breakpoint::for_width(width);
        let panel = if breakpoint.right_panel_expanded() {
            crate::theme::RIGHT_PANEL_W
        } else {
            0.0
        };
        Self::grid_metrics(width - breakpoint.sidebar().width() - panel)
    }

    /// 按可用宽度和卡片宽度区间反推列数；取整只用下限，上限由 `album_grid` 的 `max_w` 裁。
    #[cfg(test)]
    fn columns_in(available: f32) -> usize {
        Self::grid_metrics(available).0
    }

    /// 由可用宽度算出 `(列数, 单卡宽度)`，两者必须同源算。
    /// 卡宽是预测值，算法是一行 N 个等宽 `flex_1` 子项加 N-1 个固定间距，taffy 的布局结果即此值。
    pub(super) fn grid_metrics(available: f32) -> (usize, f32) {
        let usable = (available.min(crate::theme::CONTENT_MAX_W) - GRID_PAD * 2.0).max(0.0);
        if usable <= 0.0 {
            return (1, 0.0);
        }

        // 分母含 GAP、实际只占 (n-1) 个 GAP，因为最后一张卡后面没有间距。
        let columns = ((usable + GRID_GAP) / (CARD_MIN_W + GRID_GAP))
            .floor()
            .max(1.0) as usize;
        let columns = columns.min(MAX_GRID_COLUMNS);

        let gaps = GRID_GAP * (columns.saturating_sub(1)) as f32;
        ((columns), ((usable - gaps) / columns as f32).max(0.0))
    }

    /// 底栏左栏宽度随窗口连续收缩而不是两态，否则中间列会整组横向瞬移。
    /// 分两段斜坡。堆叠阈值到中档先涨到 [`crate::theme::BOTTOM_LEFT_MEDIUM_W`]，
    /// 中档以后才涨到满宽 [`crate::theme::BOTTOM_LEFT_W`]。中档处主区只剩传输带，左栏不得再占用主区空间。
    pub fn bottom_left_width(&self) -> f32 {
        let (from, to, start, end) = if self.width <= MEDIUM_MIN {
            (
                COMPACT_BOTTOM_MIN,
                MEDIUM_MIN,
                crate::theme::GAP_LG,
                crate::theme::BOTTOM_LEFT_MEDIUM_W,
            )
        } else {
            (
                MEDIUM_MIN,
                crate::theme::BOTTOM_LEFT_FULL_W,
                crate::theme::BOTTOM_LEFT_MEDIUM_W,
                crate::theme::BOTTOM_LEFT_W,
            )
        };
        let t = ((self.width - from) / (to - from)).clamp(0.0, 1.0);
        start + (end - start) * t
    }

    /// 重算列数与单卡宽度。返回 `true` 时调用方必须 notify：
    /// 数据按列数切行、封面高度按卡宽算。
    pub(super) fn recompute_grid_columns(&mut self) -> bool {
        let panel = if self.panel_docks() {
            crate::theme::RIGHT_PANEL_W
        } else {
            0.0
        };
        let (columns, card_width) = Self::grid_metrics(self.width - self.sidebar().width() - panel);

        // 卡宽按 0.5px 量化再比较。不量化的话，浮点尾数抖动会伪装成「宽度变了」，
        // 整个网格每 200ms 重绘一次。
        let changed =
            columns != self.grid_columns || (card_width - self.grid_card_width).abs() >= 0.5;

        self.grid_columns = columns;
        self.grid_card_width = card_width;
        changed
    }

    /// 重算宽度、断点与网格列数，返回是否需要重绘，即是否跨断点或列数变化。
    /// 不改动 `sidebar_override`，改写它会令手动收起的侧栏重新展开。
    fn resize_to(&mut self, width: f32) -> bool {
        if (width - self.width).abs() < f32::EPSILON {
            return false;
        }
        let previous_width = self.width;
        let previous_breakpoint = self.breakpoint;
        self.width = width;
        self.breakpoint = Breakpoint::for_width(width);

        let crossed = self.breakpoint != previous_breakpoint
            || (previous_width < COMPACT_BOTTOM_MIN) != (width < COMPACT_BOTTOM_MIN);
        if crossed
            // 中档的停靠面板需要腾宽度，歌词页和窄档可继续使用浮层。
            && self.breakpoint == Breakpoint::Medium
            && !self.shows_lyrics()
            && matches!(self.right_panel, Some(PanelTab::NowPlaying))
        {
            self.right_panel = None;
        }

        // 小幅缩放不重绘。flex 自适应，元素树不必重建。
        // 列数需单独判定。数据按列数切行后交给 `uniform_list`，列数变化即需重建行。
        // 跨断点时列数也需重算，因侧栏宽度与面板是否占宽均已改变，不可短路跳过。
        let columns_changed = self.recompute_grid_columns();
        crossed || columns_changed
    }

    /// `new()` 注册的窗口尺寸订阅，`resize_to` 返回 true 才 `notify`。
    pub(super) fn apply_viewport(&mut self, width: f32, cx: &mut Context<Self>) {
        if self.resize_to(width) {
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Breakpoint, CARD_MIN_W, COMPACT_BOTTOM_MIN, Density, GRID_GAP, GRID_PAD, MAX_GRID_COLUMNS,
        MEDIUM_MIN, PanelTab, ShellEntity, SidebarState, WIDE_MIN,
    };
    use crate::platform::Subscription;
    use crate::shell::{MusicSource, NavSection};
    use crate::theme;

    /// 只设宽度与手动侧栏形态的实体，其余字段取默认值。
    fn shell_at(width: f32, sidebar_override: Option<SidebarState>) -> ShellEntity {
        ShellEntity {
            width,
            breakpoint: Breakpoint::for_width(width),
            density: Density::Compact,
            sidebar_override,
            right_panel: None,
            lyrics: false,
            active_source: MusicSource::Local,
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
            grid_columns: ShellEntity::grid_columns_for(width),
            grid_card_width: 0.0,
            _bounds: Subscription::new(|| {}),
        }
    }

    /// 模拟一次窗口 resize，走生产路径 `resize_to`，即 `apply_viewport` 的计算部分。
    fn resize(shell: &mut ShellEntity, width: f32) {
        shell.resize_to(width);
    }

    /// 独立反解单卡宽度的另一份算式，不与 `grid_metrics` 共享中间量。
    fn card_width_for(width: f32) -> f32 {
        let breakpoint = Breakpoint::for_width(width);
        let panel = if breakpoint.right_panel_expanded() {
            theme::RIGHT_PANEL_W
        } else {
            0.0
        };
        let columns = ShellEntity::grid_columns_for(width);
        let usable = (width - breakpoint.sidebar().width() - panel).min(theme::CONTENT_MAX_W)
            - GRID_PAD * 2.0;
        (usable - GRID_GAP * (columns.saturating_sub(1)) as f32) / columns as f32
    }

    #[test]
    fn breakpoints_map_to_the_documented_layouts() {
        assert_eq!(Breakpoint::for_width(1920.0), Breakpoint::Wide);
        assert_eq!(Breakpoint::for_width(WIDE_MIN), Breakpoint::Wide);
        assert_eq!(Breakpoint::for_width(WIDE_MIN - 1.0), Breakpoint::Medium);
        assert_eq!(Breakpoint::for_width(MEDIUM_MIN), Breakpoint::Medium);
        assert_eq!(Breakpoint::for_width(MEDIUM_MIN - 1.0), Breakpoint::Narrow);
    }

    #[test]
    fn wide_and_medium_expand_sidebar_and_keep_album_column() {
        let wide = Breakpoint::for_width(1600.0);
        assert_eq!(wide.sidebar(), SidebarState::Expanded);
        assert!(!wide.right_panel_expanded());
        assert!(wide.shows_album_column());

        let medium = Breakpoint::for_width(1000.0);
        assert_eq!(medium.sidebar(), SidebarState::Expanded);
        assert!(!medium.right_panel_expanded());
        assert!(medium.shows_album_column());
    }

    #[test]
    fn a_manually_collapsed_sidebar_stays_collapsed_when_the_window_grows() {
        let mut shell = shell_at(1600.0, Some(SidebarState::Icons));
        assert_eq!(shell.sidebar(), SidebarState::Icons, "手动收起后应是图标态");

        resize(&mut shell, 800.0);
        assert_eq!(shell.sidebar(), SidebarState::Icons, "窄档下仍是收起的样子");
        resize(&mut shell, 1600.0);
        assert_eq!(
            shell.sidebar(),
            SidebarState::Icons,
            "拉宽回来不该自己弹开，用户没再动过它"
        );
    }

    #[test]
    fn resizing_never_touches_the_manual_sidebar_choice() {
        let mut shell = shell_at(1600.0, Some(SidebarState::Icons));
        for width in [800.0, 1000.0, 1400.0, 1920.0, 700.0, 1000.0, 1600.0] {
            resize(&mut shell, width);
            assert_eq!(
                shell.sidebar_override,
                Some(SidebarState::Icons),
                "resize 到 {width}px 时把手动值改掉了，侧栏会自己弹开"
            );
        }
        assert_eq!(shell.sidebar(), SidebarState::Icons, "到头来仍是收起的样子");
    }

    #[test]
    fn a_manually_expanded_sidebar_still_collapses_in_a_narrow_window() {
        let mut shell = shell_at(1600.0, Some(SidebarState::Expanded));
        assert_eq!(shell.sidebar(), SidebarState::Expanded);

        resize(&mut shell, 800.0);
        assert_eq!(
            shell.sidebar(),
            SidebarState::Icons,
            "窄档的断点默认压过手动展开值"
        );
    }

    #[test]
    fn a_hidden_sidebar_stays_hidden_at_every_width() {
        for width in [800.0, 1000.0, 1400.0, 1920.0] {
            let mut shell = shell_at(width, Some(SidebarState::Hidden));
            for step in [1920.0, 800.0, 1600.0, 1000.0] {
                resize(&mut shell, step);
                assert_eq!(
                    shell.sidebar(),
                    SidebarState::Hidden,
                    "{width}px 起、拖到 {step}px 之后被撬开了"
                );
            }
        }
    }

    #[test]
    fn narrow_keeps_icons_even_when_override_requests_expanded() {
        let narrow = shell_at(800.0, None);
        assert_eq!(narrow.sidebar(), SidebarState::Icons, "窄档默认图标条");

        // 窄档下手动值请求展开，仍被窄档压回 `Icons`。
        let after = shell_at(800.0, Some(SidebarState::Expanded));
        assert_eq!(after.sidebar(), SidebarState::Icons);
    }

    #[test]
    fn narrow_collapses_sidebar_and_drops_album_column() {
        let narrow = Breakpoint::for_width(800.0);
        assert_eq!(narrow.sidebar(), SidebarState::Icons);
        assert!(!narrow.right_panel_expanded());
        assert!(
            !narrow.shows_album_column(),
            "窄窗口下专辑列的宽度应该让给标题"
        );
    }

    #[test]
    fn sidebar_states_report_their_widths() {
        assert_eq!(SidebarState::Expanded.width(), theme::SIDEBAR_W);
        assert_eq!(SidebarState::Icons.width(), theme::SIDEBAR_ICON_W);
        assert_eq!(SidebarState::Hidden.width(), 0.0);
        assert!(
            SidebarState::Expanded.width() > SidebarState::Icons.width(),
            "展开态应当宽于图标态"
        );
        assert!(SidebarState::Expanded.shows_labels());
        assert!(!SidebarState::Icons.shows_labels());
    }

    #[test]
    fn density_toggles_between_the_two_documented_row_heights() {
        assert_eq!(Density::Compact.row_height(), 40.0);
        assert_eq!(Density::Comfortable.row_height(), 52.0);
        assert_eq!(Density::Compact.toggle(), Density::Comfortable);
        assert_eq!(Density::Comfortable.toggle(), Density::Compact);
    }

    #[test]
    fn grid_columns_stay_in_range() {
        for width in [560.0, 860.0, 1180.0, 1920.0, 3840.0] {
            let columns = ShellEntity::grid_columns_for(width);
            assert!(
                (1..=MAX_GRID_COLUMNS).contains(&columns),
                "宽 {width}px 得到 {columns} 列，越界"
            );
        }
    }

    #[test]
    fn grid_cards_stay_legible_at_every_supported_width() {
        // 560px 是 `main.rs` 里设的 `window_min_size`。
        for width in [560.0, 640.0, MEDIUM_MIN, 900.0, WIDE_MIN] {
            let card_w = card_width_for(width);
            assert!(
                card_w >= CARD_MIN_W - 0.5,
                "宽 {width}px 时卡片宽 {card_w:.1}px，低于下限 {CARD_MIN_W}"
            );
        }
    }

    #[test]
    fn grid_cards_widen_with_the_window_but_stay_bounded() {
        let narrow = card_width_for(WIDE_MIN);
        let wide = card_width_for(2560.0);
        assert!(
            wide > narrow,
            "窗口从 {WIDE_MIN}px 拉宽到 2560px，卡片宽度应从 {narrow:.1} 增长到 {wide:.1}"
        );
    }

    #[test]
    fn grid_columns_grow_monotonically_within_a_breakpoint() {
        // 同一断点内窗口越宽列数只能不变或增加，否则会「拖宽反而少一列」。
        for (low, high) in [
            (560.0, MEDIUM_MIN),
            (MEDIUM_MIN, WIDE_MIN),
            (WIDE_MIN, 3840.0),
        ] {
            let mut previous = ShellEntity::grid_columns_for(low);
            let mut step = 20.0;
            while low + step < high {
                let width = low + step;
                let columns = ShellEntity::grid_columns_for(width);
                assert!(
                    columns >= previous,
                    "{low}–{high}px 区间内，宽度 {width}px 时列数从 {previous} 掉到 {columns}"
                );
                previous = columns;
                step += 20.0;
            }
        }
    }

    #[test]
    fn grid_columns_respect_content_max_width() {
        assert!(
            ShellEntity::grid_columns_for(WIDE_MIN) >= 5,
            "宽屏下限 {WIDE_MIN}px 至少应排 5 列"
        );
        assert_eq!(ShellEntity::grid_columns_for(2560.0), MAX_GRID_COLUMNS);
        assert_eq!(ShellEntity::grid_columns_for(3840.0), MAX_GRID_COLUMNS);
        assert!(
            card_width_for(WIDE_MIN) >= CARD_MIN_W - 0.5,
            "宽屏下卡片仍不该被挤到 {}px 以下，实际 {:.1}px",
            CARD_MIN_W,
            card_width_for(WIDE_MIN)
        );
    }

    #[test]
    fn center_width_matches_the_main_area_it_describes() {
        // 1180px 是 Wide 下限。主区左右各一道缝、侧栏、右面板、中间两条缝，剩下的才是主区。
        // 用常量算出期望值，面板加宽时不用回来改这个数。
        let expected = 1180.0 - theme::GUTTER * 4.0 - theme::SIDEBAR_W - theme::RIGHT_PANEL_W;
        assert_eq!(
            ShellEntity::center_width_for(1180.0, SidebarState::Expanded, true),
            expected
        );
        assert_eq!(
            ShellEntity::center_width_for(1000.0, SidebarState::Hidden, false),
            1000.0 - theme::GUTTER * 2.0
        );
    }

    #[test]
    fn a_floating_panel_does_not_squeeze_the_center() {
        // 窄档低于 860 时面板为浮层，主区宽度与未开面板时完全一致。
        let without = ShellEntity::center_width_for(800.0, SidebarState::Icons, false);
        let with_panel = ShellEntity::center_width_for(800.0, SidebarState::Icons, true);
        assert_eq!(with_panel, without);
        assert_eq!(
            with_panel,
            800.0 - theme::GUTTER * 2.0 - theme::SIDEBAR_ICON_W - theme::GUTTER
        );
    }

    #[test]
    fn a_docked_panel_still_costs_the_center_its_width() {
        let without = ShellEntity::center_width_for(1000.0, SidebarState::Icons, false);
        let with_panel = ShellEntity::center_width_for(1000.0, SidebarState::Icons, true);
        assert_eq!(with_panel, without - theme::RIGHT_PANEL_W - theme::GUTTER);
    }

    #[test]
    fn right_panels_float_at_full_lyrics_width_and_dock_after_lyrics_close() {
        for tab in [PanelTab::Queue, PanelTab::NowPlaying] {
            let mut shell = shell_at(1360.0, None);
            shell.recompute_grid_columns();
            let full_center = shell.center_width();
            let full_columns = shell.grid_columns();

            shell.right_panel = Some(tab);
            shell.recompute_grid_columns();
            let docked_center = shell.center_width();
            let docked_columns = shell.grid_columns();
            assert!(!shell.right_panel_overlays());
            assert!(docked_center < full_center);

            assert!(shell.set_lyrics_visible(true));
            assert!(shell.right_panel_overlays());
            assert_eq!(shell.lyrics_right_inset(), 0.0);
            assert_eq!(shell.center_width(), full_center);
            assert_eq!(shell.grid_columns(), full_columns);

            assert!(shell.set_lyrics_visible(false));
            assert!(!shell.right_panel_overlays());
            assert_eq!(shell.right_panel(), Some(tab));
            assert_eq!(shell.center_width(), docked_center);
            assert_eq!(shell.grid_columns(), docked_columns);
        }
    }

    #[test]
    fn crossing_into_narrow_keeps_an_open_queue_as_an_overlay() {
        let mut shell = shell_at(1000.0, None);
        shell.right_panel = Some(PanelTab::Queue);
        shell.recompute_grid_columns();
        let docked_columns = shell.grid_columns;
        let docked_center = shell.center_width();

        resize(&mut shell, 840.0);
        assert!(shell.right_panel_overlays(), "窄档下打开着的队列应当转浮层");
        assert_eq!(
            shell.right_panel,
            Some(PanelTab::Queue),
            "有浮层可用就不该收起队列"
        );
        assert!(
            shell.center_width() > docked_center,
            "浮层不该再占掉 320px：主区从 {docked_center} 涨到 {}",
            shell.center_width()
        );
        assert!(
            shell.grid_columns > docked_columns,
            "跨断点后列数要按新布局重算：{} 列没有变",
            shell.grid_columns
        );
    }

    #[test]
    fn crossing_into_medium_still_collapses_now_playing() {
        // 中档面板仍占一列，给窄窗口留出主区是原有约束。
        let mut shell = shell_at(1600.0, None);
        shell.right_panel = Some(PanelTab::NowPlaying);
        resize(&mut shell, 1000.0);
        assert_eq!(shell.right_panel, None);
    }

    #[test]
    fn crossing_into_medium_keeps_now_playing_floating_over_lyrics() {
        let mut shell = shell_at(1600.0, None);
        shell.right_panel = Some(PanelTab::NowPlaying);
        assert!(shell.set_lyrics_visible(true));
        resize(&mut shell, 1000.0);
        assert_eq!(shell.right_panel(), Some(PanelTab::NowPlaying));
        assert!(shell.right_panel_overlays());
    }

    /// 底栏左栏宽度必须连续，不许在 `MEDIUM_MIN` 处跳变。
    /// 中间列靠 `justify_center` 居中，跳变会让它整组瞬移。
    #[test]
    fn bottom_left_width_never_jumps_across_the_medium_threshold() {
        let stride = 8.0;
        // 上限按最陡那段斜坡算。窗口每走 `stride`，左栏最多增长该值。两态实现会在阈值处
        // 一步跳完整个差值，触犯这条约束；写死绝对值会在调整左栏目标宽度时误报。
        let slope = ((theme::BOTTOM_LEFT_MEDIUM_W - theme::GAP_LG)
            / (MEDIUM_MIN - COMPACT_BOTTOM_MIN))
            .max(
                (theme::BOTTOM_LEFT_W - theme::BOTTOM_LEFT_MEDIUM_W)
                    / (theme::BOTTOM_LEFT_FULL_W - MEDIUM_MIN),
            );
        let allowed = slope * stride + 0.5;

        let mut previous = shell_at(COMPACT_BOTTOM_MIN, None).bottom_left_width();
        let mut width = COMPACT_BOTTOM_MIN + stride;
        while width <= theme::BOTTOM_LEFT_FULL_W + 40.0 {
            let current = shell_at(width, None).bottom_left_width();
            let delta = current - previous;
            assert!(
                delta >= -f32::EPSILON,
                "左栏宽度在 {width}px 处反而缩小了 {delta:.1}px，应当单调不减"
            );
            assert!(
                delta <= allowed,
                "左栏宽度在 {width}px 处跳了 {delta:.1}px，超过线性斜坡的 {allowed:.1}px，\
                 中间列会跟着瞬移一半的距离"
            );
            previous = current;
            width += stride;
        }
    }

    #[test]
    fn bottom_left_width_spans_the_documented_range_and_clamps() {
        let bottom = shell_at(COMPACT_BOTTOM_MIN, None).bottom_left_width();
        assert!(
            (bottom - theme::GAP_LG).abs() < 0.01,
            "堆叠阈值处应当只剩一个 {:.0}px 占位，实际 {bottom:.1}px",
            theme::GAP_LG
        );
        let medium = shell_at(MEDIUM_MIN, None).bottom_left_width();
        assert!(
            (medium - theme::BOTTOM_LEFT_MEDIUM_W).abs() < 0.01,
            "中档处应当是 {}px，主区只剩传输带，实际 {medium:.1}px",
            theme::BOTTOM_LEFT_MEDIUM_W
        );
        let full = shell_at(theme::BOTTOM_LEFT_FULL_W, None).bottom_left_width();
        assert!(
            (full - theme::BOTTOM_LEFT_W).abs() < 0.01,
            "{}px 处应当是满宽 {}px，实际 {full:.1}px",
            theme::BOTTOM_LEFT_FULL_W,
            theme::BOTTOM_LEFT_W
        );
        // 区间之外继续夹紧，更窄不缩成负数，更宽不无限长。
        assert!((shell_at(400.0, None).bottom_left_width() - bottom).abs() < 0.01);
        assert!((shell_at(3840.0, None).bottom_left_width() - full).abs() < 0.01);
    }

    #[test]
    fn hiding_the_sidebar_adds_room_for_another_column() {
        // 隐藏侧栏腾出的宽度必须真的换来多一列。
        let width = MEDIUM_MIN;
        let with_sidebar = ShellEntity::columns_in(width - theme::SIDEBAR_W);
        let without = ShellEntity::columns_in(width);
        assert!(
            without > with_sidebar,
            "隐藏侧栏后可用宽度多了 {}px，列数应从 {with_sidebar} 增到 {without}",
            theme::SIDEBAR_W
        );
    }

    #[test]
    fn grid_column_changes_are_coarse_enough_to_notify_sparingly() {
        // 1px 抖动就改列数会作废「断点内不 notify」的约定。
        let base = ShellEntity::grid_columns_for(1600.0);
        for delta in [-1.0, 0.0, 1.0] {
            assert_eq!(
                ShellEntity::grid_columns_for(1600.0 + delta),
                base,
                "1px 级抖动不该改变列数"
            );
        }
    }
}
