//! 音频链路集成测试，通过假后端覆盖命令、线程、事件与快照，无需声卡。
//! 重点验证切歌瞬间不会误报播放结束。
//! `clippy.toml` 不适用于独立测试 crate，故显式允许 `unwrap` 与 `expect`。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use capstan_audio::{
    AudioBackend, AudioError, AudioHandle, EventReceiver, OutputMode, PlaybackState, PlayerCommand,
    PlayerEvent, RecvTimeoutError, Result, event_channel,
};

#[derive(Default)]
struct FakeState {
    finished: AtomicBool,
    position_ms: AtomicU64,
    volume_bits: AtomicU32,
    /// 后端收到的 `set_device` 参数，按调用顺序。
    device_calls: Mutex<Vec<Option<String>>>,
    /// `describe_output` 要报的口径，由用例摆布。
    reported: Mutex<String>,
}

/// 不碰声卡的后端，行为完全由测试摆布。
struct FakeBackend {
    state: Arc<FakeState>,
}

impl FakeBackend {
    fn new(state: Arc<FakeState>) -> Self {
        Self { state }
    }
}

impl AudioBackend for FakeBackend {
    fn load(&mut self, path: &Path, _autoplay: bool) -> Result<Duration> {
        if path.to_string_lossy().contains("broken") {
            return Err(AudioError::Decode("fake decode failure".to_owned()));
        }
        self.state.position_ms.store(0, Relaxed);
        self.state.finished.store(false, Relaxed);
        Ok(Duration::from_secs(180))
    }

    fn play(&mut self) -> Result<()> {
        self.state.finished.store(false, Relaxed);
        Ok(())
    }

    fn pause(&mut self) {}

    fn stop(&mut self) {
        self.state.finished.store(true, Relaxed);
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        self.state
            .position_ms
            .store(position.as_millis() as u64, Relaxed);
        Ok(())
    }

    fn set_volume(&mut self, volume: f32) {
        self.state.volume_bits.store(volume.to_bits(), Relaxed);
    }

    fn position(&self) -> Duration {
        Duration::from_millis(self.state.position_ms.load(Relaxed))
    }

    fn is_finished(&self) -> bool {
        self.state.finished.load(Relaxed)
    }

    fn set_device(&mut self, device: Option<&str>) -> Result<()> {
        self.state
            .device_calls
            .lock()
            .unwrap()
            .push(device.map(str::to_owned));
        Ok(())
    }

    /// 最近一次被告知的目标设备，与真实后端同语义（`None` 表示跟随默认）。
    fn current_device(&self) -> Option<String> {
        self.state
            .device_calls
            .lock()
            .unwrap()
            .last()
            .cloned()
            .flatten()
    }

    /// 真实的 `RodioBackend` 在共享模式返回空串，这里由用例摆布，验证控制线程有没有把口径变化如实播报。
    fn describe_output(&self) -> String {
        self.state.reported.lock().unwrap().clone()
    }
}

fn harness() -> (AudioHandle, EventReceiver, Arc<FakeState>) {
    let (tx, rx) = event_channel();
    let state = Arc::new(FakeState::default());
    let moved = Arc::clone(&state);

    let handle = AudioHandle::spawn_with(tx, move || {
        Ok(Box::new(FakeBackend::new(moved)) as Box<dyn AudioBackend>)
    })
    .expect("测试里起音频线程不该失败");

    (handle, rx, state)
}

fn wait_for<F>(rx: &EventReceiver, mut predicate: F) -> Option<PlayerEvent>
where
    F: FnMut(&PlayerEvent) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(event) = rx.try_recv() {
            if predicate(&event) {
                return Some(event);
            }
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    None
}

#[test]
fn load_reports_duration_and_starts_playing() {
    let (handle, rx, _state) = harness();

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/RABBIT.flac"),
        autoplay: true,
    });

    let event =
        wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. })).expect("应当收到 Loaded");
    match event {
        PlayerEvent::Loaded { path, duration, .. } => {
            assert!(path.ends_with("RABBIT.flac"));
            assert_eq!(duration, Duration::from_secs(180));
        }
        _ => unreachable!(),
    }

    assert_eq!(
        handle.duration(),
        Duration::from_secs(180),
        "快照应当同步时长"
    );
    assert_eq!(handle.snapshot().state(), PlaybackState::Playing);
}

#[test]
fn load_without_autoplay_stays_paused() {
    let (handle, rx, _state) = harness();

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: false,
    });

    wait_for(&rx, |e| matches!(e, PlayerEvent::State(_))).expect("应当收到状态变化");
    assert_eq!(handle.snapshot().state(), PlaybackState::Paused);
}

#[test]
fn toggle_play_flips_between_paused_and_playing() {
    let (handle, rx, _state) = harness();

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: false,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::State(_)));

    handle.send(PlayerCommand::TogglePlay);
    wait_for(&rx, |e| {
        matches!(e, PlayerEvent::State(PlaybackState::Playing))
    });
    assert_eq!(handle.snapshot().state(), PlaybackState::Playing);

    handle.send(PlayerCommand::TogglePlay);
    wait_for(&rx, |e| {
        matches!(e, PlayerEvent::State(PlaybackState::Paused))
    });
    assert_eq!(handle.snapshot().state(), PlaybackState::Paused);
}

#[test]
fn seek_is_reflected_in_snapshot_immediately() {
    let (handle, rx, _state) = harness();

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. }));

    handle.send(PlayerCommand::Seek(Duration::from_secs(75)));

    // 快照走的是无锁原子量，不等事件、不等下一次 tick 就该跟手。
    let deadline = Instant::now() + Duration::from_secs(2);
    while handle.position() != Duration::from_secs(75) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(handle.position(), Duration::from_secs(75));
}

#[test]
fn volume_updates_event_and_snapshot_and_clamps() {
    let (handle, rx, _state) = harness();

    handle.send(PlayerCommand::SetVolume(0.35));
    let event = wait_for(&rx, |e| matches!(e, PlayerEvent::Volume(_))).expect("应当收到音量事件");
    assert_eq!(event, PlayerEvent::Volume(0.35));
    assert!((handle.volume() - 0.35).abs() < f32::EPSILON);

    handle.send(PlayerCommand::SetVolume(4.0));
    let deadline = Instant::now() + Duration::from_secs(2);
    while handle.volume() != 1.0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(handle.volume(), 1.0, "越界音量应当被夹住");
}

#[test]
fn a_volume_set_before_the_device_opens_still_reaches_the_backend() {
    let (handle, rx, state) = harness();

    // 启动时下发存档音量是最早的命令之一，那时设备还没打开（后端是懒创建的）
    handle.send(PlayerCommand::SetVolume(0.35));
    wait_for(&rx, |e| matches!(e, PlayerEvent::Volume(_))).expect("应当收到音量事件");
    assert_eq!(state.volume_bits.load(Relaxed), 0, "调音量本身不该去开设备");

    // 真正装载时才开设备，此时必须把当前音量补发给新后端，否则第一首会以满音量出声。
    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. })).expect("应当收到 Loaded");

    let deadline = Instant::now() + Duration::from_secs(2);
    while state.volume_bits.load(Relaxed) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let received = f32::from_bits(state.volume_bits.load(Relaxed));
    assert!(
        (received - 0.35).abs() < f32::EPSILON,
        "后端拿到的音量应当是先前设的那个，实际 {received}"
    );
}

#[test]
fn natural_end_is_reported_exactly_once() {
    let (handle, rx, state) = harness();

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. }));

    // 先播放一段时间。线程需观察到一次「未播空」，之后 `empty()` 的结论才被采信，以防切歌瞬间误报。
    std::thread::sleep(Duration::from_millis(150));

    state.finished.store(true, Relaxed);
    let first = wait_for(&rx, |e| matches!(e, PlayerEvent::Ended));
    assert!(first.is_some(), "自然播完应当上报 Ended");

    let mut extra = 0;
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        if let Ok(PlayerEvent::Ended) = rx.recv_timeout(Duration::from_millis(50)) {
            extra += 1;
        }
    }
    assert_eq!(extra, 0, "Ended 不允许重复上报，否则会自动连跳好几首");
}

#[test]
fn freshly_loaded_track_does_not_falsely_report_end() {
    let (handle, rx, state) = harness();
    // 模拟「刚 append、音频还没被消费」的窗口期，`empty()` 暂时为 true。
    state.finished.store(true, Relaxed);

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. }));

    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if let Ok(PlayerEvent::Ended) = rx.recv_timeout(Duration::from_millis(50)) {
            panic!("切歌瞬间不应误报播放结束");
        }
    }
}

#[test]
fn decode_failure_surfaces_as_an_error_not_a_panic() {
    let (handle, rx, _state) = harness();

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/broken.flac"),
        autoplay: true,
    });

    let event = wait_for(&rx, |e| matches!(e, PlayerEvent::Error(_))).expect("坏文件应当上报错误");
    match event {
        PlayerEvent::Error(message) => assert!(message.contains("fake decode failure")),
        _ => unreachable!(),
    }
    assert_eq!(handle.snapshot().state(), PlaybackState::Idle);
}

#[test]
fn undecodable_device_does_not_prevent_commands_from_returning() {
    let (tx, rx) = event_channel();
    let handle = AudioHandle::spawn_with(tx, || {
        Err(AudioError::DeviceOpen("no audio device".to_owned()))
    })
    .expect("起线程本身应当成功，打不开的是设备");

    handle.send(PlayerCommand::Play);

    let event =
        wait_for(&rx, |e| matches!(e, PlayerEvent::Error(_))).expect("设备打不开应当上报错误");
    match event {
        PlayerEvent::Error(message) => {
            assert_eq!(message, "打开输出设备失败：no audio device");
        }
        _ => unreachable!(),
    }

    // 设备不可用时后续命令不得 panic，程序应继续运行。
    handle.send(PlayerCommand::SetVolume(0.5));
    handle.send(PlayerCommand::Seek(Duration::from_secs(10)));
    handle.send(PlayerCommand::Pause);
}

#[test]
fn commands_after_a_failed_device_open_keep_reporting() {
    // 第一次失败时 `open` 已经被 take 走，后续命令走的是「不再重试」那条路。
    // 那一条也必须报出来，否则上层 `load` 乐观设成的播放状态永远没人纠正。
    let (tx, rx) = event_channel();
    let handle = AudioHandle::spawn_with(tx, || {
        Err(AudioError::DeviceOpen("no audio device".to_owned()))
    })
    .expect("起线程本身应当成功，打不开的是设备");

    handle.send(PlayerCommand::Play);
    wait_for(&rx, |e| matches!(e, PlayerEvent::Error(_))).expect("第一次打不开要报错");

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Error(_))).expect("设备已经废了，Load 也必须报出来");
}

#[test]
fn enumerate_devices_reports_a_list() {
    let (handle, rx, _state) = harness();

    handle.send(PlayerCommand::EnumerateDevices);

    let event = wait_for(&rx, |e| matches!(e, PlayerEvent::Devices(_))).expect("应当收到设备列表");
    match event {
        // 没声卡的机器上拿到空列表也是正常结果，这里只要求列表本身可用。
        PlayerEvent::Devices(devices) => {
            assert!(devices.iter().all(|device| !device.id.is_empty()));
        }
        _ => unreachable!(),
    }
}

#[test]
fn selecting_a_device_gets_an_acknowledgement() {
    let (handle, rx, _state) = harness();

    handle.send(PlayerCommand::SetDevice { id: None });

    let event = wait_for(&rx, |e| matches!(e, PlayerEvent::DeviceChanged { .. }))
        .expect("切换设备应当有回执");
    // `None` 表示跟随系统默认，回执里的 name 是那一刻默认设备的友好名。
    assert!(matches!(event, PlayerEvent::DeviceChanged { id: None, .. }));
}

#[test]
fn switching_device_mid_playback_does_not_report_the_track_as_ended() {
    let (handle, rx, state) = harness();

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. }));
    // 先播放一段时间，`seen_content` 才会置真。之后 `empty()` 的结论才被采信。
    std::thread::sleep(Duration::from_millis(150));

    // 换流的那一瞬间新音源还没出声，`empty()` 会短暂为 true。
    state.finished.store(true, Relaxed);
    handle.send(PlayerCommand::SetDevice { id: None });

    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if let Ok(PlayerEvent::Ended) = rx.recv_timeout(Duration::from_millis(50)) {
            panic!("换设备不该被当成播放结束，否则界面会当场跳下一曲");
        }
    }
}

#[test]
fn smooth_switch_setting_does_not_disturb_playback() {
    let (handle, rx, _state) = harness();

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. }));

    // 假后端采用 trait 默认空实现，该开关应保持状态不变且不阻断后续命令。
    handle.send(PlayerCommand::SetSmoothSwitch(true));
    handle.send(PlayerCommand::SetSmoothSwitch(false));
    handle.send(PlayerCommand::SetVolume(0.5));

    let event =
        wait_for(&rx, |e| matches!(e, PlayerEvent::Volume(_))).expect("开关不该挡住后续命令");
    assert_eq!(event, PlayerEvent::Volume(0.5));
    assert_eq!(
        handle.snapshot().state(),
        PlaybackState::Playing,
        "改开关不该改变播放状态"
    );
}

#[test]
fn asking_for_exclusive_without_a_backend_falls_back_and_says_so() {
    let (handle, rx, _state) = harness();

    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. }));

    // 注入式假后端没有独占实现。要独占必须如实退回共享，而不是让开关看起来生效了。
    // 两条事件按「先报原因、再报结果」的顺序发出，所以这里也按同样的顺序收。
    // 走 Notice 而不是 Error。共享输出照常出声，界面不该因此把播放状态打回 Idle。
    handle.send(PlayerCommand::SetOutputMode { exclusive: true });

    let event = wait_for(&rx, |e| matches!(e, PlayerEvent::Notice(_))).expect("降级要让人知道原因");
    match event {
        PlayerEvent::Notice(message) => assert!(message.contains("独占"), "{message}"),
        _ => unreachable!(),
    }

    let event = wait_for(&rx, |e| matches!(e, PlayerEvent::OutputModeChanged { .. }))
        .expect("切输出模式应当有回执");
    match event {
        PlayerEvent::OutputModeChanged { mode, .. } => {
            assert_eq!(mode, OutputMode::Shared, "没有独占后端时不该报成独占");
        }
        _ => unreachable!(),
    }

    // 切换失败不得中断正在播放的流。
    assert_eq!(handle.snapshot().state(), PlaybackState::Playing);
}

#[test]
fn dropping_one_clone_keeps_the_audio_thread_running() {
    let (handle, rx, _state) = harness();
    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. })).expect("应当收到 Loaded");

    let clone = handle.clone();
    drop(handle);

    // 克隆仍存在时命令必须正常处理，不得被句柄析构发出的 Shutdown 提前终止。
    clone.send(PlayerCommand::Pause);
    wait_for(&rx, |e| {
        matches!(e, PlayerEvent::State(PlaybackState::Paused))
    })
    .expect("丢一个克隆不该关掉音频线程");
    clone.send(PlayerCommand::Play);
    wait_for(&rx, |e| {
        matches!(e, PlayerEvent::State(PlaybackState::Playing))
    })
    .expect("剩下的句柄应当还能继续播放");

    drop(clone);

    // 最后一个句柄释放后，线程才结束、事件发送端才关闭。
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut disconnected = false;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Err(RecvTimeoutError::Disconnected) => {
                disconnected = true;
                break;
            }
            Err(RecvTimeoutError::Timeout) | Ok(_) => {}
        }
    }
    assert!(disconnected, "最后一个句柄析构之后音频线程才应结束");
}

#[test]
fn dropping_the_handle_shuts_the_thread_down() {
    let (handle, rx, _state) = harness();
    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. }));

    drop(handle);

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut disconnected = false;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Err(RecvTimeoutError::Disconnected) => {
                disconnected = true;
                break;
            }
            Err(RecvTimeoutError::Timeout) | Ok(_) => {}
        }
    }
    assert!(disconnected, "句柄析构之后音频线程应当结束");
}

#[test]
fn a_device_that_is_not_present_falls_back_instead_of_pretending() {
    let (handle, rx, state) = harness();

    // 先把后端建起来。真实的插拔总是发生在流已经开着的时候。
    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. })).expect("应当收到 Loaded");

    // 从菜单里选不到不存在的设备，但存档里的标识会失效（换机器、换驱动、设备已拔出），
    // 恢复设置时就会走到这条路上。此时必须退回默认设备，而不是等待一个不存在的标识。
    handle.send(PlayerCommand::SetDevice {
        id: Some("wasapi:{0.0.0.00000000}.{no-such-endpoint}".to_owned()),
    });

    let event = wait_for(&rx, |e| matches!(e, PlayerEvent::DeviceChanged { .. }))
        .expect("切换设备应当有回执");
    match event {
        PlayerEvent::DeviceChanged { id, .. } => {
            assert_eq!(id, None, "设备不存在时不该报成已经切过去了");
        }
        _ => unreachable!(),
    }

    assert_eq!(
        *state.device_calls.lock().unwrap(),
        vec![None],
        "该把「跟随默认」下发给后端，而不是那台不存在的设备"
    );
}

#[test]
fn the_backend_output_detail_is_announced_after_every_load() {
    let (handle, rx, state) = harness();

    // 首个 Load 创建后端并上报一次口径，假后端此时返回空串。
    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夢我夢中.flac"),
        autoplay: true,
    });
    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. })).expect("应当收到 Loaded");
    wait_for(&rx, |e| matches!(e, PlayerEvent::OutputModeChanged { .. }))
        .expect("创建后端时应当报一次输出模式");

    // 模拟一次重新协商。独占会按新曲目的声源格式重开流，上报的格式随之变化。
    // 若只在创建后端时上报一次，界面会一直沿用第一首的格式，表现为「切歌后未重新协商」。
    *state.reported.lock().unwrap() = "44100 Hz / 2 声道 / 32-bit int".to_owned();
    handle.send(PlayerCommand::Load {
        path: PathBuf::from("/music/夏の終わり.flac"),
        autoplay: true,
    });

    let event = wait_for(&rx, |e| {
        matches!(
            e,
            PlayerEvent::OutputModeChanged { detail, .. }
                if detail == "44100 Hz / 2 声道 / 32-bit int"
        )
    })
    .expect("装载之后应当把新的输出口径报上来");
    match event {
        PlayerEvent::OutputModeChanged { mode, .. } => {
            assert_eq!(mode, OutputMode::Shared, "假后端走的是共享路径");
        }
        _ => unreachable!(),
    }
}

/// 异步准备后端，测试 `AudioLoader` 在后台打开 WAV、`Load + Seek` 合并及 `Snapshot::track_epoch`。
struct AsyncFakeBackend {
    loaded_starts: Arc<Mutex<Vec<(PathBuf, Duration, bool)>>>,
    position_ms: AtomicU64,
}

impl AudioBackend for AsyncFakeBackend {
    fn prefers_async_prepare(&self) -> bool {
        true
    }

    fn load(&mut self, _path: &Path, _autoplay: bool) -> Result<Duration> {
        panic!("异步加载路径不应退回同步 load");
    }

    fn load_prepared(
        &mut self,
        prepared: capstan_audio::PreparedTrack,
        autoplay: bool,
    ) -> Result<Duration> {
        self.position_ms
            .store(prepared.start.as_millis() as u64, Relaxed);
        self.loaded_starts
            .lock()
            .unwrap()
            .push((prepared.path, prepared.start, autoplay));
        Ok(prepared.duration)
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
        Duration::from_millis(self.position_ms.load(Relaxed))
    }
    fn is_finished(&self) -> bool {
        false
    }
}

fn write_test_wav(path: &Path, sample_rate: u32, frames: usize) {
    let channels: u16 = 2;
    let data_len = (frames * 4) as u32;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.resize(44 + data_len as usize, 0);
    std::fs::write(path, bytes).expect("写入测试 WAV 失败");
}

#[test]
fn async_loader_coalesces_load_and_seek_and_bumps_snapshot_epoch() {
    let dir = tempfile::tempdir().expect("临时目录");
    let wav = dir.path().join("resume.wav");
    write_test_wav(&wav, 8_000, 8_000 * 4);

    let (tx, rx) = event_channel();
    let loaded_starts = Arc::new(Mutex::new(Vec::new()));
    let moved = Arc::clone(&loaded_starts);
    let handle = AudioHandle::spawn_with(tx, move || {
        Ok(Box::new(AsyncFakeBackend {
            loaded_starts: moved,
            position_ms: AtomicU64::new(0),
        }) as Box<dyn AudioBackend>)
    })
    .expect("启动音频线程");

    let snap = handle.snapshot();
    assert_eq!(snap.track_epoch(), 0);

    // 模拟启动续播，紧连着发送 Load(autoplay=false) + Seek(1500ms)。
    handle.send(PlayerCommand::Load {
        path: wav.clone(),
        autoplay: false,
    });
    handle.send(PlayerCommand::Seek(Duration::from_millis(1500)));

    wait_for(&rx, |e| matches!(e, PlayerEvent::Loaded { .. })).expect("应当收到 Loaded");
    let view = snap.read_consistent();
    assert!(view.track_epoch >= 1, "装载曲目后应递增 track_epoch");
    assert_eq!(view.state, PlaybackState::Paused);
    assert!(
        (view.duration.as_secs_f64() - 4.0).abs() < 0.05,
        "时长应约 4s，实测 {:?}",
        view.duration
    );

    let calls = loaded_starts.lock().unwrap();
    assert_eq!(calls.len(), 1, "Load + Seek 应合并为一次异步打开");
    assert_eq!(calls[0].0, wav);
    assert!(
        calls[0].1 >= Duration::from_millis(1400),
        "合并后的起始偏移应接近 1500ms，实测 {:?}",
        calls[0].1
    );
    assert!(!calls[0].2);
}
