use super::curve::*;
use super::state::*;
use super::*;

impl MixEditor {
    pub(super) fn render_curve_panel(
        &self,
        plan: &MixPlan,
        playhead_frac: Option<f32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let channel = self.channel;
        let active_lane = if channel.is_single_lane() {
            Lane::A
        } else {
            self.active_lane
        };
        let (min_v, max_v) = self.curve_range();
        let fallback_zero = |curve: &Automation| {
            if curve.is_empty() {
                Automation::flat(0.0)
            } else {
                curve.clone()
            }
        };
        let (curve_a, curve_b): (Automation, Option<Automation>) = match channel {
            CurveChannel::Gain => (plan.a_gain.clone(), Some(plan.b_gain.clone())),
            CurveChannel::LowEq => (
                fallback_zero(&plan.a_low_db),
                Some(fallback_zero(&plan.b_low_db)),
            ),
            CurveChannel::MidEq => (
                fallback_zero(&plan.a_mid_db),
                Some(fallback_zero(&plan.b_mid_db)),
            ),
            CurveChannel::HighEq => (
                fallback_zero(&plan.a_high_db),
                Some(fallback_zero(&plan.b_high_db)),
            ),
            CurveChannel::Filter => (
                fallback_zero(&plan.a_filter),
                Some(fallback_zero(&plan.b_filter)),
            ),
            CurveChannel::Echo => (fallback_zero(&plan.a_echo_send), None),
        };

        let weak = cx.entity().downgrade();
        let capture = move |bounds: Bounds<Pixels>, _window: &mut Window, cx: &mut App| {
            weak.update(cx, |this, _| this.curve_bounds = Some(bounds))
                .ok();
        };

        // 第一行用于过渡风格配方一键切换与当前编辑轨道选择。
        let mut recipe_row = div()
            .flex()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(theme::GAP_XS))
            .child(
                div()
                    .pr(px(theme::GAP_XS))
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child("配方"),
            )
            .child(
                tab_chip("mix-style-auto", "自动", false).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.apply_auto_recipe(cx);
                    },
                )),
            );
        for style in MixStyle::RECIPES {
            recipe_row = recipe_row.child(
                tab_chip(
                    SharedString::from(format!("mix-style-{style:?}")),
                    style.label(),
                    plan.style == style,
                )
                .flex_none()
                .tooltip(crate::common::tooltip::builder(style.description()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.apply_style(style, cx);
                })),
            );
        }

        let lane_row = if channel.is_single_lane() {
            div()
                .flex_none()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("仅作用于前曲 A")
        } else {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(theme::GAP_XS))
                .child(
                    tab_chip("mix-lane-a", "编辑 A", active_lane == Lane::A).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.active_lane = Lane::A;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    tab_chip("mix-lane-b", "编辑 B", active_lane == Lane::B).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.active_lane = Lane::B;
                            cx.notify();
                        },
                    )),
                )
        };

        let top_bar = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_SM))
            .child(recipe_row)
            .child(lane_row);

        // 第二行用于六通道曲线切换与当前通道的快捷预设按钮。
        let mut chan_tabs = div().flex().items_center().gap(px(theme::GAP_XS));
        for ch in CurveChannel::ALL {
            let active_in_plan = ch != CurveChannel::Gain && ch.is_active_in(plan);
            let label = if active_in_plan {
                format!("{} ·", ch.label())
            } else {
                ch.label().to_owned()
            };
            chan_tabs = chan_tabs.child(tab_chip(ch.id(), &label, channel == ch).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.channel = ch;
                    if ch.is_single_lane() {
                        this.active_lane = Lane::A;
                    }
                    cx.notify();
                }),
            ));
        }

        let quick_tools: AnyElement =
            match channel {
                CurveChannel::Gain => {
                    let mut presets = div().flex().items_center().gap(px(theme::GAP_XS));
                    for preset in CurvePreset::BUILTINS {
                        presets = presets.child(
                            tab_chip(
                                SharedString::from(format!("mix-preset-{preset:?}")),
                                preset.label(),
                                self.preset == preset,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.apply_preset(preset, cx);
                                },
                            )),
                        );
                    }
                    presets.into_any_element()
                }
                CurveChannel::LowEq => {
                    let has_low = CurveChannel::LowEq.is_active_in(plan);
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_XS))
                        .child(
                            tab_chip("mix-low-swap", "低频交换", has_low).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.apply_low_swap(true, cx);
                                },
                            )),
                        )
                        .child(tab_chip("mix-low-clear", "平直 0 dB", !has_low).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.apply_low_swap(false, cx);
                            }),
                        ))
                        .into_any_element()
                }
                CurveChannel::MidEq => {
                    let has_mid = CurveChannel::MidEq.is_active_in(plan);
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_XS))
                        .child(tab_chip("mix-mid-handover", "中频错峰", has_mid).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.apply_mid_handover(true, cx);
                            }),
                        ))
                        .child(tab_chip("mix-mid-clear", "平直 0 dB", !has_mid).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.apply_mid_handover(false, cx);
                            }),
                        ))
                        .into_any_element()
                }
                CurveChannel::HighEq => {
                    let has_high = CurveChannel::HighEq.is_active_in(plan);
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_XS))
                        .child(
                            tab_chip("mix-high-handover", "高频交接", has_high).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.apply_high_handover(true, cx);
                                }),
                            ),
                        )
                        .child(tab_chip("mix-high-clear", "平直 0 dB", !has_high).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.apply_high_handover(false, cx);
                            }),
                        ))
                        .into_any_element()
                }
                CurveChannel::Filter => {
                    let has_flt = CurveChannel::Filter.is_active_in(plan);
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_XS))
                        .child(
                            tab_chip("mix-flt-rise", "高通推升", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.apply_filter_preset(1, cx);
                                },
                            )),
                        )
                        .child(
                            tab_chip("mix-flt-lpf", "低通退远", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.apply_filter_preset(-1, cx);
                                },
                            )),
                        )
                        .child(tab_chip("mix-flt-clear", "直通关闭", !has_flt).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.apply_filter_preset(0, cx);
                            }),
                        ))
                        .into_any_element()
                }
                CurveChannel::Echo => {
                    let has_echo = CurveChannel::Echo.is_active_in(plan);
                    let beat_a = self.analysis_a.as_ref().map_or(0.5, |an| an.beat_period());
                    let cur_mult = if has_echo && beat_a > 0.05 {
                        plan.echo_delay_secs / beat_a
                    } else {
                        0.0
                    };
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_XS))
                        .child(
                            tab_chip(
                                "mix-echo-half",
                                "½ 拍",
                                has_echo && (cur_mult - 0.5).abs() < 0.12,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.apply_echo_beats(Some(0.5), cx);
                            })),
                        )
                        .child(
                            tab_chip(
                                "mix-echo-3q",
                                "¾ 拍",
                                has_echo && (cur_mult - 0.75).abs() < 0.12,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.apply_echo_beats(Some(0.75), cx);
                            })),
                        )
                        .child(
                            tab_chip(
                                "mix-echo-1b",
                                "1 拍",
                                has_echo && (cur_mult - 1.0).abs() < 0.15,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.apply_echo_beats(Some(1.0), cx);
                            })),
                        )
                        .child(
                            tab_chip("mix-echo-off", "关闭", !has_echo).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.apply_echo_beats(None, cx);
                                },
                            )),
                        )
                        .into_any_element()
                }
            };

        let toolbar = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_SM))
            .child(chan_tabs)
            .child(quick_tools);

        let caption = match channel {
            CurveChannel::Gain => {
                "音量曲线（0%–100%）：拖拽控制点调整，双击空白处新增，右键移除（黑/白线 = A 轨，青线 = B 轨）"
                    .to_owned()
            }
            CurveChannel::LowEq | CurveChannel::MidEq | CurveChannel::HighEq => {
                "均衡曲线（-24 dB 至 +6 dB，实线基准为 0 dB）：拖拽控制点调整，双击新增，右键移除"
                    .to_owned()
            }
            CurveChannel::Filter => {
                "扫频滤镜（中线 0 为直通，向上为高通 HPF 变薄，向下为低通 LPF 闷暗）：拖拽控制点、双击新增、右键移除"
                    .to_owned()
            }
            CurveChannel::Echo => {
                if CurveChannel::Echo.is_active_in(plan) {
                    format!(
                        "A 轨节拍回声发送（延迟 {:.0} ms，反馈 {:.0}%）：干声切落后回声继续在 B 轨上方渐弱",
                        plan.echo_delay_secs * 1000.0,
                        plan.echo_feedback * 100.0,
                    )
                } else {
                    "回声发送已关闭：点击右侧节拍按钮或双击画布启用 A 轨节拍同步 Echo Out"
                        .to_owned()
                }
            }
        };

        // 为均衡（0 dB）与扫频滤镜（0.0 直通）提供显眼的基准水平线。
        let ref_zero_y = match channel {
            CurveChannel::LowEq
            | CurveChannel::MidEq
            | CurveChannel::HighEq
            | CurveChannel::Filter => Some(0.0_f32),
            CurveChannel::Gain | CurveChannel::Echo => None,
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XS))
            .child(top_bar)
            .child(toolbar)
            .child(
                div()
                    .id("mix-curve-canvas")
                    .w_full()
                    .h(px(CURVE_H))
                    .bg(theme::window_base())
                    .border_1()
                    .border_color(theme::border())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.handle_curve_left_down(event, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.handle_curve_right_down(event, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        this.handle_curve_move(event, cx);
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.finish_drag(cx)),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.finish_drag(cx)),
                    )
                    .child(
                        canvas(capture, move |bounds, (), window, _cx| {
                            let left = f32::from(bounds.origin.x) + CURVE_PAD_X;
                            let top = f32::from(bounds.origin.y) + CURVE_PAD_Y;
                            let width = (f32::from(bounds.size.width) - 2.0 * CURVE_PAD_X).max(1.0);
                            let height =
                                (f32::from(bounds.size.height) - 2.0 * CURVE_PAD_Y).max(1.0);
                            let range = (max_v - min_v).max(1e-5);

                            // 背景 4×4 参考网格。
                            for step in 0..=4 {
                                let frac = step as f32 / 4.0;
                                paint::paint_rect(
                                    window,
                                    left,
                                    top + frac * height,
                                    width,
                                    1.0,
                                    theme::border_soft(),
                                );
                                paint::paint_rect(
                                    window,
                                    left + frac * width,
                                    top,
                                    1.0,
                                    height,
                                    theme::border_soft(),
                                );
                            }

                            if let Some(zero_v) = ref_zero_y {
                                let ny = ((zero_v - min_v) / range).clamp(0.0, 1.0);
                                let zy = top + (1.0 - ny) * height;
                                paint::paint_rect(
                                    window,
                                    left,
                                    zy,
                                    width,
                                    1.5,
                                    theme::text_faint().opacity(0.65),
                                );
                            }

                            let draw_curve =
                                |window: &mut Window,
                                 auto: &Automation,
                                 color: Rgba,
                                 bold: bool| {
                                    let compiled = auto.compile();
                                    let samples = 64usize;
                                    let pts: Vec<(f32, f32)> = (0..=samples)
                                        .map(|idx| {
                                            let frac = idx as f32 / samples as f32;
                                            let val = compiled.eval(frac).clamp(min_v, max_v);
                                            let ny = (val - min_v) / range;
                                            (left + frac * width, top + (1.0 - ny) * height)
                                        })
                                        .collect();
                                    paint::paint_polyline(
                                        window,
                                        &pts,
                                        if bold { 2.5 } else { 1.6 },
                                        color,
                                    );
                                    let sz = if bold { 8.0 } else { 6.0 };
                                    for pt in auto.points() {
                                        let px_x = left + pt.t * width;
                                        let ny = ((pt.value - min_v) / range).clamp(0.0, 1.0);
                                        let px_y = top + (1.0 - ny) * height;
                                        paint::paint_rect(
                                            window,
                                            px_x - sz * 0.5,
                                            px_y - sz * 0.5,
                                            sz,
                                            sz,
                                            color,
                                        );
                                    }
                                };

                            draw_curve(window, &curve_a, theme::text(), active_lane == Lane::A);
                            if let Some(ref cb) = curve_b {
                                draw_curve(
                                    window,
                                    cb,
                                    paint::track_b_color(),
                                    active_lane == Lane::B,
                                );
                            }
                            if let Some(frac) = playhead_frac {
                                paint::paint_playhead(window, left + frac * width, top, height);
                            }
                        })
                        .size_full(),
                    ),
            )
            .child(
                div()
                    .text_size(px(theme::FONT_MICRO))
                    .text_color(theme::text_faint())
                    .child(caption),
            )
            .into_any_element()
    }

    pub(super) fn render_footer(has_override: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .w_full()
            .pt(px(theme::GAP_SM))
            .border_t_1()
            .border_color(theme::border())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_SM))
            .child(
                action_btn("mix-preview", "▶ 试听过渡", true).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.preview_play(cx);
                    },
                )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .when(has_override, |row| {
                        row.child(
                            action_btn("mix-reset", "恢复自动", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.reset_override(cx);
                                },
                            )),
                        )
                    })
                    .child(
                        action_btn("mix-save", "保存为此对歌曲", true).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.save_override(cx);
                            },
                        )),
                    ),
            )
            .into_any_element()
    }
}
