use super::curve::*;
use super::state::*;
use super::*;

impl Render for MixEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((track_a, track_b)) = self.pair.clone() else {
            return div().into_any_element();
        };

        let has_override = self.overrides.read(cx).contains(track_a.id, track_b.id);
        let drift_ms = self.drift_ms();
        let drift_warning = drift_ms.is_some_and(|ms| ms > 40.0);

        let header = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_MD))
            .pb(px(theme::GAP_MD))
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(crate::common::section::eyebrow("Mix Editor / 过渡编辑"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme::GAP_SM))
                            .text_size(px(theme::FONT_SUBTITLE))
                            .font_weight(theme::WEIGHT_TITLE)
                            .text_color(theme::text())
                            .child(format!("{}  ⇄  {}", track_a.title, track_b.title)),
                    ),
            )
            .child(
                div()
                    .id("mix-editor-close")
                    .size(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme::elevated())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::border()))
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                    .child(icon(Glyph::Cross, 15., theme::text())),
            );

        let body: AnyElement = if let (Some(an_a), Some(an_b), Some(plan)) = (
            self.analysis_a.as_ref().map(Arc::clone),
            self.analysis_b.as_ref().map(Arc::clone),
            self.plan.clone(),
        ) {
            let meta_bar = render_meta_bar(&an_a, &an_b, &plan, drift_ms, has_override);
            let timeline = self.render_timeline(an_a, an_b, &plan, drift_warning, cx);
            let curve_area = self.render_curve_panel(&plan, cx);
            let footer = Self::render_footer(has_override, cx);

            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(theme::GAP_MD))
                .child(meta_bar)
                .child(timeline)
                .child(curve_area)
                .child(footer)
                .into_any_element()
        } else {
            div()
                .w_full()
                .h(px(320.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::GAP_SM))
                .child(
                    div()
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text())
                        .child("正在分析两首曲目的 BPM、节拍网格与能量结构…"),
                )
                .child(
                    div()
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child("分析完成后会自动填入推荐的混音切点与曲线"),
                )
                .into_any_element()
        };

        // 模态遮罩，点击外围可关闭。
        div()
            .id("mix-editor-backdrop")
            .absolute()
            .inset_0()
            .bg(theme::scrim())
            .flex()
            .items_center()
            .justify_center()
            .p(px(theme::GAP_XL))
            .occlude()
            .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
            .child(
                div()
                    .id("mix-editor-dialog")
                    .w(px(840.))
                    .max_w_full()
                    .bg(theme::panel())
                    .border_1()
                    .border_color(theme::border())
                    .p(px(theme::GAP_LG))
                    .flex()
                    .flex_col()
                    .gap(px(theme::GAP_MD))
                    // 阻断内部点击冒泡到遮罩，避免编辑时误关闭弹窗。
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(header)
                    .child(body),
            )
            .into_any_element()
    }
}

impl MixEditor {
    pub(super) fn render_timeline(
        &self,
        an_a: Arc<TrackAnalysis>,
        an_b: Arc<TrackAnalysis>,
        plan: &MixPlan,
        drift_warning: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (view_start, span) = self.timeline_window();
        let out_start = plan.out_start.as_secs_f32();
        let out_end = plan.out_end.as_secs_f32();
        let in_start = plan.in_start.as_secs_f32();
        let b_ratio = plan.effective_tempo_ratio();
        let b_span = span * b_ratio;
        let beat_b = an_b.beat_period();
        // B 轨按变速倍率折算媒体跨度，使 B 的 `in_start` 对齐 A 的 `out_start` 且节拍网格一一重合。
        let b_origin = in_start - (out_start - view_start) * b_ratio;

        let weak = cx.entity().downgrade();
        let capture = move |bounds: Bounds<Pixels>, _window: &mut Window, cx: &mut App| {
            weak.update(cx, |this, _| this.timeline_bounds = Some(bounds))
                .ok();
        };

        let nudge_strip = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_XS))
                    .child(
                        div()
                            .pr(px(theme::GAP_XS))
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .child("微调 B 入点"),
                    )
                    .child(
                        tab_chip("mix-nudge-b-m1", "−1 拍", false).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.nudge_in_start(-beat_b, cx);
                            },
                        )),
                    )
                    .child(
                        tab_chip("mix-nudge-b-m20", "−20 ms", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.nudge_in_start(-0.02, cx);
                            },
                        )),
                    )
                    .child(
                        tab_chip("mix-nudge-b-p20", "+20 ms", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.nudge_in_start(0.02, cx);
                            },
                        )),
                    )
                    .child(
                        tab_chip("mix-nudge-b-p1", "+1 拍", false).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.nudge_in_start(beat_b, cx);
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .child(legend_dot(paint::BAND_LOW_HEX, "低频"))
                    .child(legend_dot(paint::BAND_MID_HEX, "中频"))
                    .child(legend_dot(paint::BAND_HIGH_HEX, "高频"))
                    .child(legend_dot(paint::VOCAL_MARK_HEX, "人声段")),
            );

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XS))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child("双轨时间轴（拖出点 / 终点线吸附小节，拖下轨平移入点；按住 Shift 自由微调）")
                    .child(format!(
                        "A 出点 {} → {} │ B 入点 {}",
                        format_duration(plan.out_start),
                        format_duration(plan.out_end),
                        format_duration(plan.in_start),
                    )),
            )
            .child(
                div()
                    .id("mix-timeline")
                    .w_full()
                    .h(px(TIMELINE_H))
                    .bg(theme::window_base())
                    .border_1()
                    .border_color(theme::border())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.handle_timeline_down(event, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        this.handle_timeline_move(event, cx);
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
                            let x = f32::from(bounds.origin.x);
                            let y = f32::from(bounds.origin.y);
                            let w = f32::from(bounds.size.width).max(1.0);
                            let h = f32::from(bounds.size.height).max(1.0);
                            let half_h = h * 0.5;
                            let to_x = |t: f32| x + (t - view_start) / span * w;

                            // 轨道 A（上半）与轨道 B（下半）的彩色波形、人声标记与节拍网格。
                            paint::paint_track_lane(
                                window,
                                x,
                                y + 4.0,
                                w,
                                half_h - 8.0,
                                &an_a,
                                view_start,
                                span,
                                theme::text(),
                            );
                            paint::paint_track_lane(
                                window,
                                x,
                                y + half_h + 4.0,
                                w,
                                half_h - 8.0,
                                &an_b,
                                b_origin,
                                b_span,
                                paint::track_b_color(),
                            );

                            // 中间分隔线。
                            paint::paint_rect(window, x, y + half_h, w, 1.0, theme::border());

                            // 重叠区间高亮；节拍漂移超限时染警示色。
                            let ox0 = to_x(out_start).clamp(x, x + w);
                            let ox1 = to_x(out_end).clamp(x, x + w);
                            let zone_color = if drift_warning {
                                theme::danger().opacity(0.24)
                            } else {
                                theme::accent().opacity(0.18)
                            };
                            paint::paint_rect(window, ox0, y, (ox1 - ox0).max(0.0), h, zone_color);

                            // A 在 `out_end` 之后被裁剪掉的片段压暗。
                            if ox1 < x + w {
                                paint::paint_rect(
                                    window,
                                    ox1,
                                    y,
                                    x + w - ox1,
                                    half_h,
                                    theme::scrim().opacity(0.35),
                                );
                            }

                            // B 在 `out_start` 之前的未播放前导压暗。
                            if ox0 > x {
                                paint::paint_rect(
                                    window,
                                    x,
                                    y + half_h,
                                    ox0 - x,
                                    half_h,
                                    theme::scrim().opacity(0.35),
                                );
                            }

                            // 出点与终点拖拽手柄竖线。
                            paint::paint_rect(window, ox0 - 1.5, y, 3.0, h, theme::accent());
                            paint::paint_rect(
                                window,
                                ox1 - 1.5,
                                y,
                                3.0,
                                h,
                                paint::track_b_color(),
                            );

                        })
                        .size_full(),
                    ),
            )
            .child(nudge_strip)
            .into_any_element()
    }
}

impl Render for MixPlayheads {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let editor = self.editor.clone();
        div().absolute().inset_0().child(
            canvas(
                |_, _, _| (),
                move |_, (), window, cx| {
                    let Some(editor) = editor.upgrade() else {
                        return;
                    };
                    let editor = editor.read(cx);
                    let (Some(time), Some(plan)) = (editor.playhead_time(cx), editor.plan.as_ref())
                    else {
                        return;
                    };

                    // 两个底图的画布先记录实际布局，再以它们的窗口坐标绘制播放头。
                    if let Some(bounds) = editor.timeline_bounds {
                        let (start, span) = editor.timeline_window();
                        if (start..=start + span).contains(&time) {
                            let width = f32::from(bounds.size.width).max(1.0);
                            let x = f32::from(bounds.origin.x) + (time - start) / span * width;
                            paint::paint_playhead(
                                window,
                                x,
                                bounds.origin.y.into(),
                                f32::from(bounds.size.height).max(1.0),
                            );
                        }
                    }
                    if let Some(bounds) = editor.curve_bounds {
                        let start = plan.out_start.as_secs_f32();
                        let overlap = plan.overlap_duration().as_secs_f32();
                        if overlap > 0.05 && (start..=start + overlap).contains(&time) {
                            let width = (f32::from(bounds.size.width) - 2.0 * CURVE_PAD_X).max(1.0);
                            let height =
                                (f32::from(bounds.size.height) - 2.0 * CURVE_PAD_Y).max(1.0);
                            let x = f32::from(bounds.origin.x)
                                + CURVE_PAD_X
                                + (time - start) / overlap * width;
                            let y = f32::from(bounds.origin.y) + CURVE_PAD_Y;
                            paint::paint_playhead(window, x, y, height);
                        }
                    }
                },
            )
            .size_full(),
        )
    }
}
