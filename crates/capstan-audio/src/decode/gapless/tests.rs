use super::*;
use crate::mix::{Automation, CurvePreset, MixKind, MixPlan};
use crate::stream::{MemPcmStream, channel_count, sample_rate};
use std::sync::atomic::AtomicBool;

fn rate() -> SampleRate {
    sample_rate(48_000)
}

fn channels() -> ChannelCount {
    channel_count(2)
}

fn constant(value: f32, samples: usize) -> Box<dyn PcmStream> {
    Box::new(MemPcmStream::new(channels(), rate(), vec![value; samples]))
}

fn chain(current: Box<dyn PcmStream>, slot: NextSlot, state: Arc<GaplessState>) -> GaplessSource {
    GaplessSource::new(current, slot, state, rate(), channels())
}

#[test]
fn mix_progress_tracks_the_overlap_window() {
    let state = GaplessState::default();
    state.mixing.store(true, Ordering::Release);
    state.mix_start.store(1000, Ordering::Release);
    state.mix_end.store(3000, Ordering::Release);
    state.samples.store(1500, Ordering::Relaxed);
    assert!((state.mix_progress() - 0.25).abs() < 1e-6);
    state.samples.store(5000, Ordering::Relaxed);
    assert_eq!(state.mix_progress(), 1.0);
    state.mixing.store(false, Ordering::Release);
    assert_eq!(state.mix_progress(), 0.0);
}

#[test]
fn segments_join_without_inserted_samples() {
    let slot = new_slot();
    let state = Arc::new(GaplessState::default());
    *slot.lock().unwrap() = Some(Segment::new(constant(0.5, 1024)));

    let mut source = chain(constant(0.25, 1024), Arc::clone(&slot), Arc::clone(&state));
    let out: Vec<f32> = source.by_ref().take(2048).collect();

    assert_eq!(out.len(), 2048, "两段应当完整衔接");
    assert!(out[..1024].iter().all(|s| *s == 0.25));
    assert!(out[1024..].iter().all(|s| *s == 0.5), "边界不得插入零样本");
    assert_eq!(state.segment_seq(), 1, "跨过一次边界");
    assert_eq!(
        state.segment_start(),
        1024,
        "第二段从累计第 1024 个样本起算"
    );
}

#[test]
fn preloaded_segment_can_be_replaced_before_the_boundary() {
    let slot = new_slot();
    let state = Arc::new(GaplessState::default());
    *slot.lock().unwrap() = Some(Segment::new(constant(0.25, 1024)));

    let mut source = chain(constant(0.5, 1024), Arc::clone(&slot), Arc::clone(&state));
    assert!(source.by_ref().take(512).all(|s| s == 0.5));

    *slot.lock().unwrap() = Some(Segment::new(constant(0.75, 1024)));
    let out: Vec<f32> = source.by_ref().take(1536).collect();

    assert!(out[..512].iter().all(|s| *s == 0.5), "当前段不能被改写");
    assert!(
        out[512..].iter().all(|s| *s == 0.75),
        "边界之后应当播替换后的下一段"
    );
}

#[test]
fn no_next_segment_ends_the_chain() {
    let state = Arc::new(GaplessState::default());
    let mut source = chain(constant(0.5, 1024), new_slot(), Arc::clone(&state));

    let out: Vec<f32> = source.by_ref().collect();
    assert_eq!(out.len(), 1024);
    assert_eq!(state.segment_seq(), 0, "没跨段");
    assert_eq!(state.segment_start(), 0);
}

#[test]
fn segment_position_restarts_at_each_boundary() {
    let slot = new_slot();
    *slot.lock().unwrap() = Some(Segment::new(constant(0.5, 4096)));
    let state = Arc::new(GaplessState::default());
    let mut source = chain(constant(0.25, 1024), slot, Arc::clone(&state));

    let first: Vec<f32> = source.by_ref().take(1024).collect();
    assert_eq!(first.len(), 1024);
    assert_eq!(
        state.segment_position(48_000, 2),
        Duration::from_secs_f64(1024.0 / 96_000.0),
        "第一段的已播时长"
    );

    let _: Vec<f32> = source.by_ref().take(1024).collect();
    assert_eq!(
        state.segment_position(48_000, 2),
        Duration::from_secs_f64(1024.0 / 96_000.0),
        "换段后进度要从新段起点算"
    );
}

/// 验证双轨叠加；起点前全为 A，叠加期间逐帧吻合 `A·gA + B·gB`，终点后丢弃 A 且全为 B。
#[test]
fn mix_overlaps_two_sources_follows_curves_and_drops_trimmed_a() {
    struct TrackDrop {
        left: usize,
        value: f32,
        dropped: Arc<AtomicBool>,
    }
    impl Iterator for TrackDrop {
        type Item = f32;
        fn next(&mut self) -> Option<f32> {
            if self.left == 0 {
                None
            } else {
                self.left -= 1;
                Some(self.value)
            }
        }
    }
    impl Drop for TrackDrop {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }
    impl PcmStream for TrackDrop {
        fn channels(&self) -> ChannelCount {
            channels()
        }
        fn sample_rate(&self) -> SampleRate {
            rate()
        }
        fn total_duration(&self) -> Option<Duration> {
            None
        }
    }

    let a_dropped = Arc::new(AtomicBool::new(false));
    // 采样率 1000 Hz 立体声方便逐帧核算，A 共 500 帧（被裁掉最后 200 帧），B 共 400 帧。
    let sr = sample_rate(1000);
    let src_a = TrackDrop {
        left: 500 * 2,
        value: 0.5,
        dropped: Arc::clone(&a_dropped),
    };
    let src_b = Box::new(MemPcmStream::new(channels(), sr, vec![0.25_f32; 400 * 2]));

    let plan = MixPlan {
        kind: MixKind::Crossfade,
        out_start: Duration::from_millis(100), // 100 帧
        out_end: Duration::from_millis(300),   // 200 帧重叠
        in_start: Duration::ZERO,
        a_gain: Automation::preset_out(CurvePreset::Linear),
        b_gain: Automation::preset_in(CurvePreset::Linear),
        ..MixPlan::default()
    };
    let compiled = CompiledMix::compile(&plan, Duration::ZERO, 1000).unwrap();
    assert_eq!(compiled.start_frame, 100);
    assert_eq!(compiled.length_frames, 200);

    let slot = new_slot();
    *slot.lock().unwrap() = Some(Segment::with_mix(src_b, compiled));
    let state = Arc::new(GaplessState::default());

    let mut source = GaplessSource::new(Box::new(src_a), slot, Arc::clone(&state), sr, channels());

    // 前 100 帧（200 样本）全为 A = 0.5，尚未跨段。
    let pre: Vec<f32> = source.by_ref().take(100 * 2).collect();
    assert!(pre.iter().all(|&s| (s - 0.5).abs() < 1e-6));
    assert_eq!(state.segment_seq(), 0);
    assert!(!state.is_mixing());

    // 中间 200 帧（400 样本）处于重叠期。
    let first_mix = source.next().unwrap();
    assert_eq!(state.segment_seq(), 1, "过渡开始即应上报段边界");
    assert_eq!(state.segment_start(), 200);
    assert!(state.is_mixing(), "过渡期间 mixing 标志应为真");

    let mut mid = Vec::with_capacity(400);
    mid.push(first_mix);
    mid.extend(source.by_ref().take(399));

    // 逐帧检查与线性混合公式 0.5*(1-t) + 0.25*t 一致。
    for frame in 0..200 {
        let progress = frame as f32 / 200.0;
        let expected = 0.5 * (1.0 - progress) + 0.25 * progress;
        let left = mid[frame * 2];
        let right = mid[frame * 2 + 1];
        assert!(
            (left - expected).abs() < 1e-3 && (right - expected).abs() < 1e-3,
            "第 {frame} 帧：期望 {expected:.4}，实际 ({left:.4}, {right:.4})"
        );
    }

    // 重叠结束，A 应当已被丢弃（裁剪了剩余 200 帧），此后全为 B = 0.25。
    assert!(!state.is_mixing(), "过渡结束后 mixing 标志应复原");
    assert!(
        a_dropped.load(Ordering::SeqCst),
        "过渡结束必须丢弃被裁剪的 A"
    );

    let tail: Vec<f32> = source.collect();
    assert_eq!(tail.len(), 200 * 2, "B 剩余 200 帧应当完整播出");
    assert!(tail.iter().all(|&s| (s - 0.25).abs() < 1e-6));
}

#[test]
fn early_exhaustion_of_a_during_overlap_continues_b_cleanly() {
    let sr = sample_rate(1000);
    // A 只有 150 帧，但计划在 100..300 帧重叠，A 会在重叠一半时耗尽。
    let a = Box::new(MemPcmStream::new(channels(), sr, vec![0.5_f32; 150 * 2]));
    let b = Box::new(MemPcmStream::new(channels(), sr, vec![0.4_f32; 300 * 2]));
    let plan = MixPlan {
        kind: MixKind::Crossfade,
        out_start: Duration::from_millis(100),
        out_end: Duration::from_millis(300),
        in_start: Duration::ZERO,
        a_gain: Automation::preset_out(CurvePreset::Linear),
        b_gain: Automation::preset_in(CurvePreset::Linear),
        ..MixPlan::default()
    };
    let compiled = CompiledMix::compile(&plan, Duration::ZERO, 1000).unwrap();

    let slot = new_slot();
    *slot.lock().unwrap() = Some(Segment::with_mix(b, compiled));
    let state = Arc::new(GaplessState::default());
    let source = GaplessSource::new(a, slot, state, sr, channels());

    let out: Vec<f32> = source.collect();
    // 100 帧纯 A + 300 帧 B（其中前 200 帧为重叠期） = 400 帧。
    assert_eq!(out.len(), 400 * 2);
    // 最后 100 帧全为 B = 0.4。
    assert!(out[300 * 2..].iter().all(|&s| (s - 0.4).abs() < 1e-6));
}

#[test]
fn echo_out_keeps_ringing_after_dry_a_cuts_and_soft_limiter_prevents_clipping() {
    let sr = sample_rate(8_000);
    let frames = 4_000_usize; // 0.5 秒
    // A 轨输出 1 kHz 正弦波，B 轨为静音，验证干声切零后回声仍在重叠尾段延续。
    let mut samples_a = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let v = (std::f32::consts::TAU * 1_000.0 * i as f32 / 8_000.0).sin() * 0.8;
        samples_a.push(v);
        samples_a.push(v);
    }
    let a = Box::new(MemPcmStream::new(channels(), sr, samples_a));
    let b = Box::new(MemPcmStream::new(channels(), sr, vec![0.0_f32; frames * 2]));

    let plan = MixPlan {
        kind: MixKind::Cut,
        out_start: Duration::ZERO,
        out_end: Duration::from_millis(400),
        in_start: Duration::ZERO,
        a_gain: Automation::ramp(0.15, 1.0, 0.25, 0.0),
        b_gain: Automation::flat(1.0),
        a_echo_send: Automation::pulse(0.0, 0.05, 0.20, 0.25, 0.9),
        echo_delay_secs: 0.10,
        echo_feedback: 0.60,
        ..MixPlan::default()
    };
    let compiled = CompiledMix::compile(&plan, Duration::ZERO, 8_000).unwrap();
    let slot = new_slot();
    *slot.lock().unwrap() = Some(Segment::with_mix(b, compiled));
    let source = GaplessSource::new(a, slot, Arc::new(GaplessState::default()), sr, channels());
    let out: Vec<f32> = source.collect();

    // t ∈ [0.35, 0.80] 区间 A 干声已归零且 B 为静音，此时只剩回声散尾，峰值应显著非零。
    let tail_peak = out[1_200 * 2..2_600 * 2]
        .iter()
        .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    assert!(
        tail_peak > 0.1,
        "干声切零后应能听到回声散尾，实测 {tail_peak}"
    );

    // 验证两首满幅轨叠加时软限幅把峰值压在 1.0 以内，避免削波。
    let hot_a = Box::new(MemPcmStream::new(channels(), sr, vec![0.9_f32; 800 * 2]));
    let hot_b = Box::new(MemPcmStream::new(channels(), sr, vec![0.9_f32; 800 * 2]));
    let hot_plan = MixPlan {
        kind: MixKind::Crossfade,
        out_start: Duration::ZERO,
        out_end: Duration::from_millis(100),
        in_start: Duration::ZERO,
        a_gain: Automation::flat(1.0),
        b_gain: Automation::flat(1.0),
        ..MixPlan::default()
    };
    let hot_compiled = CompiledMix::compile(&hot_plan, Duration::ZERO, 8_000).unwrap();
    let hot_slot = new_slot();
    *hot_slot.lock().unwrap() = Some(Segment::with_mix(hot_b, hot_compiled));
    let hot_source = GaplessSource::new(
        hot_a,
        hot_slot,
        Arc::new(GaplessState::default()),
        sr,
        channels(),
    );
    let hot_peak = hot_source.fold(0.0_f32, |acc, s| acc.max(s.abs()));
    assert!(
        hot_peak <= 0.99,
        "双轨满幅叠加必须被软限幅压在 1.0 以内，实测 {hot_peak}"
    );
}

#[test]
fn tempo_stretched_overlap_releases_back_to_direct_b_and_finishes_cleanly() {
    let sr = sample_rate(8_000);
    // A 共 0.5 秒（4000 帧），B 共 1.0 秒（8000 帧）；0.1s..0.4s 重叠，
    // B 以 0.94× 拉伸并在结束后 0.2s 内滑回原速。
    let a = Box::new(MemPcmStream::new(channels(), sr, vec![0.3_f32; 4_000 * 2]));
    let mut samples_b = Vec::with_capacity(8_000 * 2);
    for i in 0..8_000 {
        let v = (std::f32::consts::TAU * 440.0 * i as f32 / 8_000.0).sin() * 0.5;
        samples_b.push(v);
        samples_b.push(v);
    }
    let b = Box::new(MemPcmStream::new(channels(), sr, samples_b));

    let plan = MixPlan {
        kind: MixKind::BeatMatched,
        out_start: Duration::from_millis(100),
        out_end: Duration::from_millis(400),
        in_start: Duration::ZERO,
        a_gain: Automation::preset_out(CurvePreset::EqualPower),
        b_gain: Automation::preset_in(CurvePreset::EqualPower),
        tempo_mode: TempoMode::PitchPreserving,
        b_tempo_ratio: 0.94,
        b_tempo_release: Duration::from_millis(200),
        ..MixPlan::default()
    };
    let compiled = CompiledMix::compile(&plan, Duration::ZERO, 8_000).unwrap();
    let slot = new_slot();
    *slot.lock().unwrap() = Some(Segment::with_mix(b, compiled));
    let state = Arc::new(GaplessState::default());
    let mut source = GaplessSource::new(a, slot, Arc::clone(&state), sr, channels());

    let out: Vec<f32> = source.by_ref().collect();
    assert_eq!(state.segment_seq(), 1, "应当正常跨段一次");
    assert!(!state.is_mixing(), "播完后混音标志必须复位");
    assert!(
        matches!(source.current, TrackSource::Direct(_)),
        "回速结束后必须解包回零开销直出音源"
    );
    // 0.1s A + ~1.02s 拉伸后的 B ≈ 9000 帧（18000 样本）。
    let expected_samples = 18_000_usize;
    assert!(
        out.len().abs_diff(expected_samples) < 1_600,
        "带拉伸与回速的总样本数应接近 {expected_samples}，实测 {}",
        out.len()
    );
    assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
}
