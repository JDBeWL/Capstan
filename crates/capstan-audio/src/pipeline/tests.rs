use super::*;
use crate::stream::MemPcmStream;

const SOURCE_RATE: u32 = 8_000;
const FADE_FRAMES: usize = SOURCE_RATE as usize * 60 / 1000;

fn wav(dir: &tempfile::TempDir, channels: u16, frames: usize) -> PathBuf {
    const BITS: u16 = 16;
    let block_align = channels * BITS / 8;
    let data_len = (frames * channels as usize * 2) as u32;

    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&SOURCE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SOURCE_RATE * u32::from(block_align)).to_le_bytes());
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&BITS.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());

    let level = |channel: usize| [0.5_f32, 0.25, 0.2, 0.9, 0.1, 0.2][channel % 6];
    for _ in 0..frames {
        for channel in 0..channels as usize {
            let value = level(channel).clamp(-1.0, 1.0);
            let quantized = (value * 32_767.0).round() as i16;
            bytes.extend_from_slice(&quantized.to_le_bytes());
        }
    }

    let path = dir.path().join(format!("{channels}ch.wav"));
    std::fs::write(&path, bytes).expect("写入测试 WAV 失败");
    path
}

fn drain(mut source: Box<dyn PcmStream>) -> Vec<f32> {
    let mut out = Vec::new();
    let mut buf = [0.0f32; 4096];
    loop {
        let n = source.read_interleaved(&mut buf);
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    out
}

#[test]
fn a_matching_layout_passes_through_untouched() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let path = wav(&dir, 2, 2_000);
    let format = OutputFormat::new(SOURCE_RATE, 2);

    let decoder = TrackDecoder::open(&path).expect("打开");
    let (segment, duration) =
        MixPipeline::build_segment(format, decoder, Duration::ZERO, false).expect("构建链路");
    assert!((duration.as_secs_f64() - 0.25).abs() < 0.01, "{duration:?}");

    let samples = drain(MixPipeline::shape_output(segment, format, true));
    assert_eq!(samples.len(), 4_000, "同格式不该增减样本");

    for (index, sample) in samples.iter().enumerate().skip(FADE_FRAMES * 2) {
        let wanted = if index % 2 == 0 { 0.5 } else { 0.25 };
        assert!(
            (sample - wanted).abs() < 2e-3,
            "第 {index} 个样本 = {sample}，期望约 {wanted}"
        );
    }
}

#[test]
fn surround_is_downmixed_to_the_device_channel_count() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let path = wav(&dir, 6, 2_000);
    let format = OutputFormat::new(SOURCE_RATE, 2);

    let decoder = TrackDecoder::open(&path).expect("打开");
    let (segment, _) =
        MixPipeline::build_segment(format, decoder, Duration::ZERO, false).expect("构建链路");
    let samples = drain(MixPipeline::shape_output(segment, format, true));
    assert_eq!(samples.len(), 4_000, "6 声道应当被压成 2 声道");

    let expected_left = (0.5 + 0.2 * 0.707 + 0.1 * 0.707) * 0.707;
    let expected_right = (0.25 + 0.2 * 0.707 + 0.2 * 0.707) * 0.707;
    for (index, sample) in samples.iter().enumerate().skip(FADE_FRAMES * 2) {
        let wanted = if index % 2 == 0 {
            expected_left
        } else {
            expected_right
        };
        assert!(
            (sample - wanted).abs() < 3e-3,
            "第 {index} 个样本 = {sample}，期望约 {wanted}"
        );
    }
}

#[test]
fn a_preloaded_next_track_joins_without_a_fade_or_gap() {
    let first_dir = tempfile::tempdir().expect("创建临时目录失败");
    let second_dir = tempfile::tempdir().expect("创建临时目录失败");
    let first = wav(&first_dir, 2, 4_000);
    let second = wav(&second_dir, 2, 4_000);
    let format = OutputFormat::new(SOURCE_RATE, 2);

    let slot = new_slot();
    let state = Arc::new(GaplessState::default());
    let (seg_a, _) = MixPipeline::build_segment(
        format,
        TrackDecoder::open(&first).expect("a"),
        Duration::ZERO,
        false,
    )
    .expect("a");
    let (seg_b, _) = MixPipeline::build_segment(
        format,
        TrackDecoder::open(&second).expect("b"),
        Duration::ZERO,
        false,
    )
    .expect("b");
    *slot.lock().expect("槽位锁") = Some(Segment::new(seg_b));

    let chained = GaplessSource::new(
        seg_a,
        slot,
        Arc::clone(&state),
        sample_rate(SOURCE_RATE),
        channel_count(2),
    );
    let samples = drain(MixPipeline::shape_output(Box::new(chained), format, true));
    assert_eq!(samples.len(), 16_000, "两段都应当完整交出");

    let boundary = 8_000;
    for (index, sample) in samples.iter().enumerate().skip(boundary - 200).take(400) {
        let wanted = if index % 2 == 0 { 0.5 } else { 0.25 };
        assert!(
            (sample - wanted).abs() < 2e-3,
            "第 {index} 个样本 = {sample}，边界出现静音或淡入凹陷"
        );
    }
    assert_eq!(state.segment_seq(), 1, "边界计数应当前进一次");
}

#[test]
fn the_chain_resamples_to_the_device_rate_with_rubato() {
    const FRAMES: usize = 4_000;
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let path = wav(&dir, 2, FRAMES);
    let format = OutputFormat::new(48_000, 2);

    let decoder = TrackDecoder::open(&path).expect("打开");
    let (segment, _) =
        MixPipeline::build_segment(format, decoder, Duration::ZERO, false).expect("构建链路");
    let samples = drain(MixPipeline::shape_output(segment, format, true));

    let expected = FRAMES * 2 * 6;
    let ratio = samples.len() as f64 / expected as f64;
    assert!(
        (ratio - 1.0).abs() < 0.01,
        "解出 {} 个样本，期望约 {expected} 个",
        samples.len()
    );

    // 跳过 sinc 启动与淡入窗，稳态值应逼近原始直流。
    let fade_samples = 48_000 / 1000 * 80 * 2;
    for (index, sample) in samples
        .iter()
        .enumerate()
        .skip(fade_samples)
        .take(samples.len().saturating_sub(fade_samples + 4096))
    {
        let wanted = if index % 2 == 0 { 0.5 } else { 0.25 };
        assert!(
            (sample - wanted).abs() < 5e-3,
            "第 {index} 个样本 = {sample}，期望约 {wanted}"
        );
    }
}

#[test]
fn expired_mix_plan_degrades_to_gapless() {
    let plan = MixPlan {
        kind: MixKind::BeatMatched,
        out_start: Duration::from_secs(10),
        out_end: Duration::from_secs(18),
        in_start: Duration::from_secs(4),
        a_gain: crate::mix::Automation::preset_out(crate::mix::CurvePreset::EqualPower),
        b_gain: crate::mix::Automation::preset_in(crate::mix::CurvePreset::EqualPower),
        ..MixPlan::default()
    };
    assert!(
        resolve_effective_plan(
            Some(&plan),
            Duration::from_secs(8),
            Some(Duration::from_secs(3))
        )
        .is_none(),
        "剩余提前量不足 3 秒时必须退回无缝"
    );
    assert!(
        resolve_effective_plan(
            Some(&plan),
            Duration::from_secs(5),
            Some(Duration::from_secs(3))
        )
        .is_some(),
        "剩余提前量充裕时保留混音计划"
    );
}

#[test]
fn mixed_segment_starts_at_in_start_and_crossfades_wav_files() {
    let first_dir = tempfile::tempdir().expect("临时目录");
    let second_dir = tempfile::tempdir().expect("临时目录");
    let first = wav(&first_dir, 2, 8_000);
    let second = wav(&second_dir, 2, 8_000);
    let format = OutputFormat::new(SOURCE_RATE, 2);

    let slot = new_slot();
    let state = Arc::new(GaplessState::default());
    let (seg_a, _) = MixPipeline::build_segment(
        format,
        TrackDecoder::open(&first).expect("a"),
        Duration::ZERO,
        false,
    )
    .expect("a");
    let plan = MixPlan {
        kind: MixKind::Crossfade,
        out_start: Duration::from_millis(400),
        out_end: Duration::from_millis(600),
        in_start: Duration::from_millis(200),
        a_gain: crate::mix::Automation::preset_out(crate::mix::CurvePreset::Linear),
        b_gain: crate::mix::Automation::preset_in(crate::mix::CurvePreset::Linear),
        ..MixPlan::default()
    };
    let (seg_b, _) = MixPipeline::build_segment(
        format,
        TrackDecoder::open(&second).expect("b"),
        plan.in_start,
        false,
    )
    .expect("b");
    let compiled = CompiledMix::compile(&plan, Duration::ZERO, SOURCE_RATE).unwrap();
    *slot.lock().expect("槽位锁") = Some(Segment::with_mix(seg_b, compiled));

    let chained = GaplessSource::new(
        seg_a,
        slot,
        Arc::clone(&state),
        sample_rate(SOURCE_RATE),
        channel_count(2),
    );
    let samples = drain(MixPipeline::shape_output(Box::new(chained), format, true));
    let expected = 9_600 * 2;
    assert!(
        samples.len().abs_diff(expected) <= 64,
        "带裁剪与入点的双轨总长度应约 {expected} 样本，实测 {}",
        samples.len()
    );
    assert_eq!(state.segment_seq(), 1, "应当触发一次换段");
}

#[test]
fn direct_shape_output_is_bit_exact() {
    let input = vec![0.25f32, -0.5, 0.75, -1.0];
    let src: Box<dyn PcmStream> = Box::new(MemPcmStream::new(
        channel_count(2),
        sample_rate(48_000),
        input.clone(),
    ));
    let out = drain(MixPipeline::shape_output(
        src,
        OutputFormat::new(48_000, 2),
        false,
    ));
    assert_eq!(out, input);
}
