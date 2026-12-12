//! 进度条。全项目唯一按 10Hz 重绘的组件，单独成 `Entity` 自行 observe 播放实体，将重绘隔离于此。
//! 拖动期间只显示本地预览值，松手才下发一次 `Seek`。seek 会重建解码链，拖动过程中连续下发会卡顿并爆音。

use std::time::Duration;

use capstan_core::format_duration;

use crate::entities::PlaybackEntity;
use crate::platform::*;
use crate::theme;

const TRACK_H: f32 = 2.0;
const TRACK_H_ACTIVE: f32 = 4.0;
/// 顶边通栏进度条命中区高度，停在底栏上缘。
const HIT_H: f32 = 12.0;

pub struct SeekBar {
    playback: Entity<PlaybackEntity>,
    /// 拖动中的预览比例；`Some` 表示用户正按着。
    drag: Option<f32>,
    /// 只用来显示滑柄与加粗轨道，不参与进度预览。
    hovered: bool,
    /// 轨道在窗口中的绝对几何，由 `canvas` 的 prepaint 捕获。
    track_bounds: Option<Bounds<Pixels>>,
    _sub: Subscription,
}

impl SeekBar {
    pub fn new(playback: Entity<PlaybackEntity>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&playback, |_, _, cx| cx.notify());
        Self {
            playback,
            drag: None,
            hovered: false,
            track_bounds: None,
            _sub: subscription,
        }
    }

    fn ratio_at(&self, x: Pixels) -> f32 {
        let Some(bounds) = self.track_bounds else {
            return 0.0;
        };
        let width = f32::from(bounds.size.width);
        if width <= 0.0 {
            return 0.0;
        }
        (f32::from(x - bounds.origin.x) / width).clamp(0.0, 1.0)
    }

    /// 结束拖动并把预览位置真正下发。条内松手和条外松手都走这里，两条路径必须等价。
    /// `drag` 为 `None` 时什么都不做，`on_mouse_up_out` 会被窗口里任何一次无关点击触发。
    fn commit_drag(&mut self, cx: &mut Context<Self>) {
        if self.playback.read(cx).is_live() {
            self.drag = None;
            return;
        }
        if let Some(preview) = self.drag.take() {
            let duration = self.playback.read(cx).duration();
            self.playback.update(cx, |playback, cx| {
                playback.seek(duration.mul_f32(preview), cx);
            });
            cx.notify();
        }
    }
}

impl Render for SeekBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (playing_ratio, position, duration, mixing, live, buffering, buffered_ratio) = {
            let playback = self.playback.read(cx);
            (
                playback.progress(),
                playback.position(),
                playback.duration(),
                playback.is_mixing() && playback.is_playing(),
                playback.is_live(),
                playback.is_buffering(),
                playback.buffered_ratio(),
            )
        };
        let reduce = cx.reduce_motion();

        let ratio = if live {
            1.0
        } else {
            self.drag.unwrap_or(playing_ratio)
        };
        let shown = match self.drag {
            Some(preview) => duration.mul_f32(preview),
            None => position,
        };

        let shittim = theme::is_textured();
        let mix_gradient = theme::is_plain() && !theme::is_builtin_default();
        let fill = theme::progress_fill();
        let tip = theme::progress_tip();
        let thumb = if shittim || (mixing && mix_gradient) {
            tip
        } else {
            fill
        };
        let active = !live && (self.hovered || self.drag.is_some());
        let track_height = if active { TRACK_H_ACTIVE } else { TRACK_H };

        let weak = cx.entity().downgrade();
        let capture = move |bounds: Bounds<Pixels>, _window: &mut Window, cx: &mut App| {
            weak.update(cx, |this, _| this.track_bounds = Some(bounds))
                .ok();
        };

        let mut root = div()
            .id("seek-bar")
            .tab_index(crate::common::button::TAB_STOP)
            .focus_visible(theme::focus_ring)
            .role(Role::Slider)
            .aria_label(if live {
                "直播流"
            } else if buffering {
                "正在缓冲"
            } else {
                "播放进度"
            })
            .relative()
            .w_full()
            .h(px(HIT_H))
            .when(!live, Styled::cursor_pointer)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    if this.playback.read(cx).is_live() {
                        return;
                    }
                    this.drag = Some(this.ratio_at(event.position.x));
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                if this.drag.is_some() {
                    this.drag = Some(this.ratio_at(event.position.x));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    this.commit_drag(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    this.commit_drag(cx);
                }),
            )
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if this.hovered != *hovered {
                    this.hovered = *hovered;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(track_height))
                    .bg(theme::border_soft())
                    // 边缓冲边播放期间，在已播进度条下方铺一层淡色已缓冲进度，下满转正后自然隐去。
                    .when_some(
                        buffered_ratio
                            .filter(|&buffered| !live && buffered > 0.0 && buffered < 1.0),
                        |track, buffered| {
                            track.child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .h_full()
                                    .w(relative(buffered.clamp(0.0, 1.0)))
                                    .bg(theme::text_muted().opacity(0.42)),
                            )
                        },
                    )
                    // 学院主题保持双色轨，Default 与工业主题始终使用指示色。
                    .child(
                        div()
                            .relative()
                            .absolute()
                            .left_0()
                            .top_0()
                            .h_full()
                            .w(relative(ratio))
                            .when(shittim, |el| {
                                el.bg(linear_gradient(
                                    90.0,
                                    linear_color_stop(theme::accent(), 0.0),
                                    linear_color_stop(tip, 1.0),
                                ))
                            })
                            .when(!shittim, |el| el.bg(fill))
                            .when(mix_gradient, |bar| {
                                bar.child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .bg(linear_gradient(
                                            90.0,
                                            linear_color_stop(theme::accent(), 0.0),
                                            linear_color_stop(tip, 1.0),
                                        ))
                                        .with_animation(
                                            SharedString::from(format!("seek-mix-fill-{mixing}")),
                                            Animation::new(Duration::from_millis(160)),
                                            move |el, t| {
                                                el.opacity(if mixing { t } else { 1.0 - t })
                                            },
                                        ),
                                )
                            }),
                    )
                    // 混音前沿的呼吸光晕，明暗只走透明度，不挪位置。
                    .when(mixing && ratio > 0.0, |track| {
                        if reduce {
                            track.child(glow(ratio, thumb).opacity(0.22))
                        } else {
                            track.child(glow(ratio, thumb).with_animation(
                                "seek-mix-glow",
                                Animation::new(Duration::from_millis(900)).repeat(),
                                |el, t| {
                                    let pulse = 0.5 + 0.5 * (t * std::f32::consts::TAU).sin();
                                    el.opacity(0.18 + 0.28 * pulse)
                                },
                            ))
                        }
                    })
                    .child(
                        div()
                            .absolute()
                            .top(relative(0.5))
                            .mt(px(-5.))
                            .left(relative(ratio))
                            .ml(px(-5.))
                            .size(px(10.))
                            .rounded(px(theme::radius_pill()))
                            .bg(thumb)
                            .border_2()
                            .border_color(theme::panel())
                            .opacity(if active { 1.0 } else { 0.0 }),
                    ),
            )
            .child(
                canvas(
                    capture,
                    |_bounds: Bounds<Pixels>, _state: (), _window: &mut Window, _cx: &mut App| {},
                )
                .absolute()
                .size_full(),
            );

        if active && duration > Duration::ZERO {
            root = root.child(
                div()
                    .absolute()
                    .right(px(theme::GAP_LG))
                    .top(px(track_height + 2.0))
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::panel().opacity(0.92))
                    .border_1()
                    .border_color(theme::border())
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_MICRO))
                    .text_color(theme::text())
                    .child(format!(
                        "{} / {}",
                        format_duration(shown),
                        format_duration(duration)
                    )),
            );
        }

        root
    }
}

/// 混音前沿的光晕。位置跟随播放比例，呼吸靠外层动画改透明度。
fn glow(ratio: f32, color: Rgba) -> Div {
    div()
        .absolute()
        .top(relative(0.5))
        .mt(px(-5.))
        .left(relative(ratio))
        .ml(px(-5.))
        .size(px(10.))
        .rounded(px(theme::radius_pill()))
        .bg(color)
}
