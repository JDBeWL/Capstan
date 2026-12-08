//! 安全模式。`--safe-mode`、`CAPSTAN_SAFE_MODE=1` 或连续异常启动崩溃达到阈值时
//! 自动禁用全部第三方插件，用于排查插件导致的崩溃与启动死锁。

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 连续多少次未正常完成启动后自动进入安全模式。
pub const AUTO_SAFE_MODE_CRASH_THRESHOLD: u32 = 2;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SafeMode {
    pub enabled: bool,
    pub reason: Option<String>,
    /// 是否由连续异常启动自动触发。显式 `--safe-mode` / 环境变量为 `false`，
    /// 自动触发的安全模式允许在正常退出后清零崩溃计数，否则会永久锁死。
    pub auto: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StartupMarker {
    unclean_starts: u32,
}

/// 启动期崩溃循环守卫：启动时递增计数，主窗口就绪（或正常退出）后清零。
#[derive(Clone, Debug)]
pub struct StartupCrashGuard {
    marker_path: PathBuf,
}

impl StartupCrashGuard {
    /// 开始一次启动检测：结合 CLI 参数、环境变量与上次未清零的异常启动次数决定是否进安全模式。
    pub fn begin_startup<I, S>(data_dir: &Path, args: I) -> (Self, SafeMode)
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let marker_path = data_dir.join(".startup-guard.json");
        let explicit = SafeMode::detect(args);
        let guard = Self {
            marker_path: marker_path.clone(),
        };
        if explicit.enabled {
            return (guard, explicit);
        }

        let previous = load_marker(&marker_path).unclean_starts;
        let current = previous.saturating_add(1);
        let _ = save_marker(
            &marker_path,
            &StartupMarker {
                unclean_starts: current,
            },
        );
        if previous >= AUTO_SAFE_MODE_CRASH_THRESHOLD {
            return (
                guard,
                SafeMode {
                    enabled: true,
                    reason: Some(format!(
                        "检测到连续 {previous} 次异常启动，已自动进入安全模式"
                    )),
                    auto: true,
                },
            );
        }
        (guard, SafeMode::default())
    }

    /// 标记本次启动已健康完成（清零崩溃计数）。
    pub fn mark_healthy(&self) {
        let _ = fs::remove_file(&self.marker_path);
    }
}

fn load_marker(path: &Path) -> StartupMarker {
    fs::read_to_string(path)
        .ok()
        .and_then(|source| serde_json::from_str(&source).ok())
        .unwrap_or_default()
}

fn save_marker(path: &Path, marker: &StartupMarker) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", crate::temp_suffix()));
    let json = serde_json::to_vec(marker).unwrap_or_default();
    fs::write(&tmp, json)?;
    // rename 覆盖是原子的；不先删目标，避免崩溃窗口把标记文件删掉而漏记异常启动。
    fs::rename(&tmp, path)
}

impl SafeMode {
    #[must_use]
    pub fn detect<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        for arg in args {
            let arg = arg.into();
            if arg == "--safe-mode" {
                return Self {
                    enabled: true,
                    reason: Some("命令行参数 --safe-mode".to_owned()),
                    auto: false,
                };
            }
        }
        let env = std::env::var("CAPSTAN_SAFE_MODE").unwrap_or_default();
        if matches!(env.trim(), "1" | "true" | "TRUE" | "yes") {
            return Self {
                enabled: true,
                reason: Some("环境变量 CAPSTAN_SAFE_MODE".to_owned()),
                auto: false,
            };
        }
        Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::{SafeMode, StartupCrashGuard};

    #[test]
    fn detects_the_flag_without_reading_the_process_environment() {
        let mode = SafeMode::detect(["capstan.exe", "--safe-mode"]);
        assert!(mode.enabled);
        assert!(!mode.auto, "显式安全模式不能被当成崩溃自动触发");
        assert!(mode.reason.is_some());
        assert!(!SafeMode::detect(["capstan.exe"]).enabled);
    }

    #[test]
    fn enters_safe_mode_after_consecutive_unclean_starts_and_recovers_once_healthy() {
        let temp = tempfile::tempdir().expect("临时目录");
        let (_, first) = StartupCrashGuard::begin_startup(temp.path(), ["capstan.exe"]);
        assert!(!first.enabled);
        let (_, second) = StartupCrashGuard::begin_startup(temp.path(), ["capstan.exe"]);
        assert!(!second.enabled);
        let (guard, third) = StartupCrashGuard::begin_startup(temp.path(), ["capstan.exe"]);
        assert!(third.enabled, "连续异常启动必须触发自动安全模式");
        assert!(
            third.auto,
            "崩溃触发的安全模式必须标记为自动，才能正常退出恢复"
        );
        assert!(third.reason.is_some());

        guard.mark_healthy();
        let (_, recovered) = StartupCrashGuard::begin_startup(temp.path(), ["capstan.exe"]);
        assert!(!recovered.enabled, "健康启动清零后应恢复正常模式");
    }
}
