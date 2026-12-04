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

/// Windows：注册系统设备通知，并保留低频快照校验兜底。
///
/// 实测仅靠 `IMMNotificationClient` 时，部分 USB DAC 在插入瞬间会先触发 `OnDeviceAdded`，
/// 隔 150~400ms 才真正变为 `DEVICE_STATE_ACTIVE`（此时 cpal 才能枚举到），且部分驱动会丢通知；
/// 同时必须让 `DeviceEnumerator` 与注册句柄一同保活。因此在事件触发后立即合并 100ms 突发回调并
/// 通知控制线程，并在 350ms 后补做一次稳定复检，空闲时每秒对比一次设备快照作为兜底。
#[cfg(windows)]
fn event_loop(
    signals: &Sender<DeviceSignal>,
    stop: &std::sync::mpsc::Receiver<()>,
    stop_flag: &AtomicBool,
) {
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::Instant;
    use wasapi::{DeviceEnumerator, DeviceEventCallbacks};

    let (wake_tx, wake_rx) = mpsc::channel::<()>();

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
        let default = wake_tx;
        callbacks.set_default_device_callback(move |_, _, _| {
            let _ = default.send(());
        });

        let reg = enumerator.register_notification_callback(callbacks).ok()?;
        Some((enumerator, reg))
    })();

    if registration.is_none() {
        log::warn!("设备通知注册失败，退回轮询");
        poll_loop_with_stop(signals, stop, stop_flag);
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
