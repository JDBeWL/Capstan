//! 独占输出的渲染线程，负责命令处理、事件驱动的样本搬运，以及音量与淡入淡出。
//! COM 对象只在创建它的那条线程上使用，控制线程只经命令通道与它打交道。
//! 正常播放按提交的采样帧推进增益；设备不再发事件时用挂钟完成待处理的动作。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use capstan_audio::{ProducerSync, RingReader};
use capstan_audio_simd::PcmFormat;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};

use crate::device::{ExclusiveFormat, OpenStream, RenderStream};

const EVENT_MARGIN_MS: u32 = 5;
const DEVICE_PROBE_AFTER: Duration = Duration::from_millis(200);
const FLUSH_FADE: Duration = Duration::from_millis(5);
const IDLE_SLICE: Duration = Duration::from_millis(5);
/// 淡入淡出时长。够抹平接缝又听不出爬升。
pub const FADE: Duration = Duration::from_millis(30);
/// 欠载日志的最小间隔，避免异常时日志洪泛。
const UNDERRUN_REPORT: Duration = Duration::from_secs(1);
/// 环排空之后再写这么久静音才收尾。备份缓冲仅一个设备周期，即几毫秒，
/// 取一个周期再多一点的余量。
const DRAIN_LINGER: Duration = Duration::from_millis(20);
/// 一首放完之后还留着独占流多久。下一首通常几十毫秒后就到，接在同一条流上即可；
/// 立刻停流的话，下次起播要重新抢占设备、重新锁时钟。独占下这段停顿可以听出。
const IDLE_GRACE: Duration = Duration::from_secs(1);

/// 送给渲染线程的命令。只有协商需要回执，其余是单向的。通道本身保序。
#[derive(Clone, Debug)]
pub enum RenderCommand {
    /// 按指定设备与声源口径协商，然后打开或重建独占流。
    /// `request_id` 用于丢弃超时后迟到回执，避免错配给下一次 Configure。
    Configure {
        request_id: u64,
        device: Option<String>,
        preferred: Option<(u32, u16)>,
        dop: bool,
    },
    Start,
    Pause,
    Stop,
    SetVolume(f32),
    /// 环里残留的样本作废，播放位置归零；换曲与 seek 均走这条。
    /// 携带控制线程推进后的新代次，读取端按世代丢掉旧存量，新写进来的采样照常交付。
    Flush {
        epoch: u64,
    },
    Shutdown,
}

/// 渲染线程的回执。
#[derive(Clone, Debug)]
pub enum RenderResponse {
    Configured {
        request_id: u64,
        format: ExclusiveFormat,
        device_name: String,
        /// 流实际落在哪台设备上，可能因选定设备已拔出而退回默认设备。
        device_endpoint: String,
    },
    Failed {
        request_id: u64,
        message: String,
    },
    /// 已建立的流中途失效，如拔卡、驱动复位、写入失败。控制线程据此退避重建。
    DeviceLost {
        message: String,
    },
}

/// 渲染线程与控制线程共享的几个标志。
#[derive(Clone)]
pub struct RenderShared {
    sync: ProducerSync,
    /// 按设备事件确认已经播出的源样本数，不含预填与欠载静音。
    pub written: Arc<AtomicU64>,
    written_epoch: Arc<AtomicU64>,
    /// 当前曲目自然放完并排空时写入的代次。只有与 `flush_epoch` 相等才算当前代次已放完，
    /// 避免旧曲目排空在 `Flush` 到达前误标刚切入的新曲目。
    finished_epoch: Arc<AtomicU64>,
    /// 每次换曲或 seek 由控制线程递增；从 1 起算，`finished_epoch == 0` 表示尚未放完。
    flush_epoch: Arc<AtomicU64>,
    /// 累计欠载采样数，即环内无数据、只能以静音填充的那部分。
    /// 仅在推送线程尚未报告完工时计入；曲尾按 `DRAIN_LINGER` 有意补齐的静音不计。
    pub starved: Arc<AtomicU64>,
    /// 流起播次数。同一台设备上换曲不应使其增长；一旦增长即表示流被停止后重新启动，
    /// 而重新抢占设备与锁定时钟在独占模式下可以听出。
    pub stream_starts: Arc<AtomicU64>,
}

impl RenderShared {
    pub fn new() -> Self {
        Self::with_sync(ProducerSync::new())
    }

    pub fn with_sync(sync: ProducerSync) -> Self {
        Self {
            sync,
            written: Arc::new(AtomicU64::new(0)),
            written_epoch: Arc::new(AtomicU64::new(1)),
            finished_epoch: Arc::new(AtomicU64::new(0)),
            flush_epoch: Arc::new(AtomicU64::new(1)),
            starved: Arc::new(AtomicU64::new(0)),
            stream_starts: Arc::new(AtomicU64::new(0)),
        }
    }

    /// 控制线程在换曲或 seek 时同步推进代次并清零位置，返回新代次随 `RenderCommand::Flush` 下发。
    /// 即使渲染线程在 `Flush` 到达前刚好完成旧曲目排空，它写回的仍是旧代次，不会把新曲目误判为已播完。
    pub fn begin_flush(&self) -> u64 {
        let next = self.flush_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        self.finished_epoch.store(0, Ordering::SeqCst);
        next
    }

    /// 当前代次已播出的源样本数。切换命令尚未处理时从零报告。
    pub fn played_samples(&self) -> u64 {
        let epoch = self.written_epoch.load(Ordering::Acquire);
        let samples = self.written.load(Ordering::Acquire);
        if epoch == self.current_epoch() {
            samples
        } else {
            0
        }
    }

    /// 当前播放代次编号。
    #[must_use]
    pub fn current_epoch(&self) -> u64 {
        self.flush_epoch.load(Ordering::Acquire)
    }

    /// 当前代次是否已自然放完。
    #[must_use]
    pub fn is_finished(&self) -> bool {
        let finished = self.finished_epoch.load(Ordering::Acquire);
        finished != 0 && finished == self.flush_epoch.load(Ordering::Acquire)
    }

    /// 渲染线程确认本代排空后上报完工；仅当 `epoch` 仍为最新代次且首次上报时返回 `true`。
    pub fn mark_finished(&self, epoch: u64) -> bool {
        if epoch == 0 || self.flush_epoch.load(Ordering::Acquire) != epoch {
            return false;
        }
        let previous = self.finished_epoch.swap(epoch, Ordering::SeqCst);
        previous != epoch && self.flush_epoch.load(Ordering::Acquire) == epoch
    }

    /// 起一代新的推送线程，返回它的世代号。
    #[cfg(test)]
    pub fn begin_producer(&self) -> u64 {
        self.sync.begin_producer()
    }

    /// 交给推送线程的完工标志；其中写入的是该线程所属世代的编号。
    #[cfg(test)]
    pub fn done_flag(&self) -> Arc<AtomicU64> {
        self.sync.done_flag()
    }

    /// 当前这一代推送线程是否已经把整首写完。
    pub fn producer_done(&self) -> bool {
        self.sync.is_producer_done()
    }
}

impl Default for RenderShared {
    fn default() -> Self {
        Self::new()
    }
}

/// 渲染线程主体。返回时独占流已经关掉。
/// 两个通道按值收，线程主体要长期持有它们。
#[allow(clippy::needless_pass_by_value)]
pub fn run(
    commands: Receiver<RenderCommand>,
    responses: Sender<RenderResponse>,
    reader: RingReader,
    shared: RenderShared,
    open: OpenStream,
) {
    let epoch = shared.current_epoch();
    let mut renderer = Renderer {
        dop: false,
        marker: 5,
        reader,
        stream: None,
        format: None,
        volume: 1.0,
        fade: Fade::idle(),
        last_gain: 0.0,
        last_frame: Vec::new(),
        pending_samples: 0,
        event_timeout_ms: EVENT_MARGIN_MS,
        last_event: Instant::now(),
        last_probe: Instant::now(),
        flushing: false,
        playing: false,
        epoch,
        drain_deadline: None,
        release_deadline: None,
        shared,
        samples: Vec::new(),
        bytes: Vec::new(),
        underrun: Underrun::new(),
        open,
        responses: responses.clone(),
    };

    crate::rt::init_logging();
    // 守卫必须活到线程结束，`Drop` 时才会归还 MMCSS 凭据。
    let _priority = crate::rt::AudioPriority::promote();

    log::info!("独占输出渲染线程已启动");

    loop {
        if renderer.playing {
            let mut shutting_down = false;
            while let Ok(command) = commands.try_recv() {
                match command {
                    RenderCommand::Shutdown => {
                        shutting_down = true;
                        break;
                    }
                    other => renderer.handle(other),
                }
            }
            if shutting_down {
                break;
            }

            if renderer.playing {
                renderer.pump();
            }
            renderer.release_if_idle();
            continue;
        }

        // 空闲态阻塞等命令，不再每 10ms 空转。只有淡出尚未走完或独占流还在宽限期内时
        // 才按截止时刻醒来；其余时间完全由命令通道唤醒。
        let command = match renderer.wake_deadline() {
            Some(deadline) => match commands.recv_deadline(deadline) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match commands.recv() {
                Ok(command) => Some(command),
                Err(_) => break,
            },
        };
        match command {
            Some(RenderCommand::Shutdown) => break,
            Some(other) => renderer.handle(other),
            None => {}
        }

        renderer.advance_fade();
        renderer.release_if_idle();
    }

    renderer.shutdown();
    log::info!("独占输出渲染线程已退出");
}

/// WASAPI little-endian stereo. Each frame has one marker shared by both channels.
/// MSB first on the wire. Left-align 24 valid bits in a 32-bit container.
pub(crate) fn pack_dop(out: &mut [u8], format: PcmFormat, words: &[f32], marker: &mut u8) {
    let width = if format == PcmFormat::I24 { 3 } else { 4 };
    let mut input = words.iter();
    for frame in out.chunks_exact_mut(width * 2) {
        for sample in frame.chunks_exact_mut(width) {
            let [lo, hi] = input.next().map_or(0x6969, |v| *v as u16).to_le_bytes();
            sample.copy_from_slice(&[0, lo, hi, *marker][4 - width..]);
        }
        *marker = !*marker;
    }
}

struct Renderer {
    dop: bool,
    marker: u8,
    reader: RingReader,
    stream: Option<Box<dyn RenderStream>>,
    format: Option<ExclusiveFormat>,
    volume: f32,
    fade: Fade,
    last_gain: f32,
    last_frame: Vec<f32>,
    pending_samples: u64,
    event_timeout_ms: u32,
    last_event: Instant,
    last_probe: Instant,
    flushing: bool,
    playing: bool,
    /// 渲染线程当前正在播放的代次，仅在收到 `RenderCommand::Flush` 后更新。
    epoch: u64,
    /// 环已排空、正在等设备缓冲播完的时刻。
    drain_deadline: Option<Instant>,
    /// 已上报放完、独占流仍在保留的截止时刻。到点仍无新曲目则释放设备。
    release_deadline: Option<Instant>,
    shared: RenderShared,
    samples: Vec<f32>,
    bytes: Vec<u8>,
    underrun: Underrun,
    open: OpenStream,
    responses: Sender<RenderResponse>,
}

impl Renderer {
    fn handle(&mut self, command: RenderCommand) {
        match command {
            RenderCommand::Shutdown => {}

            RenderCommand::Configure {
                request_id,
                device,
                preferred,
                dop,
            } => {
                // 独占具有排他性，不先释放现有流，新的流永远无法开启，因设备已被本进程占用。
                // 顺序错误表现为「初始化超时」，而非明确的错误信息。
                self.stop_stream();
                self.stream = None;
                self.drain_deadline = None;
                self.release_deadline = None;

                let opened = (self.open)(device.as_deref(), preferred, dop);
                let reply = match opened {
                    Ok(stream) => {
                        let format = stream.format();
                        let device_name = stream.device_name().to_owned();
                        let device_endpoint = stream.device_endpoint().to_owned();
                        let frames = stream.buffer_frames();
                        self.samples
                            .resize(frames * usize::from(format.channels), 0.0);
                        self.bytes.reserve(frames * usize::from(format.block_align));
                        self.last_frame.resize(usize::from(format.channels), 0.0);
                        let period_ms =
                            (frames as u64 * 1_000).div_ceil(u64::from(format.sample_rate.max(1)));
                        self.event_timeout_ms = (period_ms as u32).saturating_add(EVENT_MARGIN_MS);
                        self.dop = dop;
                        self.format = Some(format);
                        self.stream = Some(stream);
                        // 新设备上从静音起播，起播时 `start()` 会从当前增益淡入到 1.0，
                        // 这里若留在 1.0 就成了 `1.0 -> 1.0`，完全没有淡入，容易爆音。
                        self.fade = Fade::silent();
                        self.playing = false;
                        RenderResponse::Configured {
                            request_id,
                            format,
                            device_name,
                            device_endpoint,
                        }
                    }
                    Err(err) => {
                        self.format = None;
                        RenderResponse::Failed {
                            request_id,
                            message: err.to_string(),
                        }
                    }
                };
                let _ = self.responses.send(reply);
            }

            RenderCommand::Start => self.start(),
            RenderCommand::Pause => {
                self.release_deadline = None;
                self.fade.to(0.0, FadeThen::Pause);
            }
            RenderCommand::Stop => {
                self.release_deadline = None;
                self.fade.to(0.0, FadeThen::Stop);
            }
            RenderCommand::SetVolume(volume) => self.volume = volume.clamp(0.0, 1.0),

            RenderCommand::Flush { epoch } => {
                self.epoch = epoch;
                self.shared.written.store(0, Ordering::Relaxed);
                self.shared.written_epoch.store(epoch, Ordering::Release);
                self.pending_samples = 0;
                self.fade = Fade::silent();
                self.flushing = self.playing && self.last_gain != 0.0;
                if !self.flushing {
                    self.reader.discard_stale();
                }
                self.drain_deadline = None;
                self.release_deadline = None;
                self.underrun.reset();
            }
        }
    }

    fn start(&mut self) {
        // 新曲目到来，宽限作废，该曲接在仍开着的那条流上，此时上一首刚放完而流尚未释放。
        self.release_deadline = None;
        if self.playing {
            // Start 也可能紧跟 Flush，目标增益留给旧音频淡出之后的新数据。
            if matches!(self.fade.then, FadeThen::Pause | FadeThen::Stop) || self.fade.target < 1.0
            {
                self.fade.to(1.0, FadeThen::Nothing);
            }
            return;
        }
        let Some(stream) = self.stream.as_ref() else {
            return;
        };
        // WASAPI prefill already emitted one complete buffer of marked silence.
        self.marker = if stream.buffer_frames().is_multiple_of(2) {
            5
        } else {
            0xfa
        };
        let started = stream.start();
        if let Err(err) = started {
            self.fail_stream(format!("启动独占流失败：{err}"));
            return;
        }
        self.shared.stream_starts.fetch_add(1, Ordering::Relaxed);
        self.playing = true;
        self.last_event = Instant::now();
        self.last_probe = self.last_event;
        self.drain_deadline = None;
        // 从当前增益淡入到 1.0，暂停后恢复则由 0 起始。
        self.fade.to(1.0, FadeThen::Nothing);
    }

    /// 空闲态下一次必须醒来的时刻。淡出进行中按 `IDLE_SLICE` 推进，设备宽限期到点释放；
    /// 两者都没有时返回 `None`，调用方可以无限阻塞等命令。
    fn wake_deadline(&self) -> Option<Instant> {
        let fading = self.fade.factor != self.fade.target || self.fade.then != FadeThen::Nothing;
        let fade_at = fading.then(|| Instant::now() + IDLE_SLICE);
        match (fade_at, self.release_deadline) {
            (Some(fade), Some(release)) => Some(fade.min(release)),
            (fade, release) => fade.or(release),
        }
    }

    /// 播放结束后的空闲宽限期已满，关闭独占流，不再占用设备。
    fn release_if_idle(&mut self) {
        let Some(deadline) = self.release_deadline else {
            return;
        };
        if Instant::now() < deadline {
            return;
        }
        self.release_deadline = None;
        self.stop_stream();
    }

    /// 按挂钟时间推进淡入淡出，走完就执行挂起的动作。
    fn advance_fade(&mut self) {
        let action = self.fade.advance();
        self.finish_fade(action);
    }

    fn finish_fade(&mut self, action: FadeThen) {
        match action {
            FadeThen::Nothing => {}
            FadeThen::Pause => {
                self.stop_stream();
                self.fade.jump(0.0);
            }
            FadeThen::Stop => {
                self.stop_stream();
                self.shared.written.store(0, Ordering::SeqCst);
                // 停播后回到静音起点，下一次 `Start` 才能重新淡入。
                self.fade.jump(0.0);
            }
        }
    }

    fn stop_stream(&mut self) {
        if self.playing
            && let Some(stream) = self.stream.as_ref()
        {
            let _ = stream.stop();
        }
        if self.flushing {
            self.reader.discard_stale();
        }
        self.flushing = false;
        self.pending_samples = 0;
        self.last_gain = 0.0;
        self.last_frame.fill(0.0);
        self.playing = false;
    }

    /// 设备操作失败时停掉这条流，并让控制线程知道。
    /// `playing` 必须同步置假，否则外层循环会立刻再次 `pump`，在死设备上空转。
    fn fail_stream(&mut self, message: String) {
        log::warn!("独占输出中断：{message}");
        self.stop_stream();
        self.stream = None;
        self.format = None;
        self.drain_deadline = None;
        self.release_deadline = None;
        let _ = self.responses.send(RenderResponse::DeviceLost { message });
    }

    /// 等一次设备事件，把缓冲里的空间填满。
    fn pump(&mut self) {
        let Some(format) = self.format else {
            return;
        };
        if self.stream.is_none() {
            return;
        }

        // 先区分「等到超时」和「设备报错」。超时是正常轮询，不能当成流失效。
        let waited = self
            .stream
            .as_ref()
            .map(|stream| stream.wait_event(self.event_timeout_ms));
        match waited {
            Some(Ok(true)) => self.last_event = Instant::now(),
            Some(Ok(false)) => {
                let now = Instant::now();
                if now.duration_since(self.last_event) >= DEVICE_PROBE_AFTER
                    && now.duration_since(self.last_probe) >= DEVICE_PROBE_AFTER
                {
                    self.last_probe = now;
                    if let Some(Err(err)) = self.stream.as_ref().map(|stream| stream.probe()) {
                        self.fail_stream(format!("设备事件连续超时：{err}"));
                        return;
                    }
                }
                if now.duration_since(self.last_event) >= FADE {
                    self.advance_fade();
                }
                return;
            }
            None => return,
            Some(Err(err)) => {
                self.fail_stream(format!("等待设备事件失败：{err}"));
                return;
            }
        }

        if self.epoch == self.shared.current_epoch() {
            self.shared
                .written
                .fetch_add(self.pending_samples, Ordering::SeqCst);
        }
        self.pending_samples = 0;

        // 最后一包淡出已被设备消费，这时才执行停流。
        if !self.flushing
            && self.last_gain == 0.0
            && self.fade.target == 0.0
            && self.fade.then != FadeThen::Nothing
        {
            let action = std::mem::replace(&mut self.fade.then, FadeThen::Nothing);
            self.finish_fade(action);
            return;
        }

        let frames = match self.stream.as_ref().map(|stream| stream.available_frames()) {
            Some(Ok(frames)) => frames,
            Some(Err(err)) => {
                self.fail_stream(format!("查询设备空间失败：{err}"));
                return;
            }
            None => return,
        };
        if frames == 0 {
            return;
        }
        let channels = usize::from(format.channels);
        let needed = frames * channels;
        let samples = &mut self.samples[..needed];
        if self.dop {
            let filled = self.reader.read_current(samples);
            if filled < needed && !self.shared.producer_done() {
                self.shared
                    .starved
                    .fetch_add((needed - filled) as u64, Ordering::Relaxed);
                self.underrun.record(needed - filled);
            }
            self.bytes
                .resize(frames * usize::from(format.block_align), 0);
            let audible = if self.volume == 0.0 { 0 } else { filled };
            pack_dop(
                &mut self.bytes,
                format.samples,
                &samples[..audible],
                &mut self.marker,
            );
            if let Some(stream) = self.stream.as_ref()
                && let Err(err) = stream.write(frames, &self.bytes)
            {
                self.fail_stream(format!("DoP: {err}"));
                return;
            }
            self.pending_samples = filled as u64;
            self.check_drained();
            return;
        }
        let gain_start = self.last_gain;
        let target = self.volume * self.fade.target;
        let ramp_frames = |duration: Duration| {
            (u128::from(format.sample_rate) * duration.as_nanos())
                .div_ceil(1_000_000_000)
                .max(1) as usize
        };

        let (filled, gain_end) = if self.flushing {
            let fade_frames = frames.min(ramp_frames(FLUSH_FADE).saturating_add(1));
            let fade_samples = fade_frames * channels;
            let read = self.reader.read_stale(&mut samples[..fade_samples]);
            // 曲尾或欠载时没有足够的旧数据；用最后一个源帧接续至静音。
            if read >= channels {
                self.last_frame
                    .copy_from_slice(&samples[read - channels..read]);
            }
            for frame in samples[read..fade_samples].chunks_exact_mut(channels) {
                frame.copy_from_slice(&self.last_frame);
            }
            apply_gain(&mut samples[..fade_samples], channels, gain_start, 0.0);
            samples[fade_samples..].fill(0.0);
            (0, 0.0)
        } else {
            let filled = if self.epoch == self.shared.current_epoch() {
                self.reader.read_current(samples)
            } else {
                0
            };
            samples[filled..].fill(0.0);
            self.last_frame
                .copy_from_slice(&samples[needed - channels..]);
            if filled < needed && !self.shared.producer_done() {
                let missing = needed - filled;
                self.shared
                    .starved
                    .fetch_add(missing as u64, Ordering::Relaxed);
                self.underrun.record(missing);
            }
            let max_step = frames.saturating_sub(1).max(1) as f32 / ramp_frames(FADE) as f32;
            let gain_end = target.clamp(gain_start - max_step, gain_start + max_step);
            apply_gain(samples, channels, gain_start, gain_end);
            (filled, gain_end)
        };

        let written = {
            let payload: &[u8] = if format.samples == PcmFormat::F32 {
                // 可直接零拷贝，f32 的内存布局正是设备要的字节布局。
                capstan_audio_simd::f32_as_bytes(&self.samples[..needed])
            } else {
                capstan_audio_simd::write(&self.samples[..needed], format.samples, &mut self.bytes);
                &self.bytes
            };
            self.stream
                .as_ref()
                .map(|stream| stream.write(frames, payload))
        };
        match written {
            Some(Ok(())) => {}
            Some(Err(err)) => {
                self.fail_stream(format!("写入设备失败：{err}"));
                return;
            }
            None => return,
        }
        self.last_gain = gain_end;
        self.fade.factor = if self.volume > 0.0 {
            (gain_end / self.volume).clamp(0.0, 1.0)
        } else {
            self.fade.target
        };
        if self.flushing {
            self.flushing = false;
            self.reader.discard_stale();
            self.last_frame.fill(0.0);
        }
        self.pending_samples = filled as u64;
        self.check_drained();
    }

    /// 推送已结束且环已排空。整首已播放完毕，如实上报，但暂不停止流。
    /// 宽限到点仍无新曲目时，才交给 [`Self::release_if_idle`] 释放设备。
    fn check_drained(&mut self) {
        if !self.shared.producer_done() {
            return;
        }
        if self.reader.pending() > 0 {
            self.drain_deadline = None;
            return;
        }

        // 环空了不代表设备缓冲里的内容已经播完，再写入一小段静音等待其播放完毕。
        let linger = DRAIN_LINGER.max(Duration::from_millis(u64::from(self.event_timeout_ms)));
        let deadline = *self
            .drain_deadline
            .get_or_insert_with(|| Instant::now() + linger);
        if Instant::now() < deadline {
            return;
        }

        if self.shared.mark_finished(self.epoch) {
            self.release_deadline = Some(Instant::now() + IDLE_GRACE);
        }
    }

    fn shutdown(&mut self) {
        self.stop_stream();
        self.stream = None;
    }
}

/// 每帧共用同一增益，与上一个包严格接续。
fn apply_gain(samples: &mut [f32], channels: usize, start: f32, end: f32) {
    if start == 1.0 && end == 1.0 {
        return;
    }
    let mut frames = samples.chunks_exact_mut(channels);
    let Some(last) = frames.next_back() else {
        return;
    };
    let step = (end - start) / frames.len().max(1) as f32;
    let mut gain = start;
    let (min, max) = (start.min(end), start.max(end));
    for frame in frames {
        for sample in frame {
            *sample *= gain.clamp(min, max);
        }
        gain += step;
    }
    for sample in last {
        *sample *= end;
    }
}

/// 增益包络。
#[derive(Clone, Copy, Debug)]
struct Fade {
    from: f32,
    factor: f32,
    target: f32,
    then: FadeThen,
    start: Instant,
    duration: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FadeThen {
    Nothing,
    Pause,
    Stop,
}

impl Fade {
    fn idle() -> Self {
        Self {
            from: 1.0,
            factor: 1.0,
            target: 1.0,
            then: FadeThen::Nothing,
            start: Instant::now(),
            duration: Duration::ZERO,
        }
    }

    /// 静音起点。设备起播、Flush 与停播之后回到这里，让下一次 `to(1.0)` 真正从 0 淡入。
    fn silent() -> Self {
        Self {
            from: 0.0,
            factor: 0.0,
            target: 0.0,
            then: FadeThen::Nothing,
            start: Instant::now(),
            duration: Duration::ZERO,
        }
    }

    fn to(&mut self, target: f32, then: FadeThen) {
        self.from = self.factor;
        self.target = target.clamp(0.0, 1.0);
        self.then = then;
        self.start = Instant::now();
        self.duration = FADE;
    }

    /// 立即到位，不淡。
    fn jump(&mut self, value: f32) {
        self.from = value;
        self.factor = value;
        self.target = value;
        self.then = FadeThen::Nothing;
        self.duration = Duration::ZERO;
    }

    /// 推进到当前时刻，返回这一步要执行的动作；该动作只返回一次。
    fn advance(&mut self) -> FadeThen {
        if self.factor != self.target {
            let elapsed = self.start.elapsed();
            if elapsed < self.duration {
                let progress = elapsed.as_secs_f32() / self.duration.as_secs_f32();
                self.factor = ease(self.from, self.target, progress);
                return FadeThen::Nothing;
            }
            // 走完了，落点严格等于目标，不做浮点外推。
            self.factor = self.target;
        }

        // 已到位。挂起的动作只执行一次；纯淡入即 `then` 为 Nothing 时也走这里，返回 Nothing。
        let then = self.then;
        self.then = FadeThen::Nothing;
        then
    }
}

/// 线性插值到 `progress` 处，落点严格夹在两端之间。
fn ease(from: f32, target: f32, progress: f32) -> f32 {
    from + (target - from) * progress.clamp(0.0, 1.0)
}

struct Underrun {
    samples: u64,
    since: Instant,
}

impl Underrun {
    fn new() -> Self {
        Self {
            samples: 0,
            since: Instant::now(),
        }
    }

    fn reset(&mut self) {
        self.samples = 0;
        self.since = Instant::now();
    }

    fn record(&mut self, missing: usize) {
        self.samples += missing as u64;
        if self.since.elapsed() >= UNDERRUN_REPORT {
            // 实时线程不能直接拿日志锁或写盘；交给独立线程处理。
            crate::rt::report_underrun(self.samples);
            self.reset();
        }
    }
}

#[cfg(test)]
mod tests;
