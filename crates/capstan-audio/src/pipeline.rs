//! 共享输出与独占输出共用的非实时混音推流管线。
//! 统一维护当前曲目、预载槽位、在途段元信息、混音进度窗口、重采样与声道转换，
//! 输出端（共享 `cpal` 回调或独占 WASAPI 渲染线程）只需从无锁 [`SampleRing`] 消费样本。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::backend::BackendNotice;
use crate::decode::{
    ChannelConvertSource, GainControl, GainRamp, GaplessSource, GaplessState, LfeConfig,
    LockFreeSource, NextSlot, RubatoResampleSource, Segment, SoftClip, TrackDecoder, WhenEmpty,
    new_slot,
};
use crate::error::Result;
use crate::mix::{CompiledMix, MixKind, MixPlan, NextTrack};
use crate::push::{self, PushThread};
use crate::ring::{RingReader, SampleRing};
use crate::stream::{PcmStream, channel_count, sample_rate};

/// 混音链起播淡入时长，抹平接缝爆音。
pub const MIX_FADE: Duration = Duration::from_millis(60);

/// 输出流格式（采样率与声道数）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl OutputFormat {
    pub const fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            sample_rate,
            channels,
        }
    }

    pub const fn samples_per_second(self) -> u64 {
        self.sample_rate as u64
            * (if self.channels == 0 {
                1
            } else {
                self.channels as u64
            })
    }
}

/// 推流世代同步原语，在 [`MixPipeline`] 与实时输出端之间共享。
/// 完工标志携带世代号，换曲时上一代迟到的完工写入不会误标新一代。
#[derive(Clone, Debug)]
pub struct ProducerSync {
    epoch: Arc<AtomicU64>,
    done_epoch: Arc<AtomicU64>,
}

impl ProducerSync {
    pub fn new() -> Self {
        Self {
            epoch: Arc::new(AtomicU64::new(1)),
            done_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    /// 起一代新的推送线程，返回该代世代号。
    pub fn begin_producer(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// 交给推送线程的完工标志。
    pub fn done_flag(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.done_epoch)
    }

    /// 当前这一代推送线程是否已把整首（含已无缝/混音衔接的后续段）写完。
    pub fn is_producer_done(&self) -> bool {
        self.done_epoch.load(Ordering::Acquire) == self.epoch.load(Ordering::Acquire)
    }
}

impl Default for ProducerSync {
    fn default() -> Self {
        Self::new()
    }
}

/// 已由异步加载器在后台线程打开、定位并预填的曲目。
pub struct PreparedTrack {
    pub path: PathBuf,
    pub decoder: TrackDecoder,
    pub duration: Duration,
    pub start: Duration,
}

/// 已由异步加载器准备好的下一首预载载荷。
pub struct PreparedNext {
    pub next: NextTrack,
    pub decoder: TrackDecoder,
    pub duration: Duration,
    pub in_start: Duration,
}

/// 当前或排队中的曲目元信息。
#[derive(Clone, Debug)]
pub struct LoadedTrack {
    pub path: PathBuf,
    pub duration: Duration,
    /// 当前段的起始媒体位置（加载为 0，seek 或入点混音为目标秒数）。
    pub base: Duration,
    pub playing: bool,
}

#[derive(Clone)]
struct Chain {
    state: Arc<GaplessState>,
    next: NextSlot,
}

struct QueuedNext {
    loaded: LoadedTrack,
    key: (PathBuf, Option<u64>),
}

/// 共享与独占共用的非实时音频混音推流控制器。
pub struct MixPipeline {
    ring: Arc<SampleRing>,
    sync: ProducerSync,
    push: Option<PushThread>,
    current: Option<LoadedTrack>,
    auto_mix: bool,
    /// 共享模式恒为 `true`（关闭自动混音时仍支持无缝预载）；
    /// 独占模式为 `false`（关闭自动混音时保持纯净单段位完美直出）。
    always_use_chain: bool,
    watermark_seconds: usize,
    min_lead: Duration,
    chain: Option<Chain>,
    queued_next: Option<QueuedNext>,
    in_flight: VecDeque<LoadedTrack>,
    consumed_seq: u64,
    segment_start_written: u64,
    active_mix_window: Option<(u64, u64)>,
    stopped: bool,
}

impl MixPipeline {
    /// 创建一条新管线，同时返回交给实时输出端的 [`RingReader`] 与 [`ProducerSync`]。
    pub fn new(
        always_use_chain: bool,
        watermark_seconds: usize,
        min_lead: Duration,
    ) -> (Self, RingReader, ProducerSync) {
        let (ring, _writer, reader) = SampleRing::new();
        let sync = ProducerSync::new();
        let pipeline = Self {
            ring,
            sync: sync.clone(),
            push: None,
            current: None,
            auto_mix: false,
            always_use_chain,
            watermark_seconds,
            min_lead,
            chain: None,
            queued_next: None,
            in_flight: VecDeque::new(),
            consumed_seq: 0,
            segment_start_written: 0,
            active_mix_window: None,
            stopped: false,
        };
        (pipeline, reader, sync)
    }

    /// 替换底层采样环与世代同步（用于共享模式平滑切设备时挂载新流）。
    /// 返回旧的推送线程，便于调用方随旧输出流一起淡出回收。
    pub fn replace_ring(
        &mut self,
        ring: Arc<SampleRing>,
        sync: ProducerSync,
    ) -> Option<PushThread> {
        self.ring = ring;
        self.sync = sync;
        self.push.take()
    }

    pub fn ring(&self) -> &Arc<SampleRing> {
        &self.ring
    }

    pub fn sync(&self) -> &ProducerSync {
        &self.sync
    }

    pub fn current(&self) -> Option<&LoadedTrack> {
        self.current.as_ref()
    }

    pub fn current_mut(&mut self) -> Option<&mut LoadedTrack> {
        self.current.as_mut()
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub fn set_stopped(&mut self, stopped: bool) {
        self.stopped = stopped;
    }

    pub fn auto_mix(&self) -> bool {
        self.auto_mix
    }

    pub fn set_auto_mix_flag(&mut self, enabled: bool) {
        self.auto_mix = enabled;
    }

    pub fn has_chain(&self) -> bool {
        self.chain.is_some()
    }

    pub fn has_queued_next(&self) -> bool {
        self.queued_next.is_some()
    }

    pub fn has_push(&self) -> bool {
        self.push.is_some()
    }

    pub fn min_lead(&self) -> Duration {
        self.min_lead
    }

    pub fn set_active_mix_window(&mut self, window: Option<(u64, u64)>) {
        self.active_mix_window = window;
    }

    /// 按目标格式构建单段音源（解码 → 按需 rubato sinc 重采样 → 声道对齐）。
    /// `prefilled` 为真表示解码器已完成 `seek` 与 `prefill`。
    pub fn build_segment(
        format: OutputFormat,
        mut decoder: TrackDecoder,
        start: Duration,
        prefilled: bool,
    ) -> Result<(Box<dyn PcmStream>, Duration)> {
        let duration = decoder.total_duration().unwrap_or(Duration::ZERO);
        if !prefilled && !start.is_zero() {
            decoder.seek(start)?;
        }
        let source_rate = decoder.sample_rate();

        let source = if prefilled {
            LockFreeSource::from_prefilled(decoder, WhenEmpty::Wait)?
        } else {
            LockFreeSource::new(decoder, WhenEmpty::Wait)?
        };

        let resampled: Box<dyn PcmStream> = if source_rate == format.sample_rate {
            Box::new(source)
        } else {
            Box::new(RubatoResampleSource::new(
                source,
                sample_rate(format.sample_rate),
            )?)
        };

        let converted = ChannelConvertSource::new(
            resampled,
            channel_count(format.channels),
            LfeConfig::default(),
        );
        Ok((Box::new(converted), duration))
    }

    /// 决定是否在推送链末端施加 60ms 增益斜坡与软削波。
    /// 独占模式单段直出（`use_chain == false`）保持样本完全未修改（位完美）。
    pub fn shape_output(
        source: Box<dyn PcmStream>,
        format: OutputFormat,
        use_chain: bool,
    ) -> Box<dyn PcmStream> {
        if use_chain {
            Box::new(SoftClip::new(GainRamp::new(
                source,
                MIX_FADE,
                format.sample_rate,
                format.channels,
                Arc::new(GainControl::new()),
            )))
        } else {
            source
        }
    }

    /// 准备并切换到一条新链路。先在旧推送继续运行时建完解码/重采样/混音链，
    /// 全部就绪后一次性停止旧推送、作废环、调用 `before_push` 通知输出端归零并启动新推送。
    pub fn rebuild_with_next<F>(
        &mut self,
        format: OutputFormat,
        decoder: TrackDecoder,
        prefilled: bool,
        path: &Path,
        start: Duration,
        autoplay: bool,
        preinstalled: Option<(Segment, LoadedTrack)>,
        before_push: F,
    ) -> Result<Duration>
    where
        F: FnOnce(),
    {
        let (segment, duration) = Self::build_segment(format, decoder, start, prefilled)?;
        let use_chain = self.always_use_chain || self.auto_mix || preinstalled.is_some();

        let (chain, queued_next, chained_source): (
            Option<Chain>,
            Option<QueuedNext>,
            Box<dyn PcmStream>,
        ) = if use_chain {
            let slot = new_slot();
            let state = Arc::new(GaplessState::default());
            let queued = if let Some((seg, next_loaded)) = preinstalled {
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(seg);
                }
                let key = (next_loaded.path.clone(), None);
                Some(QueuedNext {
                    loaded: next_loaded,
                    key,
                })
            } else {
                None
            };
            let source = GaplessSource::new(
                segment,
                Arc::clone(&slot),
                Arc::clone(&state),
                sample_rate(format.sample_rate),
                channel_count(format.channels),
            );
            (Some(Chain { state, next: slot }), queued, Box::new(source))
        } else {
            (None, None, segment)
        };

        let source = Self::shape_output(chained_source, format, use_chain);

        self.stop_push();
        self.ring.invalidate();
        let generation = self.sync.begin_producer();
        before_push();

        self.push = Some(push::spawn_stream(
            source,
            SampleRing::writer(&self.ring),
            format.sample_rate,
            format.channels,
            self.watermark_seconds,
            self.sync.done_flag(),
            generation,
        )?);

        self.chain = chain;
        self.queued_next = queued_next;
        self.in_flight.clear();
        self.consumed_seq = 0;
        self.segment_start_written = 0;
        self.active_mix_window = None;
        self.current = Some(LoadedTrack {
            path: path.to_path_buf(),
            duration,
            base: start,
            playing: autoplay,
        });
        self.stopped = false;
        Ok(duration)
    }

    /// 构建试听过渡所需的 `to` 预载段与元信息。
    pub fn build_preview_next(
        format: OutputFormat,
        from_start: Duration,
        to_path: &Path,
        to_decoder: TrackDecoder,
        to_prefilled: bool,
        plan: &MixPlan,
    ) -> Result<(Segment, LoadedTrack)> {
        let (to_source, to_duration) =
            Self::build_segment(format, to_decoder, plan.in_start, to_prefilled)?;
        let compiled = CompiledMix::compile(plan, from_start, format.sample_rate);
        let segment = match compiled {
            Some(mix) => Segment::with_mix(to_source, mix),
            None => Segment::new(to_source),
        };
        let next_loaded = LoadedTrack {
            path: to_path.to_path_buf(),
            duration: to_duration,
            base: plan.in_start,
            playing: true,
        };
        Ok((segment, next_loaded))
    }

    /// 预载下一段。允许传入已由异步加载器打开的 `prepared_decoder`，缺省则就地打开。
    pub fn set_next(
        &mut self,
        format: OutputFormat,
        after: &Path,
        next: Option<&NextTrack>,
        prepared: Option<(TrackDecoder, Duration)>,
        written: u64,
        finished: bool,
        notices: &mut VecDeque<BackendNotice>,
    ) -> Result<()> {
        if !self.always_use_chain && !self.auto_mix {
            return Ok(());
        }
        self.advance_if_needed(written, notices);

        let Some(current) = self.current.as_ref() else {
            return Ok(());
        };
        if current.path != after || self.stopped || finished {
            return Ok(());
        }
        let Some(chain) = self.chain.as_ref() else {
            return Ok(());
        };

        let Some(next_track) = next else {
            self.clear_next();
            return Ok(());
        };

        let key = (
            next_track.path.clone(),
            next_track.mix.as_ref().map(MixPlan::fingerprint),
        );
        if self.queued_next.as_ref().is_some_and(|q| q.key == key) {
            return Ok(());
        }

        let current_base = current.base;
        let current_pos = self.position(Some(format), written);
        let slot = Arc::clone(&chain.next);

        // 先清旧槽位再构建下一段，防止推送线程在构建期间消费过期曲目。
        if let Ok(mut guard) = slot.lock() {
            *guard = None;
        }
        self.queued_next = None;

        let effective =
            resolve_effective_plan(next_track.mix.as_ref(), current_pos, Some(self.min_lead));
        let in_start = effective.map_or(Duration::ZERO, |plan| plan.in_start);

        let (decoder, prefilled) = match prepared {
            // 仅当异步预备的入点与当前有效入点一致时复用，避免混音降级为无缝后入点错位。
            Some((decoder, prepared_start)) if prepared_start == in_start => (decoder, true),
            _ => (TrackDecoder::open(&next_track.path)?, false),
        };
        let (source, duration) = Self::build_segment(format, decoder, in_start, prefilled)?;
        let compiled =
            effective.and_then(|plan| CompiledMix::compile(plan, current_base, format.sample_rate));
        let segment = match compiled {
            Some(mix) => Segment::with_mix(source, mix),
            None => Segment::new(source),
        };

        self.queued_next = Some(QueuedNext {
            loaded: LoadedTrack {
                path: next_track.path.clone(),
                duration,
                base: in_start,
                playing: true,
            },
            key,
        });
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(segment);
        } else {
            self.queued_next = None;
        }
        Ok(())
    }

    pub fn clear_next(&mut self) {
        if let Some(chain) = self.chain.as_ref()
            && let Ok(mut guard) = chain.next.lock()
        {
            *guard = None;
        }
        self.queued_next = None;
    }

    pub fn stop_push(&mut self) {
        if let Some(push) = self.push.take() {
            push.join();
        }
    }

    /// 停止播放后重置在途段与混音窗口，保留 `current` 以便重播。
    pub fn reset_after_stop(&mut self) {
        self.clear_next();
        self.stop_push();
        self.in_flight.clear();
        self.active_mix_window = None;
        if let Some(current) = self.current.as_mut() {
            current.base = Duration::ZERO;
            current.playing = false;
        }
        self.stopped = true;
    }

    /// 扣除环缓冲延迟：只有输出端实际消费到边界样本落点，才推进 `current` 并上报 `Advanced`。
    pub fn advance_if_needed(&mut self, written: u64, notices: &mut VecDeque<BackendNotice>) {
        self.capture_consumed_next();
        let Some(chain) = self.chain.as_ref() else {
            return;
        };
        while let Some(boundary) = chain.state.pop_boundary_at(written) {
            let Some(next) = self.in_flight.pop_front() else {
                continue;
            };
            self.segment_start_written = boundary.start_sample;
            self.active_mix_window = (boundary.mix_end_sample > boundary.start_sample)
                .then_some((boundary.start_sample, boundary.mix_end_sample));
            self.current = Some(LoadedTrack {
                path: next.path.clone(),
                duration: next.duration,
                base: next.base,
                playing: true,
            });
            notices.push_back(BackendNotice::Advanced {
                path: next.path,
                duration: next.duration,
                start: next.base,
            });
        }
    }

    fn capture_consumed_next(&mut self) {
        let Some(chain) = self.chain.as_ref() else {
            return;
        };
        let seq = chain.state.segment_seq();
        if seq > self.consumed_seq {
            self.consumed_seq = seq;
            if let Some(queued) = self.queued_next.take() {
                self.in_flight.push_back(queued.loaded);
            }
        }
    }

    pub fn position(&self, format: Option<OutputFormat>, written: u64) -> Duration {
        let Some(current) = self.current.as_ref() else {
            return Duration::ZERO;
        };
        let Some(format) = format else {
            return current.base;
        };
        let per_second = format.samples_per_second();
        if per_second == 0 {
            return current.base;
        }
        let segment_written = written.saturating_sub(self.segment_start_written);
        let seconds = segment_written as f64 / per_second as f64;
        let position = current.base + Duration::from_secs_f64(seconds);
        if current.duration > Duration::ZERO {
            position.min(current.duration)
        } else {
            position
        }
    }

    pub fn is_mixing(&self, written: u64) -> bool {
        let Some((start, end)) = self.active_mix_window else {
            return false;
        };
        written >= start && written < end
    }

    pub fn mix_progress(&self, written: u64) -> f32 {
        let Some((start, end)) = self.active_mix_window else {
            return 0.0;
        };
        if end <= start {
            return 0.0;
        }
        let ratio = written.saturating_sub(start) as f64 / (end - start) as f64;
        ratio.clamp(0.0, 1.0) as f32
    }
}

/// 校验混音计划是否满足提前量要求。已过窗口或为纯无缝计划时返回 `None`，退回普通无缝衔接。
pub fn resolve_effective_plan(
    plan: Option<&MixPlan>,
    current_position: Duration,
    min_lead: Option<Duration>,
) -> Option<&MixPlan> {
    let plan = plan?;
    if plan.kind == MixKind::Gapless {
        return None;
    }
    if let Some(lead) = min_lead
        && plan.out_start < current_position.saturating_add(lead)
    {
        log::info!(
            "混音出点余量不足（{:?} / {:?} < {:?}），退回无缝衔接",
            plan.out_start,
            current_position,
            lead
        );
        return None;
    }
    Some(plan)
}

#[cfg(test)]
mod tests {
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
}
