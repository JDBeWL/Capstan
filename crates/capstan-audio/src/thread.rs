use std::path::PathBuf;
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
use crate::loader::{AudioLoader, LoadRequest, LoadResponse};
use crate::mix::NextTrack;
use crate::pipeline::resolve_effective_plan;
use crate::snapshot::Snapshot;

/// 轮询间隔，播放中与挂起收尾期间每 50ms 刷新一次进度快照（20fps）。
/// 完全空闲（暂停/停止且无挂起任务）时控制线程进入纯事件阻塞等待，零空转。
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
    path: PathBuf,
    autoplay: bool,
    deferred_next: DeferredNext,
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
        default_id: device::default_device_id(),
        backend: None,
        open_failed: false,
        seen_content: false,
        ended_reported: false,
        smooth_switch: false,
        auto_mix: false,
        detached: None,
        pending_switch: None,
        loader: AudioLoader::spawn(),
        pending_load: None,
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
    current: Option<PathBuf>,
    /// 用户选定的输出设备；`None` 表示跟随系统默认，拔掉时不清空。
    /// 这是用户意图，插回来要自动切回；设备不在时由 [`AudioThread::target_now`] 用系统默认设备。
    device: Option<String>,
    /// 上一次真正开流用的目标。设备插回来时它和当前目标会不一样，据此判断要不要切回去。
    last_target: Option<String>,
    /// 上一次看到的系统默认设备，用来判断「跟随默认」时是否需要重建输出流。
    default_id: Option<String>,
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
    auto_mix: bool,
    /// 被拔掉的选定设备。它存在时输出暂时落在默认设备上，插回后要切回去。
    detached: Option<String>,
    /// 拓扑变化后失败的切换。拔插瞬间设备可能还没就绪，稍后重试，不立即弹错。
    pending_switch: Option<PendingSwitch>,
    /// 后台异步文件打开与预填工作线程，避免慢盘/大文件 I/O 阻塞控制线程。
    loader: AudioLoader,
    /// 当前在途的异步装载请求；若在返回前收到 Seek/Play/Pause/SetNext 会在此合并。
    pending_load: Option<PendingLoad>,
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
    /// 是否需要 50ms 定时节拍。完全静止且无挂起交接/重试时返回 `false`，进入零唤醒事件阻塞。
    fn needs_tick(&self) -> bool {
        self.snapshot.state() == PlaybackState::Playing
            || self.pending_switch.is_some()
            || self.pending_load.is_some()
            || self
                .backend
                .as_deref()
                .is_some_and(AudioBackend::has_pending_work)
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

    fn handle_loader_response(&mut self, resp: LoadResponse) {
        match resp {
            LoadResponse::Loaded {
                generation,
                path,
                autoplay,
                result,
            } => {
                if self.loader.current_load_gen() != generation {
                    return;
                }
                let pending = self.pending_load.take();
                let effective_autoplay = pending.as_ref().map_or(autoplay, |p| p.autoplay);
                let deferred_next = pending.map_or(DeferredNext::Unset, |p| p.deferred_next);

                let prepared = match result {
                    Ok(prepared) => *prepared,
                    Err(err) => {
                        self.snapshot.set_state(PlaybackState::Idle);
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                        self.emit_state();
                        return;
                    }
                };
                let start = prepared.start;
                let outcome = self
                    .backend()
                    .map(|backend| backend.load_prepared(prepared, effective_autoplay));
                let Some(outcome) = outcome else {
                    self.emit_state();
                    return;
                };
                match outcome {
                    Ok(duration) => {
                        self.current = Some(path.clone());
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
                            duration,
                        });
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
                        self.snapshot.set_state(PlaybackState::Idle);
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                        self.emit_state();
                    }
                }
            }
            LoadResponse::Sought { generation, result } => {
                if self.loader.current_load_gen() != generation {
                    return;
                }
                match result {
                    Ok(prepared) => {
                        let prepared = *prepared;
                        let target = prepared.start;
                        match self.backend().map(|b| b.seek_prepared(prepared)) {
                            Some(Ok(())) => {
                                self.snapshot.set_position(target);
                                self.ended_reported = false;
                            }
                            Some(Err(err)) => {
                                let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                            }
                            None => {}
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
                let outcome = self
                    .backend()
                    .map(|backend| backend.preview_mix_prepared(from, to, &plan));
                let Some(outcome) = outcome else {
                    self.emit_state();
                    return;
                };
                match outcome {
                    Ok(duration) => {
                        self.current = Some(from_path.clone());
                        self.seen_content = false;
                        self.ended_reported = false;
                        self.snapshot
                            .begin_track(from_start, duration, PlaybackState::Playing);
                        let _ = self.events.send(PlayerEvent::Loaded {
                            path: from_path,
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

        if let Some(backend) = self.backend.as_deref_mut() {
            backend.stop();
        }
        self.loader.cancel_all();
        self.pending_load = None;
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
    fn restore_after_switch(&mut self) {
        let Some(path) = self.current.clone() else {
            return;
        };
        let state = self.snapshot.state();
        if matches!(state, PlaybackState::Idle | PlaybackState::Stopped) {
            return;
        }

        let position = self.snapshot.position();
        let duration = self.snapshot.duration();
        let playing = state.is_playing();

        let outcome = self.backend().map(|backend| {
            backend.load(&path, false).and_then(|_| {
                if position.is_zero() {
                    Ok(())
                } else {
                    backend.seek(position)
                }
            })
        });

        match outcome {
            Some(Ok(())) => {
                self.seen_content = false;
                self.ended_reported = false;
                self.snapshot.set_position(position);
                self.snapshot.set_duration(duration);

                if playing && let Some(backend) = self.backend.as_deref_mut() {
                    let _ = backend.play();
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
            }
            Some(Err(err)) => {
                self.snapshot.set_state(PlaybackState::Idle);
                let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                self.emit_state();
            }
            None => {}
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
                }
            }
        }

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
                self.loader.cancel_preload();
                if self.use_async_loader() {
                    let generation = self.loader.next_load_gen();
                    self.pending_load = Some(PendingLoad {
                        path: from.clone(),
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
                        self.current = Some(from.clone());
                        self.seen_content = false;
                        self.ended_reported = false;
                        self.snapshot
                            .begin_track(from_start, duration, PlaybackState::Playing);
                        let _ = self.events.send(PlayerEvent::Loaded {
                            path: from,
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
                // 用户显式装载。上一次打不开不代表这次也不行，必须先给设备一次机会。
                self.open_failed = false;
                self.loader.cancel_preload();
                if self.use_async_loader() {
                    let generation = self.loader.next_load_gen();
                    self.pending_load = Some(PendingLoad {
                        path: path.clone(),
                        autoplay,
                        deferred_next: DeferredNext::Unset,
                    });
                    if self.loader.send(LoadRequest::Load {
                        generation,
                        path,
                        start: Duration::ZERO,
                        autoplay,
                    }) {
                        return;
                    }
                    self.pending_load = None;
                    return;
                }

                let outcome = self.backend().map(|backend| backend.load(&path, autoplay));

                let Some(outcome) = outcome else {
                    // `backend()` 已上报具体原因，并将快照退回 Idle；此处仅把状态同步给界面，
                    // 否则 `PlaybackEntity::load` 乐观设成的播放状态会一直悬挂。
                    self.emit_state();
                    return;
                };

                match outcome {
                    Ok(duration) => {
                        self.current = Some(path.clone());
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
                        let _ = self.events.send(PlayerEvent::Loaded { path, duration });
                        self.emit_state();
                        // 独占会按这一首的口径重开流，协商结果要跟上，否则界面显示的还是上一首的。
                        self.announce_output();
                    }
                    Err(err) => {
                        self.snapshot.set_state(PlaybackState::Idle);
                        let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                        self.emit_state();
                    }
                }
            }

            PlayerCommand::SetNext { after, next } => {
                // 若主曲目仍在异步加载中且目标路径吻合，暂存预载，待主曲装载落地后立刻下发。
                if let Some(pending) = self.pending_load.as_mut()
                    && pending.path == after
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
                    return;
                }
                let ok = self.backend().map(AudioBackend::pause).is_some();
                if ok {
                    self.snapshot.set_state(PlaybackState::Paused);
                    self.emit_state();
                }
            }

            PlayerCommand::TogglePlay => {
                let next = if self.snapshot.state().is_playing() {
                    PlayerCommand::Pause
                } else {
                    PlayerCommand::Play
                };
                self.handle(next);
            }

            PlayerCommand::Stop => {
                self.loader.cancel_all();
                self.pending_load = None;
                let ok = self.backend().map(AudioBackend::stop).is_some();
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
                    let generation = self.loader.next_load_gen();
                    let path = pending.path;
                    let autoplay = pending.autoplay;
                    self.pending_load = Some(PendingLoad {
                        path: path.clone(),
                        autoplay,
                        deferred_next: pending.deferred_next,
                    });
                    let _ = self.loader.send(LoadRequest::Load {
                        generation,
                        path,
                        start: position,
                        autoplay,
                    });
                    self.snapshot.set_position(position);
                    self.ended_reported = false;
                    return;
                }
                if self.use_async_loader()
                    && let Some(path) = self.current.clone()
                {
                    self.loader.cancel_preload();
                    let generation = self.loader.next_load_gen();
                    let _ = self.loader.send(LoadRequest::Seek {
                        generation,
                        path,
                        position,
                    });
                    self.snapshot.set_position(position);
                    self.ended_reported = false;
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
                    let _ = self.events.send(PlayerEvent::Error(err.to_string()));
                    if self.snapshot.state().is_playing() {
                        self.snapshot.set_state(PlaybackState::Paused);
                    }
                    // 界面收到 Error 会先把状态显示成 Idle；这里把音频线程的真实状态补发一次。
                    self.emit_state();
                    // 流已经断了，不能再把下一拍的空缓冲判成自然播完。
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
                    duration,
                    start,
                } => {
                    // 音频已经连续过渡，此处只更换元信息。播放或暂停状态保持不变，
                    // 因为用户恰在边界按下暂停时，下一段并未真正开始出声。
                    self.current = Some(path.clone());
                    self.ended_reported = false;
                    let state = self.snapshot.state();
                    self.snapshot.begin_track(start, duration, state);
                    let _ = self.events.send(PlayerEvent::TrackStarted {
                        path,
                        duration,
                        start,
                    });
                }
            }
        }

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

/// 重试退避：300ms、600ms、1.2s、2.4s。拔插瞬间设备重新枚举通常一秒内完成。
fn switch_retry_delay(attempts: u32) -> Duration {
    SWITCH_RETRY_BASE * (1 << attempts.min(3))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::{AudioThread, OpenFn, PendingSwitch};
    use crate::backend::{AudioBackend, BackendNotice};
    use crate::command::PlayerCommand;
    use crate::device::AudioDeviceInfo;
    use crate::error::{AudioError, Result};
    use crate::event::{OutputMode, PlaybackState, PlayerEvent};
    use crate::snapshot::Snapshot;

    struct NullBackend;

    impl AudioBackend for NullBackend {
        fn load(&mut self, _path: &Path, _autoplay: bool) -> Result<Duration> {
            Ok(Duration::from_secs(60))
        }

        fn play(&mut self) -> Result<()> {
            Ok(())
        }

        fn pause(&mut self) {}

        fn stop(&mut self) {}

        fn seek(&mut self, _position: Duration) -> Result<()> {
            Ok(())
        }

        fn set_volume(&mut self, _volume: f32) {}

        fn position(&self) -> Duration {
            Duration::ZERO
        }

        fn is_finished(&self) -> bool {
            false
        }

        fn set_device(&mut self, _device: Option<&str>) -> Result<()> {
            Err(AudioError::DeviceOpen("switch failed".to_owned()))
        }
    }

    /// 由用例注入通知的后端；`finished` 由用例设定，用于验证断流不会被误判为播完。
    struct NoticeBackend {
        notices: Arc<Mutex<VecDeque<BackendNotice>>>,
        finished: bool,
    }

    impl AudioBackend for NoticeBackend {
        fn load(&mut self, _path: &Path, _autoplay: bool) -> Result<Duration> {
            Ok(Duration::ZERO)
        }

        fn play(&mut self) -> Result<()> {
            Ok(())
        }

        fn pause(&mut self) {}

        fn stop(&mut self) {}

        fn seek(&mut self, _position: Duration) -> Result<()> {
            Ok(())
        }

        fn set_volume(&mut self, _volume: f32) {}

        fn position(&self) -> Duration {
            Duration::from_secs(5)
        }

        fn is_finished(&self) -> bool {
            self.finished
        }

        fn take_notice(&mut self) -> Option<BackendNotice> {
            self.notices.lock().expect("notices lock").pop_front()
        }
    }

    fn thread(open: OpenFn) -> (AudioThread, crate::EventReceiver, Arc<Snapshot>) {
        let (events, events_rx) = crate::event_channel();
        let snapshot = Arc::new(Snapshot::default());
        let thread = AudioThread {
            events,
            snapshot: Arc::clone(&snapshot),
            open,
            open_exclusive: None,
            output_mode: OutputMode::Shared,
            current: None,
            device: None,
            last_target: None,
            default_id: None,
            backend: None,
            open_failed: false,
            seen_content: false,
            ended_reported: false,
            smooth_switch: false,
            auto_mix: false,
            detached: None,
            pending_switch: None,
            loader: crate::loader::AudioLoader::spawn(),
            pending_load: None,
        };
        (thread, events_rx, snapshot)
    }

    #[test]
    fn an_explicit_play_retries_a_device_that_failed_to_open() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let opened = Arc::clone(&attempts);
        let (mut thread, events, snapshot) = thread(Box::new(move |_| {
            if opened.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(AudioError::DeviceOpen("device busy".to_owned()))
            } else {
                Ok(Box::new(NullBackend) as Box<dyn AudioBackend>)
            }
        }));

        thread.handle(PlayerCommand::Play);
        assert_eq!(
            snapshot.state(),
            PlaybackState::Idle,
            "第一次打不开只能退回 Idle"
        );
        assert!(
            matches!(events.try_recv(), Some(PlayerEvent::Error(_))),
            "第一次失败要上报"
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        // 设备可能只是被别的程序临时占用。用户再点一次播放必须真正重试，而不是因 open_failed 被拦截。
        thread.handle(PlayerCommand::Play);
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "显式播放必须重新尝试开设备"
        );
        assert_eq!(
            snapshot.state(),
            PlaybackState::Playing,
            "设备恢复后应当能播"
        );
    }

    #[test]
    fn a_failed_device_switch_does_not_move_the_remembered_target() {
        let (mut thread, _events, _snapshot) = thread(Box::new(|_| {
            Ok(Box::new(NullBackend) as Box<dyn AudioBackend>)
        }));
        thread.handle(PlayerCommand::Play);
        thread.last_target = Some("old".to_owned());

        thread.handle(PlayerCommand::SetDevice { id: None });

        assert_eq!(
            thread.last_target.as_deref(),
            Some("old"),
            "切换失败时后端已经回滚到旧设备，记忆的目标不能跟着变"
        );
    }

    #[test]
    fn a_lost_stream_parks_playback_until_the_backend_resumes() {
        let notices = Arc::new(Mutex::new(VecDeque::new()));
        let (mut thread, events, snapshot) = thread(Box::new(|_| {
            Err(AudioError::DeviceOpen("这条用例不靠工厂开口".to_owned()))
        }));
        thread.backend = Some(Box::new(NoticeBackend {
            notices: Arc::clone(&notices),
            finished: true,
        }));
        snapshot.set_state(PlaybackState::Playing);

        notices
            .lock()
            .expect("notices lock")
            .push_back(BackendNotice::Lost(AudioError::Exclusive(
                "独占输出中断：测试".to_owned(),
            )));
        thread.tick();

        assert_eq!(
            snapshot.state(),
            PlaybackState::Paused,
            "流断了就不能继续显示播放中"
        );
        assert!(snapshot.position() > Duration::ZERO, "位置不能被打回零");
        assert!(matches!(events.try_recv(), Some(PlayerEvent::Error(_))));
        assert!(matches!(
            events.try_recv(),
            Some(PlayerEvent::State(PlaybackState::Paused))
        ));
        // 后端此刻报 is_finished，但流已断开，不能同时报告 Ended。
        assert!(events.try_recv().is_none());

        notices
            .lock()
            .expect("notices lock")
            .push_back(BackendNotice::Resumed);
        thread.tick();

        assert_eq!(
            snapshot.state(),
            PlaybackState::Playing,
            "后端自行重建并续播之后，状态要跟回来"
        );
    }

    #[test]
    fn an_advanced_notice_moves_metadata_without_ending_playback() {
        let notices = Arc::new(Mutex::new(VecDeque::new()));
        let (mut thread, events, snapshot) = thread(Box::new(|_| {
            Err(AudioError::DeviceOpen("这条用例不靠工厂开口".to_owned()))
        }));
        thread.backend = Some(Box::new(NoticeBackend {
            notices: Arc::clone(&notices),
            finished: false,
        }));
        thread.current = Some(std::path::PathBuf::from("/music/a.flac"));
        thread.seen_content = true;
        snapshot.set_state(PlaybackState::Playing);

        notices
            .lock()
            .expect("notices lock")
            .push_back(BackendNotice::Advanced {
                path: std::path::PathBuf::from("/music/b.flac"),
                duration: Duration::from_secs(42),
                start: Duration::from_secs(4),
            });
        thread.tick();

        assert_eq!(
            thread.current.as_deref(),
            Some(Path::new("/music/b.flac")),
            "音频线程要跟着换当前曲目"
        );
        assert_eq!(snapshot.duration(), Duration::from_secs(42));
        assert_eq!(
            snapshot.state(),
            PlaybackState::Playing,
            "无缝换段不是播放结束"
        );
        assert!(
            matches!(
                events.try_recv(),
                Some(PlayerEvent::TrackStarted { start, .. }) if start == Duration::from_secs(4)
            ),
            "界面需要收到换段事件并带入点"
        );
        assert!(events.try_recv().is_none(), "无缝换段不能再补一条 Ended");
    }

    fn device(id: &str, is_default: bool) -> AudioDeviceInfo {
        AudioDeviceInfo {
            id: id.to_owned(),
            name: id.to_owned(),
            is_default,
        }
    }

    fn drain_events(events: &crate::EventReceiver) -> Vec<PlayerEvent> {
        std::iter::from_fn(|| events.try_recv()).collect()
    }

    #[test]
    fn device_labels_prefer_friendly_names() {
        let devices = [
            AudioDeviceInfo {
                id: "speakers".to_owned(),
                name: "Speakers (Realtek)".to_owned(),
                is_default: true,
            },
            AudioDeviceInfo {
                id: "usb-dac".to_owned(),
                name: "USB DAC".to_owned(),
                is_default: false,
            },
        ];

        assert_eq!(
            AudioThread::device_label(&devices, Some("usb-dac")),
            "USB DAC",
            "提示里应使用设备友好名，而不是内部标识"
        );
        assert_eq!(
            AudioThread::device_label(&devices, None),
            "Speakers (Realtek)",
            "跟随默认时应报出默认设备的友好名"
        );
        assert_eq!(
            AudioThread::device_label(&devices, Some("gone")),
            "gone",
            "设备已消失时退回标识，不能报空字符串"
        );
    }

    #[test]
    fn a_pending_switch_reports_the_notice_only_after_it_succeeds() {
        let notices = Arc::new(Mutex::new(VecDeque::new()));
        let (mut thread, events, _) = thread(Box::new({
            let notices = Arc::clone(&notices);
            move |_| {
                Ok(Box::new(NoticeBackend {
                    notices: Arc::clone(&notices),
                    finished: false,
                }) as Box<dyn AudioBackend>)
            }
        }));
        thread.handle(PlayerCommand::Play);
        while events.try_recv().is_some() {}

        thread.pending_switch = Some(PendingSwitch {
            id: Some("usb-dac".to_owned()),
            name: "USB DAC".to_owned(),
            notice: "输出设备已重新连接，已切换回「USB DAC」".to_owned(),
            attempts: 0,
            next_at: Instant::now(),
        });
        thread.poll_pending_switch();

        assert!(thread.pending_switch.is_none(), "切换成功后不能再重试");
        let events = drain_events(&events);
        assert!(
            events.iter().any(|event| matches!(
                event,
                PlayerEvent::Notice(message) if message.contains("USB DAC")
            )),
            "应当补发带上设备名的提示：{events:?}"
        );
    }

    #[test]
    fn a_switch_that_keeps_failing_reports_the_device_name() {
        let (mut thread, events, _) = thread(Box::new(|_| {
            Ok(Box::new(NullBackend) as Box<dyn AudioBackend>)
        }));
        thread.handle(PlayerCommand::Play);
        while events.try_recv().is_some() {}

        thread.pending_switch = Some(PendingSwitch {
            id: Some("usb-dac".to_owned()),
            name: "USB DAC".to_owned(),
            notice: "输出设备已重新连接，已切换回「USB DAC」".to_owned(),
            attempts: 0,
            next_at: Instant::now(),
        });
        for _ in 0..5 {
            if let Some(pending) = thread.pending_switch.as_mut() {
                pending.next_at = Instant::now();
            }
            thread.poll_pending_switch();
        }

        assert!(thread.pending_switch.is_none(), "重试用尽后应放弃");
        let events = drain_events(&events);
        assert!(
            events.iter().any(|event| matches!(
                event,
                PlayerEvent::Error(message)
                    if message.contains("USB DAC") && message.contains("失败")
            )),
            "最终失败要带上设备名：{events:?}"
        );
    }

    #[test]
    fn a_selected_device_that_is_gone_falls_back_to_the_default() {
        let devices = [device("speakers", true), device("headset", false)];

        assert_eq!(
            AudioThread::target_of(Some("headset"), &devices).as_deref(),
            Some("headset"),
            "选中的设备还在就用它"
        );
        assert_eq!(
            AudioThread::target_of(Some("usb-dac"), &devices),
            None,
            "选中的被拔掉了，该交给系统默认顶着"
        );
        assert_eq!(
            AudioThread::target_of(None, &devices),
            None,
            "没选就是跟随默认"
        );

        // 用户的选择不因拔插消失。设备回到列表里，目标又会指向它。这就是「插回来切回去」的依据。
        let reattached = [device("speakers", true), device("usb-dac", false)];
        assert_eq!(
            AudioThread::target_of(Some("usb-dac"), &reattached).as_deref(),
            Some("usb-dac")
        );
    }
}
