//! 播放实体。向音频线程下发 [`PlayerCommand`]，把 [`PlayerEvent`] 翻成 [`PlaybackEvent`]。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use capstan_audio::{
    AudioDeviceInfo, AudioHandle, MediaInput, MixPlan, NextTrack, OutputMode, PlaybackState,
    PlayerCommand, PlayerEvent, Snapshot, UrlGuard,
};
use capstan_core::{Track, TrackId, TrackSource};
use capstan_plugin_host::PluginHostManager;

use crate::platform::*;

/// 进度快照的刷新节拍。仅在播放中运行，暂停、停止与空载时任务直接退出。
const PUMP_INTERVAL: Duration = Duration::from_millis(100);

/// 混音过半的交接点。走到这里耳朵里后曲才开始占多数，界面此前不该把标题先换过去。
/// 手感需要微调时改它，展示层读的是同一个数。
pub const MIX_TITLE_HANDOFF: f32 = 0.50;

/// 对外广播的语义事件（进度不在此列，它走 [`PlaybackEntity::position`]）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaybackEvent {
    /// 换曲了（含首次装载）
    TrackChanged,
    /// 启动续播把上次那首装回来了，停在存档位置。与 `TrackChanged` 的区别是这不算一次播放。
    Restored,
    StateChanged,
    VolumeChanged,
    /// 可用设备列表或当前输出设备变了。
    DevicesChanged,
    /// 实际生效的输出模式（或独占协商到的格式）变了。
    OutputModeChanged,
    /// 一首曲目自然播完了，由上层决定下一曲还是循环。
    Finished,
    /// 音频已无缝或混音接入预载的下一首。上层据此将 `path` 解析为完整曲目，再调用 [`PlaybackEntity::adopt`]。
    /// `track_id` 存在时优先用它定位，同一镜像的 CUE 子轨共用一个 `path`。
    TrackStarted {
        path: PathBuf,
        track_id: Option<TrackId>,
        duration: Duration,
        start: Duration,
    },
    /// 双轨混音叠加态发生变化（进入或退出过渡期）。
    MixingChanged,
    /// 混音进度前进了一小步。只在过渡期间发出，供不 observe 播放实体的视图跟帧。
    MixProgress,
    /// 用户执行了跳转。后端重建链路会清除预载，上层必须重新下发。
    Sought,
    /// 网络流缓冲状态发生变化。
    BufferingChanged,
    /// 出声失败。同一句话连续失败只发一次，以免反复重置提示条计时。
    Failed(String),
    /// 出声未中断、但偏离用户所选设备的降级（设备被拔掉、独占退回共享）。
    Notice(String),
}

/// [`PlaybackEntity::display_track`] 的判据。抽成纯函数，边界条件不必启动音频线程就能断言。
fn handoff_track<'a>(
    current: Option<&'a Track>,
    previous: Option<&'a Track>,
    mixing: bool,
    progress: f32,
) -> Option<&'a Track> {
    // 没有在播的曲目就没有展示曲目，退场曲不能顶上来。
    let current = current?;
    match previous {
        // 混音前半段且确实记着退场曲时，标题仍属它。
        Some(prev) if mixing && progress < MIX_TITLE_HANDOFF => Some(prev),
        _ => Some(current),
    }
}

pub struct PlaybackEntity {
    /// 音频线程起不来时为 `None`。界面照常可用，只是没有声音。
    handle: Option<AudioHandle>,
    snapshot: Arc<Snapshot>,

    state: PlaybackState,
    current: Option<Track>,
    duration: Duration,
    volume: f32,
    error: Option<String>,

    /// 可用输出设备，由音频线程枚举后送上来。
    devices: Vec<AudioDeviceInfo>,
    /// 当前输出设备标识；`None` 表示跟随系统默认。
    device: Option<String>,
    /// 当前输出设备的友好名，仅用于展示。
    device_name: String,
    /// 已经下发给音频线程的换设备平滑开关；`false` 与音频线程的初值一致。
    smooth_switch: bool,
    /// 已经下发给音频线程的自动混音总开关。
    auto_mix: bool,
    /// 最近一次触发自动混音前的上一首曲目，供过渡期间界面显示「A → B BPM」。
    previous_track: Option<Track>,
    /// 换曲代次。UI 的换曲过渡拿它当动画键，连点快速换曲时新键直接顶掉上一段。
    track_seq: u64,
    /// 后台异步解析代次。每次点击或换曲都推进，慢返回的旧请求不得写回播放状态。
    load_epoch: u64,
    /// 已经下发给音频线程的独占开关。
    exclusive_wanted: bool,
    dop_device: Option<String>,
    /// 实际生效的输出模式。
    output_mode: OutputMode,
    /// 独占协商到的口径，由音频线程报上来。
    output_detail: String,
    /// 当前是否正在缓冲远程流。
    buffering: bool,
    /// 远程流缓冲进度（`None` 表示不定，如直播或建连中）。
    buffered_ratio: Option<f32>,
    /// 换曲后屏蔽 Snapshot 里旧曲目残留的缓冲态，直到新曲目事件（Loaded/TrackStarted/Error 或新代次 Buffering）到达。
    /// 缓冲状态的唯一写者是音频线程，UI 只做本地屏蔽，避免进度条闪出上一首的旧缓冲比例。
    suppress_snapshot_buffering: bool,
    /// 发起装载时音频线程的曲目代次；不晚于它的 Buffering 事件属于旧曲目，必须丢弃。
    buffering_epoch_floor: u64,

    /// 事件任务。持有它任务才不会被提前中断。
    _events: Task<()>,
    /// 播放中的进度任务。暂停与空载时为 `None`，不再每 100ms 唤醒主线程。
    progress: Option<Task<()>>,
    /// 进度任务是否仍在运行。任务自行退出时置假，下次播放重新拉起。
    progress_live: bool,
    /// 插件宿主，用于在恢复队列时继续复核 HLS 分片与续签地址。
    plugin_host: Option<Arc<PluginHostManager>>,
    /// 启动恢复的插件曲目尚未向音频线程装载流地址，停在暂停态展示元信息与上次进度，
    /// 等用户点击播放时再向插件解析最新流地址并跳转到此位置。
    deferred_plugin_seek: Option<Duration>,
    /// 正在后台解析直链的插件曲目。同一曲目重复点击复用在途请求，
    /// 解析期间拖动进度条只更新这里的 `target`，完成时以最新目标起播。
    pending_plugin_resolve: Option<PendingPluginResolve>,
}

/// 一次在途的插件直链解析。`ticket` 与 [`PlaybackEntity::load_epoch`] 对齐，
/// 任何一次显式装载推进代次后旧记录即视为过期。
struct PendingPluginResolve {
    ticket: u64,
    plugin_id: String,
    item_id: String,
    target: Duration,
}

impl EventEmitter<PlaybackEvent> for PlaybackEntity {}

impl PlaybackEntity {
    pub fn new(
        initial_device: Option<String>,
        exclusive_factory: capstan_audio::ExclusiveOpenFn,
        plugin_host: Option<Arc<PluginHostManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, rx) = capstan_audio::event_channel();
        // 线程起不来（资源耗尽）不是致命错误。退化成没声音但界面可用，原因留在 `error` 里显示。
        let mut startup_error = None;
        let handle = match AudioHandle::spawn_with_exclusive(tx, initial_device, exclusive_factory)
        {
            Ok(handle) => Some(handle),
            Err(err) => {
                let message = err.to_string();
                log::error!("音频线程启动失败（无声模式）：{message}");
                startup_error = Some(message);
                None
            }
        };
        // 设备列表不会主动推给一个还没问过的新句柄，先要一份，否则菜单在首次插拔前一直是空的。
        if let Some(handle) = &handle {
            handle.send(PlayerCommand::EnumerateDevices);
        }
        // 无句柄即无共享快照，构建一份默认值。进度恒为 0，界面不至于崩溃。
        let snapshot = handle
            .as_ref()
            .map_or_else(|| Arc::new(Snapshot::default()), AudioHandle::snapshot);
        let volume = snapshot.volume();

        // 事件通道是异步的，空闲时 `recv().await` 不占任何定时器，事件到达才唤醒界面。
        let events_task = cx.spawn(async move |this, cx| {
            while let Some(first) = rx.recv().await {
                let mut batch = vec![first];
                while let Some(event) = rx.try_recv() {
                    batch.push(event);
                }
                let alive = this
                    .update(cx, |this, cx| {
                        let mut emitted: Vec<PlaybackEvent> = Vec::new();
                        for event in batch {
                            this.apply(event, &mut emitted);
                        }
                        // 状态可能在事件里发生变化，播放开始或结束时启停进度任务。
                        this.sync_progress_task(cx);
                        cx.notify();
                        for event in emitted {
                            cx.emit(event);
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        Self {
            handle,
            snapshot,
            state: PlaybackState::Idle,
            current: None,
            duration: Duration::ZERO,
            volume,
            error: startup_error,
            devices: Vec::new(),
            device: None,
            device_name: String::new(),
            smooth_switch: false,
            auto_mix: false,
            previous_track: None,
            track_seq: 0,
            load_epoch: 0,
            exclusive_wanted: false,
            dop_device: None,
            output_mode: OutputMode::Shared,
            output_detail: String::new(),
            buffering: false,
            buffered_ratio: None,
            suppress_snapshot_buffering: false,
            buffering_epoch_floor: 0,
            _events: events_task,
            progress: None,
            progress_live: false,
            plugin_host,
            deferred_plugin_seek: None,
            pending_plugin_resolve: None,
        }
    }

    /// 按播放状态启停进度任务。播放时每 100ms 采样快照，其余状态不保留任何定时器。
    fn sync_progress_task(&mut self, cx: &mut Context<Self>) {
        if self.state != PlaybackState::Playing {
            // 从事件任务里丢弃进度任务即取消，不会与它自身重入。
            self.progress = None;
            self.progress_live = false;
            return;
        }
        if self.progress_live {
            return;
        }
        self.progress_live = true;
        let executor = cx.background_executor().clone();
        let task = cx.spawn(async move |this, cx| {
            let mut shown = Duration::ZERO;
            let mut shown_mixing = false;
            let mut shown_mix_progress = 0.0f32;
            loop {
                executor.timer(PUMP_INTERVAL).await;
                let alive = this.update(cx, |this, cx| {
                    if this.state != PlaybackState::Playing {
                        return false;
                    }
                    let view = this.snapshot.read_consistent();
                    let moved = view.position != shown;
                    if moved {
                        shown = view.position;
                    }
                    let mixing = view.mixing;
                    let mix_flipped = mixing != shown_mixing;
                    if mix_flipped {
                        shown_mixing = mixing;
                        cx.emit(PlaybackEvent::MixingChanged);
                    }
                    let mix_progress = view.mix_progress;
                    if mixing && (mix_progress - shown_mix_progress).abs() >= 0.004 {
                        shown_mix_progress = mix_progress;
                        cx.emit(PlaybackEvent::MixProgress);
                    }
                    if moved || mix_flipped {
                        cx.notify();
                    }
                    true
                });
                match alive {
                    Ok(true) => {}
                    Ok(false) | Err(_) => break,
                }
            }
            // 任务已退出，允许下一次进入播放时重新拉起。
            let _ = this.update(cx, |this, _| this.progress_live = false);
        });
        self.progress = Some(task);
    }

    /// 下发一条命令。音频线程起不来时静默忽略。
    fn send(&self, command: PlayerCommand) {
        if let Some(handle) = &self.handle {
            handle.send(command);
        }
    }

    /// 高频读取走无锁快照，不经过 Entity、不触发通知。
    pub fn position(&self) -> Duration {
        self.snapshot.position()
    }

    pub fn progress(&self) -> f32 {
        self.snapshot.progress()
    }

    /// 双轨混音已走比例，`0.0..=1.0`。未混音时为 0。
    pub fn mix_progress(&self) -> f32 {
        self.snapshot.mix_progress()
    }

    /// 用户是否开启了自动混音总开关。
    pub const fn is_auto_mix_enabled(&self) -> bool {
        self.auto_mix
    }

    /// 换曲代次。每装载一首新曲目加一，动画以它为键。
    pub const fn track_seq(&self) -> u64 {
        self.track_seq
    }

    /// 为一次后台流解析领取代次。只有最新一次请求允许写回播放状态：
    /// 任何显式装载（本地曲、插件曲、续播、混音接管）都会推进代次，
    /// 使仍在路上的旧解析结果失效。
    pub fn begin_async_load(&mut self) -> u64 {
        self.load_epoch = self.load_epoch.wrapping_add(1);
        self.load_epoch
    }

    /// 后台结果写回前核对代次，防止慢返回的旧曲目覆盖用户刚点的曲目。
    #[must_use]
    pub const fn is_current_async_load(&self, ticket: u64) -> bool {
        self.load_epoch == ticket
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }

    pub fn state(&self) -> PlaybackState {
        self.state
    }

    pub fn is_playing(&self) -> bool {
        self.state.is_playing()
    }

    pub fn is_buffering(&self) -> bool {
        self.buffering || (!self.suppress_snapshot_buffering && self.snapshot.is_buffering())
    }

    pub fn buffered_ratio(&self) -> Option<f32> {
        if self.buffered_ratio.is_some() {
            return self.buffered_ratio;
        }
        if self.suppress_snapshot_buffering {
            None
        } else {
            self.snapshot.buffered_ratio()
        }
    }

    pub fn is_live(&self) -> bool {
        self.current.as_ref().is_some_and(Track::is_live)
    }

    pub fn current(&self) -> Option<&Track> {
        self.current.as_ref()
    }

    /// 界面展示用曲目，混音未超过 [`MIX_TITLE_HANDOFF`] 时取退场曲，
    /// 否则取当前曲。仅影响展示，播放控制、进度、队列与换曲仍读 [`Self::current`]；
    /// 混音中断后立即恢复当前曲，标题不会停留在旧曲目。
    pub fn display_track(&self) -> Option<&Track> {
        handoff_track(
            self.current.as_ref(),
            self.previous_track.as_ref(),
            self.is_mixing(),
            self.mix_progress(),
        )
    }

    pub fn previous_track(&self) -> Option<&Track> {
        self.previous_track.as_ref()
    }

    /// 当前是否正处于双轨混音叠加期。
    pub fn is_mixing(&self) -> bool {
        self.snapshot.is_mixing()
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// 可用输出设备，顺序即音频线程枚举出来的顺序。
    pub fn device_list(&self) -> &[AudioDeviceInfo] {
        &self.devices
    }

    pub fn current_device(&self) -> Option<&str> {
        self.device.as_deref()
    }

    /// 当前输出设备的友好名，跟随默认时是那一刻默认设备的名字。
    pub fn current_device_name(&self) -> &str {
        &self.device_name
    }

    /// 主动向音频线程重新请求一次最新输出设备列表。
    pub fn refresh_devices(&self) {
        self.send(PlayerCommand::EnumerateDevices);
    }

    /// 切换输出设备。`None` 表示跟随系统默认。真正的落盘由调用方交给设置实体。
    pub fn set_device(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.send(PlayerCommand::SetDevice { id });
        cx.notify();
    }

    /// 装载曲目。`current` 与状态乐观更新，时长稍后由 `PlayerEvent::Loaded` 校正。
    pub fn load(&mut self, track: Track, autoplay: bool, cx: &mut Context<Self>) {
        let command = load_command_for(&track, autoplay, self.plugin_host.as_ref());
        self.load_with_command(track, command, autoplay, cx);
    }

    /// 装载带显式媒体输入的曲目（插件流媒体，附带自定义 HTTP 头、403 续签回调、格式提示或自定义字节流）。
    pub fn load_with_input(
        &mut self,
        track: Track,
        input: MediaInput,
        autoplay: bool,
        cx: &mut Context<Self>,
    ) {
        self.load_with_input_at(track, input, Duration::ZERO, autoplay, cx);
    }

    /// 装载带显式媒体输入的曲目并从指定进度起播（用于延迟续播恢复后的首次点击播放）。
    pub fn load_with_input_at(
        &mut self,
        track: Track,
        input: MediaInput,
        position: Duration,
        autoplay: bool,
        cx: &mut Context<Self>,
    ) {
        self.load_with_command_at(
            track,
            PlayerCommand::LoadInput { input, autoplay },
            position,
            autoplay,
            cx,
        );
    }

    fn load_with_command(
        &mut self,
        track: Track,
        command: PlayerCommand,
        autoplay: bool,
        cx: &mut Context<Self>,
    ) {
        self.load_with_command_at(track, command, Duration::ZERO, autoplay, cx);
    }

    fn load_with_command_at(
        &mut self,
        track: Track,
        command: PlayerCommand,
        position: Duration,
        autoplay: bool,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        self.deferred_plugin_seek = None;
        self.pending_plugin_resolve = None;
        let prev_buffering = self.buffering;
        let prev_ratio = self.buffered_ratio;
        self.buffering = command_needs_buffering(&command, &track);
        self.buffered_ratio = None;
        // 缓冲态只由音频线程写 Snapshot；这里记录基线并屏蔽旧曲目残留比例，
        // 避免从缓冲中的远程曲切到未缓存曲时闪出上一首的 95%。
        self.suppress_snapshot_buffering = true;
        self.buffering_epoch_floor = self.snapshot.track_epoch();
        self.state = if autoplay {
            PlaybackState::Playing
        } else {
            PlaybackState::Paused
        };
        self.duration = track.duration.unwrap_or(Duration::ZERO);
        let start_pos = if track.is_live() {
            Duration::ZERO
        } else if self.duration > Duration::ZERO {
            position.min(self.duration)
        } else {
            position
        };
        // 切到新曲目时乐观同步快照位置，普通换曲清零，延迟续播保留目标进度避免闪回 0:00。
        self.snapshot.set_position(start_pos);

        self.send(command);
        if start_pos > Duration::ZERO {
            self.send(PlayerCommand::Seek(start_pos));
        }
        self.current = Some(track);

        self.load_epoch = self.load_epoch.wrapping_add(1);
        self.track_seq = self.track_seq.wrapping_add(1);
        cx.emit(PlaybackEvent::TrackChanged);
        if prev_buffering != self.buffering || prev_ratio.is_some() {
            cx.emit(PlaybackEvent::BufferingChanged);
        }
        cx.notify();
    }

    /// 启动续播专用。装载并跳位，只发 `Restored` 不发 `TrackChanged`。
    /// 根视图靠这个区分「用户点了播放」与「装回上次那首」，否则会记一次播放、并把尚未生效的
    /// 0 秒写回 `resume.json`。
    pub fn restore(&mut self, track: Track, position: Duration, cx: &mut Context<Self>) {
        self.error = None;
        self.deferred_plugin_seek = None;
        self.pending_plugin_resolve = None;
        let command = load_command_for(&track, false, self.plugin_host.as_ref());
        self.buffering = command_needs_buffering(&command, &track);
        self.buffered_ratio = None;
        // 同 `load_with_command_at`，不写 Snapshot，只屏蔽旧曲目残留的缓冲回退。
        self.suppress_snapshot_buffering = true;
        self.buffering_epoch_floor = self.snapshot.track_epoch();
        self.state = PlaybackState::Paused;
        self.duration = track.duration.unwrap_or(Duration::ZERO);
        let live = track.is_live();
        // 乐观写入恢复进度，确保紧随其后的首曲混音规划按真实续播位置计算提前量。
        self.snapshot
            .set_position(if live { Duration::ZERO } else { position });
        self.send(command);
        if !live {
            self.send(PlayerCommand::Seek(position));
        }
        self.current = Some(track);
        self.load_epoch = self.load_epoch.wrapping_add(1);
        self.track_seq = self.track_seq.wrapping_add(1);
        cx.emit(PlaybackEvent::Restored);
        cx.notify();
    }

    /// 插件曲目启动续播专用，静默恢复曲目元数据与上次进度、停在暂停态，不立即请求音频流，
    /// 等用户真正点击播放时再向插件解析最新直链并跳到此处记录的进度。
    pub fn restore_deferred_plugin(
        &mut self,
        track: Track,
        position: Duration,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        self.buffering = false;
        self.buffered_ratio = None;
        self.state = PlaybackState::Paused;
        let duration = track.duration.unwrap_or(Duration::ZERO);
        self.duration = duration;
        let pos = if track.is_live() {
            Duration::ZERO
        } else if duration > Duration::ZERO {
            position.min(duration)
        } else {
            position
        };
        // 同步写入位置与时长，进度条的百分比与时间标签在首帧即精确对齐。
        self.snapshot
            .begin_track(pos, duration, PlaybackState::Paused);
        self.deferred_plugin_seek = Some(pos);
        self.current = Some(track);
        self.load_epoch = self.load_epoch.wrapping_add(1);
        self.track_seq = self.track_seq.wrapping_add(1);
        cx.emit(PlaybackEvent::Restored);
        cx.notify();
    }

    /// 若当前曲目处于启动延迟恢复态，返回曲目快照与待跳转进度，供首次播放时解析流地址。
    #[must_use]
    pub fn deferred_plugin_resume(&self) -> Option<(Track, Duration)> {
        let seek = self.deferred_plugin_seek?;
        let track = self.current.clone()?;
        track.plugin_origin()?;
        Some((track, seek))
    }

    /// 开始一次插件曲目直链解析，返回 `(票据, 起播进度)`。
    /// 同一曲目已有在途请求时返回 `None`。连点播放只需复用在途任务，不再重复发起解析。
    /// 延迟续播态下同时点亮缓冲态，让解析期间停在暂停的界面有明确反馈。
    pub fn begin_plugin_resolve(
        &mut self,
        plugin_id: &str,
        item_id: &str,
        start_position: Duration,
        cx: &mut Context<Self>,
    ) -> Option<(u64, Duration)> {
        if let Some(pending) = self
            .pending_plugin_resolve
            .as_ref()
            .filter(|pending| pending.ticket == self.load_epoch)
            && pending.plugin_id == plugin_id
            && pending.item_id == item_id
        {
            return None;
        }
        if self.deferred_plugin_seek.is_some() {
            let was_buffering = self.buffering;
            self.buffering = true;
            self.buffered_ratio = None;
            // 解析期间没有新的装载，旧曲目残留的缓冲事件与比例必须屏蔽。
            self.suppress_snapshot_buffering = true;
            self.buffering_epoch_floor = self.snapshot.track_epoch();
            if !was_buffering {
                cx.emit(PlaybackEvent::BufferingChanged);
            }
        }
        let target = clamp_position(start_position, self.duration);
        let ticket = self.begin_async_load();
        self.pending_plugin_resolve = Some(PendingPluginResolve {
            ticket,
            plugin_id: plugin_id.to_owned(),
            item_id: item_id.to_owned(),
            target,
        });
        cx.notify();
        Some((ticket, target))
    }

    /// 解析完成时取本次票据的最新目标进度；期间拖动进度条会覆盖闭包捕获的旧值。
    #[must_use]
    pub fn resolved_plugin_target(&self, ticket: u64) -> Option<Duration> {
        self.pending_plugin_resolve
            .as_ref()
            .filter(|pending| pending.ticket == ticket)
            .map(|pending| pending.target)
    }

    /// 放弃在途解析（例如用户改去拉取合集），清掉缓冲态，避免界面一直停在缓冲。
    pub fn abort_plugin_resolve(&mut self, cx: &mut Context<Self>) {
        if self.pending_plugin_resolve.take().is_none() {
            return;
        }
        if self.buffering || self.buffered_ratio.is_some() {
            self.buffering = false;
            self.buffered_ratio = None;
            self.suppress_snapshot_buffering = false;
            cx.emit(PlaybackEvent::BufferingChanged);
        }
        cx.notify();
    }

    /// 解析失败时，清掉在途标记并熄灭缓冲态，保留待跳进度以便用户再次点击重试。
    pub fn fail_plugin_resolve(&mut self, ticket: u64, cx: &mut Context<Self>) {
        if self
            .pending_plugin_resolve
            .as_ref()
            .is_none_or(|pending| pending.ticket != ticket)
        {
            return;
        }
        self.pending_plugin_resolve = None;
        if self.buffering || self.buffered_ratio.is_some() {
            self.buffering = false;
            self.buffered_ratio = None;
            self.suppress_snapshot_buffering = false;
            cx.emit(PlaybackEvent::BufferingChanged);
        }
        cx.notify();
    }

    pub fn toggle_play(&mut self, cx: &mut Context<Self>) {
        self.send(PlayerCommand::TogglePlay);
        // 不做乐观更新，播放与暂停以音频线程回来的 State 事件为准。
        cx.notify();
    }

    pub fn play(&mut self) {
        self.send(PlayerCommand::Play);
    }

    pub fn pause(&mut self) {
        self.send(PlayerCommand::Pause);
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.deferred_plugin_seek = None;
        self.pending_plugin_resolve = None;
        // 音频线程会在 Stop 处理中清空 Snapshot 的缓冲态；这里同步清零本地显示值。
        let had_buffering = self.buffering || self.buffered_ratio.is_some();
        self.buffering = false;
        self.buffered_ratio = None;
        self.suppress_snapshot_buffering = false;
        self.send(PlayerCommand::Stop);
        if had_buffering {
            cx.emit(PlaybackEvent::BufferingChanged);
        }
        cx.notify();
    }

    /// 回到当前曲目的开头并继续播。
    pub fn restart(&mut self) {
        self.deferred_plugin_seek = None;
        self.pending_plugin_resolve = None;
        self.send(PlayerCommand::Seek(Duration::ZERO));
        self.send(PlayerCommand::Play);
    }

    /// 跳到指定位置。只在「用户松开进度条」时调用：
    /// 重建式跳转在拖动中连续调用会频繁重建解码链并引入多余延迟。
    pub fn seek(&mut self, position: Duration, cx: &mut Context<Self>) {
        if self.is_live() {
            return;
        }
        if self.deferred_plugin_seek.is_some() {
            let target = clamp_position(position, self.duration);
            self.deferred_plugin_seek = Some(target);
            // 解析在途时同步更新目标进度，完成回调据此起播，避免被闭包里的旧值覆盖。
            let ticket = self.load_epoch;
            if let Some(pending) = self
                .pending_plugin_resolve
                .as_mut()
                .filter(|pending| pending.ticket == ticket)
                && self
                    .current
                    .as_ref()
                    .and_then(Track::plugin_origin)
                    .is_some_and(|(plugin_id, item_id)| {
                        pending.plugin_id == plugin_id && pending.item_id == item_id
                    })
            {
                pending.target = target;
            }
            self.snapshot.set_position(target);
            cx.emit(PlaybackEvent::Sought);
            cx.notify();
            return;
        }
        self.send(PlayerCommand::Seek(position));
        // 后端重建链路会一并丢弃预载，上层收到此事件后重新计算下一首。
        cx.emit(PlaybackEvent::Sought);
        cx.notify();
    }

    /// 预载下一首及可选混音计划。`after` 是当前曲目，音频线程据此丢弃过期命令。
    pub fn preload_next(&self, after: &std::path::Path, next: Option<NextTrack>) {
        self.send(PlayerCommand::SetNext {
            after: after.to_path_buf(),
            next,
        });
    }

    /// 试听过渡编辑器里的混音计划，从 `from_start` 起播 `from` 并按 `plan` 混入 `to`。
    pub fn preview_mix(
        &mut self,
        from: Track,
        from_start: Duration,
        to: PathBuf,
        plan: MixPlan,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        self.deferred_plugin_seek = None;
        self.pending_plugin_resolve = None;
        self.state = PlaybackState::Playing;
        self.duration = from.duration.unwrap_or(Duration::ZERO);
        // 试听链路同样是本地解码，旧曲目残留的缓冲态不应延续到这次过渡。
        let had_buffering = self.buffering || self.buffered_ratio.is_some();
        self.buffering = false;
        self.buffered_ratio = None;
        self.suppress_snapshot_buffering = true;
        self.buffering_epoch_floor = self.snapshot.track_epoch();
        self.send(PlayerCommand::PreviewMix {
            from: from.path.clone(),
            from_start,
            to,
            plan,
        });
        self.current = Some(from);
        self.load_epoch = self.load_epoch.wrapping_add(1);
        self.track_seq = self.track_seq.wrapping_add(1);
        cx.emit(PlaybackEvent::TrackChanged);
        if had_buffering {
            cx.emit(PlaybackEvent::BufferingChanged);
        }
        cx.notify();
    }

    /// 无缝或混音换段后接管新曲目。音频已在播放，不再下发 `Load`。
    /// `TrackChanged` 让续播、最近播放与界面高亮复用既有路径。
    pub fn adopt(&mut self, track: Track, duration: Duration, cx: &mut Context<Self>) {
        self.deferred_plugin_seek = None;
        self.pending_plugin_resolve = None;
        if duration > Duration::ZERO {
            self.duration = duration;
        }
        self.previous_track = self.current.take();
        self.current = Some(track);
        self.load_epoch = self.load_epoch.wrapping_add(1);
        self.track_seq = self.track_seq.wrapping_add(1);
        // 播放与暂停状态沿用音频线程上报的值，用户恰在边界按下暂停时不得显示为播放中。
        cx.emit(PlaybackEvent::TrackChanged);
        cx.notify();
    }

    pub fn set_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        let clamped = volume.clamp(0.0, 1.0);
        self.volume = clamped;
        self.send(PlayerCommand::SetVolume(clamped));
        cx.emit(PlaybackEvent::VolumeChanged);
        cx.notify();
    }

    /// 换设备是否交叉淡化。设置项在 UI 线程、后端在音频线程，只能这样下发。
    pub fn set_smooth_switch(&mut self, enabled: bool) {
        if self.smooth_switch == enabled {
            return;
        }
        self.smooth_switch = enabled;
        self.send(PlayerCommand::SetSmoothSwitch(enabled));
    }

    /// 同步自动混音总开关到音频线程。
    pub fn set_auto_mix(&mut self, enabled: bool) {
        if self.auto_mix == enabled {
            return;
        }
        self.auto_mix = enabled;
        self.send(PlayerCommand::SetAutoMix(enabled));
    }

    pub fn set_dop_device(&mut self, device: Option<&str>) {
        if self.dop_device.as_deref() != device {
            self.dop_device = device.map(str::to_owned);
            self.send(PlayerCommand::SetDopDevice(self.dop_device.clone()));
        }
    }

    /// 是否启用 WASAPI 独占输出。独占无法建立时，音频线程会自行退回共享模式并发回事件。
    pub fn set_exclusive_output(&mut self, exclusive: bool) {
        if self.exclusive_wanted == exclusive {
            return;
        }
        self.exclusive_wanted = exclusive;
        self.send(PlayerCommand::SetOutputMode { exclusive });
    }

    /// 实际生效的输出模式。与开关的期望值可能不同，独占协商失败会退回共享。
    pub const fn output_mode(&self) -> OutputMode {
        self.output_mode
    }

    /// 独占协商到的口径（采样率、声道与位深）；共享模式或尚未协商到时为空串。
    pub fn output_detail(&self) -> &str {
        &self.output_detail
    }

    fn apply(&mut self, event: PlayerEvent, emitted: &mut Vec<PlaybackEvent>) {
        match event {
            PlayerEvent::Loaded { duration, .. } => {
                // 标签里的时长可能不准，以解码器报的为准。
                if duration > Duration::ZERO {
                    self.duration = duration;
                }
                // 新曲目已装载，Snapshot 已被音频线程重置，可以恢复快照回退。
                self.suppress_snapshot_buffering = false;
                if self.buffering || self.buffered_ratio.is_some() {
                    self.buffering = false;
                    self.buffered_ratio = None;
                    emitted.push(PlaybackEvent::BufferingChanged);
                }
            }

            PlayerEvent::State(state) => {
                if self.state != state {
                    self.state = state;
                    emitted.push(PlaybackEvent::StateChanged);
                }
            }

            PlayerEvent::Ended => {
                self.state = PlaybackState::Paused;
                emitted.push(PlaybackEvent::Finished);
            }

            PlayerEvent::TrackStarted {
                path,
                track_id,
                duration,
                start,
            } => {
                if duration > Duration::ZERO {
                    self.duration = duration;
                }
                // 无缝或混音换段后旧曲目的缓冲态必须清零；新段若仍在下载，紧随其后的
                // Buffering 事件会带上新的曲目代次再把它点亮。
                self.suppress_snapshot_buffering = false;
                if self.buffering || self.buffered_ratio.is_some() {
                    self.buffering = false;
                    self.buffered_ratio = None;
                    emitted.push(PlaybackEvent::BufferingChanged);
                }
                emitted.push(PlaybackEvent::TrackStarted {
                    path,
                    track_id,
                    duration,
                    start,
                });
            }

            PlayerEvent::Volume(volume) => {
                if self.volume != volume {
                    self.volume = volume;
                    emitted.push(PlaybackEvent::VolumeChanged);
                }
            }

            PlayerEvent::Devices(devices) => {
                self.devices = devices;
                emitted.push(PlaybackEvent::DevicesChanged);
            }

            PlayerEvent::DeviceChanged { id, name } => {
                self.device = id;
                self.device_name = name;
                emitted.push(PlaybackEvent::DevicesChanged);
            }

            PlayerEvent::OutputModeChanged { mode, detail } => {
                // 口径会在换曲、换设备时重协商，值没变就不必惊动界面。
                if self.output_mode != mode || self.output_detail != detail {
                    self.output_mode = mode;
                    self.output_detail = detail;
                    emitted.push(PlaybackEvent::OutputModeChanged);
                }
            }

            PlayerEvent::Buffering {
                active,
                ratio,
                epoch,
            } => {
                // 换曲后旧曲目的 Buffering 可能晚于新曲目 Load 到达；代次不超过基线的一律丢弃，
                // 否则会把新曲目的缓冲态改回旧曲目的值。
                if self.suppress_snapshot_buffering && epoch <= self.buffering_epoch_floor {
                    return;
                }
                self.suppress_snapshot_buffering = false;
                if self.buffering != active || self.buffered_ratio != ratio {
                    self.buffering = active;
                    self.buffered_ratio = ratio;
                    emitted.push(PlaybackEvent::BufferingChanged);
                }
            }

            PlayerEvent::Error(message) => {
                // 同一个故障连着报（设备失联的每一拍都会来一次）只提示一次，
                // 否则提示条的 6 秒计时会不断重新开始。
                let repeated = self.error.as_deref() == Some(message.as_str());
                self.error = Some(message.clone());
                self.suppress_snapshot_buffering = false;
                self.buffering = false;
                self.buffered_ratio = None;
                self.state = PlaybackState::Idle;
                emitted.push(PlaybackEvent::StateChanged);
                if !repeated {
                    emitted.push(PlaybackEvent::Failed(message));
                }
            }

            // 降级不动播放状态。声音还在出，只是输出口径和用户的选择不一样。
            PlayerEvent::Notice(message) => emitted.push(PlaybackEvent::Notice(message)),
        }
    }

    /// 构造曲目的完整媒体入口，供预载下一首时与 `NextTrack` 一同下发，
    /// 让无缝换段后仍保留请求头、格式提示、续签器与 `UrlGuard`。
    pub fn media_input_for(&self, track: &Track) -> MediaInput {
        media_input_for(track, self.plugin_host.as_ref())
    }

    /// 关窗时显式释放音频句柄，触发 `PlayerCommand::Shutdown`，避免直接 `process::exit`
    /// 把音频线程连同未消费的命令一起截断。句柄离开作用域后不再接受新命令。
    pub fn shutdown(&mut self) {
        self.handle = None;
    }
}

/// 进度目标统一按已有时长收敛；时长未知时原样保留。
fn clamp_position(position: Duration, duration: Duration) -> Duration {
    if duration > Duration::ZERO {
        position.min(duration)
    } else {
        position
    }
}

fn command_needs_buffering(command: &PlayerCommand, track: &Track) -> bool {
    match command {
        PlayerCommand::LoadInput { input, .. } => input.needs_buffering(),
        PlayerCommand::Load { .. } => false,
        _ => track.is_remote(),
    }
}

fn load_command_for(
    track: &Track,
    autoplay: bool,
    plugin_host: Option<&Arc<PluginHostManager>>,
) -> PlayerCommand {
    match media_input_for(track, plugin_host) {
        MediaInput::Local(path) => PlayerCommand::Load { path, autoplay },
        input => PlayerCommand::LoadInput { input, autoplay },
    }
}

fn media_input_for(track: &Track, plugin_host: Option<&Arc<PluginHostManager>>) -> MediaInput {
    match &track.source {
        TrackSource::Local => MediaInput::local(track.path.clone()),
        // CUE 子轨走区间入口。路径仍是真实音频文件，起止由歌本给出。
        TrackSource::Cue { .. } => {
            let (start, end) = track.source.cue_range().unwrap_or_default();
            MediaInput::local_slice(track.path.clone(), start, end).with_track_id(Some(track.id))
        }
        TrackSource::Remote { url, live, .. } => {
            let cache_dir = crate::persist::stream_dir()
                .unwrap_or_else(|| std::env::temp_dir().join("capstan-stream-cache"));
            let path_part = url.split(['?', '#']).next().unwrap_or(url);
            let is_hls = path_part.to_ascii_lowercase().ends_with(".m3u8");
            let mut input = if is_hls {
                MediaInput::hls(url.clone(), cache_dir).with_live(*live)
            } else {
                MediaInput::http(url.clone(), cache_dir).with_live(*live)
            };
            if let (Some(host), Some((plugin_id, _))) = (plugin_host, track.plugin_origin()) {
                let host = Arc::clone(host);
                let plugin_id = plugin_id.to_owned();
                // 与首次播放路径保持一致，插件拿到 network.private 时，媒体抓取
                // 不能再用公网-only 解析器，否则局域网串流在重建或续播时会被拦截。
                let allows_private = host.plugin_allows_private_network(&plugin_id);
                input = input.with_url_guard(
                    UrlGuard::new(move |target: &str| {
                        host.authorize_plugin_media_url(&plugin_id, target)
                            .map_err(|error| error.to_string())
                    })
                    .allowing_private_network(allows_private),
                );
            }
            input
        }
    }
}

#[cfg(test)]
impl PlaybackEntity {
    pub(crate) fn for_test() -> Self {
        Self {
            handle: None,
            snapshot: Arc::new(Snapshot::default()),
            state: PlaybackState::Idle,
            current: None,
            duration: Duration::ZERO,
            volume: 1.0,
            error: None,
            devices: Vec::new(),
            device: None,
            device_name: String::new(),
            smooth_switch: false,
            auto_mix: false,
            previous_track: None,
            track_seq: 0,
            load_epoch: 0,
            exclusive_wanted: false,
            dop_device: None,
            output_mode: OutputMode::Shared,
            output_detail: String::new(),
            buffering: false,
            buffered_ratio: None,
            suppress_snapshot_buffering: false,
            buffering_epoch_floor: 0,
            _events: Task::ready(()),
            progress: None,
            progress_live: false,
            plugin_host: None,
            deferred_plugin_seek: None,
            pending_plugin_resolve: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use capstan_core::{AudioInfo, FieldSources, FileStamp, Track, TrackId};

    use super::{MIX_TITLE_HANDOFF, handoff_track};

    fn track(path: &str) -> Track {
        Track {
            id: TrackId::from_path(Path::new(path)),
            path: PathBuf::from(path),
            source: capstan_core::TrackSource::Local,
            temporary: false,
            title: path.to_owned(),
            artist: None,
            album: None,
            track_no: None,
            duration: Some(Duration::from_secs(200)),
            has_cover: false,
            audio: AudioInfo::default(),
            sources: FieldSources::default(),
            stamp: FileStamp::default(),
            bpm_tag: None,
            album_artist: None,
            disc_no: None,
            year: None,
            external_cover: None,
        }
    }

    /// 混音前半段标题仍属前曲，耳朵里九成还是它，界面不能先跑。
    #[test]
    fn 混音过半前展示退场曲() {
        let current = track("b.flac");
        let previous = track("a.flac");
        for progress in [0.0, 0.2, 0.49] {
            assert_eq!(
                handoff_track(Some(&current), Some(&previous), true, progress)
                    .map(|t| t.title.as_str()),
                Some("a.flac"),
                "进度 {progress} 时仍应显示前曲"
            );
        }
        // 跨到中点（含恰好 0.5）就交给当前曲。
        for progress in [MIX_TITLE_HANDOFF, 0.6, 1.0] {
            assert_eq!(
                handoff_track(Some(&current), Some(&previous), true, progress)
                    .map(|t| t.title.as_str()),
                Some("b.flac"),
                "进度 {progress} 时应显示当前曲"
            );
        }
    }

    /// 混音被打断时 `is_mixing` 立刻为假，标题必须立刻回到当前曲，不滞留旧标题。
    #[test]
    fn 中断混音立刻回到当前曲() {
        let current = track("b.flac");
        let previous = track("a.flac");
        assert_eq!(
            handoff_track(Some(&current), Some(&previous), false, 0.1).map(|t| t.title.as_str()),
            Some("b.flac")
        );
        // 没有退场曲可显示时也退回当前曲，不能给出空标题。
        assert_eq!(
            handoff_track(Some(&current), None, true, 0.1).map(|t| t.title.as_str()),
            Some("b.flac")
        );
        assert!(handoff_track(None, Some(&previous), true, 0.1).is_none());
    }

    #[test]
    fn remote_tracks_build_http_and_hls_load_commands() {
        let http = Track::remote("https://example.test/song.flac?sig=1", "Song", false);
        match super::load_command_for(&http, true, None) {
            super::PlayerCommand::LoadInput {
                input: super::MediaInput::Http { url, live, .. },
                autoplay,
            } => {
                assert_eq!(url, "https://example.test/song.flac?sig=1");
                assert!(!live);
                assert!(autoplay);
            }
            other => panic!("expected HTTP LoadInput, got {other:?}"),
        }

        let hls = Track::remote("https://example.test/radio/index.M3U8", "Radio", true);
        match super::load_command_for(&hls, false, None) {
            super::PlayerCommand::LoadInput {
                input: super::MediaInput::Hls { url, live, .. },
                autoplay,
            } => {
                assert_eq!(url, "https://example.test/radio/index.M3U8");
                assert!(live);
                assert!(!autoplay);
            }
            other => panic!("expected HLS LoadInput, got {other:?}"),
        }
    }

    #[test]
    fn stale_async_ticket_is_discarded_after_a_new_load() {
        let mut playback = super::PlaybackEntity::for_test();
        let ticket = playback.begin_async_load();
        assert!(playback.is_current_async_load(ticket));

        let newer = playback.begin_async_load();
        assert!(
            !playback.is_current_async_load(ticket),
            "新装载推进代次后，旧解析票据必须失效"
        );
        assert!(playback.is_current_async_load(newer));
    }

    /// 解析期间拖动进度条只更新在途目标；完成时按最新目标起播，过期票据拿不到目标。
    #[test]
    fn in_flight_resolve_returns_the_latest_target_and_rejects_stale_tickets() {
        let mut playback = super::PlaybackEntity::for_test();
        let ticket = playback.begin_async_load();
        playback.pending_plugin_resolve = Some(super::PendingPluginResolve {
            ticket,
            plugin_id: "community.netease".to_owned(),
            item_id: "song:1".to_owned(),
            target: Duration::from_secs(30),
        });
        assert_eq!(
            playback.resolved_plugin_target(ticket),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            playback.resolved_plugin_target(ticket.wrapping_add(1)),
            None,
            "过期票据不得改写正在播放的曲目"
        );
    }

    #[test]
    fn buffering_event_updates_playback_state() {
        let mut playback = super::PlaybackEntity::for_test();
        let mut emitted = Vec::new();
        playback.apply(
            super::PlayerEvent::Buffering {
                active: true,
                ratio: Some(0.5),
                epoch: 0,
            },
            &mut emitted,
        );
        assert!(playback.is_buffering());
        assert_eq!(playback.buffered_ratio(), Some(0.5));
        assert_eq!(emitted, vec![super::PlaybackEvent::BufferingChanged]);

        emitted.clear();
        playback.apply(
            super::PlayerEvent::Buffering {
                active: false,
                ratio: None,
                epoch: 0,
            },
            &mut emitted,
        );
        assert!(!playback.is_buffering());
        assert_eq!(playback.buffered_ratio(), None);
        assert_eq!(emitted, vec![super::PlaybackEvent::BufferingChanged]);
    }

    #[test]
    fn stale_buffering_event_after_track_change_is_dropped() {
        let mut playback = super::PlaybackEntity::for_test();
        // 换曲瞬间，旧曲目仍在缓冲 95%，UI 已记录代次基线并屏蔽快照回退。
        playback.buffering = true;
        playback.buffered_ratio = Some(0.95);
        playback.suppress_snapshot_buffering = true;
        playback.buffering_epoch_floor = 3;
        let mut emitted = Vec::new();

        playback.apply(
            super::PlayerEvent::Buffering {
                active: false,
                ratio: None,
                epoch: 3,
            },
            &mut emitted,
        );
        assert!(playback.is_buffering(), "旧曲迟到事件不得清掉新曲缓冲态");
        assert_eq!(
            playback.buffered_ratio(),
            Some(0.95),
            "旧曲迟到事件不得改写缓冲比例"
        );
        assert!(emitted.is_empty());

        // 新曲目代次的事件正常生效，并解除快照屏蔽。
        playback.apply(
            super::PlayerEvent::Buffering {
                active: true,
                ratio: None,
                epoch: 4,
            },
            &mut emitted,
        );
        assert!(playback.is_buffering());
        assert_eq!(playback.buffered_ratio(), None);
        assert!(!playback.suppress_snapshot_buffering);
        assert_eq!(emitted, vec![super::PlaybackEvent::BufferingChanged]);
    }
}
