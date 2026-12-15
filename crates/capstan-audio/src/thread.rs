use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, after, select};

use crate::ExclusiveOpenFn;
use crate::backend::{AudioBackend, BackendNotice};
use crate::command::PlayerCommand;
use crate::device::{self, AudioDeviceInfo};
use crate::device_monitor::DeviceSignal;
use crate::error::{AudioError, Result};
use crate::event::{EventSender, OutputMode, PlaybackState, PlayerEvent};
use crate::loader::{self, AudioLoader, LoadRequest, LoadResponse};
use crate::mix::NextTrack;
use crate::net::MediaInput;
use crate::pipeline::resolve_effective_plan;
use crate::progressive::{ProgressiveAbort, ProgressiveDownload};
use crate::snapshot::Snapshot;

/// 轮询间隔，播放中与挂起收尾期间每 50ms 刷新一次进度快照（20fps）。
/// 完全空闲（暂停与停止且无挂起任务）时控制线程进入纯事件阻塞等待，零空转。
const TICK: Duration = Duration::from_millis(50);
/// 设备拓扑变化后的切换重试次数与退避。拔插瞬间设备可能尚未就绪。
const SWITCH_RETRY_MAX: u32 = 5;
const SWITCH_RETRY_BASE: Duration = Duration::from_millis(300);

/// 后端工厂，参数为目标设备标识，`None` 表示跟随系统默认。
/// 可以重复调用。切换设备、选定设备被拔掉都要重开一条输出流。
pub(crate) type OpenFn = Box<dyn FnMut(Option<&str>) -> Result<Box<dyn AudioBackend>> + Send>;

enum DeferredNext {
    Unset,
    Clear,
    Set(Box<NextTrack>),
}

struct PendingLoad {
    input: MediaInput,
    autoplay: bool,
    deferred_next: DeferredNext,
}

impl PendingLoad {
    fn display_path(&self) -> PathBuf {
        self.input.display_path()
    }
}

pub(crate) fn run(
    rx: &Receiver<PlayerCommand>,
    device_signals: &Receiver<DeviceSignal>,
    events: EventSender,
    snapshot: Arc<Snapshot>,
    initial_device: Option<String>,
    open: OpenFn,
    open_exclusive: Option<ExclusiveOpenFn>,
) {
    let initial_devices = device::enumerate_output_devices();
    let default_id = initial_devices
        .iter()
        .find(|device| device.is_default)
        .map(|device| device.id.clone());
    let mut thread = AudioThread {
        events,
        snapshot,
        open,
        open_exclusive,
        output_mode: OutputMode::Shared,
        current: None,
        // 启动时还没开过流，把当前选择当作已生效的目标，以免第一条命令触发无效切换。
        device: initial_device.clone(),
        last_target: initial_device,
        default_id,
        known_devices: initial_devices,
        has_device_baseline: true,
        backend: None,
        open_failed: false,
        seen_content: false,
        ended_reported: false,
        smooth_switch: false,
        dop_device: None,
        auto_mix: false,
        detached: None,
        pending_switch: None,
        loader: AudioLoader::spawn(),
        pending_load: None,
        pending_seek: None,
        next_input: None,
        active_download: None,
        current_reader_abort: None,
    };

    loop {
        let mut shutting_down = false;
        let loader_rx = thread.loader.receiver().clone();

        if thread.needs_tick() {
            let tick = after(TICK);
            select! {
                recv(rx) -> msg => match msg {
                    Ok(PlayerCommand::Shutdown) | Err(_) => break,
                    Ok(command) => shutting_down = thread.drain_commands(command, rx),
                },
                recv(device_signals) -> msg => {
                    if msg.is_ok() {
                        thread.drain_device_signals(device_signals);
                    }
                },
                recv(loader_rx) -> msg => {
                    if let Ok(resp) = msg {
                        thread.handle_loader_response(resp);
                    }
                },
                recv(tick) -> _ => {}
            }
        } else {
            select! {
                recv(rx) -> msg => match msg {
                    Ok(PlayerCommand::Shutdown) | Err(_) => break,
                    Ok(command) => shutting_down = thread.drain_commands(command, rx),
                },
                recv(device_signals) -> msg => {
                    if msg.is_ok() {
                        thread.drain_device_signals(device_signals);
                    }
                },
                recv(loader_rx) -> msg => {
                    if let Ok(resp) = msg {
                        thread.handle_loader_response(resp);
                    }
                },
            }
        }

        if shutting_down {
            break;
        }
        thread.drain_loader_responses();
        thread.drain_device_signals(device_signals);
        thread.tick();
    }
}

/// 音频线程状态。`!Send`，因其持有后端；永不离开所在线程。
struct AudioThread {
    events: EventSender,
    snapshot: Arc<Snapshot>,
    open: OpenFn,
    /// 独占后端的工厂；`None` 表示本次运行没有可用的独占后端。
    open_exclusive: Option<ExclusiveOpenFn>,
    /// 当前生效的输出模式。
    output_mode: OutputMode,
    /// 最近一次成功装载的曲目。切输出模式之后要用它把播放接回原位置。
    /// 位置与播放状态本身从快照读，不另存一份，以免两份状态各自漂移。
    current: Option<MediaInput>,
    /// 用户选定的输出设备；`None` 表示跟随系统默认，拔掉时不清空。
    /// 这是用户意图，插回来要自动切回；设备不在时由 [`AudioThread::target_now`] 用系统默认设备。
    device: Option<String>,
    /// 上一次真正开流用的目标。设备插回来时它和当前目标会不一样，据此判断要不要切回去。
    last_target: Option<String>,
    /// 上一次看到的系统默认设备，用来判断「跟随默认」时是否需要重建输出流。
    default_id: Option<String>,
    /// 上一次枚举到的全部输出设备，用于在未自动切流时识别独立设备的插入与拔出并通知用户。
    known_devices: Vec<AudioDeviceInfo>,
    has_device_baseline: bool,
    /// 还没打开过时是 `None`。
    backend: Option<Box<dyn AudioBackend>>,
    /// 打开失败后置真，避免后台定时器反复重试开启设备而导致日志洪泛；
    /// 用户显式播放、装载、切设备时复位。
    open_failed: bool,
    /// 本曲是否已经真正出声过，用来区分「刚开始装载」和「播完了」
    seen_content: bool,
    /// 本轮播放是否已经上报过 Ended，避免重复上报。
    ended_reported: bool,
    /// 换设备时是否交叉淡化。后端是懒创建的，所以标志得先在控制线程里存着。
    smooth_switch: bool,
    /// 自动混音总开关。与 `smooth_switch` 同理，在控制线程留存供后端懒创建时补发。
    dop_device: Option<String>,
    auto_mix: bool,
    /// 被拔掉的选定设备。它存在时输出暂时落在默认设备上，插回后要切回去。
    detached: Option<String>,
    /// 拓扑变化后失败的切换。拔插瞬间设备可能还没就绪，稍后重试，不立即弹错。
    pending_switch: Option<PendingSwitch>,
    /// 后台异步文件打开与预填工作线程，避免慢盘与大文件 I/O 阻塞控制线程。
    loader: AudioLoader,
    /// 当前在途的异步装载请求；若在返回前收到 Seek/Play/Pause/SetNext 会在此合并。
    pending_load: Option<PendingLoad>,
    /// 当前在途的异步跳转代次；完成前不让 `tick()` 用旧后端位置覆写快照或误报 `Ended`。
    pending_seek: Option<u64>,
    /// 预载下一首的完整媒体入口。换段时按 `display_path` 匹配接管，
    /// 避免只凭路径重建而丢失请求头、格式提示、续签器与 `UrlGuard`。
    next_input: Option<MediaInput>,
    /// 当前曲目的在途渐进下载，用于每拍推送进度条已缓冲比例并在停播与换曲时取消。
    active_download: Option<Arc<ProgressiveDownload>>,
    /// 当前播放推送线程持有的渐进流读端中止句柄；同一曲目 Seek 或停流前先唤醒旧读端，避免 `PushThread::join` 卡住。
    current_reader_abort: Option<ProgressiveAbort>,
}

impl Drop for AudioThread {
    fn drop(&mut self) {
        self.abort_current_reader();
        self.cancel_previous_downloads(None);
    }
}

/// 一次等待重试的设备切换。`notice` 是成功后要告诉用户的文案。
struct PendingSwitch {
    id: Option<String>,
    name: String,
    notice: String,
    attempts: u32,
    next_at: Instant,
}

impl AudioThread {
    /// 是否需要 50ms 定时节拍。完全静止且无挂起交接与重试时返回 `false`，进入零唤醒事件阻塞。
    fn needs_tick(&self) -> bool {
        self.snapshot.state() == PlaybackState::Playing
            || self.pending_switch.is_some()
            || self.pending_load.is_some()
            || self.active_download.is_some()
            || self
                .backend
                .as_deref()
                .is_some_and(AudioBackend::has_pending_work)
    }

    fn abort_current_reader(&mut self) {
        if let Some(abort) = self.current_reader_abort.take() {
            abort.abort();
        }
    }

    fn cancel_previous_downloads(&mut self, next_input: Option<&MediaInput>) {
        let next_cache = next_input.and_then(MediaInput::cached_file_path);
        if let Some(pending) = &self.pending_load
            && pending.input.cached_file_path() != next_cache
        {
            pending.input.cancel_progressive_download();
        }
        if let Some(current) = &self.current
            && current.cached_file_path() != next_cache
        {
            current.cancel_progressive_download();
        }
        if let Some(dl) = self.active_download.take() {
            let same_track = next_input
                .and_then(MediaInput::cached_file_path)
                .is_some_and(|next_path| {
                    self.current
                        .as_ref()
                        .and_then(MediaInput::cached_file_path)
                        .is_some_and(|cur_path| cur_path == next_path)
                });
            if same_track {
                self.active_download = Some(dl);
            } else {
                dl.cancel();
            }
        }
    }

    fn poll_active_download(&mut self) {
        let Some(dl) = self.active_download.clone() else {
            return;
        };
        let snap = dl.snapshot();
        if snap.completed {
            self.active_download = None;
            if self.pending_load.is_none() {
                self.set_buffering(false, None);
            }
            return;
        }
        if let Some(err) = snap.error {
            self.active_download = None;
            if !snap.cancelled && self.pending_load.is_none() {
                self.set_buffering(false, None);
                let _ = self.events.send(PlayerEvent::Error(err));
                // 下载中途失败不能随后被环排空误判成自然播完，否则会自动跳下一首。
                self.ended_reported = true;
                self.snapshot.set_state(PlaybackState::Paused);
                self.emit_state();
            }
            return;
        }
        let rounded = (snap.ratio.clamp(0.0, 1.0) * 100.0).round() / 100.0;
        let active = snap.stalled || self.pending_load.is_some();
        self.set_buffering(active, Some(rounded));
    }

    /// 排空同批命令，合并连续的音量调节。返回 `true` 表示收到退出命令。
    fn drain_commands(&mut self, first: PlayerCommand, rx: &Receiver<PlayerCommand>) -> bool {
        let mut shutting_down = false;
        let mut pending_volume = None;
        let mut next = Some(first);
        while let Some(command) = next.take().or_else(|| rx.try_recv().ok()) {
            match command {
                PlayerCommand::Shutdown => {
                    shutting_down = true;
                    break;
                }
                PlayerCommand::SetVolume(volume) => pending_volume = Some(volume),
                other => {
                    if let Some(volume) = pending_volume.take() {
                        self.handle(PlayerCommand::SetVolume(volume));
                    }
                    self.handle(other);
                }
            }
        }
        if let Some(volume) = pending_volume {
            self.handle(PlayerCommand::SetVolume(volume));
        }
        shutting_down
    }

    fn drain_loader_responses(&mut self) {
        let rx = self.loader.receiver().clone();
        while let Ok(resp) = rx.try_recv() {
            self.handle_loader_response(resp);
        }
    }

    fn set_buffering(&self, active: bool, ratio: Option<f32>) {
        if self.snapshot.is_buffering() == active && self.snapshot.buffered_ratio() == ratio {
            return;
        }
        self.snapshot.set_buffering(active, ratio);
        let epoch = self.snapshot.track_epoch();
        let _ = self.events.send(PlayerEvent::Buffering {
            active,
            ratio,
            epoch,
        });
    }

    fn load_media_input(&mut self, input: MediaInput, autoplay: bool) {
        // 换曲后旧的预载入口不再适用，避免后续换段误接管。
        self.next_input = None;
        // 用户显式装载。上一次打不开不代表这次也不行，必须先给设备一次机会。
        self.open_failed = false;
        self.pending_seek = None;
        self.loader.cancel_preload();
        self.abort_current_reader();
        self.cancel_previous_downloads(Some(&input));
        if self.use_async_loader() {
            let generation = self.loader.next_load_gen();
            let remote = input.is_remote();
            let needs_buffering = input.needs_buffering();
            self.pending_load = Some(PendingLoad {
                input: input.clone(),
                autoplay,
                deferred_next: DeferredNext::Unset,
            });
            if remote {
                // 切到远程流时立即停住旧曲目输出，避免下载缓冲期间旧曲目继续出声并把进度条留在旧位置。
                if let Some(backend) = self.backend.as_deref_mut() {
                    backend.stop();
                }
                self.snapshot.set_position(Duration::ZERO);
            }
            self.set_buffering(needs_buffering, None);
            if self.loader.send(LoadRequest::Load {
                generation,
                input,
                start: Duration::ZERO,
                autoplay,
            }) {
                self.snapshot.set_state(if autoplay {
                    PlaybackState::Playing
                } else {
                    PlaybackState::Paused
                });
                self.emit_state();
                return;
            }
            self.pending_load = None;
            self.set_buffering(false, None);
            return;
        }

        let path = input.display_path();
        let mut next_download = None;
        let mut next_abort = None;
        let outcome = if let MediaInput::Local(local) = &input {
            self.backend().map(|backend| backend.load(local, autoplay))
        } else {
            let needs_buffering = input.needs_buffering();
            if needs_buffering {
                self.set_buffering(true, None);
            }
            let prepared = loader::prepare_input(&input, Duration::ZERO, None, None);
            if needs_buffering {
                self.set_buffering(false, None);
            }
            match prepared {
                Ok(loaded) => {
                    next_download = loaded.download;
                    next_abort = loaded.reader_abort;
                    self.backend()
                        .map(|backend| backend.load_prepared(loaded.track, autoplay))
                }
                Err(err) => Some(Err(err)),
            }
        };

        let Some(outcome) = outcome else {
            if let Some(abort) = next_abort {
                abort.abort();
            }
            self.emit_state();
            return;
        };

        match outcome {
            Ok(duration) => {
                self.current = Some(input);
                self.active_download = next_download;
                self.current_reader_abort = next_abort;
                self.seen_content = false;
                self.ended_reported = false;
                self.snapshot.begin_track(
                    Duration::ZERO,
                    duration,
                    if autoplay {
                        PlaybackState::Playing
                    } else {
                        PlaybackState::Paused
                    },
                );
                let track_id = self
                    .current
                    .as_ref()
                    .and_then(crate::net::MediaInput::track_id);
                let _ = self.events.send(PlayerEvent::Loaded {
                    path,
                    track_id,
                    duration,
                });
                self.poll_active_download();
                self.emit_state();
                self.announce_output();
            }
            Err(err) => {
                if let Some(abort) = next_abort {
                    abort.abort();
                }
                if let Some(dl) = next_download {
                    dl.cancel();
                }
                self.snapshot.set_state(PlaybackState::Idle);
                let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                self.emit_state();
            }
        }
    }

    fn handle_loader_response(&mut self, resp: LoadResponse) {
        match resp {
            LoadResponse::Buffering { generation, ratio } => {
                if self.loader.current_load_gen() != generation || self.pending_load.is_none() {
                    return;
                }
                self.set_buffering(true, Some(ratio));
            }
            LoadResponse::Loaded {
                generation,
                input,
                autoplay,
                result,
            } => {
                if self.loader.current_load_gen() != generation {
                    if let Ok(loaded) = result
                        && let Some(abort) = loaded.reader_abort
                    {
                        abort.abort();
                    }
                    return;
                }
                self.pending_seek = None;
                self.set_buffering(false, None);
                let pending = self.pending_load.take();
                let effective_autoplay = pending.as_ref().map_or(autoplay, |p| p.autoplay);
                let deferred_next = pending.map_or(DeferredNext::Unset, |p| p.deferred_next);

                let loaded = match result {
                    Ok(loaded) => *loaded,
                    Err(err) => {
                        self.snapshot.set_state(PlaybackState::Idle);
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                        self.emit_state();
                        return;
                    }
                };
                let path = input.display_path();
                let start = loaded.track.start;
                let next_download = loaded.download;
                let next_abort = loaded.reader_abort;
                self.abort_current_reader();
                let outcome = self
                    .backend()
                    .map(|backend| backend.load_prepared(loaded.track, effective_autoplay));
                let Some(outcome) = outcome else {
                    if let Some(abort) = next_abort {
                        abort.abort();
                    }
                    self.emit_state();
                    return;
                };
                match outcome {
                    Ok(duration) => {
                        self.current = Some(input);
                        self.active_download = next_download;
                        self.current_reader_abort = next_abort;
                        self.seen_content = false;
                        self.ended_reported = false;
                        self.snapshot.begin_track(
                            start,
                            duration,
                            if effective_autoplay {
                                PlaybackState::Playing
                            } else {
                                PlaybackState::Paused
                            },
                        );
                        let _ = self.events.send(PlayerEvent::Loaded {
                            path: path.clone(),
                            track_id: self
                                .current
                                .as_ref()
                                .and_then(crate::net::MediaInput::track_id),
                            duration,
                        });
                        // 若后台仍在渐进下载，立即推送当前已缓冲比例供进度条渲染底轨。
                        self.poll_active_download();
                        self.emit_state();
                        self.announce_output();
                        match deferred_next {
                            DeferredNext::Unset => {}
                            DeferredNext::Clear => {
                                self.handle(PlayerCommand::SetNext {
                                    after: path,
                                    next: None,
                                });
                            }
                            DeferredNext::Set(next) => {
                                self.handle(PlayerCommand::SetNext {
                                    after: path,
                                    next: Some(*next),
                                });
                            }
                        }
                    }
                    Err(err) => {
                        if let Some(abort) = next_abort {
                            abort.abort();
                        }
                        if let Some(dl) = next_download {
                            dl.cancel();
                        }
                        self.snapshot.set_state(PlaybackState::Idle);
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                        self.emit_state();
                    }
                }
            }
            LoadResponse::Sought { generation, result } => {
                if self.loader.current_load_gen() != generation {
                    if let Ok(loaded) = result
                        && let Some(abort) = loaded.reader_abort
                    {
                        abort.abort();
                    }
                    return;
                }
                self.pending_seek = None;
                match result {
                    Ok(loaded) => {
                        let loaded = *loaded;
                        let target = loaded.track.start;
                        let next_download = loaded.download;
                        let next_abort = loaded.reader_abort;
                        // 先唤醒旧推送线程的阻塞读，但不中止底层共享下载，保证 seek 毫秒级接管。
                        self.abort_current_reader();
                        match self.backend().map(|b| b.seek_prepared(loaded.track)) {
                            Some(Ok(())) => {
                                if next_download.is_some() {
                                    self.active_download = next_download;
                                }
                                self.current_reader_abort = next_abort;
                                self.snapshot.set_position(target);
                                self.seen_content = false;
                                self.ended_reported = false;
                                if self.active_download.is_some() {
                                    self.poll_active_download();
                                } else {
                                    self.set_buffering(false, None);
                                }
                            }
                            Some(Err(err)) => {
                                if let Some(abort) = next_abort {
                                    abort.abort();
                                }
                                let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                            }
                            None => {
                                if let Some(abort) = next_abort {
                                    abort.abort();
                                }
                            }
                        }
                    }
                    Err(err) => {
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                    }
                }
            }
            LoadResponse::Preloaded {
                generation,
                after,
                result,
            } => {
                if self.loader.current_preload_gen() != generation {
                    // 预载过期时，释放解码器并取消其后台下载与读端阻塞。
                    if let Ok(prepared) = result {
                        prepared.cancel_handles();
                    }
                    return;
                }
                match result {
                    Ok(prepared) => {
                        if let Some(backend) = self.backend.as_deref_mut()
                            && let Err(err) = backend.set_next_prepared(&after, Some(*prepared))
                        {
                            log::warn!("预载下一首失败：{err}");
                        }
                    }
                    Err(err) => {
                        log::warn!("异步预载下一首失败：{err}");
                    }
                }
            }
            LoadResponse::PreviewReady {
                generation,
                from_path,
                plan,
                result,
            } => {
                if self.loader.current_load_gen() != generation {
                    return;
                }
                self.pending_load = None;
                self.pending_seek = None;
                let (from, to) = match result {
                    Ok(pair) => *pair,
                    Err(err) => {
                        self.snapshot.set_state(PlaybackState::Idle);
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                        self.emit_state();
                        return;
                    }
                };
                let from_start = from.start;
                let from_track_id = from.track_id;
                let outcome = self
                    .backend()
                    .map(|backend| backend.preview_mix_prepared(from, to, &plan));
                let Some(outcome) = outcome else {
                    self.emit_state();
                    return;
                };
                match outcome {
                    Ok(duration) => {
                        self.current = Some(MediaInput::local(from_path.clone()));
                        self.seen_content = false;
                        self.ended_reported = false;
                        self.snapshot
                            .begin_track(from_start, duration, PlaybackState::Playing);
                        let _ = self.events.send(PlayerEvent::Loaded {
                            path: from_path,
                            track_id: from_track_id,
                            duration,
                        });
                        self.emit_state();
                        self.announce_output();
                    }
                    Err(err) => {
                        self.snapshot.set_state(PlaybackState::Idle);
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                        self.emit_state();
                    }
                }
            }
        }
    }

    /// 无缝换段只上报 `display_path`。远程曲目的 URL 不能回退成本地文件，
    /// 沿用原输入的缓存目录重建远程入口，保住后续 Seek 与重开能力。
    fn advanced_input(&self, path: &Path) -> MediaInput {
        let raw = path.to_string_lossy();
        let remote_url = raw.starts_with("http://") || raw.starts_with("https://");
        if remote_url {
            match self.current.as_ref() {
                Some(MediaInput::Http { cache_dir, .. }) => {
                    return MediaInput::http(raw.into_owned(), cache_dir.clone());
                }
                Some(MediaInput::Hls { cache_dir, .. }) => {
                    return MediaInput::hls(raw.into_owned(), cache_dir.clone());
                }
                _ => {}
            }
        }
        MediaInput::local(path.to_path_buf())
    }

    fn use_async_loader(&mut self) -> bool {
        self.loader.is_available()
            && self
                .backend()
                .is_some_and(|backend| backend.prefers_async_prepare())
    }

    /// 懒创建，真的收到命令时才去开设备。
    fn backend(&mut self) -> Option<&mut dyn AudioBackend> {
        if self.backend.is_none() {
            if self.open_failed {
                return None;
            }
            match self.open_backend() {
                Ok((mut backend, mode, detail)) => {
                    backend.set_smooth_switch(self.smooth_switch);
                    if let Err(err) = backend.set_dop_device(self.dop_device.clone()) {
                        log::warn!("DoP: {err}");
                    }
                    backend.set_auto_mix(self.auto_mix);
                    // 音量可能在设备打开之前就设过了，新后端得补上，否则会是默认的满音量。
                    backend.set_volume(self.snapshot.volume());
                    self.backend = Some(backend);
                    self.output_mode = mode;
                    let _ = self
                        .events
                        .send(PlayerEvent::OutputModeChanged { mode, detail });
                }
                Err(err) => {
                    self.open_failed = true;
                    self.snapshot.set_state(PlaybackState::Idle);
                    let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                    return None;
                }
            }
        }
        self.backend.as_deref_mut()
    }

    /// 按当前输出模式开一条流。要独占却没开起来时退回共享，并额外发一条错误而不是静默降级。
    fn open_backend(&mut self) -> Result<(Box<dyn AudioBackend>, OutputMode, String)> {
        let device = self.target_now();
        let events = self.events.clone();

        if self.output_mode == OutputMode::Exclusive {
            let opened = self
                .open_exclusive
                .as_mut()
                .map(|factory| factory(device.as_deref()));
            match opened {
                Some(Ok(backend)) => {
                    let detail = backend.describe_output();
                    return Ok((backend, OutputMode::Exclusive, detail));
                }
                Some(Err(err)) => {
                    let reason = err.to_string();
                    log::warn!("独占不可用，退回共享：{reason}");
                    // 退回共享后声音照出，这是降级，不是故障。发 Error 会让界面把状态打回 Idle。
                    let _ = events.send(PlayerEvent::Notice(format!(
                        "独占不可用，已切回共享：{reason}"
                    )));
                    self.output_mode = OutputMode::Shared;
                    let _ = events.send(PlayerEvent::OutputModeChanged {
                        mode: OutputMode::Shared,
                        detail: reason,
                    });
                }
                // 本次运行没有注入独占后端，直接走共享。
                None => {}
            }
        }

        let backend = (self.open)(device.as_deref())?;
        Ok((backend, OutputMode::Shared, String::new()))
    }

    /// 切输出模式。独占与共享在同一台设备上互斥，所以先把手上这条流停掉、放掉设备，
    /// 再按新模式开流，最后把当前曲目接回原来的位置。
    fn select_output_mode(&mut self, exclusive: bool) {
        let wanted = if exclusive {
            OutputMode::Exclusive
        } else {
            OutputMode::Shared
        };
        if wanted == self.output_mode && self.backend.is_some() {
            return;
        }

        if wanted == OutputMode::Exclusive && self.open_exclusive.is_none() {
            // 本次运行没有注入独占后端。不动正在播的那条流，但也不能让开关看起来生效了。
            let _ = self.events.send(PlayerEvent::Notice(
                AudioError::Exclusive("当前不支持独占输出".to_owned()).to_string(),
            ));
            let _ = self.events.send(PlayerEvent::OutputModeChanged {
                mode: OutputMode::Shared,
                detail: String::new(),
            });
            return;
        }

        // 先唤醒可能阻塞在网络读上的推送线程，`stop()`/drop 才不会卡在 join。
        self.abort_current_reader();
        self.cancel_previous_downloads(None);
        if let Some(backend) = self.backend.as_deref_mut() {
            backend.stop();
        }
        self.loader.cancel_all();
        self.pending_load = None;
        self.pending_seek = None;
        self.backend = None;
        self.open_failed = false;
        self.output_mode = wanted;
        let _ = self.events.send(PlayerEvent::OutputModeChanged {
            mode: wanted,
            detail: String::new(),
        });

        // 后端是懒创建的，这里不主动开流；但正在播的曲目必须接回原位置。
        self.restore_after_switch();
    }

    /// 换完输出流之后把当前曲目接回原来的位置与播放状态。
    /// 返回是否成功接回；远程流失联时也复用它按 `MediaInput` 重建。
    fn restore_after_switch(&mut self) -> bool {
        let Some(input) = self.current.clone() else {
            return false;
        };
        let state = self.snapshot.state();
        if matches!(state, PlaybackState::Idle | PlaybackState::Stopped) {
            return false;
        }

        let position = if input.is_live() {
            Duration::ZERO
        } else {
            self.snapshot.position()
        };
        let duration = self.snapshot.duration();
        let playing = state.is_playing();

        // 远程流重开要下载、解析容器，同步做会占着控制线程，暂停、音量与退出全部被卡住。
        // 交给后台 loader，控制线程只负责发请求与更新状态，结果走既有的代次校验回写。
        // 独占后端同样支持 `load_prepared`，因此 `prefers_async_prepare` 为真时不走下面的同步路径。
        if !matches!(input, MediaInput::Local(_)) && self.use_async_loader() {
            let generation = self.loader.next_load_gen();
            self.loader.cancel_preload();
            self.pending_seek = None;
            self.pending_load = Some(PendingLoad {
                input: input.clone(),
                autoplay: playing,
                deferred_next: DeferredNext::Unset,
            });
            self.seen_content = false;
            self.ended_reported = false;
            self.snapshot.set_position(position);
            self.snapshot.set_duration(duration);
            self.set_buffering(input.needs_buffering(), None);
            if self.loader.send(LoadRequest::Load {
                generation,
                input: input.clone(),
                start: position,
                autoplay: playing,
            }) {
                return true;
            }
            // 后台线程已退出，退回下面的同步路径，否则曲目会静默消失。
            self.pending_load = None;
            self.set_buffering(false, None);
        }

        let mut next_download = None;
        let mut next_abort = None;
        let outcome = match &input {
            MediaInput::Local(path) => self.backend().map(|backend| {
                backend.load(path, false).and_then(|_| {
                    if position.is_zero() {
                        Ok(())
                    } else {
                        backend.seek(position)
                    }
                })
            }),
            _ => match loader::prepare_input(&input, position, None, None) {
                Ok(loaded) => {
                    next_download = loaded.download;
                    next_abort = loaded.reader_abort;
                    self.abort_current_reader();
                    self.backend()
                        .map(|backend| backend.load_prepared(loaded.track, false).map(|_| ()))
                }
                Err(err) => Some(Err(err)),
            },
        };
        if matches!(outcome, Some(Ok(()))) {
            if next_download.is_some() {
                self.active_download = next_download;
            }
            self.current_reader_abort = next_abort;
        } else if let Some(abort) = next_abort {
            abort.abort();
        }

        match outcome {
            Some(Ok(())) => {
                self.seen_content = false;
                self.ended_reported = false;
                self.snapshot.set_position(position);
                self.snapshot.set_duration(duration);

                if playing && let Some(backend) = self.backend.as_deref_mut() {
                    // 起播失败不得报 Playing，否则界面显示在播，设备却没有声音。
                    if let Err(err) = backend.play() {
                        self.snapshot.set_state(PlaybackState::Paused);
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                        self.emit_state();
                        return true;
                    }
                }
                let volume = self.snapshot.volume();
                if let Some(backend) = self.backend.as_deref_mut() {
                    backend.set_volume(volume);
                }

                self.snapshot.set_state(if playing {
                    PlaybackState::Playing
                } else {
                    PlaybackState::Paused
                });
                self.emit_state();
                self.announce_output();
                true
            }
            Some(Err(err)) => {
                self.snapshot.set_state(PlaybackState::Idle);
                let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                self.emit_state();
                false
            }
            None => false,
        }
    }

    fn emit_state(&self) {
        let _ = self.events.send(PlayerEvent::State(self.snapshot.state()));
    }

    /// 把后端实际使用的输出口径播报出去。独占口径随曲目变化，因为需按声源重开流；
    /// 若仅在创建后端时播报一次，界面会停留在首曲协商得到的口径上。
    fn announce_output(&self) {
        let Some(backend) = self.backend.as_deref() else {
            return;
        };
        let _ = self.events.send(PlayerEvent::OutputModeChanged {
            mode: self.output_mode,
            detail: backend.describe_output(),
        });
    }

    /// 当前实际生效的设备。优先采信后端，因后端知道流实际落在哪台设备上，选定设备被拔出时
    /// 会占用默认设备；后端尚未建立时才采用用户的选择。
    fn effective_device(&self, devices: &[AudioDeviceInfo]) -> (Option<String>, String) {
        let selected = match self.backend.as_deref() {
            Some(backend) => backend.current_device(),
            None => Self::target_of(self.device.as_deref(), devices),
        };

        let Some(id) = selected else {
            let name = devices
                .iter()
                .find(|device| device.is_default)
                .map_or_else(String::new, |device| device.name.clone());
            return (None, name);
        };

        let name = devices
            .iter()
            .find(|device| device.id == id)
            .map_or_else(|| id.clone(), |device| device.name.clone());
        (Some(id), name)
    }

    /// 用已经枚举好的设备列表广播，避免同一事件里重复跨 COM 枚举。
    fn refresh_devices_with(&mut self, devices: Vec<AudioDeviceInfo>) {
        self.default_id = devices
            .iter()
            .find(|device| device.is_default)
            .map(|device| device.id.clone());

        let (id, name) = self.effective_device(&devices);
        let _ = self.events.send(PlayerEvent::Devices(devices));
        let _ = self.events.send(PlayerEvent::DeviceChanged { id, name });
    }

    /// 现在该往哪台设备开流。选定的设备还在就用它；没选、或者选的那台被拔掉了，
    /// 就使用系统默认设备。拔掉期间不能没有声音，插回来还要自动切回去。
    fn target_now(&self) -> Option<String> {
        Self::target_of(self.device.as_deref(), &device::enumerate_output_devices())
    }

    /// 从设备列表里挑出该用的那台。选定设备仍在列表里即取它，否则为 `None`，即使用系统默认设备。
    fn target_of(selected: Option<&str>, devices: &[AudioDeviceInfo]) -> Option<String> {
        let id = selected?;
        devices
            .iter()
            .any(|device| device.id == id)
            .then(|| id.to_owned())
    }

    /// 把后端切到目标设备。换流之后新音源在头几毫秒里 `empty()` 仍可能为 true，所以要和 [`Self::handle`]
    /// 里 `Play` 那样清掉两个结束判定标记，否则 `tick` 会误报 Ended，界面立即跳到下一曲。
    /// 失败只返回原因，由调用方决定如何提示与是否重试。
    fn switch_output(&mut self, id: Option<&str>) -> std::result::Result<(), String> {
        // 远程流没有本地路径供后端直接 TrackDecoder::open，停旧流后通过 restore_after_switch
        // 按最新目标设备重建输出流并恢复到原位置，避免「打开输出设备失败或找不到文件」。
        if self.current.as_ref().is_some_and(MediaInput::is_remote) && self.backend.is_some() {
            let prev_target = self.last_target.clone();
            // 远程流的推送线程可能阻塞在网络读上，先中止读端再停流。
            self.abort_current_reader();
            self.cancel_previous_downloads(None);
            if let Some(backend) = self.backend.as_deref_mut() {
                backend.stop();
            }
            self.backend = None;
            self.open_failed = false;
            self.last_target = id.map(str::to_owned);
            self.restore_after_switch();
            if self.backend.is_none()
                && !matches!(
                    self.snapshot.state(),
                    PlaybackState::Idle | PlaybackState::Stopped
                )
            {
                self.last_target = prev_target;
                return Err("无法在新音频设备上重建远程流".to_owned());
            }
            return Ok(());
        }

        let outcome = self
            .backend
            .as_deref_mut()
            .map(|backend| backend.set_device(id));
        match outcome {
            Some(Ok(())) => {
                self.seen_content = false;
                self.ended_reported = false;
                self.announce_output();
                self.last_target = id.map(str::to_owned);
                Ok(())
            }
            Some(Err(err)) => {
                // 后端会回滚到旧设备接着播，记忆的目标也必须留在旧值上。
                Err(err.to_string())
            }
            // 后端还没建起来。下次懒创建自然用新设备，此刻没有音源需要重置。
            None => {
                self.last_target = id.map(str::to_owned);
                Ok(())
            }
        }
    }

    fn select_device(&mut self, id: Option<String>) {
        self.device = id;
        // 显式选择优先于拓扑事件的待重试任务。
        self.detached = None;
        self.pending_switch = None;
        // 换了目标设备就该再给一次机会，上一次的失败是针对旧设备的。
        self.open_failed = false;

        let devices = device::enumerate_output_devices();
        let target = Self::target_of(self.device.as_deref(), &devices);
        let name = Self::device_label(&devices, target.as_deref());
        if let Err(err) = self.switch_output(target.as_deref()) {
            let _ = self
                .events
                .send(PlayerEvent::Error(format!("切换到「{name}」失败：{err}")));
        }

        self.refresh_devices_with(devices);
    }

    /// 设备名，用于提示。找不到就退回标识，总比一个空字符串强。
    fn device_label(devices: &[AudioDeviceInfo], id: Option<&str>) -> String {
        match id {
            Some(id) => devices
                .iter()
                .find(|device| device.id == id)
                .map_or_else(|| id.to_owned(), |device| device.name.clone()),
            None => devices
                .iter()
                .find(|device| device.is_default)
                .map_or_else(|| "系统默认设备".to_owned(), |device| device.name.clone()),
        }
    }

    /// 设备列表变更时需处理三种情形。选定设备被拔出，先以默认设备顶替；跟随默认时默认设备更换；
    /// 以及选定设备重新接入，需切回。cpal 的流不会自行迁移至其它设备，不重建则一直无声。
    /// 提示只在切换成功后播报，并带上实际设备名；瞬时失败先退避重试，避免拔插抖动弹错。
    fn handle_topology_changed(&mut self) {
        let devices = device::enumerate_output_devices();
        self.handle_topology_with(devices);
    }

    fn handle_topology_with(&mut self, devices: Vec<AudioDeviceInfo>) {
        let default_id = devices
            .iter()
            .find(|device| device.is_default)
            .map(|device| device.id.clone());

        let target = Self::target_of(self.device.as_deref(), &devices);
        let unplugged = self.device.is_some() && target.is_none() && self.detached.is_none();
        let replugged = self.detached.is_some()
            && target.is_some()
            && target.as_deref() == self.detached.as_deref();

        // 跟随默认时目标恒为「默认」，所以默认设备换掉要多判一次；
        // 被拔设备尚未插回时，也要跟着系统默认走。
        let default_changed = self.default_id != default_id;
        let follows_default = (self.device.is_none() || self.detached.is_some()) && default_changed;
        let target_moved = self.last_target != target;
        self.default_id = default_id;

        let mut switch_notified = false;
        if target_moved || follows_default || unplugged || replugged {
            self.open_failed = false;
            if unplugged {
                self.detached = self.device.clone();
            }
            let name = Self::device_label(&devices, target.as_deref());
            let notice = if unplugged {
                format!("输出设备已断开，已切换到「{name}」")
            } else if replugged {
                format!("输出设备已重新连接，已切换回「{name}」")
            } else if follows_default {
                format!("默认输出设备已切换为「{name}」")
            } else {
                format!("已切换到「{name}」")
            };

            // 先记账目标，重试时 target_moved 不会因同一事件反复触发。
            self.last_target.clone_from(&target);
            match self.switch_output(target.as_deref()) {
                Ok(()) => {
                    if replugged {
                        self.detached = None;
                    }
                    let _ = self.events.send(PlayerEvent::Notice(notice));
                    switch_notified = true;
                }
                Err(err) => {
                    log::warn!("切换到「{name}」失败，稍后重试：{err}");
                    self.pending_switch = Some(PendingSwitch {
                        id: target,
                        name,
                        notice,
                        attempts: 0,
                        next_at: Instant::now() + SWITCH_RETRY_BASE,
                    });
                    switch_notified = true;
                }
            }
        }

        if self.has_device_baseline && !switch_notified {
            let added: Vec<&AudioDeviceInfo> = devices
                .iter()
                .filter(|dev| !self.known_devices.iter().any(|old| old.id == dev.id))
                .collect();
            let removed: Vec<&AudioDeviceInfo> = self
                .known_devices
                .iter()
                .filter(|old| !devices.iter().any(|dev| dev.id == old.id))
                .collect();
            if let Some(msg) = topology_delta_notice(&added, &removed) {
                let _ = self.events.send(PlayerEvent::Notice(msg));
            }
        }
        self.known_devices.clone_from(&devices);
        self.has_device_baseline = true;

        self.refresh_devices_with(devices);
    }

    /// 拓扑抖动后的重试。成功后补发那次被推迟的提示，最终失败才报错。
    fn poll_pending_switch(&mut self) {
        let Some(pending) = self.pending_switch.as_ref() else {
            return;
        };
        if Instant::now() < pending.next_at {
            return;
        }
        let id = pending.id.clone();
        let name = pending.name.clone();
        let notice = pending.notice.clone();

        match self.switch_output(id.as_deref()) {
            Ok(()) => {
                if id.is_some() && self.detached.as_deref() == id.as_deref() {
                    self.detached = None;
                }
                self.pending_switch = None;
                let _ = self.events.send(PlayerEvent::Notice(notice));
            }
            Err(err) => {
                let attempts = self
                    .pending_switch
                    .as_ref()
                    .map_or(SWITCH_RETRY_MAX, |pending| pending.attempts + 1);
                if attempts >= SWITCH_RETRY_MAX {
                    self.pending_switch = None;
                    let _ = self
                        .events
                        .send(PlayerEvent::Error(format!("切换到「{name}」失败：{err}")));
                } else if let Some(pending) = self.pending_switch.as_mut() {
                    pending.attempts = attempts;
                    pending.next_at = Instant::now() + switch_retry_delay(attempts);
                }
            }
        }
    }

    fn drain_device_signals(&mut self, signals: &Receiver<DeviceSignal>) {
        let mut changed = false;
        while signals.try_recv().is_ok() {
            changed = true;
        }
        if changed {
            self.handle_topology_changed();
        }
    }

    fn handle(&mut self, command: PlayerCommand) {
        match command {
            PlayerCommand::Shutdown => {}

            PlayerCommand::EnumerateDevices => {
                let _ = self
                    .events
                    .send(PlayerEvent::Devices(device::enumerate_output_devices()));
            }

            PlayerCommand::SetDevice { id } => self.select_device(id),

            PlayerCommand::SetDopDevice(device) => {
                self.dop_device.clone_from(&device);
                if let Some(backend) = self.backend.as_deref_mut() {
                    if let Err(e) = backend.set_dop_device(device) {
                        let _ = self.events.send(PlayerEvent::Notice(e.to_string()));
                    }
                    self.announce_output();
                }
            }
            PlayerCommand::SetOutputMode { exclusive } => self.select_output_mode(exclusive),

            PlayerCommand::SetSmoothSwitch(enabled) => {
                self.smooth_switch = enabled;
                if let Some(backend) = self.backend.as_deref_mut() {
                    backend.set_smooth_switch(enabled);
                }
            }

            PlayerCommand::SetAutoMix(enabled) => {
                self.auto_mix = enabled;
                if let Some(backend) = self.backend.as_deref_mut() {
                    backend.set_auto_mix(enabled);
                }
            }

            PlayerCommand::PreviewMix {
                from,
                from_start,
                to,
                plan,
            } => {
                self.open_failed = false;
                self.pending_seek = None;
                self.loader.cancel_preload();
                // 试听会重建推送链路；先唤醒旧远程流的阻塞读并取消其下载，避免 join 卡住。
                self.abort_current_reader();
                self.cancel_previous_downloads(None);
                if self.use_async_loader() {
                    let generation = self.loader.next_load_gen();
                    self.pending_load = Some(PendingLoad {
                        input: MediaInput::local(from.clone()),
                        autoplay: true,
                        deferred_next: DeferredNext::Unset,
                    });
                    if self.loader.send(LoadRequest::PreviewMix {
                        generation,
                        from,
                        from_start,
                        to,
                        plan,
                    }) {
                        self.snapshot.set_state(PlaybackState::Playing);
                        self.emit_state();
                        return;
                    }
                    self.pending_load = None;
                    return;
                }
                let outcome = self
                    .backend()
                    .map(|backend| backend.preview_mix(&from, from_start, &to, &plan));
                let Some(outcome) = outcome else {
                    self.emit_state();
                    return;
                };
                match outcome {
                    Ok(duration) => {
                        self.current = Some(MediaInput::local(from.clone()));
                        self.seen_content = false;
                        self.ended_reported = false;
                        self.snapshot
                            .begin_track(from_start, duration, PlaybackState::Playing);
                        let _ = self.events.send(PlayerEvent::Loaded {
                            path: from,
                            track_id: None,
                            duration,
                        });
                        self.emit_state();
                        self.announce_output();
                    }
                    Err(err) => {
                        self.snapshot.set_state(PlaybackState::Idle);
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                        self.emit_state();
                    }
                }
            }

            PlayerCommand::Load { path, autoplay } => {
                self.load_media_input(MediaInput::local(path), autoplay);
            }

            PlayerCommand::LoadInput { input, autoplay } => {
                self.load_media_input(input, autoplay);
            }

            PlayerCommand::SetNext { after, next } => {
                // 连同完整媒体入口一起留存，供无缝换段时接管。
                self.next_input = next.as_ref().and_then(|track| track.input.clone());
                // 若主曲目仍在异步加载中且目标路径吻合，暂存预载，待主曲装载落地后立刻下发。
                if let Some(pending) = self.pending_load.as_mut()
                    && pending.display_path() == after
                {
                    pending.deferred_next = match next {
                        Some(track) => DeferredNext::Set(Box::new(track)),
                        None => DeferredNext::Clear,
                    };
                    return;
                }
                let Some(backend) = self.backend.as_deref_mut() else {
                    return;
                };
                if next.is_none() {
                    self.loader.cancel_preload();
                    if let Err(err) = backend.set_next(&after, None) {
                        log::warn!("清除下一首预载失败：{err}");
                    }
                    return;
                }
                if backend.prefers_async_prepare() && self.loader.is_available() {
                    let Some(next_track) = next else {
                        return;
                    };
                    let min_lead = match self.output_mode {
                        OutputMode::Shared => crate::MIN_LEAD_SHARED,
                        OutputMode::Exclusive => crate::MIN_LEAD_EXCLUSIVE,
                    };
                    let current_pos = backend.position();
                    let in_start = resolve_effective_plan(
                        next_track.mix.as_ref(),
                        current_pos,
                        Some(min_lead),
                    )
                    .map_or(Duration::ZERO, |plan| plan.in_start);
                    let generation = self.loader.next_preload_gen();
                    let _ = self.loader.send(LoadRequest::Preload {
                        generation,
                        after,
                        next: next_track,
                        in_start,
                    });
                    return;
                }
                if let Err(err) = backend.set_next(&after, next.as_ref()) {
                    log::warn!("预载下一首失败：{err}");
                }
            }

            PlayerCommand::Play => {
                if let Some(pending) = self.pending_load.as_mut() {
                    pending.autoplay = true;
                    self.snapshot.set_state(PlaybackState::Playing);
                    self.emit_state();
                    return;
                }
                // 远程曲目的后端只保留 display_path（`https://` / `plugin://`），Stop→Play
                // 与自然播完后的 Ended→Play 不能交给 `TrackDecoder::open` 当本地文件重开。
                if self.current.as_ref().is_some_and(MediaInput::is_remote)
                    && (self.snapshot.state() == PlaybackState::Stopped || self.ended_reported)
                    && let Some(input) = self.current.clone()
                {
                    self.load_media_input(input, true);
                    return;
                }
                // 显式播放是用户对「设备现在能用了」的重试机会。
                self.open_failed = false;
                match self.backend().map(AudioBackend::play) {
                    Some(Ok(())) => {
                        self.ended_reported = false;
                        self.seen_content = false;
                        self.snapshot.set_state(PlaybackState::Playing);
                        self.emit_state();
                    }
                    Some(Err(err)) => {
                        // 远程流可能因缓存被清理或后端换代而无法就地重开，退回异步装载。
                        if let Some(input) = self.current.clone().filter(MediaInput::is_remote) {
                            self.load_media_input(input, true);
                            return;
                        }
                        self.snapshot.set_state(PlaybackState::Idle);
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                        self.emit_state();
                    }
                    None => {}
                }
            }

            PlayerCommand::Pause => {
                if let Some(pending) = self.pending_load.as_mut() {
                    pending.autoplay = false;
                    self.snapshot.set_state(PlaybackState::Paused);
                    self.emit_state();
                    return;
                }
                // 空闲态不要为了暂停去懒打开音频设备。
                if let Some(backend) = self.backend.as_deref_mut() {
                    backend.pause();
                    self.snapshot.set_state(PlaybackState::Paused);
                    self.emit_state();
                }
            }

            PlayerCommand::TogglePlay => {
                let playing = self.pending_load.as_ref().map_or_else(
                    || self.snapshot.state().is_playing(),
                    |pending| pending.autoplay,
                );
                let next = if playing {
                    PlayerCommand::Pause
                } else {
                    PlayerCommand::Play
                };
                self.handle(next);
            }

            PlayerCommand::Stop => {
                self.loader.cancel_all();
                self.abort_current_reader();
                self.cancel_previous_downloads(None);
                self.pending_load = None;
                self.pending_seek = None;
                self.set_buffering(false, None);
                let ok = match self.backend.as_deref_mut() {
                    Some(backend) => {
                        backend.stop();
                        true
                    }
                    // 空闲态不要为了停止去懒打开音频设备。
                    None => false,
                };
                if ok {
                    self.seen_content = false;
                    self.ended_reported = true;
                    self.snapshot.set_position(Duration::ZERO);
                    self.snapshot.set_state(PlaybackState::Stopped);
                    self.emit_state();
                }
            }

            PlayerCommand::Seek(position) => {
                // 若主曲刚下发异步装载（例如启动续播 Load + Seek），直接合并为单次带偏移的装载。
                if let Some(pending) = self.pending_load.take() {
                    if pending.input.is_live() {
                        self.pending_load = Some(pending);
                        return;
                    }
                    let generation = self.loader.next_load_gen();
                    let input = pending.input;
                    let autoplay = pending.autoplay;
                    self.pending_load = Some(PendingLoad {
                        input: input.clone(),
                        autoplay,
                        deferred_next: pending.deferred_next,
                    });
                    let _ = self.loader.send(LoadRequest::Load {
                        generation,
                        input,
                        start: position,
                        autoplay,
                    });
                    self.snapshot.set_position(position);
                    self.ended_reported = false;
                    return;
                }
                if self.current.as_ref().is_some_and(MediaInput::is_live) {
                    return;
                }
                if self.use_async_loader()
                    && let Some(input) = self.current.clone()
                {
                    self.loader.cancel_preload();
                    let generation = self.loader.next_load_gen();
                    if self.loader.send(LoadRequest::Seek {
                        generation,
                        input,
                        position,
                    }) {
                        self.pending_seek = Some(generation);
                        self.snapshot.set_position(position);
                    }
                    return;
                }
                let result = self.backend().map(|b| b.seek(position));
                match result {
                    Some(Ok(())) => {
                        // 乐观更新。不等下一次 tick，进度条立刻跟手。
                        self.snapshot.set_position(position);
                        self.ended_reported = false;
                    }
                    // 失败必须上报事件，否则进度条会自行回弹，界面上无任何原因可循。
                    Some(Err(err)) => {
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                    }
                    None => {}
                }
            }

            PlayerCommand::SetVolume(volume) => {
                let clamped = volume.clamp(0.0, 1.0);
                self.snapshot.set_volume(clamped);
                // 不为调音量开输出流。启动时下发的存档音量是最早到的一条命令，
                // 开流会让音量合成器留下会话；设备留到装载时再碰，音量由 `backend()` 补发。
                if let Some(backend) = self.backend.as_deref_mut() {
                    backend.set_volume(clamped);
                }
                let _ = self.events.send(PlayerEvent::Volume(clamped));
            }
        }
    }

    /// 每 50ms 一次刷新进度快照，并检测自然播放结束。
    fn tick(&mut self) {
        // 拓扑变化后的切换失败先退避重试；成功再补发那次被推迟的提示。
        self.poll_pending_switch();
        // 渐进下载在播放、暂停或在途异步跳转期间都需要持续推送已缓冲比例并检测完成与异常。
        self.poll_active_download();
        let Some(backend) = self.backend.as_deref_mut() else {
            return;
        };
        // 淡出、挂起的交接这类收尾要等时间，靠这一拍推着走；设备失联的恢复也在这里推进。
        backend.tick();
        let notices: Vec<BackendNotice> = std::iter::from_fn(|| backend.take_notice()).collect();
        let (position, finished, mixing, mix_progress) = (
            backend.position(),
            backend.is_finished(),
            backend.is_mixing(),
            backend.mix_progress(),
        );

        for notice in notices {
            match notice {
                BackendNotice::Lost(err) => {
                    // 远程流的后端只认 `display_path`，自行重开会将 https 当作本地文件。
                    // 控制线程手上还有原始 `MediaInput`（含请求头、续签回调），直接按它
                    // 重建一条新流并恢复到快照位置，比等后端退避重试更彻底。
                    if self.current.as_ref().is_some_and(MediaInput::is_remote)
                        && !matches!(
                            self.snapshot.state(),
                            PlaybackState::Idle | PlaybackState::Stopped
                        )
                    {
                        self.abort_current_reader();
                        if let Some(mut backend) = self.backend.take() {
                            backend.stop();
                        }
                        self.open_failed = false;
                        if self.restore_after_switch() {
                            self.seen_content = false;
                            self.ended_reported = false;
                            continue;
                        }
                        // 恢复失败时 `restore_after_switch` 已发过 Error 并把状态置 Idle。
                        self.seen_content = false;
                        self.ended_reported = true;
                        self.emit_state();
                        continue;
                    }
                    let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                    if self.snapshot.state().is_playing() {
                        self.snapshot.set_state(PlaybackState::Paused);
                    }
                    // 界面收到 Error 会先把状态显示成 Idle；这里把音频线程的真实状态补发一次。
                    self.emit_state();
                    // 流已经断了，不能再把下一拍的空缓冲判成自然播完。
                    self.pending_seek = None;
                    self.seen_content = false;
                    self.ended_reported = true;
                }
                BackendNotice::Resumed => {
                    // 后端已从断流中自行恢复，状态与输出口径都要重新播报。
                    self.seen_content = false;
                    self.ended_reported = false;
                    self.snapshot.set_state(PlaybackState::Playing);
                    self.emit_state();
                    self.announce_output();
                }
                BackendNotice::Advanced {
                    path,
                    track_id,
                    duration,
                    start,
                    download,
                    reader_abort,
                } => {
                    // 接管预载阶段的渐进下载与读端句柄，换段后仍能上报缓冲比例，
                    // 换曲与停止时也能唤醒阻塞在网络上的推送线程。旧段可能仍处在混音
                    // 叠加期，不能在这里取消它的下载或中止读端，否则会切断尾奏。
                    self.active_download = download;
                    self.current_reader_abort = reader_abort;
                    // 音频已经连续过渡，此处只更换元信息。播放或暂停状态保持不变，
                    // 因为用户恰在边界按下暂停时，下一段并未真正开始出声。
                    // 远程流的 path 就是其 display_path，保留原 `MediaInput` 以免丢掉续签与请求头。
                    if self
                        .current
                        .as_ref()
                        .is_none_or(|current| current.display_path() != path)
                    {
                        // 预载时保存了完整入口，按路径匹配到就直接接管；
                        // 匹配不到才退回按路径重建（此时只能保住缓存目录）。
                        let matched = self
                            .next_input
                            .as_ref()
                            .is_some_and(|input| input.display_path() == path);
                        self.current = Some(if matched {
                            self.next_input
                                .take()
                                .unwrap_or_else(|| self.advanced_input(&path))
                        } else {
                            self.next_input = None;
                            self.advanced_input(&path)
                        });
                    } else {
                        self.next_input = None;
                    }
                    self.ended_reported = false;
                    let state = self.snapshot.state();
                    self.snapshot.begin_track(start, duration, state);
                    let _ = self.events.send(PlayerEvent::TrackStarted {
                        path,
                        track_id,
                        duration,
                        start,
                    });
                    // 新段若仍在后台下载，立即推送已缓冲比例供进度条渲染底轨。
                    if self.active_download.is_some() {
                        self.poll_active_download();
                    } else {
                        self.set_buffering(false, None);
                    }
                }
            }
        }

        // 异步装载或异步跳转在途期间，旧后端仍可能停在旧位置、空缓冲或刚好播到尾帧：
        // 这里跳过位置回写与自然播完检测，防止进度条回弹或误发 `Ended` 触发换曲。
        if self.pending_load.is_some() || self.pending_seek.is_some() {
            return;
        }

        // 远程流失联时上面可能已经换了一条新后端；进度必须从新流重新取，
        // 否则会把旧流的 0/末位置写回快照。
        let (position, finished, mixing, mix_progress) =
            self.backend
                .as_deref()
                .map_or((position, finished, mixing, mix_progress), |backend| {
                    (
                        backend.position(),
                        backend.is_finished(),
                        backend.is_mixing(),
                        backend.mix_progress(),
                    )
                });

        self.snapshot.update_frame(position, mixing, mix_progress);

        if !finished {
            // 已确实输出过音频数据，此后 `empty()` 才可信。
            self.seen_content = true;
            return;
        }

        // 刚 append 的头几十毫秒里 `empty()` 仍可能为 true，必须先真正出过声再判定结束。
        if self.seen_content
            && !self.ended_reported
            && self.snapshot.state() == PlaybackState::Playing
        {
            self.ended_reported = true;
            self.snapshot.set_state(PlaybackState::Paused);
            let _ = self.events.send(PlayerEvent::Ended);
            self.emit_state();
        }
    }
}

/// 重试退避分别为 300ms、600ms、1.2s、2.4s。拔插瞬间设备重新枚举通常一秒内完成。
fn switch_retry_delay(attempts: u32) -> Duration {
    SWITCH_RETRY_BASE * (1 << attempts.min(3))
}

fn topology_delta_notice(
    added: &[&AudioDeviceInfo],
    removed: &[&AudioDeviceInfo],
) -> Option<String> {
    if added.len() == 1 {
        return Some(format!("检测到音频设备已连接「{}」", added[0].name));
    }
    if added.len() > 1 {
        return Some(format!("检测到 {} 台音频设备已连接", added.len()));
    }
    if removed.len() == 1 {
        return Some(format!("音频设备已断开「{}」", removed[0].name));
    }
    if removed.len() > 1 {
        return Some(format!("{} 台音频设备已断开", removed.len()));
    }
    None
}

#[cfg(test)]
mod tests;
