use super::*;
use crate::model::{ANALYSIS_VERSION, KeyInfo, MusicalMode};
use capstan_core::FileStamp;

fn mock_track(bpm: f32, duration: f32, lufs: f32, tail_silence: f32) -> TrackAnalysis {
    let period = 60.0 / bpm;
    let mut beats = Vec::new();
    let mut t = 0.0_f32;
    while t < duration {
        beats.push(t);
        t += period;
    }
    let bar_count = beats.len().div_ceil(4);
    let bar_energy = (0..bar_count)
        .map(|b| {
            // 尾奏最后 16 小节能量回落。
            if b + 16 >= bar_count {
                [100, 90, 90]
            } else {
                [200, 180, 170]
            }
        })
        .collect();
    let outro_bar = bar_count.saturating_sub(16);
    let outro_start = beats.get(outro_bar * 4).copied().unwrap_or(duration * 0.8);

    TrackAnalysis {
        version: ANALYSIS_VERSION,
        stamp: FileStamp::default(),
        duration,
        bpm,
        bpm_confidence: 0.9,
        tempo_stability: 0.95,
        beats,
        downbeat_phase: 0,
        phrase_bars: 8,
        phrase_offset_bars: 0,
        bar_energy,
        bar_vocal: Vec::new(),
        beat_rms: vec![180; 64],
        waveform_rgb: Vec::new(),
        loudness_lufs: lufs,
        lead_silence: 0.0,
        tail_silence,
        intro_end: 0.0,
        outro_start,
        vocal_start: 0.0,
        vocal_end: outro_start,
        key: Some(KeyInfo {
            tonic: 0,
            mode: MusicalMode::Major,
            camelot_num: 8,
            camelot_letter: 'B',
            confidence: 0.8,
        }),
    }
}

#[test]
fn matching_tempo_produces_beat_matched_at_preferred_length() {
    let a = mock_track(128.0, 200.0, -9.0, 0.5);
    let b = mock_track(128.0, 200.0, -11.0, 0.5);
    let prefs = AutoMixPrefs {
        enabled: true,
        length: TransitionLength::Medium,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::BeatMatched);
    let expected_overlap = 8.0 * a.bar_period();
    assert!(
        (result.overlap_duration().as_secs_f32() - expected_overlap).abs() < 0.05,
        "同速 8 小节预期约 {expected_overlap:.2} s，实测 {:?}",
        result.overlap_duration()
    );
    assert!(
        !result.a_low_db.is_empty() && !result.b_low_db.is_empty(),
        "双曲低频强时应生成低频交换曲线"
    );
    assert!(
        (result.b_trim_db - 2.0).abs() < 0.01,
        "响度差 +2 dB 应写入 b_trim_db"
    );
}

#[test]
fn slight_tempo_mismatch_shrinks_overlap_when_tempo_sync_disabled() {
    let a = mock_track(128.0, 200.0, -10.0, 0.5);
    let b = mock_track(130.0, 200.0, -10.0, 0.5);
    let prefs = AutoMixPrefs {
        enabled: true,
        tempo_sync: false,
        length: TransitionLength::Long,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::BeatMatched);
    assert_eq!(result.tempo_mode, TempoMode::Off);
    // 128 vs 130 BPM 每拍差约 7.21 ms，关闭变速时 40ms 预算收敛到 2 小节。
    let bars = (result.overlap_duration().as_secs_f32() / a.bar_period()).round() as usize;
    assert_eq!(
        bars, 2,
        "128/130 关闭变速时漂移预算应把长度收敛到 2 小节，实测 {bars}"
    );
}

#[test]
fn tempo_sync_deadband_still_respects_drift_budget() {
    let a = mock_track(60.0, 200.0, -10.0, 0.5);
    let b = mock_track(60.11, 200.0, -10.0, 0.5);
    let prefs = AutoMixPrefs {
        length: TransitionLength::Long,
        ..AutoMixPrefs::default()
    };
    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::BeatMatched);
    assert_eq!(result.tempo_mode, TempoMode::Off);
    let overlap = result.overlap_duration().as_secs_f32();
    assert!((overlap - 10.0 * a.bar_period()).abs() < 0.01);
    let in_start = result.in_start.as_secs_f32();
    let downbeat = b.snap_to_grid(in_start, false);
    let end_drift = downbeat - in_start + overlap / a.beat_period() * b.beat_period() - overlap;
    assert!((downbeat - in_start).abs() <= DRIFT_BUDGET_SECS);
    assert!(end_drift.abs() <= DRIFT_BUDGET_SECS);
}

#[test]
fn tempo_sync_uses_varispeed_within_3_percent_and_keeps_full_overlap() {
    let a = mock_track(128.0, 200.0, -10.0, 0.5);
    let b = mock_track(130.0, 200.0, -10.0, 0.5);
    let prefs = AutoMixPrefs {
        enabled: true,
        tempo_sync: true,
        length: TransitionLength::Long,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::BeatMatched);
    assert_eq!(result.tempo_mode, TempoMode::Varispeed);
    let bars = (result.overlap_duration().as_secs_f32() / a.bar_period()).round() as usize;
    assert_eq!(
        bars, 16,
        "开启变速对拍后应保留完整的 16 小节重叠，实测 {bars}"
    );
    assert!((result.b_tempo_ratio - 128.0 / 130.0).abs() < 1e-4);
    assert!(result.b_tempo_release >= Duration::from_millis(1500));
}

#[test]
fn tempo_sync_uses_pitch_preserving_wsola_for_medium_tempo_gap() {
    let a = mock_track(120.0, 200.0, -10.0, 0.5);
    let b = mock_track(128.0, 200.0, -10.0, 0.5);
    let prefs = AutoMixPrefs {
        enabled: true,
        tempo_sync: true,
        length: TransitionLength::Medium,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::BeatMatched);
    assert_eq!(result.tempo_mode, TempoMode::PitchPreserving);
    let bars = (result.overlap_duration().as_secs_f32() / a.bar_period()).round() as usize;
    assert_eq!(
        bars, 8,
        "120 vs 128 BPM 应解锁完整 8 小节保音高对拍，实测 {bars}"
    );
    assert!((result.b_tempo_ratio - 120.0 / 128.0).abs() < 1e-4);
    assert!(result.b_tempo_release >= Duration::from_secs(2));
}

#[test]
fn tempo_sync_handles_half_and_double_time_matches() {
    let a = mock_track(70.0, 200.0, -10.0, 0.5);
    let b = mock_track(136.0, 200.0, -10.0, 0.5);
    let prefs = AutoMixPrefs {
        enabled: true,
        tempo_sync: true,
        length: TransitionLength::Short,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::BeatMatched);
    // 136 BPM 半速等效 68 BPM，与 70 BPM 相差 2.94%，命中微变速。
    assert_eq!(result.tempo_mode, TempoMode::Varispeed);
    assert!((result.b_tempo_ratio - 70.0 / 68.0).abs() < 1e-4);
}

#[test]
fn large_tempo_gap_falls_back_to_crossfade_or_cut() {
    let a = mock_track(90.0, 200.0, -10.0, 0.5);
    let b = mock_track(128.0, 200.0, -10.0, 0.5);
    let prefs = AutoMixPrefs {
        enabled: true,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert!(
        matches!(result.kind, MixKind::Crossfade | MixKind::Cut),
        "大速差不得走对拍，实测 {:?}",
        result.kind
    );
}

#[test]
fn consecutive_album_tracks_without_silence_stay_gapless() {
    let a = mock_track(128.0, 200.0, -10.0, 0.0);
    let b = mock_track(128.0, 200.0, -10.0, 0.0);
    let prefs = AutoMixPrefs {
        enabled: true,
        respect_album_continuity: true,
        ..AutoMixPrefs::default()
    };
    let ctx = PlanContext {
        same_album_consecutive: true,
        ..PlanContext::default()
    };

    let result = plan(&a, &b, &prefs, None, ctx);
    assert_eq!(result.kind, MixKind::Gapless);
}

#[test]
fn trim_off_never_exits_before_outro_and_respects_min_lead() {
    let a = mock_track(128.0, 200.0, -10.0, 0.5);
    let b = mock_track(128.0, 200.0, -10.0, 0.5);
    let prefs = AutoMixPrefs {
        enabled: true,
        trim: TrimLevel::Off,
        ..AutoMixPrefs::default()
    };
    let ctx = PlanContext {
        current_position: Duration::from_secs(175),
        same_album_consecutive: false,
        min_lead: Duration::from_secs(4),
    };

    let result = plan(&a, &b, &prefs, None, ctx);
    assert!(
        result.out_start.as_secs_f32() >= a.outro_start - 0.01,
        "TrimLevel::Off 不得早于 outro_start ({:.2})，实测 {:?}",
        a.outro_start,
        result.out_start
    );
    assert!(
        result.out_start >= Duration::from_secs(179),
        "出点必须满足 MIN_LEAD 约束，实测 {:?}",
        result.out_start
    );
    // 验证出点落在 A 的小节线上。
    let downbeats = a.downbeats();
    let on_bar = downbeats
        .iter()
        .any(|&t| (t - result.out_start.as_secs_f32()).abs() < 0.02);
    assert!(on_bar, "对拍出点应当落在 A 的小节线上");
}

#[test]
fn late_preload_shrinks_mix_to_the_last_audible_bar() {
    let mut a = mock_track(120.0, 100.0, -10.0, 6.0);
    a.outro_start = 88.0;
    let b = mock_track(120.0, 100.0, -10.0, 0.0);
    let prefs = AutoMixPrefs {
        trim: TrimLevel::Off,
        ..AutoMixPrefs::default()
    };
    let ctx = PlanContext {
        current_position: Duration::from_secs(88),
        ..PlanContext::default()
    };

    let aligned = plan(&a, &b, &prefs, None, ctx);
    assert_eq!(aligned.kind, MixKind::BarCrossfade);
    assert_eq!(aligned.out_start, Duration::from_secs(92));
    assert_eq!(aligned.out_end, Duration::from_secs(94));

    // 移动网格后，提前量与尾部静音之间已经放不下完整的小节过渡。
    a.beats.iter_mut().for_each(|t| *t += 0.25);
    let fade = plan(&a, &b, &prefs, None, ctx);
    assert_eq!(fade.kind, MixKind::Crossfade);
    assert_eq!(fade.out_start, Duration::from_secs(91));
    assert_eq!(fade.out_end, Duration::from_secs(94));
}

#[test]
fn incoming_grid_with_insufficient_audible_audio_falls_back_to_fade() {
    let a = mock_track(120.0, 100.0, -10.0, 0.5);
    let mut b = mock_track(120.0, 15.0, -10.0, 4.0);
    b.lead_silence = 0.25;
    b.beats.retain(|&t| t >= 8.0);

    let result = plan(
        &a,
        &b,
        &AutoMixPrefs::default(),
        None,
        PlanContext::default(),
    );
    assert_eq!(result.kind, MixKind::Crossfade);
    assert_eq!(result.in_start, Duration::from_millis(250));
    let overlap = result.overlap_duration().as_secs_f32();
    assert!((overlap - (11.0 - 0.25) * MAX_INCOMING_OVERLAP).abs() < 0.001);
}

#[test]
fn low_swap_applies_actively_on_crossfade_and_quiet_intro_outro() {
    let mut a = mock_track(92.0, 200.0, -10.0, 0.5);
    let mut b = mock_track(128.0, 200.0, -10.0, 0.5);
    // 压低首尾能量，确保走普通交叉淡化且起止小节低频很弱。
    for bar in &mut a.bar_energy {
        bar[0] = 20;
        bar[1] = 40;
        bar[2] = 40;
    }
    for bar in &mut b.bar_energy {
        bar[0] = 20;
        bar[1] = 40;
        bar[2] = 40;
    }
    let prefs = AutoMixPrefs {
        enabled: true,
        low_swap: true,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::Crossfade);
    assert!(
        !result.a_low_db.is_empty() && !result.b_low_db.is_empty(),
        "开启低频交换后，普通交叉淡化也应主动生成低频交换曲线"
    );
    assert!(result.a_low_db.eval(0.0).abs() < 0.01);
    assert!(result.a_low_db.eval(1.0) <= -20.0);
    assert!(result.b_low_db.eval(0.0) <= -20.0);
    assert!(result.b_low_db.eval(1.0).abs() < 0.01);
}

#[test]
fn low_swap_disabled_leaves_low_eq_curves_empty() {
    let a = mock_track(128.0, 200.0, -10.0, 0.5);
    let b = mock_track(128.0, 200.0, -10.0, 0.5);
    let prefs = AutoMixPrefs {
        enabled: true,
        low_swap: false,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::BeatMatched);
    assert!(result.a_low_db.is_empty() && result.b_low_db.is_empty());
}

#[test]
fn blend_recipe_populates_mid_and_high_eq_handover_curves() {
    let a = mock_track(128.0, 200.0, -10.0, 0.5);
    let b = mock_track(128.0, 200.0, -10.0, 0.5);
    let prefs = AutoMixPrefs {
        enabled: true,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.style, MixStyle::Blend);
    assert!(!result.a_mid_db.is_empty() && !result.b_mid_db.is_empty());
    assert!(!result.a_high_db.is_empty() && !result.b_high_db.is_empty());
    assert!(result.a_mid_db.eval(1.0) <= -6.0);
    assert!(result.b_mid_db.eval(0.0) <= -4.0);
    assert!(result.a_echo_send.is_empty());
}

#[test]
fn auto_selects_rise_when_incoming_track_builds_into_drop() {
    let a = mock_track(128.0, 200.0, -10.0, 0.5);
    let mut b = mock_track(128.0, 200.0, -10.0, 0.5);
    // B 的前 8 小节能量偏低，第 8 小节后进入高能副歌。
    b.bar_energy[..8].fill([60, 70, 65]);
    let prefs = AutoMixPrefs {
        enabled: true,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::BeatMatched);
    assert_eq!(result.style, MixStyle::Rise);
    assert!(
        result.a_filter.eval(0.86) >= 0.5,
        "推升配方应对 A 施加高通扫频"
    );
    assert!(
        result.b_filter.eval(0.0) <= -0.3,
        "推升配方应对 B 施加低通渐开"
    );
}

#[test]
fn auto_selects_wash_with_echo_on_high_energy_tempo_jump() {
    let mut a = mock_track(92.0, 200.0, -10.0, 0.5);
    let b = mock_track(128.0, 200.0, -10.0, 0.5);
    // 保持尾奏高能量，触发硬切并进入回声切配方。
    a.bar_energy.fill([200, 190, 185]);
    let prefs = AutoMixPrefs {
        enabled: true,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.style, MixStyle::Wash);
    assert!(!result.a_echo_send.is_empty(), "回声切必须配置回声发送曲线");
    assert!(result.echo_delay_secs >= 0.18 && result.echo_feedback > 0.4);
    assert!(result.a_filter.eval(0.36) > 0.3);
}

#[test]
fn explicit_style_preference_overrides_auto_selection() {
    let a = mock_track(128.0, 200.0, -10.0, 0.5);
    let b = mock_track(128.0, 200.0, -10.0, 0.5);
    let prefs = AutoMixPrefs {
        enabled: true,
        style: StylePreference::Rise,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.style, MixStyle::Rise);
    assert!(!result.a_filter.is_empty());
}

#[test]
fn joint_scoring_avoids_vocal_clash_and_lands_before_b_vocal_entry() {
    let mut a = mock_track(128.0, 200.0, -10.0, 0.5);
    let mut b = mock_track(128.0, 200.0, -10.0, 0.5);
    let bar_secs_a = a.bar_period();
    let bar_secs_b = b.bar_period();
    let count_a = a.bar_count();
    let count_b = b.bar_count();

    // A 在倒数第 24..12 小节仍在唱副歌，最后 12 小节为纯器乐尾奏。
    let mut vocal_a = vec![220u8; count_a];
    for v in vocal_a.iter_mut().skip(count_a.saturating_sub(12)) {
        *v = 10;
    }
    a.bar_vocal = vocal_a;
    a.vocal_end = a
        .bar_time(count_a.saturating_sub(12))
        .unwrap_or(a.outro_start);

    // B 前 16 小节为器乐前奏，第 16 小节进入主唱。
    let mut vocal_b = vec![230u8; count_b];
    for v in vocal_b.iter_mut().take(16) {
        *v = 10;
    }
    b.bar_vocal = vocal_b;
    b.vocal_start = b.bar_time(16).unwrap_or(16.0 * bar_secs_b);

    let prefs = AutoMixPrefs {
        enabled: true,
        trim: TrimLevel::Medium,
        length: TransitionLength::Medium,
        ..AutoMixPrefs::default()
    };
    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::BeatMatched);
    assert!(
        result.out_start.as_secs_f32() >= a.vocal_end - bar_secs_a * 0.6,
        "出点应避开 A 的人声段，vocal_end={:.2}，实测 {:?}",
        a.vocal_end,
        result.out_start
    );
    let b_end = result.in_start.as_secs_f32() + result.overlap_duration().as_secs_f32();
    assert!(
        (b_end - b.vocal_start).abs() <= bar_secs_b * 1.2,
        "B 入点应反推使主唱起点 ({:.2}) 落于过渡结束处 ({b_end:.2})",
        b.vocal_start
    );
}

#[test]
fn heavy_vocal_clash_with_key_mismatch_prefers_wash() {
    let mut a = mock_track(90.0, 200.0, -10.0, 0.5);
    let mut b = mock_track(90.0, 200.0, -10.0, 0.5);
    // 双曲全程高人声，且调性完全不兼容（8B 对 2B）。
    a.bar_vocal = vec![240; a.bar_count()];
    b.bar_vocal = vec![240; b.bar_count()];
    a.vocal_end = a.duration;
    b.vocal_start = 0.0;
    b.key = Some(KeyInfo {
        tonic: 6,
        mode: MusicalMode::Major,
        camelot_num: 2,
        camelot_letter: 'B',
        confidence: 0.9,
    });

    let prefs = AutoMixPrefs {
        enabled: true,
        ..AutoMixPrefs::default()
    };
    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(
        result.style,
        MixStyle::Wash,
        "重度人声冲突叠加调性反差时应自动选择回声切"
    );
    assert_eq!(result.kind, MixKind::BarCrossfade);
    assert!((result.overlap_duration().as_secs_f32() - a.bar_period()).abs() < 0.01);
    let start = result.out_start.as_secs_f32();
    assert!((start - a.snap_to_grid(start, false)).abs() < 0.01);
}

#[test]
fn overlapping_vocals_with_uncertain_key_use_vocal_handoff() {
    let mut a = mock_track(120.0, 200.0, -10.0, 0.5);
    let mut b = mock_track(120.0, 200.0, -10.0, 0.5);
    a.bar_vocal = vec![225; a.bar_count()];
    b.bar_vocal = vec![225; b.bar_count()];
    b.key = Some(KeyInfo {
        tonic: 6,
        mode: MusicalMode::Major,
        camelot_num: 2,
        camelot_letter: 'B',
        confidence: 0.20,
    });
    let prefs = AutoMixPrefs::default();
    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.style, MixStyle::VocalHandoff);
    assert!(result.a_echo_send.is_empty());
    assert!(result.b_gain.eval(0.25) < 0.22);
    assert!(result.a_gain.eval(0.75) < 0.22);
    assert!(result.a_mid_db.eval(0.65) <= -12.0);
    assert!(result.b_mid_db.eval(0.35) <= -12.0);
    assert_eq!(result.a_gain.eval(0.0), 1.0);
    assert_eq!(result.b_gain.eval(1.0), 1.0);
}

#[test]
fn bass_handoff_uses_an_interior_downbeat_on_an_odd_bar_overlap() {
    let mut a = mock_track(120.0, 100.0, -10.0, 0.0);
    let mut b = mock_track(120.0, 200.0, -10.0, 0.0);
    a.bar_energy.fill([235, 170, 140]);
    b.bar_energy.fill([235, 170, 140]);
    let ctx = PlanContext {
        current_position: Duration::from_millis(90_750),
        ..PlanContext::default()
    };
    let mut prefs = AutoMixPrefs::default();
    let result = plan(&a, &b, &prefs, None, ctx);
    assert_eq!(result.style, MixStyle::BassHandoff);
    assert_eq!(result.overlap_duration(), Duration::from_secs(6));
    let center = result.a_low_db.points()[2].t;
    assert!((center - 0.5).abs() > 0.1);
    let handoff = result.out_start.as_secs_f32() + center * 6.0;
    assert!((handoff - a.snap_to_grid(handoff, false)).abs() < 0.001);
    assert_eq!(result.a_low_db.eval(center), -1.5);
    assert_eq!(result.b_low_db.eval(center), -1.5);
    assert_eq!(result.a_low_db.eval(0.0), 0.0);
    assert_eq!(result.b_low_db.eval(1.0), 0.0);

    prefs.low_swap = false;
    assert_eq!(plan(&a, &b, &prefs, None, ctx).style, MixStyle::Blend);
    prefs.style = StylePreference::BassHandoff;
    let fixed = plan(&a, &b, &prefs, None, ctx);
    assert_eq!(fixed.style, MixStyle::BassHandoff);
    assert!(fixed.a_low_db.is_empty() && fixed.b_low_db.is_empty());
}

#[test]
fn short_wash_fits_echo_in_the_overlap_and_clears_it_when_recipe_changes() {
    let a = mock_track(90.0, 200.0, -10.0, 0.0);
    let b = mock_track(120.0, 200.0, -10.0, 0.0);
    let mut mix = MixPlan {
        kind: MixKind::Crossfade,
        out_end: Duration::from_millis(400),
        ..MixPlan::default()
    };
    let prefs = AutoMixPrefs::default();
    apply_style_recipe(&mut mix, MixStyle::Wash, &a, &b, &prefs);
    assert!(!mix.a_echo_send.is_empty());
    assert!((mix.echo_delay_secs - 0.12).abs() < 0.001);
    assert!(mix.echo_feedback < 0.5);

    apply_style_recipe(&mut mix, MixStyle::VocalHandoff, &a, &b, &prefs);
    assert!(mix.a_echo_send.is_empty());
    assert_eq!(mix.echo_delay_secs, 0.0);
    assert_eq!(mix.echo_feedback, 0.0);
    assert!(mix.a_filter.is_empty());
    assert_eq!(mix.out_end, Duration::from_millis(400));
}

#[test]
fn instrumental_downbeat_can_win_over_a_vocal_phrase_boundary() {
    let mut a = mock_track(120.0, 200.0, -10.0, 2.0);
    let mut b = mock_track(120.0, 200.0, -10.0, 0.0);
    a.outro_start = 170.0;
    a.bar_vocal = vec![0; a.bar_count()];
    a.bar_vocal[88..92].fill(240);
    a.bar_vocal[96..].fill(240);
    a.vocal_end = 198.0;
    b.bar_vocal = vec![240; b.bar_count()];
    let prefs = AutoMixPrefs {
        trim: TrimLevel::Off,
        length: TransitionLength::Short,
        ..AutoMixPrefs::default()
    };

    let result = plan(&a, &b, &prefs, None, PlanContext::default());
    assert_eq!(result.kind, MixKind::BeatMatched);
    assert_eq!(result.out_start, Duration::from_secs(184));
    assert_eq!(result.out_end, Duration::from_secs(192));
}
