//! `source.json` 溯源记录。每个通过链接安装的包旁边都落一份，
//! 「检查更新」用它比对远端版本与权限增量，卸载时随目录一起清理。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::PkgError;
use crate::url::{PackageKind, Provider};

/// 溯源文件名。
pub const SOURCE_FILE: &str = "source.json";
/// 当前溯源格式版本。
pub const SOURCE_SCHEMA_VERSION: u32 = 1;

/// 进程内递增序号。仅用 PID 时，并发写同一目录会撞上同一个临时文件名，
/// 互相截断或删掉对方正在准备的内容。
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_suffix() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// 一个已安装包的来源。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRecord {
    pub schema_version: u32,
    pub package_id: String,
    pub kind: PackageKind,
    /// 用户最初粘贴的链接，原样保存，便于「重新解析」。
    pub repo_url: String,
    pub provider: Provider,
    /// 分支、Tag 或提交。
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub ref_spec: Option<String>,
    /// Monorepo 子目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    pub version: String,
    /// 安装时压缩包的 SHA-256。
    pub sha256: String,
    pub installed_at_unix: u64,
    /// 插件权限；主题包为空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
}

impl SourceRecord {
    /// 当前 Unix 秒。系统时钟早于纪元时返回 0，不阻塞安装。
    #[must_use]
    pub fn now_unix() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs())
    }

    #[must_use]
    pub fn path_in(package_dir: &Path) -> PathBuf {
        package_dir.join(SOURCE_FILE)
    }

    /// 读取。文件不存在返回 `Ok(None)`，格式错误返回 `Err`。
    pub fn load(package_dir: &Path) -> Result<Option<Self>, PkgError> {
        let path = Self::path_in(package_dir);
        let source = match fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(PkgError::Io { path, source });
            }
        };
        let record: Self =
            serde_json::from_str(&source).map_err(|error| PkgError::Source(error.to_string()))?;
        record.validate()?;
        Ok(Some(record))
    }

    pub fn validate(&self) -> Result<(), PkgError> {
        if self.schema_version != SOURCE_SCHEMA_VERSION {
            return Err(PkgError::Source(format!(
                "不支持的 source.json 版本 {}",
                self.schema_version
            )));
        }
        if self.package_id.is_empty() || self.version.is_empty() {
            return Err(PkgError::Source("package_id 或 version 为空".to_owned()));
        }
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(PkgError::Source("sha256 不是 64 位十六进制".to_owned()));
        }
        Ok(())
    }

    /// 原子写入。先写临时文件再改名；Windows 上目标已存在时先删除。
    pub fn write_to(&self, package_dir: &Path) -> Result<(), PkgError> {
        self.validate()?;
        fs::create_dir_all(package_dir).map_err(|source| PkgError::Io {
            path: package_dir.to_path_buf(),
            source,
        })?;
        let json =
            serde_json::to_vec_pretty(self).map_err(|error| PkgError::Source(error.to_string()))?;
        let target = Self::path_in(package_dir);
        let tmp = package_dir.join(format!(".{SOURCE_FILE}.{}.tmp", temp_suffix()));
        fs::write(&tmp, json).map_err(|source| PkgError::Io {
            path: tmp.clone(),
            source,
        })?;
        if target.exists() {
            // 先写临时文件，再尝试原子覆盖；只有 Windows 拒绝覆盖时才删旧文件，
            // 避免「删完旧文件后 rename 失败」的数据丢失窗口。
            match fs::rename(&tmp, &target) {
                Ok(()) => return Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied
                    ) =>
                {
                    fs::remove_file(&target).map_err(|source| PkgError::Io {
                        path: target.clone(),
                        source,
                    })?;
                }
                Err(source) => {
                    let _ = fs::remove_file(&tmp);
                    return Err(PkgError::Io {
                        path: target.clone(),
                        source,
                    });
                }
            }
        }
        fs::rename(&tmp, &target).map_err(|source| {
            let _ = fs::remove_file(&tmp);
            PkgError::Io {
                path: target.clone(),
                source,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{SOURCE_FILE, SourceRecord};
    use crate::url::{PackageKind, Provider};

    fn record(version: &str) -> SourceRecord {
        SourceRecord {
            schema_version: 1,
            package_id: "official.shittim".to_owned(),
            kind: PackageKind::Theme,
            repo_url: "https://github.com/owner/repo/tree/main/packages/themes/shittim".to_owned(),
            provider: Provider::GitHub,
            ref_spec: Some("main".to_owned()),
            subpath: Some("packages/themes/shittim".to_owned()),
            version: version.to_owned(),
            sha256: "a".repeat(64),
            installed_at_unix: 1_700_000_000,
            permissions: Vec::new(),
        }
    }

    #[test]
    fn round_trips_and_overwrites_atomically() {
        let temp = tempfile::tempdir().expect("临时目录");
        let dir = temp.path().join("official.shittim");
        record("1.0.0").write_to(&dir).expect("写入");
        let loaded = SourceRecord::load(&dir).expect("读取").expect("存在");
        assert_eq!(loaded.version, "1.0.0");
        assert_eq!(loaded.ref_spec.as_deref(), Some("main"));

        record("1.1.0").write_to(&dir).expect("覆盖");
        let loaded = SourceRecord::load(&dir).expect("读取").expect("存在");
        assert_eq!(loaded.version, "1.1.0");
        assert!(dir.join(SOURCE_FILE).is_file());
        assert!(
            std::fs::read_dir(&dir)
                .expect("目录")
                .flatten()
                .all(|entry| !entry.file_name().to_string_lossy().ends_with(".tmp")),
            "临时文件不能残留"
        );
    }

    #[test]
    fn temp_names_are_unique_within_a_process() {
        assert_ne!(super::temp_suffix(), super::temp_suffix());
    }

    #[test]
    fn missing_file_is_not_an_error() {
        let temp = tempfile::tempdir().expect("临时目录");
        assert!(SourceRecord::load(temp.path()).expect("读取").is_none());
    }

    #[test]
    fn rejects_bad_digests() {
        let mut bad = record("1.0.0");
        bad.sha256 = "not-a-digest".to_owned();
        assert!(bad.validate().is_err());
    }
}
