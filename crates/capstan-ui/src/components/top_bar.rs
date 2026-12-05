//! 顶部栏，兼任自绘的窗口标题栏，仅保留侧栏切换、前进后退、拖拽区与窗口控件。
//! 拖拽热区一律作为可点击元素的兄弟节点。命中测试取首个命中条目，包裹按钮会让点击变成拖动窗口；
//! 确需包裹时，被包裹者必须自行调用 `.occlude()` 拦截命中测试。

use crate::components::SettingsEntity;
use crate::components::window_controls;
use crate::entities::LibraryEntity;
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::root::{NavDirection, nav_click};
use crate::shell::{Breakpoint, ShellEntity, SidebarState};
use crate::theme;

pub struct TopBar {
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    settings: Entity<SettingsEntity>,
}

impl TopBar {
    pub fn new(
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        settings: Entity<SettingsEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&shell, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            library,
            settings,
        }
    }
}

impl Render for TopBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_back, can_forward, sidebar, narrow) = {
            let shell = self.shell.read(cx);
            (
                shell.can_go_back(),
                shell.can_go_forward(),
                shell.sidebar(),
                shell.breakpoint() == Breakpoint::Narrow,
            )
        };

        let bottom_rule = if theme::is_industrial() {
            theme::border()
        } else {
            theme::border_soft()
        };

        div()
            .flex_none()
            .relative()
            .h(px(theme::TOP_BAR_H))
            .flex()
            .items_center()
            .bg(theme::topbar_bg())
            // 分界线用绝对定位细线，避免 `border_b_1` 压缩栏内垂直居中基准。
            .child(crate::common::ornament::rule_b(bottom_rule))
            .child(
                div()
                    .flex_none()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_XS))
                    // 左内边距 16px，使 32px 侧栏开关与 64px 图标侧栏的中轴对齐。
                    .pl(px(theme::GAP_LG))
                    .child(sidebar_toggle_button(
                        sidebar,
                        narrow,
                        self.shell.clone(),
                        self.settings.clone(),
                    ))
                    .child(div().flex_none().w(px(theme::GAP_XS)))
                    .child(nav_button(
                        "top-back",
                        Glyph::ArrowLeft,
                        "后退",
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
                        can_forward.then(|| {
                            Box::new(nav_click(
                                self.shell.clone(),
                                self.library.clone(),
                                NavDirection::Forward,
                            )) as NavClick
                        }),
                    )),
            )
            .child(drag_area())
            .child(
                div()
                    .flex_none()
                    .h_full()
                    .flex()
                    .items_center()
                    .pr(px(theme::GAP_MD))
                    .child(window_controls::window_controls(window)),
            )
    }
}

/// 顶栏左侧的侧栏折叠按钮，在展开态与图标态之间切换，窄窗口下禁用。
fn sidebar_toggle_button(
    sidebar: SidebarState,
    narrow: bool,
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

    let mut button = div()
        .id("top-sidebar-toggle")
        .relative()
        .flex_none()
        .size(px(TOP_NAV_BTN))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .role(Role::Button)
        .aria_label(tip)
        .bg(theme::transparent())
        .text_color(if narrow {
            theme::text_faint()
        } else {
            theme::text_muted()
        })
        .child(crate::common::ornament::cut_br(
            theme::CUT_SM,
            theme::chrome(),
        ))
        .child(icon_inherit(Glyph::PanelLeft, 17.));

    if !narrow {
        button = button
            .cursor_pointer()
            .hover(|style| style.bg(theme::elevated()).text_color(theme::text()))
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
        .min_w_0()
        .h_full()
        .window_control_area(WindowControlArea::Drag)
}

/// 顶栏的前进、后退按钮。
/// `on_click` 用 `Option` 控制可用性；禁用态必须解绑点击，防止留下无效响应。
fn nav_button(
    id: &'static str,
    glyph: Glyph,
    label: &'static str,
    on_click: Option<NavClick>,
) -> AnyElement {
    let enabled = on_click.is_some();

    let mut button = div()
        .id(id)
        .relative()
        .flex_none()
        .size(px(TOP_NAV_BTN))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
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
            .hover(|style| style.bg(theme::elevated()))
            .on_click(on_click);
    }

    button
        .tooltip(crate::common::tooltip::builder(label))
        .into_any_element()
}

type NavClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

const TOP_NAV_BTN: f32 = 32.0;

#[cfg(test)]
mod tests {
    use super::TOP_NAV_BTN;
    use crate::settings::MIN_WINDOW_W;
    use crate::theme;

    /// 窗口控件的按钮尺寸，与 `window_controls::CTRL_PX` 一致。
    const TRIGGER_PX: f32 = 32.0;
    /// 左组内容宽，含侧栏开关、前进与后退三颗按钮、间距与左内边距。
    const LEFT_MIN: f32 = 3.0 * TOP_NAV_BTN + 4.0 * theme::GAP_XS + theme::GAP_LG;
    /// 窗口控件的内容宽，最小化、最大化与关闭三颗加两道间距与右内边距。
    const RIGHT_MIN: f32 = 3.0 * TRIGGER_PX + 2.0 * theme::GAP_XS + theme::GAP_MD;

    #[test]
    fn minimal_top_bar_leaves_generous_drag_space_at_min_width() {
        let drag_space = MIN_WINDOW_W - LEFT_MIN - RIGHT_MIN;
        assert!(
            drag_space >= 240.0,
            "最小窗口 {MIN_WINDOW_W}px 下拖拽区仅剩 {drag_space:.1}px"
        );
    }
}
