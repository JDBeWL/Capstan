//! 基于纯 `cpal` 回调的实时安全共享输出后端（零 `rodio` 依赖）。
//! 与独占后端共用 [`crate::pipeline::MixPipeline`] 与无锁 [`crate::ring::SampleRing`]：
//! 解码、rubato sinc 重采样、声道转换、双轨 EQ / 滤镜 / 回声 / WSOLA 全部跑在非实时推送线程；
//! `cpal` 实时音频回调仅执行无锁 `RingReader::read`、按帧平滑增益斜坡与格式转换，
//! 全程零堆分配、零释放、零阻塞锁。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

use crate::backend::{AudioBackend, BackendNotice};
use crate::decode::{Segment, TrackDecoder};
use crate::device;
use crate::error::{AudioError, Result};
use crate::mix::{MixPlan, NextTrack};
use crate::pipeline::{
    LoadedTrack, MixPipeline, OutputFormat, PreparedNext, PreparedTrack, ProducerSync,
};
use crate::push::PushThread;
use crate::ring::{RingReader, SampleRing};

/// 共享模式混音计划最小提前量。推送水位为 1 秒，留足 2 秒调度余量。
pub const MIN_LEAD_SHARED: Duration = Duration::from_secs(3);
/// 共享推送水位（秒）。
const SHARED_WATERMARK_SECONDS: usize = 1;
/// 起播、暂停、停止、换曲与换设备的淡入淡出时长。
const FADE: Duration = Duration::from_millis(30);
/// 淡出结束后多保留一段余量再回收旧流或切换新段，确保回调已平滑归零。
const FADE_MARGIN: Duration = Duration::from_millis(20);
/// 环排空后再补这一段静音等待硬件缓冲播完，避免切尾。
const DRAIN_LINGER: Duration = Duration::from_millis(20);
/// 实时回调内的栈上临时分块大小（样本数，8 KB）。
const CALLBACK_CHUNK: usize = 2048;

/// 实时回调与控制线程共享的纯原子状态，回调内零锁零分配。
pub struct SharedSinkState {
    playing: AtomicBool,
    volume_bits: AtomicU32,
    /// 目标淡入淡出系数（`0.0` 或 `1.0`），控制线程改写，回调按帧线性逼近。
    fade_target_bits: AtomicU32,
    /// 已交给设备的有效样本数。
    pub written: AtomicU64,
    /// 当前曲目自然播完并排空。
    pub finished: AtomicBool,
    /// 累计欠载样本数（仅统计推送未完工时的补白）。
    pub starved: AtomicU64,
    /// 切歌或 seek 时递增，回调感知后立刻重置排空倒计时并从 0 爬升增益。
    flush_epoch: AtomicU64,
    /// 输出流发生底层错误时由 cpal 错误回调置位。
    stream_error: AtomicBool,
    sync: ProducerSync,
}

impl SharedSinkState {
    pub fn new(sync: ProducerSync, volume: f32) -> Self {
        Self {
            playing: AtomicBool::new(false),
            volume_bits: AtomicU32::new(volume.clamp(0.0, 1.0).to_bits()),
            fade_target_bits: AtomicU32::new(0.0f32.to_bits()),
            written: AtomicU64::new(0),
            finished: AtomicBool::new(false),
            starved: AtomicU64::new(0),
            flush_epoch: AtomicU64::new(0),
            stream_error: AtomicBool::new(false),
            sync,
        }
    }

    fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Release);
        self.fade_target_bits.store(
            (if playing { 1.0f32 } else { 0.0f32 }).to_bits(),
            Ordering::Release,
        );
    }

    fn set_fade_target(&self, target: f32) {
        self.fade_target_bits
            .store(target.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    }

    fn set_volume(&self, volume: f32) {
        self.volume_bits
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    }

    fn flush(&self, autoplay: bool) {
        self.written.store(0, Ordering::SeqCst);
        self.finished.store(false, Ordering::SeqCst);
        self.playing.store(autoplay, Ordering::Release);
        self.fade_target_bits.store(
            (if autoplay { 1.0f32 } else { 0.0f32 }).to_bits(),
            Ordering::Release,
        );
        self.flush_epoch.fetch_add(1, Ordering::AcqRel);
    }

    fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    fn fade_target(&self) -> f32 {
        f32::from_bits(self.fade_target_bits.load(Ordering::Acquire))
    }
}

/// 实时回调本地状态（无锁、无堆分配）。
struct CallbackRender {
    reader: RingReader,
    state: Arc<SharedSinkState>,
    channels: usize,
    gain: f32,
    gain_step: f32,
    last_flush_epoch: u64,
    drain_frames_total: u64,
    drain_remaining: Option<u64>,
}

impl CallbackRender {
    fn new(reader: RingReader, state: Arc<SharedSinkState>, format: OutputFormat) -> Self {
        let channels = usize::from(format.channels.max(1));
        let fade_frames = (FADE.as_secs_f64() * f64::from(format.sample_rate))
            .round()
            .max(1.0);
        let drain_frames_total = (DRAIN_LINGER.as_secs_f64() * f64::from(format.sample_rate))
            .round()
            .max(1.0) as u64;
        Self {
            reader,
            state,
            channels,
            gain: 0.0,
            gain_step: (1.0 / fade_frames) as f32,
            last_flush_epoch: 0,
            drain_frames_total,
            drain_remaining: None,
        }
    }

    /// 核心 RT 回调渲染循环，严格零分配、零锁。
    fn fill<T: SizedSample + FromSample<f32>>(&mut self, output: &mut [T]) {
        let flush_epoch = self.state.flush_epoch.load(Ordering::Acquire);
        if flush_epoch != self.last_flush_epoch {
            self.last_flush_epoch = flush_epoch;
            self.drain_remaining = None;
            self.gain = 0.0;
        }

        let playing = self.state.playing.load(Ordering::Acquire);
        let target_gain = if playing {
            self.state.fade_target()
        } else {
            0.0
        };

        // 完全静默且增益已归零时直接输出静音，不消费采样环，暂停位置精确不动。
        if target_gain == 0.0 && self.gain == 0.0 {
            let zero = T::from_sample(0.0);
            output.fill(zero);
            return;
        }

        let volume = self.state.volume();
        let channels = self.channels;
        let max_chunk = (CALLBACK_CHUNK / channels).max(1) * channels;
        let mut scratch = [0.0f32; CALLBACK_CHUNK];

        let mut offset = 0;
        while offset < output.len() {
            let remaining = output.len() - offset;
            // 按整帧对齐切块，保证同一帧内左右声道增益完全一致。
            let mut chunk = remaining.min(max_chunk);
            if chunk >= channels {
                chunk -= chunk % channels;
            }

            let filled = self.reader.read(&mut scratch[..chunk]);
            if filled < chunk {
                scratch[filled..chunk].fill(0.0);
                let missing = chunk - filled;
                if !self.state.sync.is_producer_done() {
                    self.state
                        .starved
                        .fetch_add(missing as u64, Ordering::Relaxed);
                }
            }

            let producer_done = self.state.sync.is_producer_done();
            let progress = if producer_done {
                filled as u64
            } else {
                chunk as u64
            };
            if progress > 0 {
                self.state.written.fetch_add(progress, Ordering::Release);
            }

            let frames_in_chunk = (chunk / channels) as u64;
            if producer_done && self.reader.pending() == 0 {
                let left = self.drain_remaining.get_or_insert(self.drain_frames_total);
                *left = left.saturating_sub(frames_in_chunk.max(1));
                if *left == 0 && !self.state.finished.load(Ordering::Acquire) {
                    self.state.finished.store(true, Ordering::Release);
                }
            } else {
                self.drain_remaining = None;
            }

            let dst = &mut output[offset..offset + chunk];
            if (self.gain - target_gain).abs() < 1e-6 {
                let total_gain = self.gain * volume;
                if (total_gain - 1.0).abs() < 1e-6 {
                    for (slot, &sample) in dst.iter_mut().zip(&scratch[..chunk]) {
                        *slot = T::from_sample(sample.clamp(-1.0, 1.0));
                    }
                } else {
                    for (slot, &sample) in dst.iter_mut().zip(&scratch[..chunk]) {
                        *slot = T::from_sample((sample * total_gain).clamp(-1.0, 1.0));
                    }
                }
            } else {
                for frame_idx in 0..(chunk / channels) {
                    let g = self.gain * volume;
                    let base = frame_idx * channels;
                    for ch in 0..channels {
                        dst[base + ch] = T::from_sample((scratch[base + ch] * g).clamp(-1.0, 1.0));
                    }
                    self.gain = approach(self.gain, target_gain, self.gain_step);
                }
                let tail_start = (chunk / channels) * channels;
                let g = self.gain * volume;
                for i in tail_start..chunk {
                    dst[i] = T::from_sample((scratch[i] * g).clamp(-1.0, 1.0));
                }
            }

            offset += chunk;
        }
    }
}

#[inline]
fn approach(current: f32, target: f32, step: f32) -> f32 {
    if target > current {
        (current + step).min(target)
    } else {
        (current - step).max(target)
    }
}

/// 包装一条已打开的 `cpal` 共享输出流（便于单测注入虚拟输出流）。
trait SharedOutputStream: 'static {}
impl SharedOutputStream for Stream {}

type OpenSharedFn = Box<
    dyn FnMut(
        Option<&str>,
        RingReader,
        Arc<SharedSinkState>,
    ) -> Result<(Box<dyn SharedOutputStream>, OutputFormat, Option<String>)>,
>;

fn open_cpal_stream(
    device_id: Option<&str>,
    reader: RingReader,
    state: Arc<SharedSinkState>,
) -> Result<(Box<dyn SharedOutputStream>, OutputFormat, Option<String>)> {
    let selected = device_id.and_then(|id| device::resolve_device(id).map(|dev| (id, dev)));
    if device_id.is_some() && selected.is_none() {
        log::warn!("共享输出设备不可用，回退默认设备");
    }

    let (cpal_device, resolved_id) = if let Some((id, dev)) = selected {
        (dev, Some(id.to_owned()))
    } else {
        let dev = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| AudioError::DeviceOpen("没有可用的默认输出设备".to_owned()))?;
        (dev, None)
    };

    let supported = cpal_device
        .default_output_config()
        .map_err(|err| AudioError::DeviceOpen(err.to_string()))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let format = OutputFormat::new(config.sample_rate, config.channels);

    let stream = match sample_format {
        SampleFormat::F32 => {
            build_typed_stream::<f32>(&cpal_device, &config, format, reader, state)?
        }
        SampleFormat::I16 => {
            build_typed_stream::<i16>(&cpal_device, &config, format, reader, state)?
        }
        SampleFormat::U16 => {
            build_typed_stream::<u16>(&cpal_device, &config, format, reader, state)?
        }
        SampleFormat::I32 => {
            build_typed_stream::<i32>(&cpal_device, &config, format, reader, state)?
        }
        SampleFormat::I8 => build_typed_stream::<i8>(&cpal_device, &config, format, reader, state)?,
        SampleFormat::U8 => build_typed_stream::<u8>(&cpal_device, &config, format, reader, state)?,
        SampleFormat::F64 => {
            build_typed_stream::<f64>(&cpal_device, &config, format, reader, state)?
        }
        other => {
            return Err(AudioError::DeviceOpen(format!(
                "不支持的输出采样格式：{other:?}"
            )));
        }
    };

    stream
        .play()
        .map_err(|err| AudioError::DeviceOpen(err.to_string()))?;
    Ok((Box::new(stream), format, resolved_id))
}

fn build_typed_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    format: OutputFormat,
    reader: RingReader,
    state: Arc<SharedSinkState>,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let err_state = Arc::clone(&state);
    let mut renderer = CallbackRender::new(reader, state, format);
    device
        .build_output_stream(
            *config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                renderer.fill(data);
            },
            move |err| {
                log::warn!("共享输出流回调错误：{err}");
                err_state.stream_error.store(true, Ordering::Release);
            },
            None,
        )
        .map_err(|err| AudioError::DeviceOpen(err.to_string()))
}

/// 淡出期间挂起的切换动作。
enum Handoff {
    Stop,
    Swap(Box<SwapPayload>),
}

struct SwapPayload {
    decoder: TrackDecoder,
    prefilled: bool,
    path: std::path::PathBuf,
    start: Duration,
    autoplay: bool,
    preinstalled: Option<(Segment, LoadedTrack)>,
}

struct PendingHandoff {
    action: Handoff,
    deadline: Instant,
}

impl PendingHandoff {
    fn position(&self) -> Duration {
        match &self.action {
            Handoff::Stop => Duration::ZERO,
            Handoff::Swap(payload) => payload.start,
        }
    }
}

/// 平滑换设备时正在淡出的旧流与旧推送，到点统一释放。
struct PreviousOutput {
    _stream: Box<dyn SharedOutputStream>,
    _push: Option<PushThread>,
    deadline: Instant,
}

/// 基于纯 `cpal` 回调与统一 [`MixPipeline`] 的共享输出后端。
pub struct SharedBackend {
    open_stream: OpenSharedFn,
    stream: Box<dyn SharedOutputStream>,
    sink: Arc<SharedSinkState>,
    format: OutputFormat,
    device_id: Option<String>,
    pipeline: MixPipeline,
    pending: Option<PendingHandoff>,
    wanted_next: Option<(NextTrack, Option<(TrackDecoder, Duration)>)>,
    previous: Option<PreviousOutput>,
    volume: f32,
    smooth_switch: bool,
    notices: VecDeque<BackendNotice>,
}

impl SharedBackend {
    pub fn open() -> Result<Self> {
        Self::open_with_device(None)
    }

    pub fn open_with_device(device_id: Option<&str>) -> Result<Self> {
        Self::open_with(device_id, Box::new(open_cpal_stream))
    }

    fn open_with(device_id: Option<&str>, mut open_stream: OpenSharedFn) -> Result<Self> {
        let (pipeline, reader, sync) =
            MixPipeline::new(true, SHARED_WATERMARK_SECONDS, MIN_LEAD_SHARED);
        let sink = Arc::new(SharedSinkState::new(sync, 1.0));
        let (stream, format, resolved_id) = open_stream(device_id, reader, Arc::clone(&sink))?;

        Ok(Self {
            open_stream,
            stream,
            sink,
            format,
            device_id: resolved_id,
            pipeline,
            pending: None,
            wanted_next: None,
            previous: None,
            volume: 1.0,
            smooth_switch: false,
            notices: VecDeque::new(),
        })
    }

    fn written(&self) -> u64 {
        self.sink.written.load(Ordering::Acquire)
    }

    fn sweep(&mut self) {
        let now = Instant::now();
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.deadline <= now)
            && let Some(pending) = self.pending.take()
            && let Err(err) = self.apply_handoff(pending.action)
        {
            log::warn!("共享后端挂起交接失败：{err}");
        }

        if self
            .previous
            .as_ref()
            .is_some_and(|previous| previous.deadline <= now)
        {
            self.previous = None;
        }
    }

    fn apply_handoff(&mut self, action: Handoff) -> Result<()> {
        self.pending = None;
        match action {
            Handoff::Stop => {
                self.sink.set_playing(false);
                self.sink.written.store(0, Ordering::SeqCst);
                self.sink.finished.store(false, Ordering::SeqCst);
                self.pipeline.reset_after_stop();
                self.wanted_next = None;
                Ok(())
            }
            Handoff::Swap(payload) => {
                let SwapPayload {
                    decoder,
                    prefilled,
                    path,
                    start,
                    autoplay,
                    preinstalled,
                } = *payload;
                let sink = Arc::clone(&self.sink);
                let _duration = self.pipeline.rebuild_with_next(
                    self.format,
                    decoder,
                    prefilled,
                    &path,
                    start,
                    autoplay,
                    preinstalled,
                    move || sink.flush(autoplay),
                )?;

                if !self.pipeline.has_queued_next()
                    && let Some((next, prepared)) = self.wanted_next.take()
                {
                    let written = self.written();
                    let finished = self.is_finished();
                    if let Err(err) = self.pipeline.set_next(
                        self.format,
                        &path,
                        Some(&next),
                        prepared,
                        written,
                        finished,
                        &mut self.notices,
                    ) {
                        log::warn!("预载下一首失败：{err}");
                    }
                }
                Ok(())
            }
        }
    }

    fn hand_off(&mut self, action: Handoff) -> Result<()> {
        if let Some(pending) = self.pending.as_mut() {
            pending.action = action;
            return Ok(());
        }

        let audible = !self.is_finished()
            && self.pipeline.has_push()
            && self
                .pipeline
                .current()
                .is_some_and(|current| current.playing);
        if !audible {
            return self.apply_handoff(action);
        }

        self.sink.set_fade_target(0.0);
        self.pending = Some(PendingHandoff {
            action,
            deadline: Instant::now() + FADE + FADE_MARGIN,
        });
        Ok(())
    }

    fn aim_pending_at(&mut self, autoplay: bool) {
        if let Some(pending) = self.pending.as_mut()
            && let Handoff::Swap(payload) = &mut pending.action
        {
            payload.autoplay = autoplay;
        }
    }

    fn apply_device(&mut self, device_id: Option<&str>) -> Result<()> {
        self.pipeline.clear_next();
        self.wanted_next = None;
        self.pending = None;

        let resume_at = self.pipeline.current().map(|_| self.position());
        let current_snapshot = self.pipeline.current().map(|c| (c.path.clone(), c.playing));

        let (new_ring, _writer, reader) = SampleRing::new();
        let new_sync = ProducerSync::new();
        let new_sink = Arc::new(SharedSinkState::new(new_sync.clone(), self.volume));
        let (new_stream, new_format, resolved_id) =
            (self.open_stream)(device_id, reader, Arc::clone(&new_sink))?;

        let old_stream = std::mem::replace(&mut self.stream, new_stream);
        let old_sink = std::mem::replace(&mut self.sink, new_sink);
        let old_push = self.pipeline.replace_ring(new_ring, new_sync);
        self.format = new_format;
        self.device_id = resolved_id;

        if self.smooth_switch {
            old_sink.set_fade_target(0.0);
            self.previous = Some(PreviousOutput {
                _stream: old_stream,
                _push: old_push,
                deadline: Instant::now() + FADE + FADE_MARGIN,
            });
        } else {
            old_sink.set_playing(false);
            drop(old_push);
            drop(old_stream);
        }

        if let (Some((path, playing)), Some(start)) = (current_snapshot, resume_at) {
            let decoder = TrackDecoder::open(&path)?;
            let sink = Arc::clone(&self.sink);
            self.pipeline.rebuild_with_next(
                self.format,
                decoder,
                false,
                &path,
                start,
                playing,
                None,
                move || sink.flush(playing),
            )?;
        }

        Ok(())
    }

    fn start_load(
        &mut self,
        path: &Path,
        decoder: TrackDecoder,
        prefilled: bool,
        start: Duration,
        autoplay: bool,
    ) -> Result<Duration> {
        self.sweep();
        self.pipeline.clear_next();
        self.wanted_next = None;

        let duration = decoder.total_duration().unwrap_or(Duration::ZERO);
        self.hand_off(Handoff::Swap(Box::new(SwapPayload {
            decoder,
            prefilled,
            path: path.to_path_buf(),
            start,
            autoplay,
            preinstalled: None,
        })))?;
        Ok(duration)
    }
}

impl AudioBackend for SharedBackend {
    fn prefers_async_prepare(&self) -> bool {
        true
    }

    fn load(&mut self, path: &Path, autoplay: bool) -> Result<Duration> {
        let decoder = TrackDecoder::open(path)?;
        self.start_load(path, decoder, false, Duration::ZERO, autoplay)
    }

    fn load_prepared(&mut self, prepared: PreparedTrack, autoplay: bool) -> Result<Duration> {
        self.start_load(
            &prepared.path,
            prepared.decoder,
            true,
            prepared.start,
            autoplay,
        )
    }

    fn set_next(&mut self, after: &Path, next: Option<&NextTrack>) -> Result<()> {
        self.sweep();
        let written = self.written();
        self.pipeline.advance_if_needed(written, &mut self.notices);

        if let Some(pending) = &self.pending {
            if let Handoff::Swap(payload) = &pending.action
                && payload.path == after
            {
                self.wanted_next = next.cloned().map(|n| (n, None));
            }
            return Ok(());
        }

        let finished = self.is_finished();
        self.pipeline.set_next(
            self.format,
            after,
            next,
            None,
            written,
            finished,
            &mut self.notices,
        )
    }

    fn set_next_prepared(&mut self, after: &Path, prepared: Option<PreparedNext>) -> Result<()> {
        self.sweep();
        let written = self.written();
        self.pipeline.advance_if_needed(written, &mut self.notices);

        if let Some(pending) = &self.pending {
            if let Handoff::Swap(payload) = &pending.action
                && payload.path == after
            {
                self.wanted_next = prepared.map(|p| (p.next, Some((p.decoder, p.in_start))));
            }
            return Ok(());
        }

        let finished = self.is_finished();
        match prepared {
            Some(p) => self.pipeline.set_next(
                self.format,
                after,
                Some(&p.next),
                Some((p.decoder, p.in_start)),
                written,
                finished,
                &mut self.notices,
            ),
            None => self.pipeline.set_next(
                self.format,
                after,
                None,
                None,
                written,
                finished,
                &mut self.notices,
            ),
        }
    }

    fn preview_mix(
        &mut self,
        from: &Path,
        from_start: Duration,
        to: &Path,
        plan: &MixPlan,
    ) -> Result<Duration> {
        self.sweep();
        self.pipeline.clear_next();
        self.wanted_next = None;

        let from_decoder = TrackDecoder::open(from)?;
        let duration = from_decoder.total_duration().unwrap_or(Duration::ZERO);
        let to_decoder = TrackDecoder::open(to)?;
        let preinstalled =
            MixPipeline::build_preview_next(self.format, from_start, to, to_decoder, false, plan)?;

        self.hand_off(Handoff::Swap(Box::new(SwapPayload {
            decoder: from_decoder,
            prefilled: false,
            path: from.to_path_buf(),
            start: from_start,
            autoplay: true,
            preinstalled: Some(preinstalled),
        })))?;
        Ok(duration)
    }

    fn preview_mix_prepared(
        &mut self,
        from: PreparedTrack,
        to: PreparedTrack,
        plan: &MixPlan,
    ) -> Result<Duration> {
        self.sweep();
        self.pipeline.clear_next();
        self.wanted_next = None;

        let duration = from.duration;
        let preinstalled = MixPipeline::build_preview_next(
            self.format,
            from.start,
            &to.path,
            to.decoder,
            true,
            plan,
        )?;

        self.hand_off(Handoff::Swap(Box::new(SwapPayload {
            decoder: from.decoder,
            prefilled: true,
            path: from.path,
            start: from.start,
            autoplay: true,
            preinstalled: Some(preinstalled),
        })))?;
        Ok(duration)
    }

    fn set_auto_mix(&mut self, enabled: bool) {
        self.pipeline.set_auto_mix_flag(enabled);
    }

    fn is_mixing(&self) -> bool {
        self.pending.is_none() && self.pipeline.is_mixing(self.written())
    }

    fn mix_progress(&self) -> f32 {
        if self.pending.is_some() {
            return 0.0;
        }
        self.pipeline.mix_progress(self.written())
    }

    fn play(&mut self) -> Result<()> {
        self.sweep();
        self.aim_pending_at(true);

        if self.pending.is_some() {
            return Ok(());
        }

        if self.pipeline.is_stopped() || !self.pipeline.has_push() || self.is_finished() {
            let Some(current) = self.pipeline.current() else {
                return Ok(());
            };
            let (path, start) = (current.path.clone(), current.base);
            let decoder = TrackDecoder::open(&path)?;
            let sink = Arc::clone(&self.sink);
            self.pipeline.rebuild_with_next(
                self.format,
                decoder,
                false,
                &path,
                start,
                true,
                None,
                move || sink.flush(true),
            )?;
            return Ok(());
        }

        self.sink.set_playing(true);
        self.pipeline.set_stopped(false);
        if let Some(current) = self.pipeline.current_mut() {
            current.playing = true;
        }
        Ok(())
    }

    fn pause(&mut self) {
        self.sweep();
        self.aim_pending_at(false);
        self.sink.set_playing(false);
        if let Some(current) = self.pipeline.current_mut() {
            current.playing = false;
        }
    }

    fn stop(&mut self) {
        self.sweep();
        self.pipeline.clear_next();
        self.wanted_next = None;
        let _ = self.hand_off(Handoff::Stop);
        if let Some(current) = self.pipeline.current_mut() {
            current.base = Duration::ZERO;
            current.playing = false;
        }
        self.pipeline.set_stopped(true);
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        let Some(current) = self.pipeline.current() else {
            return Ok(());
        };
        let (path, duration, was_playing) =
            (current.path.clone(), current.duration, current.playing);
        let target = if duration > Duration::ZERO {
            position.min(duration)
        } else {
            position
        };
        let decoder = TrackDecoder::open(&path)?;
        self.start_load(&path, decoder, false, target, was_playing)?;
        Ok(())
    }

    fn seek_prepared(&mut self, prepared: PreparedTrack) -> Result<()> {
        let Some(current) = self.pipeline.current() else {
            return Ok(());
        };
        if current.path != prepared.path {
            return Ok(());
        }
        let was_playing = current.playing;
        self.start_load(
            &prepared.path,
            prepared.decoder,
            true,
            prepared.start,
            was_playing,
        )?;
        Ok(())
    }

    fn set_volume(&mut self, volume: f32) {
        self.sweep();
        self.volume = volume.clamp(0.0, 1.0);
        self.sink.set_volume(self.volume);
    }

    fn position(&self) -> Duration {
        if let Some(pending) = &self.pending {
            return pending.position();
        }
        self.pipeline.position(Some(self.format), self.written())
    }

    fn is_finished(&self) -> bool {
        self.sink.finished.load(Ordering::Acquire)
    }

    fn has_pending_work(&self) -> bool {
        self.pending.is_some() || self.previous.is_some()
    }

    fn tick(&mut self) {
        self.sweep();
        if self.pending.is_none() {
            let written = self.written();
            self.pipeline.advance_if_needed(written, &mut self.notices);
        }
    }

    fn take_notice(&mut self) -> Option<BackendNotice> {
        self.notices.pop_front()
    }

    fn set_device(&mut self, device: Option<&str>) -> Result<()> {
        self.sweep();
        self.apply_device(device)
    }

    fn current_device(&self) -> Option<String> {
        self.device_id.clone()
    }

    fn set_smooth_switch(&mut self, enabled: bool) {
        self.smooth_switch = enabled;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyStream;
    impl SharedOutputStream for DummyStream {}

    fn fake_open(
        format: OutputFormat,
    ) -> (OpenSharedFn, Arc<std::sync::Mutex<Option<CallbackRender>>>) {
        let holder = Arc::new(std::sync::Mutex::new(None));
        let slot = Arc::clone(&holder);
        let open: OpenSharedFn = Box::new(move |device, reader, state| {
            let render = CallbackRender::new(reader, state, format);
            *slot.lock().expect("holder lock") = Some(render);
            Ok((
                Box::new(DummyStream) as Box<dyn SharedOutputStream>,
                format,
                device.map(str::to_owned),
            ))
        });
        (open, holder)
    }

    #[test]
    fn rt_callback_outputs_silence_when_paused_without_draining_ring() {
        let (_ring, writer, reader) = SampleRing::new();
        let sync = ProducerSync::new();
        let state = Arc::new(SharedSinkState::new(sync, 1.0));
        let mut cb = CallbackRender::new(reader, state, OutputFormat::new(48_000, 2));

        writer.write(&[0.5f32; 256]);
        let mut out = [1.0f32; 128];
        cb.fill(&mut out);

        assert!(out.iter().all(|s| *s == 0.0), "暂停态必须输出纯静音");
        assert_eq!(writer.backlog(), 256, "暂停态不得消耗采样环");
    }

    #[test]
    fn rt_callback_ramps_and_reports_finished_after_drain() {
        let (_ring, writer, reader) = SampleRing::new();
        let sync = ProducerSync::new();
        let generation = sync.begin_producer();
        let state = Arc::new(SharedSinkState::new(sync.clone(), 1.0));
        state.flush(true);
        let mut cb = CallbackRender::new(reader, Arc::clone(&state), OutputFormat::new(1000, 2));

        writer.write(&[0.5f32; 400]);
        sync.done_flag().store(generation, Ordering::Release);

        let mut out = vec![0.0f32; 400];
        cb.fill(&mut out);
        assert_eq!(out[0], 0.0, "首帧应从 0 平滑爬升");
        assert!((out[399] - 0.5).abs() < 1e-4, "淡入结束后应达到目标电平");

        // 排空后补一小段静音以等待硬件缓冲播完（20ms @ 1000Hz = 20 帧）。
        let mut tail = vec![0.0f32; 80];
        cb.fill(&mut tail);
        assert!(
            state.finished.load(Ordering::Acquire),
            "推送结束且环排空后应上报 finished"
        );
    }

    #[test]
    fn shared_backend_advances_mix_only_after_callback_consumes_boundary() {
        let dir_a = tempfile::tempdir().expect("dir a");
        let dir_b = tempfile::tempdir().expect("dir b");
        let write_wav = |dir: &tempfile::TempDir, frames: usize| {
            let sr: u32 = 8_000;
            let ch: u16 = 2;
            let data_len = (frames * 4) as u32;
            let mut bytes = Vec::with_capacity(44 + data_len as usize);
            bytes.extend_from_slice(b"RIFF");
            bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
            bytes.extend_from_slice(b"WAVE");
            bytes.extend_from_slice(b"fmt ");
            bytes.extend_from_slice(&16u32.to_le_bytes());
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&ch.to_le_bytes());
            bytes.extend_from_slice(&sr.to_le_bytes());
            bytes.extend_from_slice(&(sr * 4).to_le_bytes());
            bytes.extend_from_slice(&4u16.to_le_bytes());
            bytes.extend_from_slice(&16u16.to_le_bytes());
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&data_len.to_le_bytes());
            bytes.resize(44 + data_len as usize, 0);
            let p = dir.path().join("s.wav");
            std::fs::write(&p, bytes).expect("wav");
            p
        };

        let a = write_wav(&dir_a, 8_000 * 3);
        let b = write_wav(&dir_b, 8_000 * 3);

        let format = OutputFormat::new(8_000, 2);
        let (open, holder) = fake_open(format);
        let mut backend = SharedBackend::open_with(None, open).expect("open");

        let plan = MixPlan {
            kind: crate::MixKind::Crossfade,
            out_start: Duration::from_millis(200),
            out_end: Duration::from_millis(400),
            in_start: Duration::from_secs(1),
            a_gain: crate::Automation::preset_out(crate::CurvePreset::Linear),
            b_gain: crate::Automation::preset_in(crate::CurvePreset::Linear),
            ..MixPlan::default()
        };
        backend
            .preview_mix(&a, Duration::ZERO, &b, &plan)
            .expect("preview");

        // 等待推送线程先生产足够样本到环中。
        std::thread::sleep(Duration::from_millis(80));
        backend.tick();
        assert!(
            backend.take_notice().is_none(),
            "回调尚未消费到边界，不得提前上报换段"
        );

        // 模拟 RT 回调消费 300ms（= 2400 帧 = 4800 样本），跨过 200ms 边界并处于混音中点。
        let mut out = vec![0.0f32; 4800];
        holder
            .lock()
            .expect("lock")
            .as_mut()
            .expect("render")
            .fill(&mut out);

        backend.tick();
        let notice = backend.take_notice().expect("应上报 Advanced");
        match notice {
            BackendNotice::Advanced { path, start, .. } => {
                assert_eq!(path, b);
                assert_eq!(start, Duration::from_secs(1));
            }
            other => panic!("意外通知：{other:?}"),
        }
        assert!(backend.is_mixing(), "300ms 位于 200ms..400ms 重叠窗内");
        let progress = backend.mix_progress();
        assert!(
            (progress - 0.5).abs() < 0.05,
            "混音进度应接近 0.5，实测 {progress}"
        );
    }
}
