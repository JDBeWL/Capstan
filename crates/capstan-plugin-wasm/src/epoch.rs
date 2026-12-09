//! epoch 超时中断，由活跃调用门闩与常驻 ticker 实现。

use super::*;

/// epoch 计时器在有活跃调用时的推进间隔。
pub(super) const EPOCH_TICK_INTERVAL: Duration = Duration::from_millis(5);

/// epoch 计时门闩。`active` 记录正在执行的 WASM 调用数。为 0 时 ticker 线程阻塞在
/// 条件变量上，不产生任何周期唤醒；有调用开始时才被唤醒并推进 epoch。
pub(super) struct EpochGate {
    pub(super) active: Mutex<usize>,
    pub(super) wake: Condvar,
    pub(super) stop: AtomicBool,
}

impl EpochGate {
    pub(super) fn new() -> Self {
        Self {
            active: Mutex::new(0),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
        }
    }

    /// 标记一次 WASM 调用开始，并返回离开作用域时自动递减计数的守卫。
    pub(super) fn begin(self: &Arc<Self>) -> ActiveCall {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        *active = active.saturating_add(1);
        if *active == 1 {
            self.wake.notify_all();
        }
        drop(active);
        ActiveCall {
            gate: Arc::clone(self),
        }
    }
}

/// 一次 WASM 调用的活跃标记。`Drop` 时递减计数，最后一个调用结束会唤醒 ticker
/// 让它重新挂起。
pub(super) struct ActiveCall {
    gate: Arc<EpochGate>,
}

impl Drop for ActiveCall {
    fn drop(&mut self) {
        let mut active = self
            .gate
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *active = active.saturating_sub(1);
        if *active == 0 {
            self.gate.wake.notify_all();
        }
    }
}

/// 常驻 epoch ticker。没有活跃调用时彻底阻塞，避免 200Hz 空转妨碍 CPU 深睡。
#[allow(clippy::needless_pass_by_value)] // 三个参数都移入 ticker 线程，必须按值持有所有权。
pub(super) fn run_epoch_ticker(gate: Arc<EpochGate>, engine: Engine, ticks: Arc<AtomicU64>) {
    loop {
        {
            let active = gate.active.lock().unwrap_or_else(PoisonError::into_inner);
            let active = gate
                .wake
                .wait_while(active, |count| {
                    *count == 0 && !gate.stop.load(Ordering::Acquire)
                })
                .unwrap_or_else(PoisonError::into_inner);
            if gate.stop.load(Ordering::Acquire) {
                return;
            }
            drop(active);
        }

        let mut last = Instant::now();
        loop {
            std::thread::sleep(EPOCH_TICK_INTERVAL);
            let active = gate.active.lock().unwrap_or_else(PoisonError::into_inner);
            let busy = *active > 0;
            drop(active);
            if !busy || gate.stop.load(Ordering::Acquire) {
                break;
            }
            // Windows 的睡眠粒度可能远大于 5ms；按真实经过时间一次推进多个 epoch，
            // 否则 18s 执行预算会被系统时钟粒度拉长到 50s 以上。
            let steps = (last.elapsed().as_millis() / EPOCH_TICK_INTERVAL.as_millis()) as u64;
            if steps == 0 {
                continue;
            }
            for _ in 0..steps {
                engine.increment_epoch();
            }
            ticks.fetch_add(steps, Ordering::Relaxed);
            last += Duration::from_millis(steps.saturating_mul(5));
        }
    }
}
