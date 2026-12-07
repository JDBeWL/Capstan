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
    // COM 回调与 `Drop` 的退出唤醒共用同一条通道：旧实现让线程内部另建一条通道，
    // `Drop` 发出的唤醒没人接收，每次退出都要空等最多 1 秒。
    let callback_wake = wake.clone();
    let thread_stop = Arc::clone(&stop);
    let handle = std::thread::Builder::new()
        .name("device-monitor".to_owned())
        .spawn(move || event_loop(&signals, &wake_rx, &callback_wake, &thread_stop))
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

/// Windows 注册系统设备通知，并用低频快照校验兜底。部分 USB DAC 触发 `OnDeviceAdded`
/// 后要隔 150~400ms 才进入 `DEVICE_STATE_ACTIVE`，部分驱动还会丢通知，因此回调先合并
/// 100ms 突发，350ms 后复检，空闲时每秒比对一次快照；枚举器与注册句柄须一同保活。
#[cfg(windows)]
fn event_loop(
    signals: &Sender<DeviceSignal>,
    wake_rx: &std::sync::mpsc::Receiver<()>,
    wake_tx: &std::sync::mpsc::Sender<()>,
    stop_flag: &AtomicBool,
) {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Instant;
    use wasapi::{DeviceEnumerator, DeviceEventCallbacks};

    let registration = (|| {
        wasapi::initialize_mta().ok().ok()?;
        let enumerator = DeviceEnumerator::new().ok()?;
        let mut callbacks = DeviceEventCallbacks::new();

        let added = wake_tx.clone();
        callbacks.set_device_added_callback(move |_| {
            let _ = added.send(());
        });
        let removed = wake_tx.clone();
        callbacks.set_device_removed_callback(move |_| {
            let _ = removed.send(());
        });
        let state = wake_tx.clone();
        callbacks.set_device_state_callback(move |_, _| {
            let _ = state.send(());
        });
        let default = wake_tx.clone();
        callbacks.set_default_device_callback(move |_, _, _| {
            let _ = default.send(());
        });

        let reg = enumerator.register_notification_callback(callbacks).ok()?;
        Some((enumerator, reg))
    })();

    if registration.is_none() {
        log::warn!("设备通知注册失败，退回轮询");
        poll_loop_with_stop(signals, wake_rx, stop_flag);
        return;
    }

    let mut last = device::enumerate_output_devices();
    let mut pending_settle: Option<Instant> = None;
    loop {
        if stop_flag.load(Ordering::Acquire) {
            return;
        }
        let wait = pending_settle.map_or(Duration::from_millis(1000), |at| {
            at.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(200))
        });
        match wake_rx.recv_timeout(wait) {
            Ok(()) => {
                // 合并同一次拔插在几十毫秒内连发的多个 COM 回调。
                let burst_deadline = Instant::now() + Duration::from_millis(100);
                while let Some(rem) = burst_deadline.checked_duration_since(Instant::now()) {
                    if rem.is_zero() || stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    if wake_rx.recv_timeout(rem).is_err() {
                        break;
                    }
                }
                if stop_flag.load(Ordering::Acquire) {
                    return;
                }
                last = device::enumerate_output_devices();
                if signals.send(DeviceSignal::TopologyChanged).is_err() {
                    return;
                }
                pending_settle = Some(Instant::now() + Duration::from_millis(350));
            }
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                if stop_flag.load(Ordering::Acquire) {
                    return;
                }
                if let Some(at) = pending_settle
                    && Instant::now() >= at
                {
                    pending_settle = None;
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
    }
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
