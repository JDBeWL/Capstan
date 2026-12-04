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
        known_devices: Vec::new(),
        has_device_baseline: false,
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
    thread.current = Some(crate::MediaInput::local("/music/a.flac"));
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
        thread.current.as_ref().map(crate::MediaInput::display_path),
        Some(std::path::PathBuf::from("/music/b.flac")),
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

#[test]
fn hotplug_of_non_default_device_emits_notice_and_updates_list() {
    let (mut thread, events, _) = thread(Box::new(|_| {
        Ok(Box::new(NullBackend) as Box<dyn AudioBackend>)
    }));
    thread.known_devices = vec![device("speakers", true)];
    thread.has_device_baseline = true;
    thread.default_id = Some("speakers".to_owned());

    thread.handle_topology_with(vec![
        device("speakers", true),
        AudioDeviceInfo {
            id: "dac-1".to_owned(),
            name: "NICEHCK HiFi Audio".to_owned(),
            is_default: false,
        },
    ]);
    let after_plug = drain_events(&events);
    assert!(
        after_plug.iter().any(|e| matches!(
            e,
            PlayerEvent::Notice(msg) if msg.contains("NICEHCK HiFi Audio")
        )),
        "插入非默认设备也应发出通知：{after_plug:?}"
    );
    assert!(
        after_plug.iter().any(|e| matches!(
            e,
            PlayerEvent::Devices(list) if list.iter().any(|d| d.id == "dac-1")
        )),
        "设备列表应同步包含新插入的设备：{after_plug:?}"
    );

    thread.handle_topology_with(vec![device("speakers", true)]);
    let after_unplug = drain_events(&events);
    assert!(
        after_unplug.iter().any(|e| matches!(
            e,
            PlayerEvent::Notice(msg) if msg.contains("NICEHCK HiFi Audio")
        )),
        "拔出非默认设备也应发出通知：{after_unplug:?}"
    );
}
