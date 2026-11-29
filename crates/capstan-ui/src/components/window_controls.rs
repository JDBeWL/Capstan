//! 自绘窗口控件，含最小化、最大化、还原与关闭。
//! 统一通过 GPUI 自身的点击事件与圆角悬停提示响应操作，避免 Windows `WM_NCHITTEST`
//! 触发系统原生黄色气泡与自绘提示重叠。
//! 这些按钮必须是拖拽区的兄弟节点，命中测试取第一个命中的条目。

use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::theme;

/// 顶栏圆按钮的统一直径。
const CTRL_PX: f32 = 32.0;
/// 窗口符号「— □ ×」的尺寸。方框与叉的实面积比齿轮环显眼，比齿轮小一档才平衡。
const GLYPH_PX: f32 = 16.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl Control {
    fn glyph(self) -> Glyph {
        match self {
            Self::Minimize => Glyph::WindowMinimize,
            Self::Maximize => Glyph::WindowMaximize,
            Self::Restore => Glyph::WindowRestore,
            Self::Close => Glyph::WindowClose,
        }
    }

    fn tooltip(self) -> &'static str {
        self.glyph().label()
    }

    /// 用作 `ElementId` 第二段的序号。
    fn code(self) -> u32 {
        match self {
            Self::Minimize => 0,
            Self::Maximize => 1,
            Self::Restore => 2,
            Self::Close => 3,
        }
    }
}

/// 整个窗口控件组，含最小化、最大化与关闭。最大化态取自 `window.is_maximized()`：
/// GPUI 已缓存平台层状态，不必监听窗口事件。
pub fn window_controls(window: &Window) -> impl IntoElement {
    // macOS 的红绿灯由系统绘制。
    if cfg!(target_os = "macos") {
        return div().id("window-controls").flex_none();
    }

    // 没有 compositor 的 X11 会话下 minimize / maximize 都可能不被支持，硬画会给出点不动的按钮。
    let supported = window.window_controls();
    let maximized = window.is_maximized();

    let mut row = div()
        .id("window-controls")
        .flex_none()
        .flex()
        .items_center()
        .gap(px(theme::GAP_XS))
        .h_full();

    if supported.minimize {
        row = row.child(control_button(Control::Minimize));
    }
    if supported.maximize {
        row = row.child(control_button(if maximized {
            Control::Restore
        } else {
            Control::Maximize
        }));
    }
    // 关闭不受 `supported` 限制，关掉窗口必须始终可达。
    row.child(control_button(Control::Close))
}

fn control_button(control: Control) -> impl IntoElement {
    let is_close = control == Control::Close;

    div()
        .id(("window-ctl", control.code()))
        .size(px(CTRL_PX))
        .rounded(px(theme::radius_sm()))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme::text())
        .cursor_pointer()
        .hover(move |style| {
            if is_close {
                style
                    .bg(theme::danger())
                    .text_color(theme::text_on_danger())
            } else {
                style.bg(theme::elevated()).text_color(theme::text())
            }
        })
        .active(|style| style.top(px(1.)).opacity(0.9))
        .tooltip(crate::common::tooltip::builder(control.tooltip()))
        .on_click(move |_, window, _| match control {
            Control::Minimize => window.minimize_window(),
            Control::Maximize | Control::Restore => window.zoom_window(),
            Control::Close => window.remove_window(),
        })
        .aria_label(control.tooltip())
        .child(icon_inherit(control.glyph(), GLYPH_PX))
}
