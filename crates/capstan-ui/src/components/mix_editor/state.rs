use super::*;

const fn uses_gain_preset(style: MixStyle) -> bool {
    matches!(
        style,
        MixStyle::Blend | MixStyle::Fade | MixStyle::BassHandoff
    )
}

/// 编辑器向根视图发出的语义通知。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MixEditorEvent {
    Closed,
    Saved,
    Reset,
}

/// 曲线编辑器当前激活的通道，包含音量、三段均衡、双极点扫频滤镜或回声发送。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CurveChannel {
    Gain,
    LowEq,
    MidEq,
    HighEq,
    Filter,
    Echo,
}

impl CurveChannel {
    pub(super) const ALL: [Self; 6] = [
        Self::Gain,
        Self::LowEq,
        Self::MidEq,
        Self::HighEq,
        Self::Filter,
        Self::Echo,
    ];

    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::Gain => "mix-tab-gain",
            Self::LowEq => "mix-tab-low",
            Self::MidEq => "mix-tab-mid",
            Self::HighEq => "mix-tab-high",
            Self::Filter => "mix-tab-filter",
            Self::Echo => "mix-tab-echo",
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Gain => "音量",
            Self::LowEq => "低频 150Hz",
            Self::MidEq => "中频 1kHz",
            Self::HighEq => "高频 6kHz",
            Self::Filter => "扫频滤镜",
            Self::Echo => "回声发送",
        }
    }

    pub(super) const fn range(self) -> (f32, f32) {
        match self {
            Self::Gain | Self::Echo => (0.0, 1.0),
            Self::LowEq | Self::MidEq | Self::HighEq => (-24.0, 6.0),
            Self::Filter => (-1.0, 1.0),
        }
    }

    pub(super) const fn is_single_lane(self) -> bool {
        matches!(self, Self::Echo)
    }

    pub(super) fn is_active_in(self, plan: &MixPlan) -> bool {
        match self {
            Self::Gain => true,
            Self::LowEq => !plan.a_low_db.is_empty() || !plan.b_low_db.is_empty(),
            Self::MidEq => !plan.a_mid_db.is_empty() || !plan.b_mid_db.is_empty(),
            Self::HighEq => !plan.a_high_db.is_empty() || !plan.b_high_db.is_empty(),
            Self::Filter => !plan.a_filter.is_empty() || !plan.b_filter.is_empty(),
            Self::Echo => {
                !plan.a_echo_send.is_empty()
                    && plan.echo_delay_secs >= 0.08
                    && plan.echo_feedback > 0.01
            }
        }
    }
}

/// 哪一条曲目的曲线。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lane {
    A,
    B,
}

/// 正在进行中的鼠标拖拽目标。
#[derive(Clone, Copy, Debug)]
pub(super) enum DragTarget {
    OutStart,
    OutEnd,
    TrackBShift {
        anchor_x: f32,
        initial_in_start: f32,
    },
    CurvePoint {
        lane: Lane,
        index: usize,
    },
}

pub(super) const TIMELINE_H: f32 = 168.0;
pub(super) const CURVE_H: f32 = 164.0;
pub(super) const CURVE_PAD_X: f32 = 14.0;
pub(super) const CURVE_PAD_Y: f32 = 14.0;
/// 曲线控制点命中半径（像素）。
pub(super) const POINT_HIT_RADIUS: f32 = 10.0;
/// 时间轴前后各额外留出的上下文窗口（秒）。
pub(super) const VIEW_MARGIN_SECS: f32 = 10.0;

pub struct MixEditor {
    pub(super) analysis: Entity<AnalysisEntity>,
    pub(super) settings: Entity<SettingsEntity>,
    pub(super) overrides: Entity<MixOverridesEntity>,
    pub(super) playback: Entity<PlaybackEntity>,
    pub(super) pair: Option<(Track, Track)>,
    pub(super) analysis_a: Option<Arc<TrackAnalysis>>,
    pub(super) analysis_b: Option<Arc<TrackAnalysis>>,
    pub(super) plan: Option<MixPlan>,
    pub(super) preset: CurvePreset,
    pub(super) channel: CurveChannel,
    /// 双击新增控制点时作用在哪一条曲目的曲线上。
    pub(super) active_lane: Lane,
    pub(super) drag: Option<DragTarget>,
    pub(super) timeline_bounds: Option<Bounds<Pixels>>,
    pub(super) curve_bounds: Option<Bounds<Pixels>>,
    playheads: Entity<MixPlayheads>,
    /// 记录最近一次在曲线空白处点击的时间与坐标，用于识别双击新增控制点。
    pub(super) last_curve_click: Option<(Instant, f32, f32)>,
    pub(super) _subs: Vec<Subscription>,
}

impl EventEmitter<MixEditorEvent> for MixEditor {}

impl MixEditor {
    pub fn new(
        analysis: Entity<AnalysisEntity>,
        settings: Entity<SettingsEntity>,
        overrides: Entity<MixOverridesEntity>,
        playback: Entity<PlaybackEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        let on_analysis = cx.subscribe(
            &analysis,
            |this, _, event: &AnalysisEvent, cx| match event {
                AnalysisEvent::Ready(id) => this.on_analysis_ready(*id, cx),
                AnalysisEvent::Hydrated(_) => this.on_analysis_hydrated(cx),
                AnalysisEvent::Failed(_) | AnalysisEvent::Forgotten(_) => {}
            },
        );
        // 仅在弹窗打开时响应播放进度推进，驱动时间轴与曲线区的实时试听播放头。
        let on_playback = cx.observe(&playback, |this, _, cx| {
            if this.is_open() {
                this.playheads.update(cx, |_, cx| cx.notify());
            }
        });
        let editor = cx.weak_entity();
        let playheads = cx.new(|_| MixPlayheads { editor });
        Self {
            analysis,
            settings,
            overrides,
            playback,
            pair: None,
            analysis_a: None,
            analysis_b: None,
            plan: None,
            preset: CurvePreset::EqualPower,
            channel: CurveChannel::Gain,
            active_lane: Lane::A,
            drag: None,
            timeline_bounds: None,
            curve_bounds: None,
            playheads,
            last_curve_click: None,
            _subs: vec![on_analysis, on_playback],
        }
    }

    pub fn is_open(&self) -> bool {
        self.pair.is_some()
    }

    pub(crate) fn playhead_layer(&self) -> AnyElement {
        self.playheads.clone().into_any_element()
    }

    /// 打开指定两首曲目的过渡编辑器，若尚未分析则立即投递高优先级分析任务。
    pub fn open(&mut self, a: Track, b: Track, cx: &mut Context<Self>) {
        self.analysis.update(cx, |analysis, _| {
            analysis.request(&a, AnalysisPriority::High);
            analysis.request(&b, AnalysisPriority::High);
        });
        let (an_a, an_b) = {
            let analysis = self.analysis.read(cx);
            (analysis.get(a.id), analysis.get(b.id))
        };
        self.pair = Some((a, b));
        self.analysis_a = an_a;
        self.analysis_b = an_b;
        self.drag = None;
        self.timeline_bounds = None;
        self.curve_bounds = None;
        self.rebuild_plan(cx);
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.pair.take().is_some() {
            self.drag = None;
            cx.emit(MixEditorEvent::Closed);
            cx.notify();
        }
    }

    pub(super) fn on_analysis_ready(&mut self, id: TrackId, cx: &mut Context<Self>) {
        let Some((a, b)) = self.pair.as_ref() else {
            return;
        };
        if a.id != id && b.id != id {
            return;
        }
        let analysis = self.analysis.read(cx);
        if a.id == id {
            self.analysis_a = analysis.get(a.id);
        }
        if b.id == id {
            self.analysis_b = analysis.get(b.id);
        }
        if self.plan.is_none() {
            self.rebuild_plan(cx);
        }
        cx.notify();
    }

    pub(super) fn on_analysis_hydrated(&mut self, cx: &mut Context<Self>) {
        let Some((a, b)) = self.pair.as_ref() else {
            return;
        };
        let analysis = self.analysis.read(cx);
        let mut updated = false;
        if self.analysis_a.is_none() {
            self.analysis_a = analysis.get(a.id);
            updated |= self.analysis_a.is_some();
        }
        if self.analysis_b.is_none() {
            self.analysis_b = analysis.get(b.id);
            updated |= self.analysis_b.is_some();
        }
        if updated {
            if self.plan.is_none() {
                self.rebuild_plan(cx);
            }
            cx.notify();
        }
    }

    pub(super) fn rebuild_plan(&mut self, cx: &App) {
        let Some((a, b)) = self.pair.as_ref() else {
            self.plan = None;
            return;
        };
        let (Some(an_a), Some(an_b)) = (self.analysis_a.as_ref(), self.analysis_b.as_ref()) else {
            self.plan = None;
            return;
        };
        let prefs = self.settings.read(cx).settings().auto_mix;
        let existing = self.overrides.read(cx).get(a.id, b.id).cloned();
        let ctx = PlanContext {
            current_position: Duration::ZERO,
            same_album_consecutive: same_album_consecutive(a, b),
            min_lead: Duration::ZERO,
        };
        let mut built = plan_mix(an_a, an_b, &prefs, existing.as_ref(), ctx);
        // 编辑器打开无缝计划时默认给出一段可调淡化起点，方便用户直接微调。
        if built.kind == MixKind::Gapless && existing.is_none() {
            let dur_a = an_a.duration.max(1.0);
            let overlap = prefs.length.fallback_secs().min(dur_a * 0.4).max(2.0);
            let out_end = (dur_a - an_a.tail_silence).max(overlap);
            let out_start = (out_end - overlap).max(0.0);
            built = MixPlan {
                kind: MixKind::Crossfade,
                style: MixStyle::Fade,
                out_start: Duration::from_secs_f32(out_start),
                out_end: Duration::from_secs_f32(out_end),
                in_start: Duration::from_secs_f32(an_b.lead_silence),
                ..MixPlan::default()
            };
            apply_style_recipe(&mut built, MixStyle::Fade, an_a, an_b, &prefs);
        }
        self.preset = if existing.is_some() || !uses_gain_preset(built.style) {
            CurvePreset::Custom
        } else {
            prefs.curve
        };
        self.plan = Some(built);
    }

    /// 估算不变速对拍模式下两首在当前重叠时长上的单侧最大节拍漂移（毫秒）。
    pub(super) fn drift_ms(&self) -> Option<f32> {
        let (Some(a), Some(b), Some(plan)) = (
            self.analysis_a.as_ref(),
            self.analysis_b.as_ref(),
            self.plan.as_ref(),
        ) else {
            return None;
        };
        if plan.kind != MixKind::BeatMatched
            || plan.tempo_mode != TempoMode::Off
            || a.bpm <= 1.0
            || b.bpm <= 1.0
        {
            return None;
        }
        let best_b = [b.bpm, b.bpm * 2.0, b.bpm * 0.5]
            .into_iter()
            .min_by(|x, y| (x - a.bpm).abs().total_cmp(&(y - a.bpm).abs()))
            .unwrap_or(b.bpm);
        let p_a = 60.0 / a.bpm;
        let p_b = 60.0 / best_b;
        let beats = plan.overlap_duration().as_secs_f32() / p_a;
        Some(0.5 * beats * (p_a - p_b).abs() * 1000.0)
    }

    /// 计算时间轴显示范围 `(A 的起始秒数, 可视总跨度秒数)`。
    pub(super) fn timeline_window(&self) -> (f32, f32) {
        let Some(plan) = self.plan.as_ref() else {
            return (0.0, 30.0);
        };
        let out_start = plan.out_start.as_secs_f32();
        let out_end = plan.out_end.as_secs_f32().max(out_start + 0.5);
        let start = (out_start - VIEW_MARGIN_SECS).max(0.0);
        let end = out_end + VIEW_MARGIN_SECS;
        (start, (end - start).max(12.0))
    }

    pub(super) fn apply_auto_recipe(&mut self, cx: &mut Context<Self>) {
        let (Some((a, b)), Some(an_a), Some(an_b)) = (
            self.pair.as_ref(),
            self.analysis_a.as_ref(),
            self.analysis_b.as_ref(),
        ) else {
            return;
        };
        let mut prefs = self.settings.read(cx).settings().auto_mix;
        prefs.style = StylePreference::Auto;
        let ctx = PlanContext {
            current_position: Duration::ZERO,
            same_album_consecutive: same_album_consecutive(a, b),
            min_lead: Duration::ZERO,
        };
        let mut built = plan_mix(an_a, an_b, &prefs, None, ctx);
        if built.kind == MixKind::Gapless {
            let dur_a = an_a.duration.max(1.0);
            let overlap = prefs.length.fallback_secs().min(dur_a * 0.4).max(2.0);
            let out_end = (dur_a - an_a.tail_silence).max(overlap);
            let out_start = (out_end - overlap).max(0.0);
            built = MixPlan {
                kind: MixKind::Crossfade,
                style: MixStyle::Fade,
                out_start: Duration::from_secs_f32(out_start),
                out_end: Duration::from_secs_f32(out_end),
                in_start: Duration::from_secs_f32(an_b.lead_silence),
                ..MixPlan::default()
            };
            apply_style_recipe(&mut built, MixStyle::Fade, an_a, an_b, &prefs);
        }
        self.preset = if uses_gain_preset(built.style) {
            prefs.curve
        } else {
            CurvePreset::Custom
        };
        self.plan = Some(built);
        cx.notify();
    }

    pub(super) fn apply_style(&mut self, style: MixStyle, cx: &mut Context<Self>) {
        let (Some(an_a), Some(an_b)) = (self.analysis_a.as_ref(), self.analysis_b.as_ref()) else {
            return;
        };
        let prefs = self.settings.read(cx).settings().auto_mix;
        if let Some(plan) = self.plan.as_mut() {
            apply_style_recipe(plan, style, an_a, an_b, &prefs);
            self.preset = if uses_gain_preset(style) {
                prefs.curve
            } else {
                CurvePreset::Custom
            };
            cx.notify();
        }
    }

    pub(super) fn apply_preset(&mut self, preset: CurvePreset, cx: &mut Context<Self>) {
        if let Some(plan) = self.plan.as_mut() {
            plan.a_gain = Automation::preset_out(preset);
            plan.b_gain = Automation::preset_in(preset);
            plan.style = MixStyle::Custom;
            self.preset = preset;
            cx.notify();
        }
    }

    pub(super) fn apply_low_swap(&mut self, enable: bool, cx: &mut Context<Self>) {
        if let Some(plan) = self.plan.as_mut() {
            if enable {
                plan.a_low_db = Automation::low_swap_out(0.5, 0.06, -24.0);
                plan.b_low_db = Automation::low_swap_in(0.5, 0.06, -24.0);
            } else {
                plan.a_low_db = Automation::empty();
                plan.b_low_db = Automation::empty();
            }
            plan.style = MixStyle::Custom;
            cx.notify();
        }
    }

    pub(super) fn apply_mid_handover(&mut self, enable: bool, cx: &mut Context<Self>) {
        if let Some(plan) = self.plan.as_mut() {
            if enable {
                plan.a_mid_db = Automation::ramp(0.35, 0.0, 0.78, -8.0);
                plan.b_mid_db = Automation::ramp(0.18, -6.0, 0.58, 0.0);
            } else {
                plan.a_mid_db = Automation::empty();
                plan.b_mid_db = Automation::empty();
            }
            plan.style = MixStyle::Custom;
            cx.notify();
        }
    }

    pub(super) fn apply_high_handover(&mut self, enable: bool, cx: &mut Context<Self>) {
        if let Some(plan) = self.plan.as_mut() {
            if enable {
                plan.a_high_db = Automation::ramp(0.55, 0.0, 0.92, -6.0);
                plan.b_high_db = Automation::ramp(0.12, -5.0, 0.48, 0.0);
            } else {
                plan.a_high_db = Automation::empty();
                plan.b_high_db = Automation::empty();
            }
            plan.style = MixStyle::Custom;
            cx.notify();
        }
    }

    pub(super) fn apply_filter_preset(&mut self, mode: i8, cx: &mut Context<Self>) {
        if let Some(plan) = self.plan.as_mut() {
            match mode {
                1 => {
                    plan.a_filter = Automation::ramp(0.15, 0.0, 0.86, 0.62);
                    plan.b_filter = Automation::ramp(0.0, -0.38, 0.78, 0.0);
                }
                -1 => {
                    plan.a_filter = Automation::ramp(0.35, 0.0, 0.95, -0.34);
                    plan.b_filter = Automation::empty();
                }
                _ => {
                    plan.a_filter = Automation::empty();
                    plan.b_filter = Automation::empty();
                }
            }
            plan.style = MixStyle::Custom;
            cx.notify();
        }
    }

    pub(super) fn apply_echo_beats(&mut self, beat_mult: Option<f32>, cx: &mut Context<Self>) {
        let beat_a = self.analysis_a.as_ref().map_or(0.5, |an| an.beat_period());
        if let Some(plan) = self.plan.as_mut() {
            if let Some(mult) = beat_mult {
                plan.echo_delay_secs = (beat_a * mult).clamp(0.12, 1.0);
                if plan.echo_feedback <= 0.05 {
                    plan.echo_feedback = 0.56;
                }
                if plan.a_echo_send.is_empty() {
                    plan.a_echo_send = Automation::pulse(0.02, 0.12, 0.28, 0.38, 0.72);
                }
            } else {
                plan.a_echo_send = Automation::empty();
                plan.echo_delay_secs = 0.0;
                plan.echo_feedback = 0.0;
            }
            plan.style = MixStyle::Custom;
            cx.notify();
        }
    }

    pub(super) fn preview_play(&self, cx: &mut Context<Self>) {
        let (Some((a, b)), Some(plan)) = (self.pair.as_ref(), self.plan.as_ref()) else {
            return;
        };
        let start = plan.out_start.saturating_sub(Duration::from_secs(5));
        let track_a = a.clone();
        let to_path = b.path.clone();
        let plan = plan.clone();
        self.playback.update(cx, |playback, cx| {
            playback.preview_mix(track_a, start, to_path, plan, cx);
        });
    }

    /// 微调 B 轨入点（正值向后移入更晚内容，负值提前），按变速倍率约束在合法媒体范围内。
    pub(super) fn nudge_in_start(&mut self, delta_secs: f32, cx: &mut Context<Self>) {
        let (Some(an_b), Some(plan)) = (self.analysis_b.as_ref(), self.plan.as_mut()) else {
            return;
        };
        let b_ratio = plan.effective_tempo_ratio();
        let max_in = (an_b.duration - plan.overlap_duration().as_secs_f32() * b_ratio).max(0.0);
        let next = (plan.in_start.as_secs_f32() + delta_secs).clamp(0.0, max_in);
        plan.in_start = Duration::from_secs_f32(next);
        cx.notify();
    }

    /// 将当前播放位置折算为时间轴坐标（A 轨秒数），仅当播放曲目为 A 或 B 时返回 `Some`。
    pub(super) fn playhead_time(&self, cx: &App) -> Option<f32> {
        let (Some((a, b)), Some(plan)) = (self.pair.as_ref(), self.plan.as_ref()) else {
            return None;
        };
        let playback = self.playback.read(cx);
        let current_id = playback.current()?.id;
        let pos = playback.position().as_secs_f32();
        if !playback.is_playing() && pos <= 0.0 {
            return None;
        }
        if current_id == a.id {
            Some(pos)
        } else if current_id == b.id {
            let out_start = plan.out_start.as_secs_f32();
            let out_end = plan.out_end.as_secs_f32();
            let in_start = plan.in_start.as_secs_f32();
            let b_ratio = plan.effective_tempo_ratio().max(0.1);
            let rel_b = pos - in_start;
            let b_overlap_media = (out_end - out_start).max(0.0) * b_ratio;
            if rel_b <= b_overlap_media {
                Some(out_start + rel_b / b_ratio)
            } else {
                Some(out_end + (rel_b - b_overlap_media))
            }
        } else {
            None
        }
    }
}

pub(super) struct MixPlayheads {
    pub(super) editor: WeakEntity<MixEditor>,
}
