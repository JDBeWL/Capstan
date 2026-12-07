//! 诊断日志：写入 `<数据目录>/logs/app.log`，按大小轮转，并单独记录 panic 崩溃。
//! release 下 `windows_subsystem = "windows"` 让 stderr 无处可去；文件打不开时退回 stderr。

use std::backtrace::Backtrace;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, PoisonError};

use crate::persist::data_dir;

/// 单个日志文件的上限。超过后滚动到 `app.1.log`，最多保留三份历史。
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const LOG_BACKUPS: usize = 3;
/// `crash.log` 体积上限，超过后滚动到 `crash.1.log`，避免反复崩溃把磁盘写满。
const MAX_CRASH_LOG_BYTES: u64 = 1024 * 1024;
/// 多线程同时 panic 时串行写崩溃日志。
static CRASH_LOCK: Mutex<()> = Mutex::new(());

struct RotatingFile {
    path: PathBuf,
    file: Option<File>,
    written: u64,
}

impl RotatingFile {
    fn open(path: PathBuf) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let written = file.metadata().map_or(0, |meta| meta.len());
        Ok(Self {
            path,
            file: Some(file),
            written,
        })
    }

    /// 写一行。返回 `false` 表示文件已不可用，调用方应退回 stderr。
    fn write_line(&mut self, line: &str) -> bool {
        if self.written > 0 && self.written.saturating_add(line.len() as u64) > MAX_LOG_BYTES {
            self.rotate();
        }
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        if file.write_all(line.as_bytes()).is_err() {
            self.file = None;
            return false;
        }
        self.written = self.written.saturating_add(line.len() as u64);
        // `File` 的写入直达内核缓冲区，`flush()` 本身是空操作；不再每条日志都在
        // 全局锁内调用一次。
        true
    }

    fn flush(&mut self) {
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
    }

    /// 关闭当前文件，按 `app.log -> app.1.log -> app.2.log -> app.3.log` 滚动。
    /// 任何一步失败都不影响后续写入：新文件打不开时退化为 stderr。
    fn rotate(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.sync_all();
        }

        for index in (1..LOG_BACKUPS).rev() {
            let from = backup_path(&self.path, index);
            let to = backup_path(&self.path, index + 1);
            if to.exists() {
                let _ = fs::remove_file(&to);
            }
            let _ = fs::rename(&from, &to);
        }

        let first = backup_path(&self.path, 1);
        if first.exists() {
            let _ = fs::remove_file(&first);
        }
        // Windows 上当前日志可能被杀毒/索引程序短暂占用，改名会失败。此时绝不能
        // 用 truncate 清空当前文件，否则整段历史日志直接丢失；退回继续追加。
        if fs::rename(&self.path, &first).is_ok() {
            self.file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path)
                .ok();
            self.written = 0;
        } else {
            self.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
            self.written = fs::metadata(&self.path).map_or(0, |meta| meta.len());
        }
    }
}

struct FileLogger {
    sink: Mutex<Option<RotatingFile>>,
}

impl log::Log for FileLogger {
    fn enabled(&self, _metadata: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        let line = format!(
            "[{}] {:<5} {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            record.level(),
            record.args()
        );
        let mut sink = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        match sink.as_mut() {
            Some(file) => {
                if !file.write_line(&line) {
                    eprint!("{line}");
                }
            }
            None => eprint!("{line}"),
        }
    }

    fn flush(&self) {
        let mut sink = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(file) = sink.as_mut() {
            file.flush();
        }
    }
}

/// 安装全局 logger。重复调用是幂等的；`CAPSTAN_LOG` 可覆盖级别（默认 `info`）。
pub fn init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let logger = FileLogger {
            sink: Mutex::new(open_log_file().and_then(|path| RotatingFile::open(path).ok())),
        };
        if log::set_boxed_logger(Box::new(logger)).is_err() {
            return;
        }
        log::set_max_level(configured_level());
    });
}

/// 安装 panic hook：把 panic 内容、位置与 backtrace 追加到 `logs/crash.log`。
/// release 使用 `panic = "abort"`，这是 GUI 进程唯一可靠的崩溃现场。
pub fn install_panic_hook() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let report = format_panic_report(info);
            append_crash_log(&report);
            previous(info);
        }));
    });
}

fn configured_level() -> log::LevelFilter {
    std::env::var("CAPSTAN_LOG")
        .ok()
        .and_then(|value| parse_level(&value))
        .unwrap_or(log::LevelFilter::Info)
}

fn parse_level(value: &str) -> Option<log::LevelFilter> {
    match value.trim().to_ascii_lowercase().as_str() {
        "off" => Some(log::LevelFilter::Off),
        "error" => Some(log::LevelFilter::Error),
        "warn" | "warning" => Some(log::LevelFilter::Warn),
        "info" => Some(log::LevelFilter::Info),
        "debug" => Some(log::LevelFilter::Debug),
        "trace" => Some(log::LevelFilter::Trace),
        _ => None,
    }
}

fn format_panic_report(info: &PanicHookInfo<'_>) -> String {
    let payload = info
        .payload()
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<非字符串 panic payload>".to_owned());
    let location = info.location().map_or_else(
        || "<未知位置>".to_owned(),
        |location| {
            format!(
                "{}:{}:{}",
                location.file(),
                location.line(),
                location.column()
            )
        },
    );
    let thread = std::thread::current();
    format!(
        "\n[{}] thread '{}' panicked at {location}:\n{payload}\nbacktrace:\n{}\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        thread.name().unwrap_or("<unnamed>"),
        Backtrace::force_capture()
    )
}

fn append_crash_log(report: &str) {
    let Some(path) = crash_log_path() else {
        return;
    };
    // 多线程同时 panic 时串行落盘，避免两段报告交错写坏。
    let _guard = CRASH_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // 反复崩溃时崩溃日志会无限增长，超过上限先滚动到 `crash.1.log`。
    let incoming = u64::try_from(report.len()).unwrap_or(u64::MAX);
    if fs::metadata(&path)
        .is_ok_and(|meta| meta.len().saturating_add(incoming) > MAX_CRASH_LOG_BYTES)
    {
        let backup = path.with_file_name("crash.1.log");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&path, &backup);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(report.as_bytes());
    }
}

/// `<数据目录>/logs/app.log`；目录或文件建不出来时返回 `None`，届时退回 stderr。
fn open_log_file() -> Option<PathBuf> {
    let dir = data_dir()?.join("logs");
    fs::create_dir_all(&dir).ok()?;
    Some(dir.join("app.log"))
}

fn crash_log_path() -> Option<PathBuf> {
    let dir = data_dir()?.join("logs");
    fs::create_dir_all(&dir).ok()?;
    Some(dir.join("crash.log"))
}

fn backup_path(path: &Path, index: usize) -> PathBuf {
    let name = format!(
        "{}.{index}.log",
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("app")
    );
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::{MAX_LOG_BYTES, RotatingFile, backup_path, parse_level};

    #[test]
    fn log_level_accepts_case_and_whitespace() {
        assert_eq!(parse_level(" DEBUG "), Some(log::LevelFilter::Debug));
        assert_eq!(parse_level("warning"), Some(log::LevelFilter::Warn));
        assert_eq!(parse_level("trace"), Some(log::LevelFilter::Trace));
        assert_eq!(parse_level("verbose"), None);
    }

    #[test]
    fn backups_use_the_same_stem_and_are_bounded() {
        let path = std::path::Path::new("C:/logs/app.log");
        assert_eq!(
            backup_path(path, 1),
            std::path::PathBuf::from("C:/logs/app.1.log")
        );
        assert_eq!(
            backup_path(path, 3),
            std::path::PathBuf::from("C:/logs/app.3.log")
        );
        assert_eq!(MAX_LOG_BYTES, 5 * 1024 * 1024);
    }

    #[test]
    fn rotation_moves_current_and_old_backups_without_overwriting_them() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("app.log");
        std::fs::write(&path, "current").expect("写当前日志");
        std::fs::write(dir.path().join("app.1.log"), "one").expect("写第一份备份");
        std::fs::write(dir.path().join("app.2.log"), "two").expect("写第二份备份");

        let mut file = RotatingFile::open(path.clone()).expect("打开日志");
        file.rotate();

        assert_eq!(std::fs::read_to_string(path).expect("新日志"), "");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("app.1.log")).expect("第一份备份"),
            "current"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("app.2.log")).expect("第二份备份"),
            "one"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("app.3.log")).expect("第三份备份"),
            "two"
        );
    }
}
