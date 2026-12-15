//! 独占输出后端，`capstan_audio::AudioBackend` 的 WASAPI 独占实现。
//! 与共享后端共用 [`capstan_audio::MixPipeline`] 与无锁采样环；
//! 本后端仅负责 WASAPI 独占格式协商、渲染线程驱动与失联退避重建。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use capstan_audio::decode::{Segment, TrackDecoder};
use capstan_audio::mix::{MixPlan, NextTrack};
use capstan_audio::push::DEFAULT_WATERMARK_SECONDS;
use capstan_audio::{
    AudioBackend, AudioError, BackendNotice, LoadedTrack, MIN_LEAD_EXCLUSIVE, MixPipeline,
    OutputFormat, PreparedNext, PreparedTrack,
};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};

use crate::device::{ExclusiveFormat, OpenStream, endpoint_of, open_stream};
use crate::error::{ExclusiveError, Result};
use crate::render::{self, RenderCommand, RenderResponse, RenderShared};

/// 等协商回执的最长时间。设备被别的程序占着时初始化要重试，但也不能无限等。
const CONFIGURE_TIMEOUT: Duration = Duration::from_secs(5);
/// 流中断后的首次重试间隔；此后按倍数退避，避免在故障设备上反复重试。
const RETRY_INITIAL: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(2);

pub struct ExclusiveBackend {
    commands: Sender<RenderCommand>,
    responses: Receiver<RenderResponse>,
    render_thread: Option<JoinHandle<()>>,
    shared: RenderShared,
    pipeline: MixPipeline,
    format: Option<ExclusiveFormat>,
    /// 当前流真正落在哪台设备上（WASAPI endpoint）。选定设备不可用时开流会退回默认设备，
    /// 所以它与 `device_id` 并不总是一回事。
    opened_endpoint: Option<String>,
    device_name: String,
    /// 用户选定的设备稳定标识；`None` 跟随系统默认。
    device_id: Option<String>,
    /// Configure 请求号。超时后迟到的回执带旧号，必须丢弃而不是配给下一轮。
    configure_seq: u64,
    /// 当前是否有一条能用的流。失联或协商失败时置假，`load` 会据此重新协商。
    stream_alive: bool,
    /// 当前曲目的声源口径，失联重建时按它重新协商。
    preferred: Option<(u32, u16)>,
    /// 流失联后的待重建状态；`None` 表示链路正常。
    loss: Option<LostStream>,
    /// 需要上浮给音频线程的异步通知（中断、恢复与换段）。
    notices: VecDeque<BackendNotice>,
    caps: Option<(String, capstan_audio::capabilities::Capabilities)>,
    dsd_route: String,
    dop_device: Option<String>,
    dop: bool,
    volume: f32,
}

/// 一次待重建的失联状态。
struct LostStream {
    message: String,
    attempts: u32,
    next_retry: Instant,
    /// 中断已经上报过，进程内不要每拍重复上报。
    reported: bool,
}

impl ExclusiveBackend {
    /// 打开独占后端。会立刻协商一次格式。协商不过就说明这台设备用不了独占，
    /// 由上层回退到共享后端。
    pub fn open(device_id: Option<&str>) -> Result<Self> {
        Self::open_with(device_id, Box::new(open_stream))
    }

    fn open_with(device_id: Option<&str>, open: OpenStream) -> Result<Self> {
        let (pipeline, reader, sync) =
            MixPipeline::new(false, DEFAULT_WATERMARK_SECONDS, MIN_LEAD_EXCLUSIVE);
        let (commands, command_rx) = bounded::<RenderCommand>(32);
        let (response_tx, responses) = bounded::<RenderResponse>(8);
        let shared = RenderShared::with_sync(sync);

        let thread_shared = shared.clone();
        let render_thread = std::thread::Builder::new()
            .name("capstan-exclusive-render".to_owned())
            .spawn(move || render::run(command_rx, response_tx, reader, thread_shared, open))
            .map_err(ExclusiveError::ThreadSpawn)?;

        let mut backend = Self {
            commands,
            responses,
            render_thread: Some(render_thread),
            shared,
            pipeline,
            format: None,
            opened_endpoint: None,
            device_name: String::new(),
            device_id: device_id.map(str::to_owned),
            configure_seq: 0,
            stream_alive: false,
            preferred: None,
            loss: None,
            notices: VecDeque::new(),
            caps: None,
            dsd_route: String::new(),
            dop_device: None,
            dop: false,
            volume: 1.0,
        };

        if let Err(err) = backend.configure(device_id.map(str::to_owned), None) {
            backend.shutdown();
            return Err(err);
        }
        Ok(backend)
    }

    /// 当前协商到的格式，UI 用它显示「是否位完美」。
    pub fn format(&self) -> Option<ExclusiveFormat> {
        self.format
    }

    /// 当前独占流所在设备的友好名。
    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// 累计欠载采样数，即环内无数据、只能以静音填充设备的那部分。
    pub fn underrun_samples(&self) -> u64 {
        self.shared.starved.load(Ordering::Relaxed)
    }

    /// 独占流起播过几次。同一台设备上连续放两首时这个数不应增加。
    pub fn stream_starts(&self) -> u64 {
        self.shared.stream_starts.load(Ordering::Relaxed)
    }

    fn output_format(&self) -> Result<OutputFormat> {
        self.format
            .map(|f| OutputFormat::new(f.sample_rate, f.channels))
            .ok_or_else(|| ExclusiveError::Initialize("独占格式尚未协商".to_owned()))
    }

    /// 让渲染线程协商一次。`preferred` 是声源口径，设备能接受就是位完美直出。
    fn configure(&mut self, device: Option<String>, preferred: Option<(u32, u16)>) -> Result<()> {
        self.configure_mode(device, preferred, false)
    }

    fn configure_mode(
        &mut self,
        device: Option<String>,
        preferred: Option<(u32, u16)>,
        dop: bool,
    ) -> Result<()> {
        self.configure_seq = self.configure_seq.wrapping_add(1);
        let request_id = self.configure_seq;
        self.commands
            .send(RenderCommand::Configure {
                dop,
                request_id,
                device,
                preferred,
            })
            .map_err(|_| ExclusiveError::Cancelled)?;

        let deadline = Instant::now() + CONFIGURE_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.drain_responses();
                self.stream_alive = false;
                return Err(ExclusiveError::Initialize("独占初始化超时".to_owned()));
            }

            match self.responses.recv_timeout(remaining) {
                Ok(RenderResponse::Configured {
                    request_id: id,
                    format,
                    device_name,
                    device_endpoint,
                }) if id == request_id => {
                    log::info!(
                        "独占输出：{} @ {} Hz / {} ch / {}",
                        device_name,
                        format.sample_rate,
                        format.channels,
                        format.describe()
                    );
                    if dop
                        && (preferred != Some((format.sample_rate, format.channels))
                            || format.channels != 2
                            || !matches!(
                                format.samples,
                                capstan_audio_simd::PcmFormat::I24
                                    | capstan_audio_simd::PcmFormat::I32
                            )
                            || device_endpoint.is_empty()
                            || self.dop_device.as_deref().map(endpoint_of)
                                != Some(device_endpoint.as_str()))
                    {
                        self.stream_alive = false;
                        return Err(ExclusiveError::Unsupported(
                            "DoP format or endpoint mismatch".into(),
                        ));
                    }
                    self.dop = dop;
                    self.format = Some(format);
                    self.device_name = device_name;
                    self.opened_endpoint = Some(device_endpoint);
                    self.stream_alive = true;
                    return Ok(());
                }
                Ok(RenderResponse::Failed {
                    request_id: id,
                    message,
                }) if id == request_id => {
                    self.stream_alive = false;
                    return Err(ExclusiveError::Unsupported(message));
                }
                // 已超时那一轮的迟到回执，丢弃后继续等本轮结果，不能错配给本轮。
                Ok(RenderResponse::Configured { .. } | RenderResponse::Failed { .. }) => {}
                Ok(RenderResponse::DeviceLost { message }) => self.note_lost(message),
                Err(RecvTimeoutError::Timeout) => {
                    self.drain_responses();
                    self.stream_alive = false;
                    return Err(ExclusiveError::Initialize("独占初始化超时".to_owned()));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.stream_alive = false;
                    return Err(ExclusiveError::Cancelled);
                }
            }
        }
    }

    /// 保证当前流的口径能接下这一首。现成口径就能位完美直出时不动设备，重开流要几百毫秒。
    fn ensure_format(&mut self, preferred: (u32, u16)) -> Result<()> {
        if !self.dop
            && self.stream_alive
            && self
                .format
                .is_some_and(|format| format.is_bit_perfect_for(preferred.0, preferred.1))
        {
            return Ok(());
        }
        let device = self.device_id.clone();
        self.configure(device, Some(preferred))?;
        self.loss = None;
        Ok(())
    }

    /// 当前独占流是否已经落在目标设备上。
    fn stream_is_on(&self, wanted: Option<&str>) -> bool {
        if !self.stream_alive {
            return false;
        }
        let Some(opened) = self.opened_endpoint.as_deref() else {
            return false;
        };
        match wanted {
            Some(id) => endpoint_of(id) == opened,
            None => capstan_audio::device::default_device_id()
                .is_some_and(|current| endpoint_of(&current) == opened),
        }
    }

    fn rebuild(
        &mut self,
        decoder: TrackDecoder,
        prefilled: bool,
        path: &Path,
        start: Duration,
        autoplay: bool,
    ) -> Result<Duration> {
        let rate = decoder.dsd_rate();
        self.dsd_route.clear();
        if rate.is_some() && decoder.channels() == 2 {
            let id = self
                .device_id
                .clone()
                .or_else(capstan_audio::device::default_device_id);
            if let Some(id) = id
                && self.caps.as_ref().is_none_or(|(key, _)| key != &id)
            {
                self.caps = capstan_audio::capabilities::probe(&id).map(|caps| (id, caps));
            }
        }
        if self.dop_requested()
            && rate.is_some_and(|hz| {
                self.caps
                    .as_ref()
                    .is_none_or(|(_, caps)| caps.carrier(hz / 16))
            })
            && let Ok(source) = capstan_audio::decode::DopSource::open(path, start)
        {
            let target = (source.rate(), 2);
            let ready = self.dop
                && self.preferred == Some(target)
                && self.stream_is_on(self.device_id.as_deref());
            if ready
                || self
                    .configure_mode(self.device_id.clone(), Some(target), true)
                    .inspect_err(|e| log::warn!("DoP unavailable, using PCM: {e}"))
                    .is_ok()
            {
                self.dsd_route = format!(
                    "DSD{} ({} Hz) → ",
                    target.0 * 16
                        / if target.0.is_multiple_of(44100) {
                            44100
                        } else {
                            48000
                        },
                    target.0 * 16
                );
                self.preferred = Some(target);
                self.loss = None;
                let commands = &self.commands;
                let shared = &self.shared;
                let duration = self
                    .pipeline
                    .rebuild_dop(source, path, start, autoplay, || {
                        let _ = commands.send(RenderCommand::Flush {
                            epoch: shared.begin_flush(),
                        });
                    })?;
                let _ = commands.send(if autoplay {
                    RenderCommand::Start
                } else {
                    RenderCommand::Pause
                });
                return Ok(duration);
            }
        }
        if let Some(rate) = rate {
            let mut source = (rate / 32).max(decoder.sample_rate());
            while source > 768000 {
                source /= 2;
            }
            let stereo = decoder.channels() == 2;
            let caps = self.caps.as_ref().map(|(_, c)| c).filter(|_| stereo);
            let target = caps.map_or(source, |c| c.pcm_target(source));
            let reason = if !stereo {
                "仅双声道支持 DoP".to_owned()
            } else if caps.is_some_and(|c| !c.carrier(rate / 16)) {
                format!("设备缺少 {} Hz 的 DoP 整数载波", rate / 16)
            } else if self.dop_requested() {
                format!("DoP {} Hz 独占协商失败", rate / 16)
            } else {
                "未启用 DoP".to_owned()
            };
            let preferred = (target, decoder.channels());
            self.ensure_format(preferred)?;
            self.preferred = Some(preferred);
            let actual = self.output_format()?.sample_rate;
            while source > actual && source > 96000 {
                source /= 2;
            }
            let (decoder, prefilled) = if decoder.sample_rate() == source {
                (decoder, prefilled)
            } else {
                (TrackDecoder::open_dsd_pcm(path, source)?, false)
            };
            let via = if actual == decoder.sample_rate() {
                String::new()
            } else {
                format!("PCM {} Hz → ", decoder.sample_rate())
            };
            self.dsd_route = format!(
                "{reason} · DSD{} ({} Hz) → {via}PCM ",
                rate / if rate.is_multiple_of(44100) {
                    44100
                } else {
                    48000
                },
                rate
            );
            return self.rebuild_with_next(decoder, prefilled, path, start, autoplay, None, None);
        }
        if self.dop || !self.stream_alive {
            let preferred = (decoder.sample_rate(), decoder.channels());
            self.ensure_format(preferred)?;
            self.preferred = Some(preferred);
        }
        self.rebuild_with_next(decoder, prefilled, path, start, autoplay, None, None)
    }

    fn dop_requested(&self) -> bool {
        self.dop_device.is_some() && self.dop_device == self.device_id
    }

    fn rebuild_with_next(
        &mut self,
        decoder: TrackDecoder,
        prefilled: bool,
        path: &Path,
        start: Duration,
        autoplay: bool,
        preinstalled: Option<(Segment, LoadedTrack)>,
        track_id: Option<capstan_core::TrackId>,
    ) -> Result<Duration> {
        let format = self.output_format()?;
        let shared = self.shared.clone();
        let commands = self.commands.clone();

        let duration = self.pipeline.rebuild_with_next(
            format,
            decoder,
            prefilled,
            path,
            track_id,
            start,
            autoplay,
            preinstalled,
            move || {
                // 同步推进代次并清零位置，再随 `Flush` 下发新代次：
                // 即使渲染线程在 `Flush` 到达前刚好排空旧曲目，它写回的仍是旧代次，
                // 不会把新曲目误标为已播完。
                let epoch = shared.begin_flush();
                let _ = commands.send(RenderCommand::Flush { epoch });
            },
        )?;

        if autoplay {
            let _ = self.commands.send(RenderCommand::Start);
        } else {
            // 暂停会在旧音频淡完后停流，保留新曲目已预读的样本。
            let _ = self.commands.send(RenderCommand::Pause);
        }
        Ok(duration)
    }

    fn shutdown(&mut self) {
        // 渲染线程用阻塞 `send` 发回执；通道满时它会卡在发送上，永远读不到 Shutdown。
        // 先排空再 join，避免关窗与退出时死等。
        self.drain_responses();
        let _ = self.commands.send(RenderCommand::Shutdown);
        self.pipeline.stop_push();
        if let Some(thread) = self.render_thread.take() {
            let _ = thread.join();
        }
        self.drain_responses();
    }

    fn drain_responses(&mut self) {
        while let Ok(response) = self.responses.try_recv() {
            match response {
                RenderResponse::DeviceLost { message } => self.note_lost(message),
                RenderResponse::Configured { .. } | RenderResponse::Failed { .. } => {}
            }
        }
    }

    fn note_lost(&mut self, message: String) {
        self.caps = None;
        self.stream_alive = false;
        if let Some(loss) = self.loss.as_mut() {
            loss.message = message;
            return;
        }
        log::warn!("独占输出中断：{message}");
        self.loss = Some(LostStream {
            message,
            attempts: 0,
            next_retry: Instant::now() + RETRY_INITIAL,
            reported: false,
        });
    }

    fn try_recover(&mut self) {
        if self.stream_alive {
            self.loss = None;
            return;
        }
        let Some(loss) = self.loss.as_ref() else {
            return;
        };
        if Instant::now() < loss.next_retry {
            return;
        }

        match self.recover(None) {
            Ok(()) => {
                log::info!("独占输出已恢复");
                self.loss = None;
                if self
                    .pipeline
                    .current()
                    .is_some_and(|current| current.playing)
                {
                    self.notices.push_back(BackendNotice::Resumed);
                }
            }
            Err(err) => {
                if let Some(loss) = self.loss.as_mut() {
                    loss.attempts += 1;
                    let delay = retry_delay(loss.attempts);
                    loss.next_retry = Instant::now() + delay;
                    log::warn!(
                        "独占输出重建失败（第 {} 次，{:?} 后重试）：{err}",
                        loss.attempts,
                        delay
                    );
                }
            }
        }
    }

    fn recover(&mut self, autoplay: Option<bool>) -> Result<()> {
        let preferred = self.preferred;
        let Some(current) = self.pipeline.current() else {
            self.configure(self.device_id.clone(), preferred)?;
            return Ok(());
        };

        let ended = self.shared.is_finished();
        let path = current.path.clone();
        let position = if ended { current.base } else { self.position() };
        let playing = autoplay.unwrap_or(current.playing && !ended);

        let decoder = TrackDecoder::open(&path)?;
        if !self.dop {
            self.configure(self.device_id.clone(), preferred)?;
        }
        self.rebuild(decoder, false, &path, position, playing)?;
        Ok(())
    }

    fn load_decoder(
        &mut self,
        decoder: TrackDecoder,
        prefilled: bool,
        path: &Path,
        start: Duration,
        autoplay: bool,
    ) -> std::result::Result<Duration, AudioError> {
        let preferred = (decoder.sample_rate(), decoder.channels());
        if decoder.dsd_rate().is_none() {
            self.preferred = Some(preferred);
            self.ensure_format(preferred).map_err(AudioError::from)?;
        }
        self.rebuild(decoder, prefilled, path, start, autoplay)
            .map_err(AudioError::from)
    }
}

/// 失联重建的退避间隔依次是 250ms、500ms、1s、2s，之后封顶。
fn retry_delay(attempts: u32) -> Duration {
    let factor = 1u32 << attempts.min(4);
    (RETRY_INITIAL * factor).min(RETRY_MAX)
}

fn is_dsd_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["dsf", "dff", "dsdiff"]
                .iter()
                .any(|x| ext.eq_ignore_ascii_case(x))
        })
}

impl AudioBackend for ExclusiveBackend {
    fn prefers_async_prepare(&self) -> bool {
        true
    }

    fn load(&mut self, path: &Path, autoplay: bool) -> std::result::Result<Duration, AudioError> {
        let decoder = TrackDecoder::open(path)?;
        self.load_decoder(decoder, false, path, Duration::ZERO, autoplay)
    }

    fn load_prepared(
        &mut self,
        prepared: PreparedTrack,
        autoplay: bool,
    ) -> std::result::Result<Duration, AudioError> {
        self.load_decoder(
            prepared.decoder,
            true,
            &prepared.path,
            prepared.start,
            autoplay,
        )
    }

    fn set_next(
        &mut self,
        after: &Path,
        next: Option<&NextTrack>,
    ) -> std::result::Result<(), AudioError> {
        let Ok(format) = self.output_format() else {
            return Ok(());
        };
        let next = next.filter(|item| !self.dop_requested() || !is_dsd_path(&item.path));
        let written = self.shared.played_samples();
        let finished = self.shared.is_finished();
        self.pipeline.set_next(
            format,
            after,
            next,
            None,
            written,
            finished,
            &mut self.notices,
        )
    }

    fn set_next_prepared(
        &mut self,
        after: &Path,
        prepared: Option<PreparedNext>,
    ) -> std::result::Result<(), AudioError> {
        let Ok(format) = self.output_format() else {
            return Ok(());
        };
        let written = self.shared.played_samples();
        let finished = self.shared.is_finished();
        match prepared {
            Some(p) => {
                let (next, segment) = p.split();
                if self.dop_requested() && is_dsd_path(&next.path) {
                    self.pipeline.clear_next();
                    return Ok(());
                }
                self.pipeline.set_next(
                    format,
                    after,
                    Some(&next),
                    Some(segment),
                    written,
                    finished,
                    &mut self.notices,
                )
            }
            None => self.pipeline.set_next(
                format,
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
    ) -> std::result::Result<Duration, AudioError> {
        self.dsd_route.clear();
        let from_decoder = TrackDecoder::open(from)?;
        let preferred = (from_decoder.sample_rate(), from_decoder.channels());
        self.preferred = Some(preferred);
        self.ensure_format(preferred).map_err(AudioError::from)?;

        let format = self.output_format().map_err(AudioError::from)?;
        let to_decoder = TrackDecoder::open(to)?;
        let preinstalled =
            MixPipeline::build_preview_next(format, from_start, to, to_decoder, false, plan, None)?;
        self.rebuild_with_next(
            from_decoder,
            false,
            from,
            from_start,
            true,
            Some(preinstalled),
            None,
        )
        .map_err(AudioError::from)
    }

    fn preview_mix_prepared(
        &mut self,
        from: PreparedTrack,
        to: PreparedTrack,
        plan: &MixPlan,
    ) -> std::result::Result<Duration, AudioError> {
        self.dsd_route.clear();
        let preferred = (from.decoder.sample_rate(), from.decoder.channels());
        self.preferred = Some(preferred);
        self.ensure_format(preferred).map_err(AudioError::from)?;

        let format = self.output_format().map_err(AudioError::from)?;
        let preinstalled = MixPipeline::build_preview_next(
            format,
            from.start,
            &to.path,
            to.decoder,
            true,
            plan,
            to.track_id,
        )?;
        self.rebuild_with_next(
            from.decoder,
            true,
            &from.path,
            from.start,
            true,
            Some(preinstalled),
            from.track_id,
        )
        .map_err(AudioError::from)
    }

    fn set_dop_device(&mut self, device: Option<String>) -> std::result::Result<(), AudioError> {
        if self.dop_device == device {
            return Ok(());
        }
        self.dop_device = device;
        if let Some(current) = self.pipeline.current()
            && !self.pipeline.is_stopped()
            && (self.dop
                || (self.dop_requested()
                    && current.track_id.is_none()
                    && is_dsd_path(&current.path)))
        {
            let (path, playing) = (current.path.clone(), current.playing);
            let decoder = TrackDecoder::open(&path)?;
            self.load_decoder(decoder, false, &path, self.position(), playing)?;
        }
        Ok(())
    }
    fn set_auto_mix(&mut self, enabled: bool) {
        if self.pipeline.auto_mix() == enabled {
            return;
        }
        self.pipeline.set_auto_mix_flag(enabled);
        if self.dop {
            return;
        }
        if !enabled {
            self.pipeline.clear_next();
            return;
        }
        // 已在播单段直出链路时开启自动混音，就地以当前进度重建为带槽位链路，使本首就能混入下一首。
        // 远程曲目的 path 只是其 display_path（URL），无法当本地文件重开，静默跳过并留痕。
        if !self.pipeline.has_chain()
            && !self.pipeline.is_stopped()
            && let Some(current) = self.pipeline.current()
        {
            let (path, playing) = (current.path.clone(), current.playing);
            let pos = self.position();
            match TrackDecoder::open(&path) {
                Ok(decoder) => {
                    let _ = self.rebuild(decoder, false, &path, pos, playing);
                }
                Err(err) => {
                    log::debug!("自动混音重建跳过非本地曲目 {}：{err}", path.display());
                }
            }
        }
    }

    fn is_mixing(&self) -> bool {
        self.pipeline.is_mixing(self.shared.played_samples())
    }

    fn mix_progress(&self) -> f32 {
        self.pipeline.mix_progress(self.shared.played_samples())
    }

    fn play(&mut self) -> std::result::Result<(), AudioError> {
        if self.loss.is_some() {
            self.recover(Some(true)).map_err(AudioError::from)?;
            self.loss = None;
            return Ok(());
        }

        let ended = self.shared.is_finished();
        if self.pipeline.is_stopped() || !self.pipeline.has_push() || ended {
            let Some(current) = self.pipeline.current() else {
                return Ok(());
            };
            let (path, start) = (current.path.clone(), current.base);
            let decoder = TrackDecoder::open(&path)?;
            self.rebuild(decoder, false, &path, start, true)
                .map_err(AudioError::from)?;
            return Ok(());
        }

        let _ = self.commands.send(RenderCommand::Start);
        self.pipeline.set_stopped(false);
        if let Some(current) = self.pipeline.current_mut() {
            current.playing = true;
        }
        Ok(())
    }

    fn pause(&mut self) {
        let _ = self.commands.send(RenderCommand::Pause);
        if let Some(current) = self.pipeline.current_mut() {
            current.playing = false;
        }
    }

    fn stop(&mut self) {
        let _ = self.commands.send(RenderCommand::Stop);
        self.pipeline.reset_after_stop();
    }

    fn seek(&mut self, position: Duration) -> std::result::Result<(), AudioError> {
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
        self.rebuild(decoder, false, &path, target, was_playing)
            .map_err(AudioError::from)
            .map(|_| ())
    }

    fn seek_prepared(&mut self, prepared: PreparedTrack) -> std::result::Result<(), AudioError> {
        let Some(current) = self.pipeline.current() else {
            return Ok(());
        };
        if current.path != prepared.path {
            return Ok(());
        }
        let was_playing = current.playing;
        self.rebuild(
            prepared.decoder,
            true,
            &prepared.path,
            prepared.start,
            was_playing,
        )
        .map_err(AudioError::from)
        .map(|_| ())
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        let _ = self.commands.send(RenderCommand::SetVolume(self.volume));
    }

    fn position(&self) -> Duration {
        let format = self
            .format
            .map(|f| OutputFormat::new(f.sample_rate, f.channels));
        self.pipeline.position(format, self.shared.played_samples())
    }

    fn is_finished(&self) -> bool {
        self.shared.is_finished()
    }

    fn has_pending_work(&self) -> bool {
        self.loss.is_some()
    }

    fn tick(&mut self) {
        self.drain_responses();
        let written = self.shared.played_samples();
        self.pipeline.advance_if_needed(written, &mut self.notices);
        if !self.dsd_route.is_empty()
            && self
                .pipeline
                .current()
                .is_some_and(|t| !is_dsd_path(&t.path))
        {
            self.dsd_route.clear();
        }

        if let Some(loss) = self.loss.as_mut()
            && !loss.reported
        {
            loss.reported = true;
            self.notices
                .push_back(BackendNotice::Lost(AudioError::Exclusive(format!(
                    "独占输出中断：{}",
                    loss.message
                ))));
        }

        self.try_recover();
    }

    fn take_notice(&mut self) -> Option<BackendNotice> {
        self.notices.pop_front()
    }

    fn set_device(&mut self, device: Option<&str>) -> std::result::Result<(), AudioError> {
        let wanted = device.map(str::to_owned);
        if wanted == self.device_id && self.stream_is_on(wanted.as_deref()) {
            return Ok(());
        }

        let Some(current) = self.pipeline.current() else {
            // 空载时也要核对「流是否仍在目标设备上」。系统默认设备刚变过时
            // `wanted` 与 `device_id` 可能都是 `None`，只比这两个会直接放过旧流，
            // 下一首同格式曲目就会继续从旧设备出声。
            if !self.stream_is_on(wanted.as_deref()) {
                self.stream_alive = false;
                self.format = None;
            }
            self.device_id = wanted;
            return Ok(());
        };
        let previous = self.device_id.clone();
        let (path, playing) = (current.path.clone(), current.playing);
        let start = self.position();

        let decoder = TrackDecoder::open(&path)?;
        let preferred = Some((decoder.sample_rate(), decoder.channels()));
        self.preferred = preferred;

        match self.configure(wanted.clone(), preferred) {
            Ok(()) => {
                self.device_id = wanted;
                self.loss = None;
                self.rebuild(decoder, false, &path, start, playing)
                    .map_err(AudioError::from)
                    .map(|_| ())
            }
            Err(switch_err) => {
                if previous == wanted {
                    return Err(AudioError::from(switch_err));
                }
                let rollback = match self.configure(previous, preferred) {
                    Ok(()) => self
                        .rebuild(decoder, false, &path, start, playing)
                        .map_err(AudioError::from)
                        .map(|_| ()),
                    Err(err) => Err(AudioError::from(err)),
                };
                match rollback {
                    Ok(()) => {
                        self.loss = None;
                        Err(AudioError::from(switch_err))
                    }
                    Err(rollback_err) => Err(AudioError::Exclusive(format!(
                        "{switch_err}；回退旧设备也失败：{rollback_err}"
                    ))),
                }
            }
        }
    }

    fn current_device(&self) -> Option<String> {
        self.device_id.clone()
    }

    fn describe_output(&self) -> String {
        match self.format {
            Some(format) => format!(
                "{}{}{} Hz / {} 声道 / {}",
                self.dsd_route,
                if self.dop { "DoP / " } else { "" },
                format.sample_rate,
                format.channels,
                format.describe()
            ),
            None => String::new(),
        }
    }
}

impl Drop for ExclusiveBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests;
