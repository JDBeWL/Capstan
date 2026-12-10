//! 基于纯 `cpal` 回调的实时安全共享输出后端，不依赖 `rodio`。与独占后端共用
//! [`crate::pipeline::MixPipeline`] 与无锁采样环，解码、重采样、声道转换、双轨 EQ、
//! 滤镜、回声与 WSOLA 都在非实时线程完成，回调只做无锁读取、增益斜坡与格式转换，零分配、零锁。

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
    LoadedTrack, MixPipeline, OutputFormat, PreparedNext, PreparedSegment, PreparedTrack,
    ProducerSync,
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
    /// 当前曲目自然播完并排空时记录对应代次。只有与 `flush_epoch` 相同
    /// 才算「这一代播完」，避免旧曲目排空后误标刚切入的新曲目。
    pub finished_epoch: AtomicU64,
    /// 累计欠载样本数（仅统计推送未完工时的补白）。
    pub starved: AtomicU64,
    /// 换曲或 seek 时递增，回调感知后立刻重置排空倒计时并从 0 爬升增益。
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
            finished_epoch: AtomicU64::new(0),
            starved: AtomicU64::new(0),
            // 从 1 开始，`finished_epoch == 0` 明确表示「当前代次尚未播完」。
            flush_epoch: AtomicU64::new(1),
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
        // 先清「已播完」，再推进代次，即使回调恰好在这两步之间写入旧代次，
        // `finished_epoch != flush_epoch` 也会让新曲目继续被判定为未播完。
        self.finished_epoch.store(0, Ordering::SeqCst);
        self.playing.store(autoplay, Ordering::Release);
        self.fade_target_bits.store(
            (if autoplay { 1.0f32 } else { 0.0f32 }).to_bits(),
            Ordering::Release,
        );
        self.flush_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// 当前代次是否已自然播完。`finished_epoch` 只在回调确认代次未变时写入。
    #[must_use]
    pub fn is_finished(&self) -> bool {
        let finished = self.finished_epoch.load(Ordering::Acquire);
        finished != 0 && finished == self.flush_epoch.load(Ordering::Acquire)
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
        // 但仍要丢弃上一世代的残留样本，seek、换曲时暂停态不会读环，残留会一直占着
        // 水位，让新推送线程误判环已满而停止推送，恢复播放瞬间出现 underrun。
        if target_gain == 0.0 && self.gain == 0.0 {
            self.reader.discard_stale();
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
            // 只把真实读到的样本计入播放位置。非 EOF 欠载时补的静音不能推进 `written`，
            // 否则网络卡顿 4 秒后进度条、无缝与混音边界都会提前 4 秒。
            let progress = filled as u64;
            if progress > 0 {
                self.state.written.fetch_add(progress, Ordering::Release);
            }

            let frames_in_chunk = (chunk / channels) as u64;
            if producer_done && self.reader.pending() == 0 {
                let left = self.drain_remaining.get_or_insert(self.drain_frames_total);
                *left = left.saturating_sub(frames_in_chunk.max(1));
                if *left == 0 {
                    // 写前复核代次，旧曲目排空后控制线程可能已 flush 切入新曲目，
                    // 此时不能把 `finished` 标到新代次上。
                    let current_epoch = self.state.flush_epoch.load(Ordering::Acquire);
                    if current_epoch == flush_epoch {
                        self.state
                            .finished_epoch
                            .store(current_epoch, Ordering::Release);
                    }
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

/// 包装一条已打开的 `cpal` 共享输出流，具体类型由 `OpenSharedFn` 注入。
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
            move |_err| {
                // 回调运行在实时音频线程上，不能在这里抢全局日志锁做同步写盘，
                // 只置标志，由控制线程在下一次 `service` 里统一记录并上报。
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
    track_id: Option<capstan_core::TrackId>,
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
    wanted_next: Option<(NextTrack, Option<PreparedSegment>)>,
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
            // 交接失败必须让上层重建输出流，不能只记日志后把播放停在半坏状态。
            self.notices
                .push_back(BackendNotice::Lost(AudioError::Decode(format!(
                    "切换播放失败：{err}"
                ))));
        }

        if self
            .previous
            .as_ref()
            .is_some_and(|previous| previous.deadline <= now)
        {
            self.previous = None;
        }

        // 回调错误之前只写标志、无人读取；在这里消费、记录并发一次 Lost，让上层重建输出流。
        if self.sink.stream_error.swap(false, Ordering::AcqRel) {
            log::warn!("共享输出流回调错误");
            self.notices
                .push_back(BackendNotice::Lost(AudioError::DeviceOpen(
                    "共享输出流回调错误".to_owned(),
                )));
        }
    }

    fn apply_handoff(&mut self, action: Handoff) -> Result<()> {
        self.pending = None;
        match action {
            Handoff::Stop => {
                self.sink.set_playing(false);
                self.sink.written.store(0, Ordering::SeqCst);
                self.sink.finished_epoch.store(0, Ordering::SeqCst);
                self.pipeline.reset_after_stop();
                self.wanted_next = None;
                Ok(())
            }
            Handoff::Swap(payload) => {
                let SwapPayload {
                    decoder,
                    prefilled,
                    path,
                    track_id,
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
                    track_id,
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

    /// 若挂起交接的目标与即将操作的曲目一致（或未指定目标），立即落地交接。
    /// 否则淡出窗口内的 seek 会作用在旧曲目上，或因为 `pipeline.current` 仍是旧路径被静默丢弃。
    fn settle_pending_for(&mut self, path: Option<&Path>) {
        let matches = self
            .pending
            .as_ref()
            .is_some_and(|pending| match &pending.action {
                Handoff::Swap(payload) => path.is_none_or(|path| payload.path == path),
                Handoff::Stop => false,
            });
        let Some(pending) = self.pending.take().filter(|_| matches) else {
            return;
        };
        if let Err(err) = self.apply_handoff(pending.action) {
            log::warn!("共享后端挂起交接失败：{err}");
            self.notices
                .push_back(BackendNotice::Lost(AudioError::Decode(format!(
                    "切换播放失败：{err}"
                ))));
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

        // 先把续播要用的解码器开好再动输出流，`TrackDecoder::open` 会碰磁盘，
        // 失败时必须停在旧设备上接着播，否则就违背了 `set_device` 的回滚承诺。
        let current_track = self.pipeline.current().map(|c| (c.path.clone(), c.playing));
        let position = self.pipeline.current().map(|_| self.position());
        let reopen = match (current_track, position) {
            (Some((path, playing)), Some(start)) if path.is_file() => {
                Some((TrackDecoder::open(&path)?, path, start, playing))
            }
            _ => None,
        };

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

        if let Some((decoder, path, start, playing)) = reopen {
            let sink = Arc::clone(&self.sink);
            // 换设备不是换曲。沿用当前曲目身份，否则子轨高亮会掉回整轨。
            let track_id = self.pipeline.current().and_then(|current| current.track_id);
            self.pipeline.rebuild_with_next(
                self.format,
                decoder,
                false,
                &path,
                track_id,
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
        track_id: Option<capstan_core::TrackId>,
    ) -> Result<Duration> {
        self.sweep();
        self.pipeline.clear_next();
        self.wanted_next = None;

        let duration = decoder.total_duration().unwrap_or(Duration::ZERO);
        self.hand_off(Handoff::Swap(Box::new(SwapPayload {
            decoder,
            prefilled,
            path: path.to_path_buf(),
            track_id,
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
        self.start_load(path, decoder, false, Duration::ZERO, autoplay, None)
    }

    fn load_prepared(&mut self, prepared: PreparedTrack, autoplay: bool) -> Result<Duration> {
        self.start_load(
            &prepared.path,
            prepared.decoder,
            true,
            prepared.start,
            autoplay,
            prepared.track_id,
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
                self.wanted_next = prepared.map(|p| {
                    let (next, segment) = p.split();
                    (next, Some(segment))
                });
            }
            return Ok(());
        }

        let finished = self.is_finished();
        match prepared {
            Some(p) => {
                let (next, segment) = p.split();
                self.pipeline.set_next(
                    self.format,
                    after,
                    Some(&next),
                    Some(segment),
                    written,
                    finished,
                    &mut self.notices,
                )
            }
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
        let preinstalled = MixPipeline::build_preview_next(
            self.format,
            from_start,
            to,
            to_decoder,
            false,
            plan,
            None,
        )?;

        self.hand_off(Handoff::Swap(Box::new(SwapPayload {
            decoder: from_decoder,
            prefilled: false,
            path: from.to_path_buf(),
            track_id: None,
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
            to.track_id,
        )?;

        self.hand_off(Handoff::Swap(Box::new(SwapPayload {
            decoder: from.decoder,
            prefilled: true,
            path: from.path,
            track_id: from.track_id,
            start: from.start,
            autoplay: true,
            preinstalled: Some(preinstalled),
        })))?;
        Ok(duration)
    }

    fn set_auto_mix(&mut self, enabled: bool) {
        if self.pipeline.auto_mix() == enabled {
            return;
        }
        self.pipeline.set_auto_mix_flag(enabled);
        if !enabled {
            // 关闭自动混音后，已预载段的混音计划不再适用；清掉它并与独占后端保持一致，
            // 让上层重新下发新的预载。
            self.wanted_next = None;
            self.pipeline.clear_next();
        }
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
        // 50ms 淡出窗口内出现 stop→play 时取消挂起的 Stop 并恢复播放状态，否则会停在静音。
        // `stop()` 已经提前把 `playing`/`stopped` 置为停止态，这里必须一并恢复；
        // `current.base` 在 Stop 真正落地前不被清零，因此无需重开就能接着原位置播放。
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| matches!(pending.action, Handoff::Stop))
        {
            self.pending = None;
            self.sink.set_playing(true);
            self.pipeline.set_stopped(false);
            if let Some(current) = self.pipeline.current_mut() {
                current.playing = true;
            }
            return Ok(());
        }
        self.aim_pending_at(true);

        if self.pending.is_some() {
            return Ok(());
        }

        if self.pipeline.is_stopped() || !self.pipeline.has_push() || self.is_finished() {
            let Some(current) = self.pipeline.current() else {
                return Ok(());
            };
            let (path, start) = (current.path.clone(), current.base);
            let track_id = current.track_id;
            let decoder = TrackDecoder::open(&path)?;
            let sink = Arc::clone(&self.sink);
            self.pipeline.rebuild_with_next(
                self.format,
                decoder,
                false,
                &path,
                track_id,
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
            // 位置清零留到 Stop 淡出真正落地时（`reset_after_stop`）。提前清零会让
            // 50ms 内取消 Stop 的 `play()` 找不到原位置，进度与声音错位。
            current.playing = false;
        }
        self.pipeline.set_stopped(true);
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        self.sweep();
        self.settle_pending_for(None);
        let Some(current) = self.pipeline.current() else {
            return Ok(());
        };
        let (path, duration, was_playing) =
            (current.path.clone(), current.duration, current.playing);
        let track_id = current.track_id;
        let target = if duration > Duration::ZERO {
            position.min(duration)
        } else {
            position
        };
        let decoder = TrackDecoder::open(&path)?;
        self.start_load(&path, decoder, false, target, was_playing, track_id)?;
        Ok(())
    }

    fn seek_prepared(&mut self, prepared: PreparedTrack) -> Result<()> {
        self.sweep();
        // 切换淡出窗口内的 seek 目标就是挂起的新曲目，立刻落地交接再按目标位置重建。
        self.settle_pending_for(Some(&prepared.path));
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
            prepared.track_id,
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
        // 淡出与交接进行中不能算「播完」，否则上层会提前进入 Ended→Play 分支。
        self.pending.is_none() && self.sink.is_finished()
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
mod tests;
