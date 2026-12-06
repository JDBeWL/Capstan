//! 实时渲染线程的优先级与日志通道。
//!
//! WASAPI 独占渲染线程不能依赖普通线程调度：设备周期只有几毫秒，任何一次被抢占
//! 都可能直接变成可听见的欠载。这里把线程注册进 MMCSS 的 `Pro Audio` 任务，
//! 并在失败时退回高优先级线程。
//!
//! 日志同样不能在实时线程上直接写：`log` 的实现可能拿锁、写文件甚至同步刷盘。
//! 这里只把欠载采样数投进有界通道，由独立线程负责格式化与落盘；通道满时丢弃，
//! 绝不阻塞渲染线程。

use std::sync::OnceLock;

use crossbeam_channel::{Sender, bounded};

/// 欠载日志队列长度。欠载本身已按秒聚合，64 条足够吸收突发。
const UNDERRUN_LOG_QUEUE: usize = 64;

static UNDERRUN_LOG: OnceLock<Sender<u64>> = OnceLock::new();

/// 启动日志线程。只在渲染线程启动时调用一次。
pub(crate) fn init_logging() {
    UNDERRUN_LOG.get_or_init(|| {
        let (sender, receiver) = bounded::<u64>(UNDERRUN_LOG_QUEUE);
        let spawned = std::thread::Builder::new()
            .name("capstan-underrun-log".to_owned())
            .spawn(move || {
                for samples in receiver {
                    log::warn!("独占输出欠载：丢失 {samples} 采样");
                }
            });
        // 线程创建失败时接收端立即断开，`try_send` 只会返回错误，不会阻塞实时线程。
        if let Err(error) = spawned {
            log::warn!("启动独占欠载日志线程失败：{error}");
        }
        sender
    });
}

/// 从实时线程投递一条欠载记录；队列满或日志线程未启动时直接丢弃。
pub(crate) fn report_underrun(samples: u64) {
    if let Some(sender) = UNDERRUN_LOG.get() {
        let _ = sender.try_send(samples);
    }
}

/// 渲染线程的实时优先级守卫。离开作用域时自动退出 MMCSS。
pub(crate) struct AudioPriority {
    #[cfg(windows)]
    mmcss: Option<windows::Win32::Foundation::HANDLE>,
}

impl AudioPriority {
    /// 注册 MMCSS `Pro Audio` 并提升到 Critical；失败时退回 `THREAD_PRIORITY_HIGHEST`。
    pub(crate) fn promote() -> Self {
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{
                AVRT_PRIORITY_CRITICAL, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority,
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
            };
            use windows::core::w;

            let mut task_index = 0u32;
            // SAFETY: 传入的是以 NUL 结尾的静态宽字符串，`task_index` 是可写的栈变量。
            let handle =
                unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &raw mut task_index) };
            if let Ok(handle) = handle {
                // SAFETY: `handle` 由 AvSetMmThreadCharacteristicsW 返回，调用期间保持有效。
                unsafe {
                    let _ = AvSetMmThreadPriority(handle, AVRT_PRIORITY_CRITICAL);
                }
                return Self {
                    mmcss: Some(handle),
                };
            }
            // SAFETY: 两个调用都只操作当前线程的伪句柄，不涉及跨线程生命周期。
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            }
            Self { mmcss: None }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }
}

#[cfg(windows)]
impl Drop for AudioPriority {
    fn drop(&mut self) {
        if let Some(handle) = self.mmcss.take() {
            // SAFETY: `handle` 仍由本线程持有，且每张凭据只归还一次。
            unsafe {
                let _ = windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(handle);
            }
        }
    }
}

#[cfg(not(windows))]
impl Drop for AudioPriority {
    fn drop(&mut self) {}
}
