//! 自绘窗口控件，包括最小化、最大化、还原与关闭。
//! 操作由 GPUI 点击事件与悬停提示处理，避免 Windows `WM_NCHITTEST` 触发重叠提示。
//! 按钮须为拖拽区的兄弟节点；命中测试取第一个命中的条目。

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

    // 没有 compositor 的 X11 会话下 minimize 与 maximize 都可能不被支持，硬画会给出点不动的按钮。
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
        // 自绘按钮同样要进 Tab 序列，否则纯键盘用户无法关闭或最大化窗口。
        .tab_index(crate::common::button::TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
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
        .on_click(move |_, window, cx| match control {
            Control::Minimize => {
                #[cfg(windows)]
                if let Some(hwnd) = window_hwnd(window) {
                    capstan_taskbar::Taskbar::prepare_minimize(hwnd);
                }
                window.minimize_window();
            }
            Control::Maximize | Control::Restore => window.zoom_window(),
            Control::Close => {
                // 自绘关闭直接 `remove_window`，不走 `WM_CLOSE` 的移动落定补发；且窗口
                // 会先被移出 `App`，销毁阶段再补发已找不到窗口。这里先同步刷一次 bounds，
                // 让 `observe_window_bounds` 把最新位置写进退出时要保存的窗口几何。
                window.bounds_changed(cx);
                window.remove_window();
            }
        })
        .aria_label(control.tooltip())
        .child(icon_inherit(control.glyph(), GLYPH_PX))
}
