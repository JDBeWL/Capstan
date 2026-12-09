//! 顶部栏，兼任自绘的窗口标题栏，承载品牌字标、侧栏折叠、前进后退、居中搜索入口、拖拽区与窗口控件。
//! 拖拽热区一律作为可点击元素的兄弟节点。命中测试取首个命中条目，包裹按钮会让点击变成拖动窗口；
//! 确需包裹时，被包裹者必须自行调用 `.occlude()` 拦截命中测试。

use crate::components::SettingsEntity;
use crate::components::search_box::SearchBox;
use crate::components::window_controls;
use crate::entities::LibraryEntity;
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::root::{NavDirection, nav_click};
use crate::shell::{Breakpoint, COMPACT_BOTTOM_MIN, ShellEntity, SidebarState};
use crate::theme;

/// 顶栏是否展示居中的搜索胶囊；极窄窗口下让位给窗口拖拽区，由图标侧栏与搜索页内联承接。
#[must_use]
pub(crate) fn top_bar_shows_search(width: f32) -> bool {
    width >= COMPACT_BOTTOM_MIN
}

pub struct TopBar {
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    settings: Entity<SettingsEntity>,
    search: Entity<SearchBox>,
}

impl TopBar {
    pub fn new(
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        settings: Entity<SettingsEntity>,
        search: Entity<SearchBox>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&shell, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            library,
            settings,
            search,
        }
    }
}

impl Render for TopBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_back, can_forward, sidebar, narrow, width) = {
            let shell = self.shell.read(cx);
            (
                shell.can_go_back(),
                shell.can_go_forward(),
                shell.sidebar(),
                shell.breakpoint() == Breakpoint::Narrow,
                shell.width(),
            )
        };

        let plain = theme::is_plain();
        let show_search = top_bar_shows_search(width);
        let search_w = if sidebar.shows_labels() {
            (width - 2.0 * (theme::SIDEBAR_W + 84.0)).clamp(210.0, 380.0)
        } else {
            (width * 0.34).clamp(240.0, 380.0)
        };
        let bottom_rule = if theme::is_industrial() {
            theme::border()
        } else {
            theme::border_soft()
        };

        // 展开态左段按侧栏宽度（232px）排布字标与折叠键；折叠态左段（52px）居中放品牌 C 标，
        // 折叠键挪到右侧与前进、后退并排，避免与下方线框导航图标竖直混成一列。
        let sidebar_slot = (sidebar != SidebarState::Hidden).then(|| {
            let mut slot = div()
                .flex_none()
                .w(px(sidebar.width()))
                .h_full()
                .flex()
                .items_center();

            if sidebar.shows_labels() {
                slot = slot
                    .px(px(theme::GAP_MD))
                    .child(crate::components::sidebar::brand_row())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(8.))
                            .h_full()
                            .window_control_area(WindowControlArea::Drag),
                    )
                    .child(sidebar_toggle_button(
                        sidebar,
                        narrow,
                        plain,
                        self.shell.clone(),
                        self.settings.clone(),
                    ));
            } else {
                slot = slot
                    .justify_center()
                    .window_control_area(WindowControlArea::Drag)
                    .child(crate::components::sidebar::brand_badge());
            }
            slot
        });

        let nav_controls = div()
            .flex_none()
            .h_full()
            .flex()
            .items_center()
            .gap(px(theme::GAP_XS))
            .when(!sidebar.shows_labels(), |row| {
                row.when(sidebar == SidebarState::Hidden, |r| r.pl(px(theme::GAP_MD)))
                    .child(sidebar_toggle_button(
                        sidebar,
                        narrow,
                        plain,
                        self.shell.clone(),
                        self.settings.clone(),
                    ))
            })
            .child(nav_button(
                "top-back",
                Glyph::ArrowLeft,
                "后退",
                plain,
                can_back.then(|| {
                    Box::new(nav_click(
                        self.shell.clone(),
                        self.library.clone(),
                        NavDirection::Back,
                    )) as NavClick
                }),
            ))
            .child(nav_button(
                "top-forward",
                Glyph::ArrowRight,
                "前进",
                plain,
                can_forward.then(|| {
                    Box::new(nav_click(
                        self.shell.clone(),
                        self.library.clone(),
                        NavDirection::Forward,
                    )) as NavClick
                }),
            ));

        let left_zone = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .children(sidebar_slot)
            .child(nav_controls)
            .child(drag_area());

        let right_zone = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .child(drag_area())
            .child(
                div()
                    .flex_none()
                    .h_full()
                    .flex()
                    .items_center()
                    .pr(px(theme::GAP_MD))
                    .child(window_controls::window_controls(window)),
            );

        div()
            .flex_none()
            .relative()
            .w_full()
            .h(px(theme::TOP_BAR_H))
            // macOS 透明标题栏下系统红绿灯占住左侧约 76px，不让开就会压在品牌标与
            // 折叠键上。其它平台没有系统按钮，保持零内缩。
            .pl(px(TRAFFIC_LIGHTS_INSET))
            .flex()
            .items_center()
            .bg(if plain {
                theme::sidebar_bg()
            } else {
                theme::topbar_bg()
            })
            // 默认主题一体化外壳无底线，工业与贴图主题保留顶栏底线且绝对定位不挤偏垂直居中。
            .when(!plain, |bar| {
                bar.child(crate::common::ornament::rule_b(bottom_rule))
            })
            .child(left_zone)
            .when(show_search, |bar| {
                bar.child(
                    div().flex_none().child(
                        self.search.clone().cached(
                            StyleRefinement::default()
                                .w(px(search_w))
                                .h(px(theme::SEARCH_H)),
                        ),
                    ),
                )
            })
            .child(right_zone)
    }
}

/// 顶栏的侧栏折叠按钮，在展开态与图标态之间切换，窄窗口下禁用。
fn sidebar_toggle_button(
    sidebar: SidebarState,
    narrow: bool,
    on_shell: bool,
    shell: Entity<ShellEntity>,
    settings: Entity<SettingsEntity>,
) -> AnyElement {
    let tip = if narrow {
        "窄窗口下侧边栏保持图标模式"
    } else if sidebar == SidebarState::Expanded {
        "收起侧边栏"
    } else {
        "展开侧边栏"
    };

    let cut_backdrop = if on_shell {
        theme::sidebar_bg()
    } else {
        theme::chrome()
    };
    let hover_bg = if on_shell {
        theme::sidebar_hover()
    } else {
        theme::elevated()
    };

    let mut button = div()
        .id("top-sidebar-toggle")
        .relative()
        .flex_none()
        .size(px(TOP_NAV_BTN))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .tab_index(crate::common::button::TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .aria_label(tip)
        .bg(theme::transparent())
        .text_color(if narrow {
            theme::text_faint()
        } else {
            theme::text_muted()
        })
        .child(crate::common::ornament::cut_br(theme::CUT_SM, cut_backdrop))
        .child(icon_inherit(Glyph::PanelLeft, 17.));

    if !narrow {
        button = button
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg).text_color(theme::text()))
            .on_click(move |_, _, cx| {
                let next = shell.update(cx, ShellEntity::toggle_sidebar);
                settings.update(cx, |settings, cx| {
                    settings.set_default_sidebar(Some(next), cx);
                });
            });
    }

    button
        .tooltip(crate::common::tooltip::builder(tip))
        .into_any_element()
}

/// 拖拽区只登记命中盒，不绑监听器。
/// 双击交由 `DefWindowProc` 执行最大化与还原切换，避免与系统行为冲突。
fn drag_area() -> impl IntoElement {
    div()
        .flex_1()
        .min_w(px(12.))
        .h_full()
        .window_control_area(WindowControlArea::Drag)
}

/// 顶栏的前进、后退按钮。
/// `on_click` 用 `Option` 控制可用性；禁用态必须解绑点击，防止留下无效响应。
fn nav_button(
    id: &'static str,
    glyph: Glyph,
    label: &'static str,
    on_shell: bool,
    on_click: Option<NavClick>,
) -> AnyElement {
    let enabled = on_click.is_some();
    let hover_bg = if on_shell {
        theme::sidebar_hover()
    } else {
        theme::elevated()
    };

    let mut button = div()
        .id(id)
        .relative()
        .flex_none()
        .size(px(TOP_NAV_BTN))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .tab_index(crate::common::button::TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .aria_label(label)
        .bg(theme::transparent())
        .text_color(if enabled {
            theme::text()
        } else {
            theme::text_faint()
        })
        .child(crate::common::ornament::cut_br(
            theme::CUT_SM,
            theme::chrome(),
        ))
        .child(icon_inherit(glyph, 17.));

    if let Some(on_click) = on_click {
        button = button
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg))
            .on_click(on_click);
    }

    button
        .tooltip(crate::common::tooltip::builder(label))
        .into_any_element()
}

type NavClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

const TOP_NAV_BTN: f32 = 32.0;
/// macOS 系统红绿灯的横向占位；其它平台的自绘控件在右侧，无需让位。
#[cfg(target_os = "macos")]
const TRAFFIC_LIGHTS_INSET: f32 = 76.0;
#[cfg(not(target_os = "macos"))]
const TRAFFIC_LIGHTS_INSET: f32 = 0.0;

#[cfg(test)]
mod tests {
    use super::{TOP_NAV_BTN, top_bar_shows_search};
    use crate::settings::MIN_WINDOW_W;
    use crate::shell::{COMPACT_BOTTOM_MIN, MEDIUM_MIN};
    use crate::theme;

    /// 窗口控件的按钮尺寸，与 `window_controls::CTRL_PX` 一致。
    const TRIGGER_PX: f32 = 32.0;
    /// 最小窗口下图标侧栏左段（52px 品牌 C 标）加折叠、后退、前进三键与间距。
    const LEFT_MIN: f32 = theme::SIDEBAR_ICON_W + 3.0 * TOP_NAV_BTN + 2.0 * theme::GAP_XS;
    /// 窗口控件的内容宽，最小化、最大化与关闭三颗加两道间距与右内边距。
    const RIGHT_MIN: f32 = 3.0 * TRIGGER_PX + 2.0 * theme::GAP_XS + theme::GAP_MD;

    #[test]
    fn minimal_top_bar_leaves_generous_drag_space_at_min_width() {
        assert!(!top_bar_shows_search(MIN_WINDOW_W));
        let drag_space = MIN_WINDOW_W - LEFT_MIN - RIGHT_MIN;
        assert!(
            drag_space >= 240.0,
            "最小窗口 {MIN_WINDOW_W}px 下拖拽区仅剩 {drag_space:.1}px"
        );
    }

    #[test]
    fn top_bar_search_activates_at_compact_threshold_and_keeps_drag_room() {
        assert!(top_bar_shows_search(COMPACT_BOTTOM_MIN));
        assert!(top_bar_shows_search(MEDIUM_MIN));
        let search_w = (MEDIUM_MIN - 2.0 * (theme::SIDEBAR_W + 84.0)).clamp(210.0, 380.0);
        // 中档展开态左段与侧栏同宽（232px）加前进、后退两键。
        let expanded_left = theme::SIDEBAR_W + 2.0 * TOP_NAV_BTN + theme::GAP_XS;
        let drag_space = MEDIUM_MIN - expanded_left - search_w - RIGHT_MIN;
        assert!(
            drag_space >= 200.0,
            "中档窗口 {MEDIUM_MIN}px 下居中搜索后拖拽区仅剩 {drag_space:.1}px"
        );
    }
}
