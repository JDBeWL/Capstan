//! 自动混音规划器。综合 BPM 关系、节拍置信度与稳定性、能量走势、响度差、调性与专辑连续性，
//! 产出音频层可直接执行的 [`MixPlan`]。

use std::time::Duration;

use capstan_audio::{Automation, ControlPoint, CurvePreset, MixKind, MixPlan, MixStyle, TempoMode};
use serde::{Deserialize, Serialize};

use crate::model::TrackAnalysis;

/// 不变速对拍时允许的端到端节拍漂移预算（锚定在重叠中点，单侧最大误差为本值）。
const DRIFT_BUDGET_SECS: f32 = 0.040;
/// 允许进入对拍与小节对齐的最大相对速度偏差（8%）。
const MAX_TEMPO_DELTA: f32 = 0.08;
/// 微变速与保音高拉伸的分界线（±3%）。
const VARISPEED_MAX_DELTA: f32 = 0.03;
/// 低于此偏差（0.2%）时不启动变速处理，保持零开销直通。
const TEMPO_SYNC_DEADBAND: f32 = 0.002;
/// 参与对拍的最低速度置信度与速度稳定度门槛。
const MIN_CONFIDENCE: f32 = 0.40;
const MIN_STABILITY: f32 = 0.60;
/// 低频交换切低幅度（dB）。
const LOW_SWAP_CUT_DB: f32 = -24.0;
/// 响度匹配的最大补偿幅度（±4 dB）。
const MAX_LOUDNESS_TRIM_DB: f32 = 4.0;
/// 混音最多消耗 B 入点之后 45% 的可听内容。
const MAX_INCOMING_OVERLAP: f32 = 0.45;
const MIN_OVERLAP_SECS: f32 = 0.2;

/// 自动混音的过渡风格偏好。选择 `Auto` 时由规划器结合曲目结构自动挑选配方。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StylePreference {
    #[default]
    Auto,
    Blend,
    Rise,
    Fade,
    Wash,
    VocalHandoff,
    BassHandoff,
}

impl StylePreference {
    pub const ALL: [Self; 7] = [
        Self::Auto,
        Self::Blend,
        Self::Rise,
        Self::Fade,
        Self::Wash,
        Self::VocalHandoff,
        Self::BassHandoff,
    ];

    pub const fn label(self) -> &'static str {
        match self.fixed_style() {
            Some(style) => style.label(),
            None => "自动",
        }
    }

    pub const fn fixed_style(self) -> Option<MixStyle> {
        match self {
            Self::Auto => None,
            Self::Blend => Some(MixStyle::Blend),
            Self::Rise => Some(MixStyle::Rise),
            Self::Fade => Some(MixStyle::Fade),
            Self::Wash => Some(MixStyle::Wash),
            Self::VocalHandoff => Some(MixStyle::VocalHandoff),
            Self::BassHandoff => Some(MixStyle::BassHandoff),
        }
    }
}

/// 允许提前离开当前曲目的裁剪程度。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrimLevel {
    /// 只裁掉尾部静音与尾奏低能区，不早于 `outro_start`。
    Off,
    /// 最多提前 1 个乐句，且不超过 30 秒。
    #[default]
    Light,
    /// 最多提前 60 秒。
    Medium,
    /// 可在最后 40% 时长内的任意乐句边界切出。
    Aggressive,
}

impl TrimLevel {
    pub const ALL: [Self; 4] = [Self::Off, Self::Light, Self::Medium, Self::Aggressive];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "不裁剪",
            Self::Light => "轻度",
            Self::Medium => "中度",
            Self::Aggressive => "积极",
        }
    }
}

/// 过渡长度偏好。对拍时按小节计，非对拍交叉淡化时退回对应秒数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransitionLength {
    Short,
    #[default]
    Medium,
    Long,
}

impl TransitionLength {
    pub const ALL: [Self; 3] = [Self::Short, Self::Medium, Self::Long];

    pub const fn bars(self) -> usize {
        match self {
            Self::Short => 4,
            Self::Medium => 8,
            Self::Long => 16,
        }
    }

    pub const fn fallback_secs(self) -> f32 {
        match self {
            Self::Short => 4.0,
            Self::Medium => 6.0,
            Self::Long => 10.0,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Short => "短（4 小节）",
            Self::Medium => "中（8 小节）",
            Self::Long => "长（16 小节）",
        }
    }
}

/// 持久化于 `settings.json` 的自动混音偏好。`enabled` 默认关闭，保持原有无缝直连行为。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoMixPrefs {
    pub enabled: bool,
    pub style: StylePreference,
    pub trim: TrimLevel,
    pub length: TransitionLength,
    pub curve: CurvePreset,
    pub beat_match: bool,
    pub tempo_sync: bool,
    pub low_swap: bool,
    pub loudness_match: bool,
    pub respect_album_continuity: bool,
    pub background_analyze: bool,
}

impl Default for AutoMixPrefs {
    fn default() -> Self {
        Self {
            enabled: false,
            style: StylePreference::Auto,
            trim: TrimLevel::Light,
            length: TransitionLength::Medium,
            curve: CurvePreset::EqualPower,
            beat_match: true,
            tempo_sync: true,
            low_swap: true,
            loudness_match: true,
            respect_album_continuity: true,
            background_analyze: false,
        }
    }
}

/// 规划本次过渡时的实时上下文。
#[derive(Clone, Copy, Debug)]
pub struct PlanContext {
    pub current_position: Duration,
    /// 两首是否属于同一张专辑的相邻音轨。
    pub same_album_consecutive: bool,
    /// 输出后端要求的最小提前量（共享 3 秒，独占 4 秒）。
    pub min_lead: Duration,
}

impl Default for PlanContext {
    fn default() -> Self {
        Self {
            current_position: Duration::ZERO,
            same_album_consecutive: false,
            min_lead: Duration::from_secs(3),
        }
    }
}

/// 为当前曲（A）与下一首（B）规划自动混音方案。
pub fn plan(
    a: &TrackAnalysis,
    b: &TrackAnalysis,
    prefs: &AutoMixPrefs,
    override_plan: Option<&MixPlan>,
    ctx: PlanContext,
) -> MixPlan {
    if let Some(custom) = override_plan {
        return clamp_override(custom, a, b, ctx);
    }

    // 同专辑连续音轨且连接处无静音（如现场专辑与概念专辑连轨），保持无缝直连。
    if prefs.respect_album_continuity
        && ctx.same_album_consecutive
        && a.tail_silence < 0.25
        && b.lead_silence < 0.25
    {
        return gapless_plan(a);
    }

    let min_lead = ctx.current_position.saturating_add(ctx.min_lead);
    let mut min_out_start = min_lead.as_secs_f32();
    if seconds(min_out_start) < min_lead {
        min_out_start = min_out_start.next_up();
    }
    let a_end = audible_end(a);
    let b_end = audible_end(b);
    let b_start = b.lead_silence.max(0.0);
    if a_end <= min_out_start + 0.5 || b_end - b_start < 2.0 {
        return gapless_plan(a);
    }

    // 评估节奏匹配与漂移预算。
    let confident = prefs.beat_match
        && a.bpm.is_finite()
        && a.bpm > 1.0
        && b.bpm.is_finite()
        && b.bpm > 1.0
        && a.bpm_confidence >= MIN_CONFIDENCE
        && b.bpm_confidence >= MIN_CONFIDENCE
        && a.tempo_stability >= MIN_STABILITY
        && b.tempo_stability >= MIN_STABILITY
        && a.beats.len() >= 8
        && b.beats.len() >= 8;

    let (eff_b_bpm, tempo_delta, drift_max_bars) = if confident {
        tempo_compatibility(a.bpm, b.bpm)
    } else {
        (a.bpm, 0.0, 0)
    };
    let tempo_compatible = confident && tempo_delta <= MAX_TEMPO_DELTA;
    let (tempo_mode, ratio, release) = if prefs.tempo_sync && tempo_compatible {
        tempo_sync(a.bpm / eff_b_bpm)
    } else {
        (TempoMode::Off, 1.0, Duration::ZERO)
    };
    let preferred_bars = if !tempo_compatible {
        0
    } else if tempo_mode == TempoMode::Off {
        prefs.length.bars().min(drift_max_bars)
    } else {
        prefs.length.bars()
    };
    let prefer_cut = confident && preferred_bars == 0 && {
        // 速度差过大时，若 A 出点能量高且 B 入点起拍有力，采用小节线硬切。
        let a_bar = a
            .bar_at(a.outro_start)
            .unwrap_or(a.bar_count().saturating_sub(1));
        let b_bar = b.bar_at(b_start + 0.1).unwrap_or(0);
        a.bar_total_energy(a_bar) >= 0.60 && b.bar_total_energy(b_bar) >= 0.55
    };

    let search = TransitionSearch {
        a,
        b,
        trim: prefs.trim,
        min_out_start: min_out_start.max(a.lead_silence),
        a_end,
        b_start,
        b_end,
        a_grid: a.downbeats(),
        b_grid: b.downbeats(),
    };
    let wash_cap = (a.beat_period() * 8.0).clamp(2.4, 5.0);
    let select_window = |cap: f32| {
        // 从首选长度逐小节缩短，直到双方都能在有效区间内从小节线起拍。
        for bars in (1..=preferred_bars).rev() {
            let overlap = bars as f32 * a.bar_period();
            if overlap > cap {
                continue;
            }
            let shift = if tempo_mode == TempoMode::Off {
                // 原速时把节拍对齐锚定在混音中点，让两端均摊漂移。
                2.0 * bars as f32 * (60.0 / eff_b_bpm - a.beat_period())
            } else {
                0.0
            };
            if let Some(window) = search.pick(overlap, true, ratio, shift) {
                let kind = if bars >= 2 {
                    MixKind::BeatMatched
                } else {
                    MixKind::BarCrossfade
                };
                return Some((kind, window));
            }
        }
        if prefer_cut {
            let overlap = a.bar_period().clamp(2.2, 4.5).min(cap);
            if let Some(window) = search.pick(overlap, true, 1.0, 0.0) {
                return Some((MixKind::Cut, window));
            }
        }
        let overlap = prefs
            .length
            .fallback_secs()
            .min(cap)
            .min((a_end - search.min_start(0.0)).max(0.0))
            .min((b_end - b_start) * MAX_INCOMING_OVERLAP);
        search
            .pick(overlap, false, 1.0, 0.0)
            .map(|window| (MixKind::Crossfade, window))
    };
    let initial_cap = if prefs.style == StylePreference::Wash {
        wash_cap
    } else {
        f32::INFINITY
    };
    let Some((mut kind, mut window)) = select_window(initial_cap) else {
        return gapless_plan(a);
    };
    let uses_tempo = |kind| matches!(kind, MixKind::BeatMatched | MixKind::BarCrossfade);
    let b_overlap = window.overlap * if uses_tempo(kind) { ratio } else { 1.0 };
    let style = resolve_style(a, b, kind, tempo_delta, &window, b_overlap, prefs);
    if style == MixStyle::Wash && window.overlap > wash_cap {
        // 在回声切的实际长度下重选入点和出点，保持整小节与人声交接约束。
        let Some(shorter) = select_window(wash_cap) else {
            return gapless_plan(a);
        };
        (kind, window) = shorter;
    }
    let (tempo_mode, b_tempo_ratio, b_tempo_release) = if uses_tempo(kind) {
        (tempo_mode, ratio, release)
    } else {
        (TempoMode::Off, 1.0, Duration::ZERO)
    };

    // 选择风格配方并生成音量、三段均衡、扫频滤镜、回声与响度补偿。
    let (b_trim_db, b_trim_release) =
        if prefs.loudness_match && a.loudness_lufs > -60.0 && b.loudness_lufs > -60.0 {
            let diff = (a.loudness_lufs - b.loudness_lufs)
                .clamp(-MAX_LOUDNESS_TRIM_DB, MAX_LOUDNESS_TRIM_DB);
            let release_secs = (a.bar_period() * 2.0).clamp(2.0, 8.0);
            (diff, seconds(release_secs))
        } else {
            (0.0, Duration::ZERO)
        };

    let mut built = MixPlan {
        kind,
        style,
        out_start: seconds(window.out_start),
        out_end: seconds(window.out_start + window.overlap),
        in_start: seconds(window.in_start),
        tempo_mode,
        b_tempo_ratio,
        b_tempo_release,
        b_trim_db,
        b_trim_release,
        ..MixPlan::default()
    };
    apply_style_recipe(&mut built, style, a, b, prefs);
    built
}

fn audible_end(track: &TrackAnalysis) -> f32 {
    if track.duration.is_finite() && track.tail_silence.is_finite() {
        (track.duration - track.tail_silence.max(0.0)).max(0.0)
    } else {
        0.0
    }
}

fn tempo_sync(ratio: f32) -> (TempoMode, f32, Duration) {
    let diff = (ratio - 1.0).abs();
    if diff < TEMPO_SYNC_DEADBAND {
        (TempoMode::Off, 1.0, Duration::ZERO)
    } else if diff <= VARISPEED_MAX_DELTA {
        let release = (diff * 60.0).clamp(1.5, 4.0);
        (TempoMode::Varispeed, ratio, seconds(release))
    } else {
        let release = (diff * 60.0).clamp(2.0, 5.0);
        (TempoMode::PitchPreserving, ratio, seconds(release))
    }
}

/// 无效或超出范围的秒数视为零。
fn seconds(value: f32) -> Duration {
    Duration::try_from_secs_f32(value).unwrap_or_default()
}

/// 根据曲目能量走势、速度差、调性兼容度与人声冲突度决定本次过渡的风格。
fn resolve_style(
    a: &TrackAnalysis,
    b: &TrackAnalysis,
    kind: MixKind,
    tempo_delta: f32,
    window: &TransitionWindow,
    b_overlap: f32,
    prefs: &AutoMixPrefs,
) -> MixStyle {
    if let Some(fixed) = prefs.style.fixed_style() {
        return fixed;
    }
    if kind == MixKind::Cut {
        return MixStyle::Wash;
    }

    let a_bar = a
        .bar_at(window.out_start)
        .unwrap_or(a.bar_count().saturating_sub(1));
    let b_bar = b.bar_at(window.in_start).unwrap_or(0);
    let b_after_bar = b.bar_at(window.in_start + b_overlap).unwrap_or(b_bar);

    let a_energy = a.bar_total_energy(a_bar);
    let b_in_energy = b.bar_total_energy(b_bar);
    let b_after_energy = b.bar_total_energy(b_after_bar);
    let key_compat = match (a.key, b.key) {
        (Some(ka), Some(kb)) if ka.confidence >= 0.40 && kb.confidence >= 0.40 => {
            ka.compatibility(&kb)
        }
        _ => 0.65,
    };
    let vocal_clash = measure_vocal_clash(
        a,
        window.out_start,
        window.overlap,
        b,
        window.in_start,
        b_overlap,
    );

    // 大速差、调性反差叠加抢唱，或双方中频都很满时，优先缩短干声重叠。
    if (kind == MixKind::Crossfade
        && a_energy >= 0.55
        && b_in_energy >= 0.45
        && (key_compat <= 0.25 || tempo_delta > 0.15))
        || (key_compat <= 0.35 && vocal_clash >= 0.45)
        || (kind != MixKind::Crossfade
            && key_compat <= 0.20
            && a.bar_mid_energy(a_bar) >= 0.55
            && b.bar_mid_energy(b_bar) >= 0.55)
    {
        return MixStyle::Wash;
    }

    // 旧分析缺少逐小节人声时只能估算，不据此自动套用更激进的人声交接。
    if window.overlap >= 2.0
        && vocal_clash >= 0.30
        && !a.bar_vocal.is_empty()
        && !b.bar_vocal.is_empty()
    {
        return MixStyle::VocalHandoff;
    }

    if kind == MixKind::Crossfade {
        return MixStyle::Fade;
    }

    // 对拍或小节淡化时，若 B 入点随后进入高能落点，使用推升配方拉起张力。
    if b_after_energy - b_in_energy >= 0.16 && b_after_energy >= 0.55 {
        return MixStyle::Rise;
    }

    if prefs.low_swap && kind == MixKind::BeatMatched && window.overlap >= 2.0 && key_compat >= 0.5
    {
        let center = bass_handoff_progress(a, kind, window.out_start, window.overlap);
        let a_before = window.out_start + center * window.overlap - a.beat_period() * 0.5;
        let b_after = window.in_start + center * b_overlap + b.beat_period() * 0.5;
        let a_low = a.bar_at(a_before).map_or(0.0, |bar| a.bar_low_energy(bar));
        let b_low = b.bar_at(b_after).map_or(0.0, |bar| b.bar_low_energy(bar));
        if a_low >= 0.75 && b_low >= 0.75 {
            return MixStyle::BassHandoff;
        }
    }

    MixStyle::Blend
}

/// 取重叠中点附近的小节线，非对拍过渡在中点交接。
fn bass_handoff_progress(a: &TrackAnalysis, kind: MixKind, start: f32, overlap: f32) -> f32 {
    if kind != MixKind::BeatMatched {
        return 0.5;
    }
    let Some(bar) = a.bar_at(start + 0.5 * overlap) else {
        return 0.5;
    };
    [a.bar_time(bar), a.bar_time(bar + 1)]
        .into_iter()
        .flatten()
        .map(|downbeat| (downbeat - start) / overlap)
        .filter(|progress| (0.25..=0.75).contains(progress))
        .min_by(|a, b| (a - 0.5).abs().total_cmp(&(b - 0.5).abs()))
        .unwrap_or(0.5)
}

/// 将指定风格配方写入已有 `MixPlan` 的音量、三段均衡、扫频滤镜与回声字段。
pub fn apply_style_recipe(
    plan: &mut MixPlan,
    style: MixStyle,
    a: &TrackAnalysis,
    b: &TrackAnalysis,
    prefs: &AutoMixPrefs,
) {
    plan.style = style;
    if style == MixStyle::Custom {
        return;
    }

    plan.a_low_db = Automation::empty();
    plan.b_low_db = Automation::empty();
    plan.a_mid_db = Automation::empty();
    plan.b_mid_db = Automation::empty();
    plan.a_high_db = Automation::empty();
    plan.b_high_db = Automation::empty();
    plan.a_filter = Automation::empty();
    plan.b_filter = Automation::empty();
    plan.a_echo_send = Automation::empty();
    plan.echo_delay_secs = 0.0;
    plan.echo_feedback = 0.0;

    let overlap = plan.overlap_duration().as_secs_f32().max(0.2);
    let b_overlap = overlap * plan.effective_tempo_ratio();
    let vocal_clash = measure_vocal_clash(
        a,
        plan.out_start.as_secs_f32(),
        overlap,
        b,
        plan.in_start.as_secs_f32(),
        b_overlap,
    );
    let allow_low = prefs.low_swap && overlap >= 1.0;

    match style {
        MixStyle::Blend => {
            plan.a_gain = Automation::preset_out(prefs.curve);
            plan.b_gain = Automation::preset_in(prefs.curve);
            if allow_low {
                let half_w = match plan.kind {
                    MixKind::BeatMatched => (0.5 * a.beat_period() / overlap).clamp(0.03, 0.12),
                    MixKind::BarCrossfade => (a.beat_period() / overlap).clamp(0.06, 0.16),
                    _ => (1.2 / overlap).clamp(0.08, 0.22),
                };
                plan.a_low_db = Automation::low_swap_out(0.5, half_w, LOW_SWAP_CUT_DB);
                plan.b_low_db = Automation::low_swap_in(0.5, half_w, LOW_SWAP_CUT_DB);
            }
            if overlap >= 2.0 {
                // 人声重叠明显时加深并提前衰减 A 中频，给 B 主唱让出清晰频段。
                let (mid_start, mid_end, mid_cut) = if vocal_clash >= 0.30 {
                    (0.24, 0.70, -11.5)
                } else {
                    (0.35, 0.78, -8.0)
                };
                plan.a_mid_db = Automation::ramp(mid_start, 0.0, mid_end, mid_cut);
                plan.b_mid_db = Automation::ramp(0.18, -6.0, 0.58, 0.0);
                plan.a_high_db = Automation::ramp(0.55, 0.0, 0.92, -6.0);
                plan.b_high_db = Automation::ramp(0.12, -5.0, 0.48, 0.0);
            }
        }
        MixStyle::Rise => {
            plan.a_gain = Automation::new(vec![
                ControlPoint::new(0.0, 1.0),
                ControlPoint::new(0.62, 0.92),
                ControlPoint::new(0.82, 0.45),
                ControlPoint::new(0.94, 0.0),
                ControlPoint::new(1.0, 0.0),
            ]);
            plan.b_gain = Automation::new(vec![
                ControlPoint::new(0.0, 0.0),
                ControlPoint::new(0.25, 0.35),
                ControlPoint::new(0.72, 0.78),
                ControlPoint::new(0.88, 1.0),
                ControlPoint::new(1.0, 1.0),
            ]);
            if allow_low {
                let half_w = (0.5 * a.beat_period() / overlap).clamp(0.03, 0.10);
                plan.a_low_db = Automation::low_swap_out(0.72, half_w, LOW_SWAP_CUT_DB);
                plan.b_low_db = Automation::low_swap_in(0.72, half_w, LOW_SWAP_CUT_DB);
            }
            let mid_cut = if vocal_clash >= 0.30 { -11.0 } else { -8.0 };
            plan.a_mid_db = Automation::ramp(0.45, 0.0, 0.86, mid_cut);
            plan.a_filter = Automation::ramp(0.15, 0.0, 0.86, 0.62);
            plan.b_filter = Automation::ramp(0.0, -0.38, 0.78, 0.0);
        }
        MixStyle::Fade => {
            plan.a_gain = Automation::preset_out(prefs.curve);
            plan.b_gain = Automation::preset_in(prefs.curve);
            if allow_low {
                let half_w = (1.2 / overlap).clamp(0.10, 0.22);
                plan.a_low_db = Automation::low_swap_out(0.5, half_w, LOW_SWAP_CUT_DB);
                plan.b_low_db = Automation::low_swap_in(0.5, half_w, LOW_SWAP_CUT_DB);
            }
            if vocal_clash >= 0.30 && overlap >= 2.0 {
                plan.a_mid_db = Automation::ramp(0.28, 0.0, 0.76, -10.0);
            }
            plan.a_filter = Automation::ramp(0.35, 0.0, 0.95, -0.34);
        }
        MixStyle::Wash => {
            plan.a_gain = Automation::new(vec![
                ControlPoint::new(0.0, 1.0),
                ControlPoint::new(0.18, 0.92),
                ControlPoint::new(0.34, 0.0),
                ControlPoint::new(1.0, 0.0),
            ]);
            plan.b_gain = Automation::new(vec![
                ControlPoint::new(0.0, 0.0),
                ControlPoint::new(0.12, 0.20),
                ControlPoint::new(0.36, 1.0),
                ControlPoint::new(1.0, 1.0),
            ]);
            if allow_low {
                plan.a_low_db = Automation::low_swap_out(0.22, 0.08, LOW_SWAP_CUT_DB);
                plan.b_low_db = Automation::low_swap_in(0.22, 0.08, -18.0);
            }
            plan.a_filter = Automation::ramp(0.05, 0.0, 0.36, 0.48);
            // 短过渡先缩短回声间隔，给干声切出后的回声留出衰减时间。
            let delay = (a.beat_period() * 0.75)
                .clamp(0.18, 0.75)
                .min(overlap * 0.30);
            if delay >= 0.08 {
                plan.a_echo_send = Automation::pulse(0.02, 0.12, 0.28, 0.38, 0.72);
                plan.echo_delay_secs = delay;
                plan.echo_feedback = (0.30 + 0.035 * overlap / delay).min(0.56);
            }
        }
        MixStyle::VocalHandoff => {
            let vocal_entry = (b.vocal_start - plan.in_start.as_secs_f32()) / b_overlap;
            let center = if (0.36..=0.72).contains(&vocal_entry) {
                (vocal_entry - 0.08).max(0.36)
            } else {
                0.50
            };
            plan.a_gain = Automation::new(vec![
                ControlPoint::new(0.0, 1.0),
                ControlPoint::new(center - 0.22, 0.98),
                ControlPoint::new(center, 0.71),
                ControlPoint::new(center + 0.18, 0.22),
                ControlPoint::new(center + 0.33, 0.0),
                ControlPoint::new(1.0, 0.0),
            ]);
            plan.b_gain = Automation::new(vec![
                ControlPoint::new(0.0, 0.0),
                ControlPoint::new(center - 0.33, 0.0),
                ControlPoint::new(center - 0.18, 0.22),
                ControlPoint::new(center, 0.71),
                ControlPoint::new(center + 0.22, 0.98),
                ControlPoint::new(1.0, 1.0),
            ]);
            plan.a_mid_db = Automation::ramp(center - 0.13, 0.0, center + 0.10, -13.0);
            plan.b_mid_db = Automation::ramp(center - 0.10, -13.0, center + 0.13, 0.0);
            if allow_low {
                plan.a_low_db = Automation::low_swap_out(center, 0.10, LOW_SWAP_CUT_DB);
                plan.b_low_db = Automation::low_swap_in(center, 0.10, LOW_SWAP_CUT_DB);
            }
        }
        MixStyle::BassHandoff => {
            let center = bass_handoff_progress(a, plan.kind, plan.out_start.as_secs_f32(), overlap);
            plan.a_gain = Automation::preset_out(prefs.curve);
            plan.b_gain = Automation::preset_in(prefs.curve);
            plan.a_mid_db = Automation::ramp(center, 0.0, 0.95, -4.0);
            plan.b_high_db = Automation::ramp(0.05, -4.0, center, 0.0);
            if allow_low {
                let width = (0.5 * a.beat_period() / overlap).clamp(0.015, 0.12);
                // 交接处保留两轨低频，避免对称的大幅 dB 衰减在中间挖出低频谷。
                let low = |before, after| {
                    Automation::new(vec![
                        ControlPoint::new(0.0, before),
                        ControlPoint::new(center - width, before),
                        ControlPoint::new(center, -1.5),
                        ControlPoint::new(center + width, after),
                        ControlPoint::new(1.0, after),
                    ])
                };
                plan.a_low_db = low(0.0, LOW_SWAP_CUT_DB);
                plan.b_low_db = low(LOW_SWAP_CUT_DB, 0.0);
            }
        }
        MixStyle::Custom => {}
    }
}

/// 计算 B 在 `{1×, 2×, 0.5×}` 倍率中与 A 最接近的有效速度、相对偏差与允许的最大对拍小节数。
fn tempo_compatibility(bpm_a: f32, bpm_b: f32) -> (f32, f32, usize) {
    let mut best_b = bpm_b;
    let mut best_delta = f32::INFINITY;
    for mult in [1.0_f32, 2.0, 0.5] {
        let cand = bpm_b * mult;
        let delta = ((bpm_a - cand) / bpm_a).abs();
        if delta < best_delta {
            best_delta = delta;
            best_b = cand;
        }
    }

    let p_a = 60.0 / bpm_a;
    let p_b = 60.0 / best_b;
    let dp = (p_a - p_b).abs();
    let max_beats = if dp < 1e-5 {
        128
    } else {
        ((2.0 * DRIFT_BUDGET_SECS) / dp).floor() as usize
    };
    (best_b, best_delta, max_beats / 4)
}

struct TransitionWindow {
    out_start: f32,
    in_start: f32,
    overlap: f32,
}

struct TransitionSearch<'a> {
    a: &'a TrackAnalysis,
    b: &'a TrackAnalysis,
    trim: TrimLevel,
    min_out_start: f32,
    a_end: f32,
    b_start: f32,
    b_end: f32,
    a_grid: Vec<f32>,
    b_grid: Vec<f32>,
}

impl TransitionSearch<'_> {
    fn min_start(&self, overlap: f32) -> f32 {
        let a = self.a;
        let phrase_dur = f32::from(a.phrase_bars.max(4)) * a.bar_period();
        // 长过渡可向前找最后一个能容纳整段混音的小节线，保留曲尾内容。
        let latest_bar_search = self.a_end - overlap - a.bar_period();
        let trim_floor = match self.trim {
            TrimLevel::Off => self.a_end,
            TrimLevel::Light => (self.a_end - phrase_dur.min(30.0)).min(latest_bar_search),
            TrimLevel::Medium => (self.a_end - 60.0).min(latest_bar_search),
            TrimLevel::Aggressive => a.duration * 0.60,
        };
        trim_floor.min(a.outro_start).max(self.min_out_start)
    }

    /// 联合评估能放下完整过渡的出入点，给乐句边界加分并避开双方主唱重叠。
    fn pick(
        &self,
        overlap: f32,
        grid_aligned: bool,
        ratio: f32,
        entry_shift: f32,
    ) -> Option<TransitionWindow> {
        let a = self.a;
        let b = self.b;
        let lower = self.min_start(overlap);
        let upper = self.a_end - overlap;
        if overlap < MIN_OVERLAP_SECS || lower > upper {
            return None;
        }

        let b_overlap = overlap * ratio;
        if b_overlap > (self.b_end - self.b_start) * MAX_INCOMING_OVERLAP {
            return None;
        }
        let max_in = (self.b_end - b_overlap / MAX_INCOMING_OVERLAP).max(self.b_start);
        let in_candidates =
            self.collect_in_candidates(grid_aligned, max_in, b_overlap, entry_shift);
        let base_entry = *in_candidates.first()?;

        let span = (upper - lower).max(1.0);
        let b_bar = b.bar_period();
        let b_phrase = f32::from(b.phrase_bars.max(4)) * b_bar;
        let mut best: Option<(f32, TransitionWindow)> = None;
        let mut score_out = |out_t: f32, on_phrase: bool| {
            let bar = a.bar_at(out_t).unwrap_or(0);
            let cur_energy = a.bar_total_energy(bar);
            let prev_energy = a.bar_total_energy(bar.saturating_sub(1));
            let energy_drop = (prev_energy - cur_energy).max(0.0);
            let closeness = 1.0 - ((upper - out_t) / span).clamp(0.0, 1.0);
            let phrase_bonus = if on_phrase { 0.10 } else { 0.0 };
            let vocal_end_bonus = if a.vocal_end > 0.0 && out_t >= a.vocal_end - 0.5 {
                0.22
            } else {
                0.0
            };
            let outgoing_score =
                0.30 * energy_drop + 0.25 * closeness + phrase_bonus + vocal_end_bonus
                    - 0.22 * mean_vocal_in_range(a, out_t, overlap);

            for &in_t in &in_candidates {
                let b_end = in_t + b_overlap;
                let handoff_bonus = if b.vocal_start <= base_entry + 1.0 {
                    0.0
                } else if (b_end - b.vocal_start).abs() <= b_bar * 1.1 {
                    0.25
                } else if b_end < b.vocal_start {
                    0.10
                } else {
                    0.0
                };
                let intro_bonus = if b.intro_end > base_entry + b_overlap + 1.0
                    && (b_end - b.intro_end).abs() <= b_bar * 1.1
                {
                    0.12
                } else {
                    0.0
                };
                let skip_penalty = 0.10 * ((in_t - base_entry) / b_phrase).min(3.0);
                let clash = measure_vocal_clash(a, out_t, overlap, b, in_t, b_overlap);
                let score =
                    outgoing_score + handoff_bonus + intro_bonus - skip_penalty - 0.65 * clash;
                if best
                    .as_ref()
                    .is_none_or(|&(best_score, _)| score > best_score)
                {
                    best = Some((
                        score,
                        TransitionWindow {
                            out_start: out_t,
                            in_start: in_t,
                            overlap,
                        },
                    ));
                }
            }
        };
        let phrase_offset = usize::from(a.phrase_offset_bars);
        let phrase_bars = usize::from(a.phrase_bars.max(1));
        let first = self.a_grid.partition_point(|&t| t < lower);
        let end = self.a_grid.partition_point(|&t| t <= upper);
        for bar in first..end {
            let on_phrase = phrase_offset >= self.a_grid.len()
                || bar
                    .checked_sub(phrase_offset)
                    .is_some_and(|n| n.is_multiple_of(phrase_bars));
            if grid_aligned || on_phrase {
                score_out(self.a_grid[bar], on_phrase);
            }
        }
        if !grid_aligned {
            if (lower..=upper).contains(&a.vocal_end) && a.vocal_end > 0.0 {
                score_out(a.vocal_end, false);
            }
            score_out(upper, false);
        }
        best.map(|(_, window)| window)
    }

    fn collect_in_candidates(
        &self,
        grid_aligned: bool,
        max_in: f32,
        overlap: f32,
        shift: f32,
    ) -> Vec<f32> {
        // 首尾边界可以吸收一点中点修正，只要两端仍在漂移预算内。
        let slack = if shift == 0.0 {
            0.0
        } else {
            (DRIFT_BUDGET_SECS - shift.abs()).max(0.0)
        };
        let earliest = self.b_start - shift - slack;
        let latest = max_in - shift + slack;
        let grid = &self.b_grid[self.b_grid.partition_point(|&t| t < earliest)
            ..self.b_grid.partition_point(|&t| t <= latest)];
        let entry_at = |t: f32| (t + shift).clamp(self.b_start, max_in);
        let base_entry = if grid_aligned {
            let Some(&first) = grid.first() else {
                return Vec::new();
            };
            entry_at(first)
        } else {
            self.b_start
        };
        let mut candidates = Vec::with_capacity(5);
        candidates.push(base_entry);
        let mut push = |time: f32| {
            if candidates.iter().all(|&t| (t - time).abs() > 0.001) {
                candidates.push(time);
            }
        };
        for target in [self.b.intro_end, self.b.vocal_start] {
            if !target.is_finite() || target <= base_entry + overlap + 1.0 {
                continue;
            }
            let desired = target - overlap;
            if grid_aligned {
                let next = grid.partition_point(|&t| t + shift < desired);
                // 比较目标两侧的小节线，避免只评估夹在主唱起点之后的交接。
                if let Some(&t) = grid.get(next) {
                    push(entry_at(t));
                }
                if let Some(&t) = next.checked_sub(1).and_then(|prev| grid.get(prev)) {
                    push(entry_at(t));
                }
            } else if desired <= max_in {
                push(desired);
            }
        }
        candidates
    }
}

/// 沿重叠区间中心加权采样双曲人声存在度的乘积，返回 0..=1 的同步人声冲突度。
fn measure_vocal_clash(
    a: &TrackAnalysis,
    out_start: f32,
    a_overlap: f32,
    b: &TrackAnalysis,
    in_start: f32,
    b_overlap: f32,
) -> f32 {
    const SAMPLES: usize = 8;
    let mut num = 0.0_f32;
    let mut den = 0.0_f32;
    for k in 0..SAMPLES {
        let u = (k as f32 + 0.5) / SAMPLES as f32;
        let weight = (1.0 - (2.0 * u - 1.0).abs()).max(0.25);
        let va = a.vocal_at_time(out_start + u * a_overlap);
        let vb = b.vocal_at_time(in_start + u * b_overlap);
        num += weight * va * vb;
        den += weight;
    }
    if den > 0.0 {
        (num / den).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn mean_vocal_in_range(track: &TrackAnalysis, start: f32, span: f32) -> f32 {
    const SAMPLES: usize = 6;
    let sum: f32 = (0..SAMPLES)
        .map(|k| {
            let u = (k as f32 + 0.5) / SAMPLES as f32;
            track.vocal_at_time(start + u * span)
        })
        .sum();
    (sum / SAMPLES as f32).clamp(0.0, 1.0)
}

fn clamp_override(
    custom: &MixPlan,
    a: &TrackAnalysis,
    b: &TrackAnalysis,
    ctx: PlanContext,
) -> MixPlan {
    let min_lead = ctx.current_position.saturating_add(ctx.min_lead);
    if custom.kind != MixKind::Gapless && custom.out_start < min_lead {
        return gapless_plan(a);
    }
    let dur_a = seconds(a.duration.max(0.0));
    let dur_b = seconds(b.duration.max(0.0));
    let mut out = custom.clone();
    out.out_start = out.out_start.min(dur_a);
    out.out_end = out.out_end.clamp(out.out_start, dur_a);
    out.in_start = out.in_start.min(dur_b);
    out
}

/// 构造无重叠的无缝直连计划，音频层据此保持零修改衔接。
pub fn gapless_plan(a: &TrackAnalysis) -> MixPlan {
    let end = seconds(a.duration.max(0.0));
    MixPlan {
        kind: MixKind::Gapless,
        style: MixStyle::Fade,
        out_start: end,
        out_end: end,
        in_start: Duration::ZERO,
        a_gain: Automation::flat(1.0),
        b_gain: Automation::flat(1.0),
        ..MixPlan::default()
    }
}

#[cfg(test)]
mod tests;
