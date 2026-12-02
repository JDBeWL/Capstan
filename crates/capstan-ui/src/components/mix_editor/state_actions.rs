use super::state::*;
use super::*;

impl MixEditor {
    pub(super) fn save_override(&mut self, cx: &mut Context<Self>) {
        let (Some((a, b)), Some(plan)) = (self.pair.as_ref(), self.plan.as_ref()) else {
            return;
        };
        let (a_id, b_id, plan) = (a.id, b.id, plan.clone());
        self.overrides.update(cx, |store, cx| {
            store.set(a_id, b_id, plan, cx);
        });
        cx.emit(MixEditorEvent::Saved);
        cx.notify();
    }

    pub(super) fn reset_override(&mut self, cx: &mut Context<Self>) {
        let Some((a, b)) = self.pair.as_ref() else {
            return;
        };
        let (a_id, b_id) = (a.id, b.id);
        self.overrides.update(cx, |store, cx| {
            store.remove(a_id, b_id, cx);
        });
        self.rebuild_plan(cx);
        cx.emit(MixEditorEvent::Reset);
        cx.notify();
    }

    pub(super) fn handle_timeline_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let (Some(bounds), Some(plan)) = (self.timeline_bounds, self.plan.as_ref()) else {
            return;
        };
        let x0 = f32::from(bounds.origin.x);
        let y0 = f32::from(bounds.origin.y);
        let w = f32::from(bounds.size.width).max(1.0);
        let h = f32::from(bounds.size.height).max(1.0);
        let mx = f32::from(event.position.x);
        let my = f32::from(event.position.y);

        let (view_start, span) = self.timeline_window();
        let out_start_x = x0 + (plan.out_start.as_secs_f32() - view_start) / span * w;
        let out_end_x = x0 + (plan.out_end.as_secs_f32() - view_start) / span * w;

        if (mx - out_start_x).abs() <= 12.0 {
            self.drag = Some(DragTarget::OutStart);
        } else if (mx - out_end_x).abs() <= 12.0 {
            self.drag = Some(DragTarget::OutEnd);
        } else if my >= y0 + h * 0.5 {
            self.drag = Some(DragTarget::TrackBShift {
                anchor_x: mx,
                initial_in_start: plan.in_start.as_secs_f32(),
            });
        }
        cx.notify();
    }

    pub(super) fn handle_timeline_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else {
            return;
        };
        let (Some(bounds), Some(an_a), Some(an_b)) = (
            self.timeline_bounds,
            self.analysis_a.as_ref(),
            self.analysis_b.as_ref(),
        ) else {
            return;
        };
        let (view_start, span) = self.timeline_window();
        let x0 = f32::from(bounds.origin.x);
        let w = f32::from(bounds.size.width).max(1.0);
        let mx = f32::from(event.position.x);
        let snap = !event.modifiers.shift;

        let Some(plan) = self.plan.as_mut() else {
            return;
        };

        match drag {
            DragTarget::OutStart => {
                let raw = (view_start + (mx - x0) / w * span).clamp(0.0, an_a.duration);
                let snapped = if snap {
                    an_a.snap_to_grid(raw, false)
                } else {
                    raw
                };
                let max_start = (plan.out_end.as_secs_f32() - 0.5).max(0.0);
                plan.out_start = Duration::from_secs_f32(snapped.min(max_start));
            }
            DragTarget::OutEnd => {
                let raw = (view_start + (mx - x0) / w * span).clamp(0.0, an_a.duration);
                let snapped = if snap {
                    an_a.snap_to_grid(raw, false)
                } else {
                    raw
                };
                let min_end = (plan.out_start.as_secs_f32() + 0.5).min(an_a.duration);
                plan.out_end = Duration::from_secs_f32(snapped.max(min_end));
            }
            DragTarget::TrackBShift {
                anchor_x,
                initial_in_start,
            } => {
                // 向左拖 B 轨 = 把 B 更靠后的内容拉到出点处，即增大 `in_start`。
                let b_ratio = plan.effective_tempo_ratio();
                let dt = -(mx - anchor_x) / w * span * b_ratio;
                let max_in =
                    (an_b.duration - plan.overlap_duration().as_secs_f32() * b_ratio).max(0.0);
                let raw = (initial_in_start + dt).clamp(0.0, max_in);
                let snapped = if snap {
                    an_b.snap_to_grid(raw, false).min(max_in)
                } else {
                    raw
                };
                plan.in_start = Duration::from_secs_f32(snapped);
            }
            DragTarget::CurvePoint { .. } => return,
        }
        cx.notify();
    }

    pub(super) fn curve_range(&self) -> (f32, f32) {
        self.channel.range()
    }

    pub(super) fn curve_mut(&mut self, lane: Lane) -> Option<&mut Automation> {
        let plan = self.plan.as_mut()?;
        Some(match (self.channel, lane) {
            (CurveChannel::Gain, Lane::A) => &mut plan.a_gain,
            (CurveChannel::Gain, Lane::B) => &mut plan.b_gain,
            (CurveChannel::LowEq, Lane::A) => &mut plan.a_low_db,
            (CurveChannel::LowEq, Lane::B) => &mut plan.b_low_db,
            (CurveChannel::MidEq, Lane::A) => &mut plan.a_mid_db,
            (CurveChannel::MidEq, Lane::B) => &mut plan.b_mid_db,
            (CurveChannel::HighEq, Lane::A) => &mut plan.a_high_db,
            (CurveChannel::HighEq, Lane::B) => &mut plan.b_high_db,
            (CurveChannel::Filter, Lane::A) => &mut plan.a_filter,
            (CurveChannel::Filter, Lane::B) => &mut plan.b_filter,
            (CurveChannel::Echo, Lane::A) => &mut plan.a_echo_send,
            (CurveChannel::Echo, Lane::B) => return None,
        })
    }

    pub(super) fn curve_ref(&self, lane: Lane) -> Option<&Automation> {
        let plan = self.plan.as_ref()?;
        Some(match (self.channel, lane) {
            (CurveChannel::Gain, Lane::A) => &plan.a_gain,
            (CurveChannel::Gain, Lane::B) => &plan.b_gain,
            (CurveChannel::LowEq, Lane::A) => &plan.a_low_db,
            (CurveChannel::LowEq, Lane::B) => &plan.b_low_db,
            (CurveChannel::MidEq, Lane::A) => &plan.a_mid_db,
            (CurveChannel::MidEq, Lane::B) => &plan.b_mid_db,
            (CurveChannel::HighEq, Lane::A) => &plan.a_high_db,
            (CurveChannel::HighEq, Lane::B) => &plan.b_high_db,
            (CurveChannel::Filter, Lane::A) => &plan.a_filter,
            (CurveChannel::Filter, Lane::B) => &plan.b_filter,
            (CurveChannel::Echo, Lane::A) => &plan.a_echo_send,
            (CurveChannel::Echo, Lane::B) => return None,
        })
    }

    pub(super) fn curve_coords(&self, bounds: Bounds<Pixels>, mx: f32, my: f32) -> (f32, f32) {
        let left = f32::from(bounds.origin.x) + CURVE_PAD_X;
        let top = f32::from(bounds.origin.y) + CURVE_PAD_Y;
        let width = (f32::from(bounds.size.width) - 2.0 * CURVE_PAD_X).max(1.0);
        let height = (f32::from(bounds.size.height) - 2.0 * CURVE_PAD_Y).max(1.0);
        let (min_v, max_v) = self.curve_range();
        let frac = ((mx - left) / width).clamp(0.0, 1.0);
        let norm_y = (1.0 - (my - top) / height).clamp(0.0, 1.0);
        let value = min_v + norm_y * (max_v - min_v);
        (frac, value)
    }

    pub(super) fn hit_curve_point(
        &self,
        bounds: Bounds<Pixels>,
        mx: f32,
        my: f32,
    ) -> Option<(Lane, usize)> {
        let x = f32::from(bounds.origin.x) + CURVE_PAD_X;
        let y = f32::from(bounds.origin.y) + CURVE_PAD_Y;
        let w = (f32::from(bounds.size.width) - 2.0 * CURVE_PAD_X).max(1.0);
        let h = (f32::from(bounds.size.height) - 2.0 * CURVE_PAD_Y).max(1.0);
        let (min_v, max_v) = self.curve_range();
        let range = (max_v - min_v).max(1e-5);

        let lanes: &[Lane] = if self.channel.is_single_lane() {
            &[Lane::A]
        } else if self.active_lane == Lane::A {
            &[Lane::A, Lane::B]
        } else {
            &[Lane::B, Lane::A]
        };

        let mut best: Option<(Lane, usize, f32)> = None;
        for &lane in lanes {
            let Some(curve) = self.curve_ref(lane) else {
                continue;
            };
            for (idx, pt) in curve.points().iter().enumerate() {
                let px_x = x + pt.t * w;
                let px_y = y + (1.0 - (pt.value - min_v) / range) * h;
                let dist = (mx - px_x).hypot(my - px_y);
                if dist <= POINT_HIT_RADIUS && best.is_none_or(|(_, _, prev)| dist < prev) {
                    best = Some((lane, idx, dist));
                }
            }
        }
        best.map(|(lane, idx, _)| (lane, idx))
    }

    pub(super) fn handle_curve_left_down(
        &mut self,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(bounds) = self.curve_bounds else {
            return;
        };
        let mx = f32::from(event.position.x);
        let my = f32::from(event.position.y);

        if let Some((lane, index)) = self.hit_curve_point(bounds, mx, my) {
            self.active_lane = lane;
            self.drag = Some(DragTarget::CurvePoint { lane, index });
            self.last_curve_click = None;
            cx.notify();
            return;
        }

        // 双击空白处时，在当前激活轨道曲线上新增一个控制点并立即进入拖拽。
        let now = Instant::now();
        let is_double = self.last_curve_click.is_some_and(|(prev, lx, ly)| {
            now.duration_since(prev) <= Duration::from_millis(380)
                && (mx - lx).hypot(my - ly) <= 12.0
        });
        if is_double {
            self.last_curve_click = None;
            let (t, value) = self.curve_coords(bounds, mx, my);
            let (min_v, max_v) = self.curve_range();
            let lane = if self.channel.is_single_lane() {
                Lane::A
            } else {
                self.active_lane
            };
            let channel = self.channel;
            let beat_a = self.analysis_a.as_ref().map_or(0.5, |an| an.beat_period());
            if channel == CurveChannel::Echo
                && let Some(plan) = self.plan.as_mut()
            {
                if plan.echo_delay_secs < 0.08 {
                    plan.echo_delay_secs = (beat_a * 0.75).clamp(0.18, 0.75);
                }
                if plan.echo_feedback <= 0.05 {
                    plan.echo_feedback = 0.56;
                }
            }
            if let Some(curve) = self.curve_mut(lane) {
                if curve.is_empty() && channel != CurveChannel::Gain {
                    *curve = Automation::flat(0.0);
                }
                let index = curve.insert_point(t, value, min_v, max_v);
                if let Some(plan) = self.plan.as_mut() {
                    plan.style = MixStyle::Custom;
                }
                if channel == CurveChannel::Gain {
                    self.preset = CurvePreset::Custom;
                }
                self.drag = Some(DragTarget::CurvePoint { lane, index });
                cx.notify();
            }
        } else {
            self.last_curve_click = Some((now, mx, my));
        }
    }

    pub(super) fn handle_curve_right_down(
        &mut self,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(bounds) = self.curve_bounds else {
            return;
        };
        let mx = f32::from(event.position.x);
        let my = f32::from(event.position.y);
        let channel = self.channel;
        if let Some((lane, index)) = self.hit_curve_point(bounds, mx, my)
            && let Some(curve) = self.curve_mut(lane)
            && curve.remove_point(index)
        {
            if let Some(plan) = self.plan.as_mut() {
                plan.style = MixStyle::Custom;
            }
            if channel == CurveChannel::Gain {
                self.preset = CurvePreset::Custom;
            }
            cx.notify();
        }
    }

    pub(super) fn handle_curve_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(DragTarget::CurvePoint { lane, index }) = self.drag else {
            return;
        };
        let Some(bounds) = self.curve_bounds else {
            return;
        };
        let mx = f32::from(event.position.x);
        let my = f32::from(event.position.y);
        let (t, value) = self.curve_coords(bounds, mx, my);
        let (min_v, max_v) = self.curve_range();
        let channel = self.channel;
        if let Some(curve) = self.curve_mut(lane) {
            curve.move_point(index, t, value, min_v, max_v);
            if let Some(plan) = self.plan.as_mut() {
                plan.style = MixStyle::Custom;
            }
            if channel == CurveChannel::Gain {
                self.preset = CurvePreset::Custom;
            }
            cx.notify();
        }
    }

    pub(super) fn finish_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify();
        }
    }
}
