//! 安装流程共享的临时命名工具。

use std::sync::atomic::{AtomicU64, Ordering};

/// 进程内递增序号，与 PID 一起拼进临时目录或文件名，避免同一纳秒内的并发安装互相覆盖。
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn unique_suffix() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}
