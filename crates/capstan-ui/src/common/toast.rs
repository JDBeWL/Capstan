//! 撤销提示（toast）。破坏性操作立即生效、不弹确认框，用底部提示提供限时撤销窗口。
//! 同一时刻只显示一条，新的替换旧的；超时后撤销不可用。

use std::time::Duration;

use crate::platform::*;
use crate::theme;

pub const TOAST_DURATION: Duration = Duration::from_secs(6);

struct Pending {
    message: SharedString,
    action_label: &'static str,
    action: Option<UndoAction>,
}

type UndoAction = Box<dyn FnOnce(&mut Window, &mut App) + 'static>;

pub struct ToastEntity {
    pending: Option<Pending>,
    /// 退出动画期间暂存的内容，等 160ms 播完才真正消失。
    closing: Option<Pending>,
    /// 每次 show 与开始退场时递增；定时器只在本代仍是当前代时才生效。
    generation: u64,
    _expiry: Option<Task<()>>,
    _close: Option<Task<()>>,
}

impl ToastEntity {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let _ = cx;
        Self {
            pending: None,
            closing: None,
            generation: 0,
            _expiry: None,
            _close: None,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.pending.is_some()
    }

    /// 显示一条带操作按钮的提示。
    // `_expiry` 只写不读，作用是保活，drop 时取消上一个定时器。
    #[allow(clippy::used_underscore_binding)]
    pub fn show(
        &mut self,
        message: impl Into<SharedString>,
        action_label: &'static str,
        action: impl FnOnce(&mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;

        self.closing = None;
        self._close = None;
        self.pending = Some(Pending {
            message: message.into(),
            action_label,
            action: Some(Box::new(action)),
        });
        cx.notify();

        let executor = cx.background_executor().clone();
        self._expiry = Some(cx.spawn(async move |this, cx| {
            executor.timer(TOAST_DURATION).await;
            this.update(cx, |toast, cx| {
                if toast.generation == generation {
                    toast.dismiss(cx);
                }
            })
            .ok();
        }));
    }

    pub fn show_undo(
        &mut self,
        message: impl Into<SharedString>,
        undo: impl FnOnce(&mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.show(message, "撤销", undo, cx);
    }

    /// 显示一条没有操作按钮的提示（错误、状态告知）。
    pub fn show_plain(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.show(message, "", |_, _| {}, cx);
    }

    // 置 `None` 即取消定时器，`Task` 一 drop 就中止。
    #[allow(clippy::used_underscore_binding)]
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        // 定时器与撤销都结束。内容交给退出动画，播完再真正移除。
        self._expiry = None;
        self.closing = Some(pending);
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let executor = cx.background_executor().clone();
        self._close = Some(cx.spawn(async move |this, cx| {
            executor
                .timer(Duration::from_millis(theme::motion_toast_out_ms()))
                .await;
            this.update(cx, |toast, cx| {
                if toast.generation == generation && toast.closing.is_some() {
                    toast.closing = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Render for ToastEntity {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 无内容时返回零尺寸占位；两条分支都要转 `AnyElement`，否则 `impl IntoElement` 的具体类型对不上。
        let leaving = self.pending.is_none();
        let generation = self.generation;
        let Some(pending) = self.pending.as_mut().or(self.closing.as_mut()) else {
            return div().into_any_element();
        };

        let message = pending.message.clone();
        let action_label = pending.action_label;
        let has_action = !leaving && pending.action.is_some() && !action_label.is_empty();

        let action_plate =
            crate::common::shittim_assets::available(crate::common::shittim_assets::AssetId::OkBtn);
        let shittim = crate::theme::SurfaceRenderer::has("toast")
            || crate::common::shittim_assets::available(
                crate::common::shittim_assets::AssetId::ToastBg,
            );
        let action_button = has_action.then(|| {
            let entity = cx.entity().downgrade();
            let mut btn = div()
                .id("toast-action")
                .relative()
                .flex_none()
                .px(px(if action_plate {
                    theme::GAP_MD
                } else {
                    theme::GAP_SM
                }))
                .py(px(if action_plate { 4.0 } else { 2.0 }))
                .text_size(px(theme::FONT_CAPTION))
                .font_weight(theme::WEIGHT_BUTTON)
                .text_color(if action_plate {
                    theme::text_on_accent()
                } else {
                    theme::text_on_control()
                })
                .cursor_pointer()
                // 撤销提示只活 6 秒，键盘用户也得够得着，所以它进 Tab 序列。
                .tab_index(crate::common::button::TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Button)
                .aria_label("撤销");

            if action_plate {
                btn = btn.hover(|style| style.opacity(0.92)).child(
                    crate::common::shittim_assets::slice3(
                        crate::common::shittim_assets::AssetId::OkBtn,
                        crate::common::shittim_assets::BakeMode::CrystalTint {
                            color: theme::accent_rgb(),
                        },
                    ),
                );
            } else {
                btn = btn.hover(|style| {
                    style
                        .bg(theme::accent())
                        .text_color(theme::text_on_accent())
                });
            }

            btn.on_click(move |_, window, cx| {
                entity
                    .update(cx, |toast, cx| {
                        if let Some(pending) = toast.pending.as_mut()
                            && let Some(action) = pending.action.take()
                        {
                            // 先执行撤销，再关闭提示，撤销本身可能又要弹新提示。
                            action(window, cx);
                        }
                        toast.dismiss(cx);
                    })
                    .ok();
            })
            .child(div().relative().child(action_label))
        });

        let toast = if shittim {
            let dark = theme::mode().is_dark();
            div()
                .id("toast")
                .relative()
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .pl(px(theme::GAP_LG + 8.))
                .pr(px(theme::GAP_LG + 4.))
                // ToastBg 是 320×80，可见胶囊只占 2..65 行，下方 15 行是烘死的投影。
                // 三切片把整张图拉满盒子，盒子中心比可见胶囊低约 8% 高度，
                // 所以上下内边距不对称：内容整体上移 4px 才落在胶囊正中。
                .pt(px(theme::GAP_MD + 2. - 4.))
                .pb(px(theme::GAP_MD + 2. + 4.))
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text())
                .child(
                    crate::theme::SurfaceRenderer::slice3_adaptive("toast", dark).unwrap_or_else(
                        || {
                            crate::common::shittim_assets::slice3(
                                crate::common::shittim_assets::AssetId::ToastBg,
                                crate::common::shittim_assets::BakeMode::SurfaceAdaptive { dark },
                            )
                        },
                    ),
                )
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(theme::soft_tint())
                        .text_size(px(theme::FONT_MICRO))
                        .font_weight(theme::WEIGHT_TITLE)
                        .text_color(theme::accent())
                        .child("SYSTEM"),
                )
                .child(div().relative().max_w(px(380.)).truncate().child(message))
                .children(action_button)
        } else {
            div()
                .id("toast")
                .relative()
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .pl(px(theme::GAP_LG + 6.))
                .pr(px(theme::GAP_LG))
                .py(px(theme::GAP_MD))
                .bg(theme::control())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_on_control())
                // 左边 6px 黄条，提示条唯一的强调。
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(6.))
                        .bg(theme::accent()),
                )
                .child(div().max_w(px(420.)).truncate().child(message))
                .children(action_button)
        };

        if leaving {
            toast
                .with_animation(
                    SharedString::from(format!("toast-out-{generation}")),
                    Animation::new(Duration::from_millis(theme::motion_toast_out_ms()))
                        .with_easing(theme::ease_ui()),
                    |el, delta| el.opacity(1.0 - delta).relative().left(px(delta * 12.0)),
                )
                .into_any_element()
        } else {
            toast
                .with_animation(
                    SharedString::from(format!("toast-in-{generation}")),
                    Animation::new(Duration::from_millis(theme::motion_toast_in_ms()))
                        .with_easing(theme::ease_ui()),
                    |el, delta| el.opacity(delta).relative().left(px(-12.0 * (1.0 - delta))),
                )
                .into_any_element()
        }
    }
}
