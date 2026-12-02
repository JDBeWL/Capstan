//! 独占输出后端，`capstan_audio::AudioBackend` 的 WASAPI 独占实现。
//! 与共享后端共用 [`capstan_audio::MixPipeline`] 与无锁采样环；
//! 本后端仅负责 WASAPI 独占格式协商、渲染线程驱动与失联退避重建。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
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
    /// 当前是否有一条能用的流。失联或协商失败时置假，`load` 会据此重新协商。
    stream_alive: bool,
    /// 当前曲目的声源口径，失联重建时按它重新协商。
    preferred: Option<(u32, u16)>,
    /// 流失联后的待重建状态；`None` 表示链路正常。
    loss: Option<LostStream>,
    /// 需要上浮给音频线程的异步通知（中断、恢复与换段）。
    notices: VecDeque<BackendNotice>,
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
            stream_alive: false,
            preferred: None,
            loss: None,
            notices: VecDeque::new(),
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
        self.commands
            .send(RenderCommand::Configure { device, preferred })
            .map_err(|_| ExclusiveError::Cancelled)?;

        let deadline = Instant::now() + CONFIGURE_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                while self.responses.try_recv().is_ok() {}
                self.stream_alive = false;
                return Err(ExclusiveError::Initialize("独占初始化超时".to_owned()));
            }

            match self.responses.recv_timeout(remaining) {
                Ok(RenderResponse::Configured {
                    format,
                    device_name,
                    device_endpoint,
                }) => {
                    log::info!(
                        "独占输出：{} @ {} Hz / {} ch / {}",
                        device_name,
                        format.sample_rate,
                        format.channels,
                        format.describe()
                    );
                    self.format = Some(format);
                    self.device_name = device_name;
                    self.opened_endpoint = Some(device_endpoint);
                    self.stream_alive = true;
                    return Ok(());
                }
                Ok(RenderResponse::Failed(message)) => {
                    self.stream_alive = false;
                    return Err(ExclusiveError::Unsupported(message));
                }
                Ok(RenderResponse::DeviceLost { message }) => self.note_lost(message),
                Err(RecvTimeoutError::Timeout) => {
                    while self.responses.try_recv().is_ok() {}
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
        if self.stream_alive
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
        self.rebuild_with_next(decoder, prefilled, path, start, autoplay, None)
    }

    fn rebuild_with_next(
        &mut self,
        decoder: TrackDecoder,
        prefilled: bool,
        path: &Path,
        start: Duration,
        autoplay: bool,
        preinstalled: Option<(Segment, LoadedTrack)>,
    ) -> Result<Duration> {
        let format = self.output_format()?;
        let written = Arc::clone(&self.shared.written);
        let commands = self.commands.clone();

        let duration = self.pipeline.rebuild_with_next(
            format,
            decoder,
            prefilled,
            path,
            start,
            autoplay,
            preinstalled,
            move || {
                // `written` 必须在此同步归零，不能只等渲染线程处理 `Flush`。
                written.store(0, Ordering::SeqCst);
                let _ = commands.send(RenderCommand::Flush);
            },
        )?;

        if autoplay {
            let _ = self.commands.send(RenderCommand::Start);
        }
        Ok(duration)
    }

    fn shutdown(&mut self) {
        let _ = self.commands.send(RenderCommand::Shutdown);
        self.pipeline.stop_push();
        if let Some(thread) = self.render_thread.take() {
            let _ = thread.join();
        }
    }

    fn drain_responses(&mut self) {
        while let Ok(response) = self.responses.try_recv() {
            match response {
                RenderResponse::DeviceLost { message } => self.note_lost(message),
                RenderResponse::Configured { .. } | RenderResponse::Failed(_) => {}
            }
        }
    }

    fn note_lost(&mut self, message: String) {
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

        let ended = self.shared.finished.load(Ordering::Acquire);
        let path = current.path.clone();
        let position = if ended { current.base } else { self.position() };
        let playing = autoplay.unwrap_or(current.playing && !ended);

        self.configure(self.device_id.clone(), preferred)?;
        let decoder = TrackDecoder::open(&path)?;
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
        self.preferred = Some(preferred);
        self.ensure_format(preferred).map_err(AudioError::from)?;
        self.rebuild(decoder, prefilled, path, start, autoplay)
            .map_err(AudioError::from)
    }
}

/// 失联重建的退避间隔依次是 250ms、500ms、1s、2s，之后封顶。
fn retry_delay(attempts: u32) -> Duration {
    let factor = 1u32 << attempts.min(4);
    (RETRY_INITIAL * factor).min(RETRY_MAX)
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
        let written = self.shared.written.load(Ordering::Acquire);
        let finished = self.shared.finished.load(Ordering::Acquire);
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
        let written = self.shared.written.load(Ordering::Acquire);
        let finished = self.shared.finished.load(Ordering::Acquire);
        match prepared {
            Some(p) => self.pipeline.set_next(
                format,
                after,
                Some(&p.next),
                Some((p.decoder, p.in_start)),
                written,
                finished,
                &mut self.notices,
            ),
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
        let from_decoder = TrackDecoder::open(from)?;
        let preferred = (from_decoder.sample_rate(), from_decoder.channels());
        self.preferred = Some(preferred);
        self.ensure_format(preferred).map_err(AudioError::from)?;

        let format = self.output_format().map_err(AudioError::from)?;
        let to_decoder = TrackDecoder::open(to)?;
        let preinstalled =
            MixPipeline::build_preview_next(format, from_start, to, to_decoder, false, plan)?;
        self.rebuild_with_next(
            from_decoder,
            false,
            from,
            from_start,
            true,
            Some(preinstalled),
        )
        .map_err(AudioError::from)
    }

    fn preview_mix_prepared(
        &mut self,
        from: PreparedTrack,
        to: PreparedTrack,
        plan: &MixPlan,
    ) -> std::result::Result<Duration, AudioError> {
        let preferred = (from.decoder.sample_rate(), from.decoder.channels());
        self.preferred = Some(preferred);
        self.ensure_format(preferred).map_err(AudioError::from)?;

        let format = self.output_format().map_err(AudioError::from)?;
        let preinstalled =
            MixPipeline::build_preview_next(format, from.start, &to.path, to.decoder, true, plan)?;
        self.rebuild_with_next(
            from.decoder,
            true,
            &from.path,
            from.start,
            true,
            Some(preinstalled),
        )
        .map_err(AudioError::from)
    }

    fn set_auto_mix(&mut self, enabled: bool) {
        if self.pipeline.auto_mix() == enabled {
            return;
        }
        self.pipeline.set_auto_mix_flag(enabled);
        if !enabled {
            self.pipeline.clear_next();
            return;
        }
        // 已在播单段直出链路时开启自动混音，就地以当前进度重建为带槽位链路，使本首就能混入下一首。
        if !self.pipeline.has_chain()
            && !self.pipeline.is_stopped()
            && let Some(current) = self.pipeline.current()
        {
            let (path, playing) = (current.path.clone(), current.playing);
            let pos = self.position();
            if let Ok(decoder) = TrackDecoder::open(&path) {
                let _ = self.rebuild(decoder, false, &path, pos, playing);
            }
        }
    }

    fn is_mixing(&self) -> bool {
        self.pipeline
            .is_mixing(self.shared.written.load(Ordering::Acquire))
    }

    fn mix_progress(&self) -> f32 {
        self.pipeline
            .mix_progress(self.shared.written.load(Ordering::Acquire))
    }

    fn play(&mut self) -> std::result::Result<(), AudioError> {
        if self.loss.is_some() {
            self.recover(Some(true)).map_err(AudioError::from)?;
            self.loss = None;
            return Ok(());
        }

        let ended = self.shared.finished.load(Ordering::Acquire);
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
        self.pipeline
            .position(format, self.shared.written.load(Ordering::Acquire))
    }

    fn is_finished(&self) -> bool {
        self.shared.finished.load(Ordering::Acquire)
    }

    fn has_pending_work(&self) -> bool {
        self.loss.is_some()
    }

    fn tick(&mut self) {
        self.drain_responses();
        let written = self.shared.written.load(Ordering::Acquire);
        self.pipeline.advance_if_needed(written, &mut self.notices);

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
                "{} Hz / {} 声道 / {}",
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
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};

    use capstan_audio::{MemPcmStream, PcmStream, channel_count, sample_rate};

    use super::*;
    use crate::device::{OpenStream, RenderStream};
    use crate::test_support::{FakeControl, FakeStream, silent_wav};

    fn control(controls: &Arc<Mutex<Vec<Arc<FakeControl>>>>, index: usize) -> Arc<FakeControl> {
        Arc::clone(&controls.lock().expect("controls lock")[index])
    }

    fn wait_position(backend: &ExclusiveBackend, wanted: Duration) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while backend.position() < wanted {
            assert!(
                Instant::now() < deadline,
                "播放位置没有推进到 {wanted:?}，当前 {:?}",
                backend.position()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn exclusive_errors_surface_as_a_single_audio_error_variant() {
        let error = AudioError::from(ExclusiveError::Unsupported("设备不支持".to_owned()));
        assert!(matches!(error, AudioError::Exclusive(_)));
        assert!(
            error.to_string().contains("设备不支持"),
            "原因不能丢：{error}"
        );
    }

    #[test]
    fn a_failed_device_switch_rolls_back_to_the_previous_output() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = silent_wav(dir.path(), 44_100 * 5);

        let controls = Arc::new(Mutex::new(Vec::new()));
        let devices = Arc::new(Mutex::new(Vec::new()));
        let open: OpenStream = {
            let controls = Arc::clone(&controls);
            let devices = Arc::clone(&devices);
            Box::new(move |device, _| {
                devices
                    .lock()
                    .expect("devices lock")
                    .push(device.map(str::to_owned));
                if device.is_some_and(|id| id.contains("target-B")) {
                    return Err(ExclusiveError::Unsupported("设备被占用".to_owned()));
                }
                let control = Arc::new(FakeControl::default());
                controls
                    .lock()
                    .expect("controls lock")
                    .push(Arc::clone(&control));
                Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
            })
        };

        let mut backend = ExclusiveBackend::open_with(None, open).expect("默认设备应当能开流");
        backend.load(&path, true).expect("装载应当成功");
        wait_position(&backend, Duration::from_millis(40));
        let before = backend.position();

        let error = backend
            .set_device(Some("wasapi:{0.0.0.00000000}.{target-B}"))
            .expect_err("新设备被占用时必须报错");
        assert!(error.to_string().contains("设备被占用"), "{error}");

        assert_eq!(
            backend.current_device(),
            None,
            "切换失败后选择必须留在旧设备上"
        );
        assert!(backend.stream_alive, "旧流应当已经重建回来");
        assert!(
            backend
                .pipeline
                .current()
                .is_some_and(|current| current.playing),
            "回滚之后仍应保持播放意图"
        );
        assert_eq!(
            *devices.lock().expect("devices lock"),
            vec![
                None,
                Some("wasapi:{0.0.0.00000000}.{target-B}".to_owned()),
                None,
            ],
            "失败后应当按旧设备重新协商"
        );
        assert!(
            backend.describe_output().contains("44100"),
            "回退后口径应当重新协商：{}",
            backend.describe_output()
        );

        let after = backend.position();
        assert!(
            after >= before,
            "回滚不该让进度倒退：{before:?} → {after:?}"
        );
        wait_position(&backend, after + Duration::from_millis(40));
    }

    #[test]
    fn a_lost_device_is_retried_with_backoff_and_playback_resumes() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = silent_wav(dir.path(), 44_100 * 10);

        let controls = Arc::new(Mutex::new(Vec::new()));
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let opened = Arc::new(AtomicUsize::new(0));
        let open: OpenStream = {
            let controls = Arc::clone(&controls);
            let attempts = Arc::clone(&attempts);
            let opened = Arc::clone(&opened);
            Box::new(move |_, _| {
                attempts.lock().expect("attempts lock").push(Instant::now());
                if opened.fetch_add(1, Ordering::SeqCst) == 1 {
                    return Err(ExclusiveError::Unsupported("设备被占用".to_owned()));
                }
                let control = Arc::new(FakeControl::default());
                controls
                    .lock()
                    .expect("controls lock")
                    .push(Arc::clone(&control));
                Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
            })
        };

        let mut backend = ExclusiveBackend::open_with(None, open).expect("默认设备应当能开流");
        backend.load(&path, true).expect("装载应当成功");
        wait_position(&backend, Duration::from_millis(30));

        control(&controls, 0)
            .fail_write
            .store(true, Ordering::Relaxed);
        let loss_at = Instant::now();

        let mut lost = None;
        while Instant::now() < loss_at + Duration::from_secs(2) {
            backend.tick();
            while let Some(notice) = backend.take_notice() {
                if let BackendNotice::Lost(error) = notice {
                    lost = Some(error);
                }
            }
            if lost.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let lost = lost.expect("流中断必须上报");
        assert!(lost.to_string().contains("独占输出中断"), "{lost}");
        assert!(!backend.stream_alive, "上报中断时流应当已经不可用");
        assert!(!backend.is_finished(), "设备断流不能被当成整首放完");

        let mut resumed = false;
        while Instant::now() < loss_at + Duration::from_secs(3) {
            backend.tick();
            while let Some(notice) = backend.take_notice() {
                if matches!(notice, BackendNotice::Resumed) {
                    resumed = true;
                }
            }
            if resumed {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(resumed, "设备恢复后应当自动续播");

        let times = attempts.lock().expect("attempts lock").clone();
        assert_eq!(times.len(), 3, "应当是初始 + 两次恢复尝试：{times:?}");
        let first_retry = times[1].duration_since(times[0]);
        assert!(
            first_retry >= Duration::from_millis(200),
            "首次重试必须等退避，不能每拍撞一次：{first_retry:?}"
        );
        let second_retry = times[2].duration_since(times[1]);
        assert!(
            second_retry >= Duration::from_millis(400),
            "失败后应当继续加大间隔：{second_retry:?}"
        );

        let position = backend.position();
        wait_position(&backend, position + Duration::from_millis(40));
    }

    #[test]
    fn auto_mix_disabled_keeps_exclusive_single_segment_and_ignores_set_next() {
        let dir = tempfile::tempdir().expect("临时目录");
        let a = silent_wav(dir.path(), 44_100 * 2);
        let dir_b = tempfile::tempdir().expect("临时目录");
        let b = silent_wav(dir_b.path(), 44_100 * 2);

        let open: OpenStream = Box::new(move |_, _| {
            let control = Arc::new(FakeControl::default());
            Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
        });

        let mut backend = ExclusiveBackend::open_with(None, open).expect("开流");
        backend.load(&a, true).expect("装载");
        assert!(
            !backend.pipeline.has_chain(),
            "默认关闭自动混音时不得包装混音链"
        );

        backend
            .set_next(&a, Some(&NextTrack::gapless(b)))
            .expect("关闭时应为空操作");
        assert!(!backend.pipeline.has_queued_next());
    }

    #[test]
    fn auto_mix_advances_only_after_written_reaches_ring_boundary() {
        let dir_a = tempfile::tempdir().expect("临时目录");
        let dir_b = tempfile::tempdir().expect("临时目录");
        let a = silent_wav(dir_a.path(), 44_100 * 5);
        let b = silent_wav(dir_b.path(), 44_100 * 5);

        let open: OpenStream = Box::new(move |_, _| {
            let control = Arc::new(FakeControl::default());
            Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
        });

        let mut backend = ExclusiveBackend::open_with(None, open).expect("开流");
        backend.set_auto_mix(true);

        let plan = MixPlan {
            kind: capstan_audio::MixKind::Crossfade,
            out_start: Duration::from_millis(150),
            out_end: Duration::from_millis(350),
            in_start: Duration::from_secs(1),
            a_gain: capstan_audio::Automation::preset_out(capstan_audio::CurvePreset::Linear),
            b_gain: capstan_audio::Automation::preset_in(capstan_audio::CurvePreset::Linear),
            ..MixPlan::default()
        };
        backend
            .preview_mix(&a, Duration::ZERO, &b, &plan)
            .expect("试听混音装载");
        assert!(backend.pipeline.has_chain());

        let mut advanced = None;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            backend.tick();
            while let Some(notice) = backend.take_notice() {
                if let BackendNotice::Advanced { path, start, .. } = notice {
                    let written = backend.shared.written.load(Ordering::Acquire);
                    assert!(
                        written >= 13_000,
                        "上报 Advanced 时 written={written} 尚未消费到边界，未扣除环缓冲延迟"
                    );
                    advanced = Some((path, start));
                }
            }
            if advanced.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let (path, start) = advanced.expect("应当在消费到达边界后上报 Advanced");
        assert_eq!(path, b);
        assert_eq!(start, Duration::from_secs(1), "新曲起始位置应为 in_start");
        assert!(
            backend.position() >= Duration::from_secs(1),
            "跨段后进度应从 in_start 起算：{:?}",
            backend.position()
        );
    }

    fn source(samples: &[f32]) -> Box<dyn PcmStream> {
        Box::new(MemPcmStream::new(
            channel_count(2),
            sample_rate(48_000),
            samples.to_owned(),
        ))
    }

    #[test]
    fn the_direct_path_passes_samples_through_unmodified() {
        let input = [0.25f32, -0.5, 0.75, -1.0];
        let mut direct =
            MixPipeline::shape_output(source(&input), OutputFormat::new(48_000, 2), false);
        for expected in input {
            assert_eq!(direct.next(), Some(expected), "单段直出的首帧必须原样透传");
        }
    }

    #[test]
    fn the_mix_path_still_ramps_in_to_avoid_a_click() {
        let mut ramped =
            MixPipeline::shape_output(source(&[0.25, -0.5]), OutputFormat::new(48_000, 2), true);
        assert_eq!(ramped.next(), Some(0.0), "混音链保留从静音起爬的增益斜坡");
    }

    #[test]
    fn mix_progress_follows_the_device_side_window() {
        let open: OpenStream = Box::new(|_, _| {
            let control = Arc::new(FakeControl::default());
            Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
        });
        let mut backend = ExclusiveBackend::open_with(None, open).expect("开流");
        assert_eq!(backend.mix_progress(), 0.0, "没有混音窗口时恒为 0");

        backend.pipeline.set_active_mix_window(Some((1_000, 3_000)));
        backend.shared.written.store(1_000, Ordering::SeqCst);
        assert!(backend.mix_progress().abs() < 1e-6);

        backend.shared.written.store(2_000, Ordering::SeqCst);
        assert!((backend.mix_progress() - 0.5).abs() < 1e-6);

        backend.shared.written.store(3_000, Ordering::SeqCst);
        assert_eq!(backend.mix_progress(), 1.0);

        backend.shared.written.store(9_000, Ordering::SeqCst);
        assert_eq!(backend.mix_progress(), 1.0, "越过窗口后不得超出 1.0");
    }
}
