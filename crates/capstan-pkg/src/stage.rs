//! 安装暂存与提交。下载的 ZIP 先解压到隔离目录，完成清单、权限与资产验收后，
//! 才一次性改名进 `themes/` 或 `plugins/`。任何一步失败都清理暂存，不留下半装状态。
//! 网络下载由宿主完成，本模块只接收已落盘的 ZIP，因此可用本地文件完整测试。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use capstan_plugin_api::{PermissionSet, PluginId, PluginManifest};
use capstan_theme::{ThemeId, ThemePackage};

use crate::digest::{sha256_file, sha256_tree};
use crate::error::PkgError;
use crate::safe_zip::{ExtractLimits, extract_zip, find_package_root};
use crate::source::SourceRecord;
use crate::url::PackageKind;

/// `manifest.toml` 体积上限。
pub const MAX_PLUGIN_MANIFEST_BYTES: u64 = 256 * 1024;

/// 进程内递增序号。`SystemTime` 在 Windows 时钟粒度较粗，同一时刻的并发暂存
/// 会拼出相同目录名，导致清理或解压互相干扰；序号保证同一进程内目录名唯一。
static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

fn staging_dir_name() -> String {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("staging-{}-{stamp}-{seq}", std::process::id())
}

/// 暂存包的验收摘要，直接用于安装确认卡。
#[derive(Clone, Debug)]
pub enum PackageSummary {
    Theme {
        id: ThemeId,
        name: String,
        version: String,
    },
    Plugin {
        id: PluginId,
        name: String,
        version: String,
        permissions: PermissionSet,
    },
}

impl PackageSummary {
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Theme { id, .. } => id.as_str(),
            Self::Plugin { id, .. } => id.as_str(),
        }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Theme { name, .. } | Self::Plugin { name, .. } => name,
        }
    }

    #[must_use]
    pub fn version(&self) -> &str {
        match self {
            Self::Theme { version, .. } | Self::Plugin { version, .. } => version,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> PackageKind {
        match self {
            Self::Theme { .. } => PackageKind::Theme,
            Self::Plugin { .. } => PackageKind::Plugin,
        }
    }

    #[must_use]
    pub fn permissions(&self) -> Option<&PermissionSet> {
        match self {
            Self::Theme { .. } => None,
            Self::Plugin { permissions, .. } => Some(permissions),
        }
    }
}

/// 已验收、等待提交的包。
#[derive(Clone, Debug)]
pub struct StagedPackage {
    /// 隔离暂存目录，提交或失败后整个删除。
    pub staging_dir: PathBuf,
    /// 包根目录（含 `theme.toml` / `manifest.toml`）。
    pub root: PathBuf,
    pub kind: PackageKind,
    pub summary: PackageSummary,
    /// 原始 ZIP 的 SHA-256。
    pub sha256: String,
}

/// 解压并验收一个 ZIP。
///
/// `subpath` 对应 Monorepo 子目录；`host_api` 与 `host_capstan` 用于插件版本兼容检查。
pub fn stage_zip(
    zip_path: &Path,
    work_root: &Path,
    kind: PackageKind,
    subpath: Option<&str>,
    host_api: &str,
    host_capstan: &str,
) -> Result<StagedPackage, PkgError> {
    fs::create_dir_all(work_root).map_err(|source| PkgError::Io {
        path: work_root.to_path_buf(),
        source,
    })?;
    let staging_dir = work_root.join(staging_dir_name());
    fs::create_dir_all(&staging_dir).map_err(|source| PkgError::Io {
        path: staging_dir.clone(),
        source,
    })?;
    let content = staging_dir.join("content");
    match stage_inner(
        zip_path,
        &staging_dir,
        &content,
        kind,
        subpath,
        host_api,
        host_capstan,
    ) {
        Ok(staged) => Ok(staged),
        Err(error) => {
            let _ = fs::remove_dir_all(&staging_dir);
            Err(error)
        }
    }
}

fn stage_inner(
    zip_path: &Path,
    staging_dir: &Path,
    content: &Path,
    kind: PackageKind,
    subpath: Option<&str>,
    host_api: &str,
    host_capstan: &str,
) -> Result<StagedPackage, PkgError> {
    let outcome = extract_zip(zip_path, content, &ExtractLimits::for_kind(kind))?;
    if outcome.files.is_empty() {
        return Err(PkgError::MissingRoot(kind.manifest_name().to_owned()));
    }
    let root = find_package_root(content, subpath, kind.manifest_name())?;
    let sha256 = sha256_file(zip_path)?;
    let summary = match kind {
        PackageKind::Theme => {
            // 用调用方传入的真实宿主版本校验，不能退回 capstan-theme 编译期常量。
            let package = ThemePackage::load_dir_with_host(&root, host_capstan)?;
            PackageSummary::Theme {
                id: package.manifest.id.clone(),
                name: package.manifest.name.clone(),
                version: package.manifest.version.to_string(),
            }
        }
        PackageKind::Plugin => {
            let canonical_root = root.canonicalize().map_err(|source| PkgError::Io {
                path: root.clone(),
                source,
            })?;
            let manifest_path = root.join("manifest.toml");
            let metadata = fs::metadata(&manifest_path).map_err(|source| PkgError::Io {
                path: manifest_path.clone(),
                source,
            })?;
            if metadata.len() > MAX_PLUGIN_MANIFEST_BYTES {
                return Err(PkgError::ZipLimit(format!(
                    "manifest.toml 体积 {} 超过上限 {MAX_PLUGIN_MANIFEST_BYTES}",
                    metadata.len()
                )));
            }
            let source = fs::read_to_string(&manifest_path).map_err(|source| PkgError::Io {
                path: manifest_path,
                source,
            })?;
            let manifest = PluginManifest::parse(&source)?;
            let permissions = manifest.validate(host_api, host_capstan)?;
            let entry = root.join(&manifest.entrypoint);
            let entry = entry.canonicalize().map_err(|_| {
                PkgError::Plugin(capstan_plugin_api::PluginError::Manifest(format!(
                    "入口文件 {:?} 不存在",
                    manifest.entrypoint
                )))
            })?;
            if !entry.starts_with(&canonical_root) || !entry.is_file() {
                return Err(PkgError::Plugin(capstan_plugin_api::PluginError::Manifest(
                    "入口文件指向包外或不是普通文件".to_owned(),
                )));
            }
            PackageSummary::Plugin {
                id: manifest.id.clone(),
                name: manifest.name.clone(),
                version: manifest.version.to_string(),
                permissions,
            }
        }
    };
    Ok(StagedPackage {
        staging_dir: staging_dir.to_path_buf(),
        root,
        kind,
        summary,
        sha256,
    })
}

/// 从本地目录安装：先把包根复制进隔离暂存目录，再走与 ZIP 相同的验收。
/// 不移动用户目录，安装失败时源文件夹保持原样。
pub fn stage_dir(
    root: &Path,
    work_root: &Path,
    kind: PackageKind,
    subpath: Option<&str>,
    host_api: &str,
    host_capstan: &str,
) -> Result<StagedPackage, PkgError> {
    let canonical = root.canonicalize().map_err(|source| PkgError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let package_root = if canonical.join(kind.manifest_name()).is_file() {
        canonical
    } else {
        find_package_root(&canonical, subpath, kind.manifest_name())?
    };
    fs::create_dir_all(work_root).map_err(|source| PkgError::Io {
        path: work_root.to_path_buf(),
        source,
    })?;
    let staging_dir = work_root.join(staging_dir_name());
    let content = staging_dir.join("content").join("package");
    let result = (|| {
        copy_tree(&package_root, &content, &ExtractLimits::for_kind(kind))?;
        let summary = inspect_root(&content, kind, host_api, host_capstan)?;
        let sha256 = sha256_tree(&content)?;
        Ok(StagedPackage {
            staging_dir: staging_dir.clone(),
            root: content,
            kind,
            summary,
            sha256,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    result
}

fn inspect_root(
    root: &Path,
    kind: PackageKind,
    host_api: &str,
    host_capstan: &str,
) -> Result<PackageSummary, PkgError> {
    match kind {
        PackageKind::Theme => {
            // 用调用方传入的真实宿主版本校验，不能退回 capstan-theme 编译期常量。
            let package = ThemePackage::load_dir_with_host(root, host_capstan)?;
            Ok(PackageSummary::Theme {
                id: package.manifest.id.clone(),
                name: package.manifest.name.clone(),
                version: package.manifest.version.to_string(),
            })
        }
        PackageKind::Plugin => {
            let canonical_root = root.canonicalize().map_err(|source| PkgError::Io {
                path: root.to_path_buf(),
                source,
            })?;
            let manifest_path = root.join("manifest.toml");
            let metadata = fs::metadata(&manifest_path).map_err(|source| PkgError::Io {
                path: manifest_path.clone(),
                source,
            })?;
            if metadata.len() > MAX_PLUGIN_MANIFEST_BYTES {
                return Err(PkgError::ZipLimit(format!(
                    "manifest.toml 体积 {} 超过上限 {MAX_PLUGIN_MANIFEST_BYTES}",
                    metadata.len()
                )));
            }
            let source = fs::read_to_string(&manifest_path).map_err(|source| PkgError::Io {
                path: manifest_path,
                source,
            })?;
            let manifest = PluginManifest::parse(&source)?;
            let permissions = manifest.validate(host_api, host_capstan)?;
            let entry = root.join(&manifest.entrypoint);
            let entry = entry.canonicalize().map_err(|_| {
                PkgError::Plugin(capstan_plugin_api::PluginError::Manifest(format!(
                    "入口文件 {:?} 不存在",
                    manifest.entrypoint
                )))
            })?;
            if !entry.starts_with(&canonical_root) || !entry.is_file() {
                return Err(PkgError::Plugin(capstan_plugin_api::PluginError::Manifest(
                    "入口文件指向包外或不是普通文件".to_owned(),
                )));
            }
            Ok(PackageSummary::Plugin {
                id: manifest.id.clone(),
                name: manifest.name.clone(),
                version: manifest.version.to_string(),
                permissions,
            })
        }
    }
}

fn copy_tree(from: &Path, to: &Path, limits: &ExtractLimits) -> Result<(), PkgError> {
    let mut files = 0usize;
    let mut total = 0u64;
    copy_tree_inner(from, from, to, limits, 1, &mut files, &mut total)
}

#[allow(clippy::too_many_arguments)]
fn copy_tree_inner(
    root: &Path,
    from: &Path,
    to: &Path,
    limits: &ExtractLimits,
    depth: usize,
    files: &mut usize,
    total: &mut u64,
) -> Result<(), PkgError> {
    // 本地目录导入与 ZIP 解压用同一条限深策略：嵌套目录过深时两边结论必须一致。
    if depth > limits.max_depth {
        return Err(PkgError::ZipLimit(format!(
            "{} 的目录深度超过 {}",
            from.display(),
            limits.max_depth
        )));
    }
    fs::create_dir_all(to).map_err(|source| PkgError::Io {
        path: to.to_path_buf(),
        source,
    })?;
    let entries = fs::read_dir(from).map_err(|source| PkgError::Io {
        path: from.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| PkgError::Io {
            path: from.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| PkgError::Io {
            path: path.clone(),
            source,
        })?;
        if file_type.is_symlink() {
            return Err(PkgError::UnsafeEntry(format!(
                "{} 是符号链接，安装包不允许链接",
                path.display()
            )));
        }
        let relative = path.strip_prefix(root).unwrap_or(&path);
        let relative = relative.to_string_lossy().replace('\\', "/");
        if !capstan_theme::is_safe_relative_path(&relative) {
            return Err(PkgError::UnsafeEntry(relative));
        }
        if file_type.is_dir() {
            // 本地开发目录导入时自动跳过构建产物与版本控制目录，避免把 `target/` / `.git/` 算进包体积。
            let dir_name = entry.file_name();
            if matches!(
                dir_name.to_str(),
                Some("target" | ".git" | "node_modules" | ".staging")
            ) {
                continue;
            }
            copy_tree_inner(
                root,
                &path,
                &to.join(dir_name),
                limits,
                depth + 1,
                files,
                total,
            )?;
        } else if file_type.is_file() {
            *files += 1;
            if *files > limits.max_files {
                return Err(PkgError::ZipLimit("文件数超过上限".to_owned()));
            }
            let size = entry
                .metadata()
                .map_err(|source| PkgError::Io {
                    path: path.clone(),
                    source,
                })?
                .len();
            if size > limits.max_file_bytes {
                return Err(PkgError::ZipLimit(format!(
                    "{} 超过单文件上限",
                    path.display()
                )));
            }
            *total = total.saturating_add(size);
            if *total > limits.max_total_bytes {
                return Err(PkgError::ZipLimit("包体积超过上限".to_owned()));
            }
            let target = to.join(entry.file_name());
            fs::copy(&path, &target).map_err(|source| PkgError::Io {
                path: target,
                source,
            })?;
        }
    }
    Ok(())
}

/// 把暂存包原子改名到目标目录。目标已存在时拒绝，升级由上层先卸载或使用替换流程。
pub fn commit(staged: &StagedPackage, dest_root: &Path) -> Result<PathBuf, PkgError> {
    fs::create_dir_all(dest_root).map_err(|source| PkgError::Io {
        path: dest_root.to_path_buf(),
        source,
    })?;
    let dest = dest_root.join(staged.summary.id());
    if dest.exists() {
        return Err(PkgError::AlreadyInstalled(dest));
    }
    fs::rename(&staged.root, &dest).map_err(|source| PkgError::Io {
        path: dest.clone(),
        source,
    })?;
    let _ = fs::remove_dir_all(&staged.staging_dir);
    Ok(dest)
}

/// 提交并写入 `source.json`。溯源写入失败时回滚整个目录。
pub fn commit_with_source(
    staged: &StagedPackage,
    dest_root: &Path,
    record: &SourceRecord,
) -> Result<PathBuf, PkgError> {
    let dest = commit(staged, dest_root)?;
    if let Err(error) = record.write_to(&dest) {
        let _ = fs::remove_dir_all(&dest);
        return Err(error);
    }
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::fs::File;
    use std::io::Write;

    use super::{commit, stage_zip};
    use crate::url::PackageKind;

    fn write_zip(path: &std::path::Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).expect("建 ZIP");
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in entries {
            if name.ends_with('/') {
                writer.add_directory(*name, options).expect("建目录");
            } else {
                writer.start_file(*name, options).expect("建条目");
                writer.write_all(bytes).expect("写条目");
            }
        }
        writer.finish().expect("收尾");
    }

    const THEME: &str = r##"
schema_version = 1
id = "test.stage"
name = "Stage"
version = "1.0.0"

[palettes.light]
signal = "#335eea"
"##;

    const PLUGIN: &str = r#"
schema_version = 1
id = "com.example.stage"
name = "Stage Plugin"
version = "1.0.0"
api_version = "0.1.0"

[permissions]
network = ["api.example.com"]
"#;

    #[test]
    fn stages_and_commits_a_theme() {
        let temp = tempfile::tempdir().expect("临时目录");
        let zip_path = temp.path().join("theme.zip");
        write_zip(
            &zip_path,
            &[
                ("theme-main/", b""),
                ("theme-main/theme.toml", THEME.as_bytes()),
            ],
        );
        let staged = stage_zip(
            &zip_path,
            &temp.path().join("staging"),
            PackageKind::Theme,
            None,
            "0.1.0",
            "0.9.0",
        )
        .expect("应能暂存");
        assert_eq!(staged.summary.id(), "test.stage");
        assert_eq!(staged.kind, PackageKind::Theme);

        let dest = commit(&staged, &temp.path().join("themes")).expect("应能提交");
        assert!(dest.join("theme.toml").is_file());
        assert_eq!(
            dest.file_name().and_then(|name| name.to_str()),
            Some("test.stage")
        );
    }

    const FUTURE_THEME: &str = r##"
schema_version = 1
id = "test.future"
name = "Future"
version = "1.0.0"
min_capstan_version = "9.0.0"

[palettes.light]
signal = "#335eea"
"##;

    #[test]
    fn rejects_a_theme_that_requires_a_newer_host() {
        let temp = tempfile::tempdir().expect("临时目录");
        let zip_path = temp.path().join("future-theme.zip");
        write_zip(
            &zip_path,
            &[("theme-main/theme.toml", FUTURE_THEME.as_bytes())],
        );
        let error = stage_zip(
            &zip_path,
            &temp.path().join("staging"),
            PackageKind::Theme,
            None,
            "0.1.0",
            "0.9.0",
        )
        .expect_err("低版本宿主必须拒绝高版本主题");
        assert!(error.to_string().contains("9.0.0"), "{error}");
    }

    #[test]
    fn stages_a_plugin_with_permissions() {
        let temp = tempfile::tempdir().expect("临时目录");
        let zip_path = temp.path().join("plugin.zip");
        write_zip(
            &zip_path,
            &[
                ("plugin-main/manifest.toml", PLUGIN.as_bytes()),
                ("plugin-main/plugin.wasm", b"\0asm"),
            ],
        );
        let staged = stage_zip(
            &zip_path,
            &temp.path().join("staging"),
            PackageKind::Plugin,
            None,
            "0.1.0",
            "0.9.0",
        )
        .expect("应能暂存");
        assert_eq!(staged.summary.id(), "com.example.stage");
        let permissions = staged.summary.permissions().expect("插件应有权限");
        assert!(permissions.allows_host("api.example.com"));
    }

    #[test]
    fn failed_staging_cleans_up_and_rejects_zip_slip() {
        let temp = tempfile::tempdir().expect("临时目录");
        let zip_path = temp.path().join("bad.zip");
        write_zip(&zip_path, &[("../evil.txt", b"x")]);
        let work = temp.path().join("staging");
        let error = stage_zip(&zip_path, &work, PackageKind::Theme, None, "0.1.0", "0.9.0")
            .expect_err("必须拒绝路径穿越");
        assert!(
            error.to_string().contains("不安全") || error.to_string().contains("条目"),
            "{error}"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&work)
            .expect("工作目录存在")
            .flatten()
            .collect();
        assert!(leftovers.is_empty(), "失败后不得残留暂存目录");
    }

    #[test]
    fn local_directory_copy_enforces_the_same_depth_limit_as_zip_extraction() {
        let temp = tempfile::tempdir().expect("临时目录");
        let source = temp.path().join("deep-theme");
        fs::create_dir_all(&source).expect("源目录");
        fs::write(source.join("theme.toml"), THEME).expect("清单");
        // 比 ZIP 解压的限深（32）多两层，两边结论必须一致，否则目录导入能绕过限制。
        let mut nested = source.clone();
        for index in 0..34 {
            nested = nested.join(format!("d{index}"));
        }
        fs::create_dir_all(&nested).expect("深层目录");
        fs::write(nested.join("payload.bin"), b"x").expect("深层文件");

        let error = super::stage_dir(
            &source,
            &temp.path().join("staging"),
            PackageKind::Theme,
            None,
            "0.1.0",
            "0.9.0",
        )
        .expect_err("目录层级过深必须拒绝");
        assert!(error.to_string().contains("目录深度"), "{error}");
    }

    #[test]
    fn refuses_to_overwrite_an_existing_install() {
        let temp = tempfile::tempdir().expect("临时目录");
        let zip_path = temp.path().join("theme.zip");
        write_zip(&zip_path, &[("theme-main/theme.toml", THEME.as_bytes())]);
        let dest_root = temp.path().join("themes");
        let staged = stage_zip(
            &zip_path,
            &temp.path().join("staging"),
            PackageKind::Theme,
            None,
            "0.1.0",
            "0.9.0",
        )
        .expect("暂存");
        commit(&staged, &dest_root).expect("首次提交");
        let staged = stage_zip(
            &zip_path,
            &temp.path().join("staging"),
            PackageKind::Theme,
            None,
            "0.1.0",
            "0.9.0",
        )
        .expect("再次暂存");
        let error = commit(&staged, &dest_root).expect_err("重复安装必须拒绝");
        assert!(error.to_string().contains("已存在"), "{error}");
    }
}
