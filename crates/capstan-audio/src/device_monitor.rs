//! 输出设备的插拔与默认设备变化监听。
//! Windows 走 `IMMNotificationClient` 事件回调，其它平台保留降频轮询兜底。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender as WakeSender;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::Sender;

use crate::device;

/// 非 Windows 的轮询周期。设备插拔不是高频事件，500ms 足够跟手。
#[cfg(not(windows))]
const POLL_INTERVAL: Duration = Duration::from_millis(500);
#[cfg(not(windows))]
const POLL_SLICE: Duration = Duration::from_millis(50);
#[cfg(not(windows))]
const SLICES: u32 = (POLL_INTERVAL.as_millis() / POLL_SLICE.as_millis()) as u32;

/// 监视线程发给控制线程的信号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeviceSignal {
    /// 设备列表或系统默认设备发生了变化。
    TopologyChanged,
}

/// 后台监听设备列表，变化时通知控制线程。随最后一个 `AudioHandle` 一起析构。
pub(crate) struct DeviceMonitor {
    stop: Arc<AtomicBool>,
    /// Windows 事件线程的退出唤醒；非 Windows 为 `None`。
    wake: Option<WakeSender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl DeviceMonitor {
    pub(crate) fn start(signals: Sender<DeviceSignal>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        start_platform(signals, stop)
    }
}

/// Windows：事件线程 + `IMMNotificationClient`。
#[cfg(windows)]
fn start_platform(signals: Sender<DeviceSignal>, stop: Arc<AtomicBool>) -> DeviceMonitor {
    use std::sync::mpsc;
    let (wake, wake_rx) = mpsc::channel();
    let thread_stop = Arc::clone(&stop);
    let handle = std::thread::Builder::new()
        .name("device-monitor".to_owned())
        .spawn(move || event_loop(&signals, &wake_rx, &thread_stop))
        .ok();
    DeviceMonitor {
        stop,
        wake: Some(wake),
        handle,
    }
}

/// 其它平台：保留降频轮询兜底。
#[cfg(not(windows))]
fn start_platform(signals: Sender<DeviceSignal>, stop: Arc<AtomicBool>) -> DeviceMonitor {
    let thread_stop = Arc::clone(&stop);
    // 起不来线程只是失去热插拔跟随，不该让整个音频链路失败。
    let handle = std::thread::Builder::new()
        .name("device-monitor".to_owned())
        .spawn(move || poll_loop(&signals, &thread_stop))
        .ok();
    DeviceMonitor {
        stop,
        wake: None,
        handle,
    }
}

impl Drop for DeviceMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(wake) = self.wake.take() {
            let _ = wake.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Windows：注册系统设备通知。注册成功就阻塞到退出信号，不再轮询；
/// 任何一步失败都退回轮询，热插拔跟随不会因此消失。
#[cfg(windows)]
fn event_loop(
    signals: &Sender<DeviceSignal>,
    stop: &std::sync::mpsc::Receiver<()>,
    stop_flag: &AtomicBool,
) {
    use wasapi::{DeviceEnumerator, DeviceEventCallbacks};

    let registration = (|| {
        wasapi::initialize_mta().ok().ok()?;
        let enumerator = DeviceEnumerator::new().ok()?;
        let mut callbacks = DeviceEventCallbacks::new();

        let added = signals.clone();
        callbacks.set_device_added_callback(move |_| {
            let _ = added.send(DeviceSignal::TopologyChanged);
        });
        let removed = signals.clone();
        callbacks.set_device_removed_callback(move |_| {
            let _ = removed.send(DeviceSignal::TopologyChanged);
        });
        let state = signals.clone();
        callbacks.set_device_state_callback(move |_, _| {
            let _ = state.send(DeviceSignal::TopologyChanged);
        });
        let default = signals.clone();
        callbacks.set_default_device_callback(move |_, _, _| {
            let _ = default.send(DeviceSignal::TopologyChanged);
        });

        enumerator.register_notification_callback(callbacks).ok()
    })();

    if let Some(_registration) = registration {
        // 注册对象在这里保活；收到退出信号后析构即自动反注册。
        let _ = stop.recv();
        return;
    }

    log::warn!("设备通知注册失败，退回轮询");
    poll_loop_with_stop(signals, stop, stop_flag);
}

/// Windows 注册失败时的兜底轮询，仍按退出信号切片等待。
#[cfg(windows)]
fn poll_loop_with_stop(
    signals: &Sender<DeviceSignal>,
    stop: &std::sync::mpsc::Receiver<()>,
    stop_flag: &AtomicBool,
) {
    use std::sync::mpsc::RecvTimeoutError;

    let mut last = device::enumerate_output_devices();
    loop {
        if stop_flag.load(Ordering::Relaxed) {
            return;
        }
        match stop.recv_timeout(Duration::from_millis(500)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }

        let current = device::enumerate_output_devices();
        if current == last {
            continue;
        }
        last = current;

        if signals.send(DeviceSignal::TopologyChanged).is_err() {
            return;
        }
    }
}

#[cfg(not(windows))]
fn poll_loop(signals: &Sender<DeviceSignal>, stop: &AtomicBool) {
    let mut last = device::enumerate_output_devices();
    loop {
        for _ in 0..SLICES {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(POLL_SLICE);
        }

        let current = device::enumerate_output_devices();
        if current == last {
            continue;
        }
        last = current;

        // 控制线程退出后接收端关闭，send 失败即视为结束。
        if signals.send(DeviceSignal::TopologyChanged).is_err() {
            return;
        }
    }
}
