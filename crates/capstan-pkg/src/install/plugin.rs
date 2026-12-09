//! 插件包安装，包含下载与本地暂存、两阶段权限确认、原子提交以及更新升级。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use capstan_plugin_api::{PermissionDelta, PermissionSet, PluginManifest};

use crate::digest::verify_sha256;
use crate::error::PkgError;
use crate::release::{fetch_expected_sha256, fetch_release_assets};
use crate::source::SourceRecord;
use crate::stage::{PackageSummary, StagedPackage, commit_with_source, stage_dir, stage_zip};
use crate::url::{PackageKind, ParsedSource, Provider, parse_source};

#[cfg(test)]
use crate::safe_zip::find_package_root;
#[cfg(test)]
use crate::url::RepoRef;

use super::check::ensure_no_downgrade;
use super::common::unique_suffix;
use super::download::{MAX_PLUGIN_DOWNLOAD_BYTES, download};

/// 插件安装完成后的摘要。
#[derive(Clone, Debug)]
pub struct InstalledPlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub path: PathBuf,
    pub permissions: PermissionSet,
}

/// 两阶段插件安装的「暂存等待确认」句柄，供 UI 渲染安装或升级确认卡，内容含来源、
/// 版本、SHA-256 指纹、权限列表与升级新增权限。用户取消时结构体被 `Drop` 且未调用
/// [`commit_prepared_plugin`]，暂存目录与临时压缩包会自动清理。
#[derive(Debug)]
pub struct PendingPluginInstall {
    pub id: String,
    pub name: String,
    pub version: String,
    pub sha256: String,
    pub sha256_verified: bool,
    pub source_url: String,
    pub permissions: PermissionSet,
    pub existing_version: Option<String>,
    pub permission_delta: Option<PermissionDelta>,
    pub(super) staged: StagedPackage,
    record: SourceRecord,
    temporary: Option<PathBuf>,
    committed: bool,
}

impl PendingPluginInstall {
    #[must_use]
    pub fn is_upgrade(&self) -> bool {
        self.existing_version.is_some()
    }

    /// 是否需要因为新增敏感权限或域名而在升级时二次弹窗确认。
    #[must_use]
    pub fn requires_permission_reconfirm(&self) -> bool {
        self.permission_delta
            .as_ref()
            .is_some_and(PermissionDelta::requires_confirmation)
    }
}

impl Drop for PendingPluginInstall {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.staged.staging_dir);
            if let Some(temporary) = &self.temporary {
                let _ = fs::remove_file(temporary);
            }
        }
    }
}

/// 两阶段安装的第一步，从仓库链接或 `.capstan-pkg` 直链下载、校验并暂存插件，
/// 返回等待确认权限卡的 [`PendingPluginInstall`]。仓库链接优先取 Release 预编译资产，
/// 未发布时直接提示而不在本机构建；升级时读取旧清单计算 [`PermissionDelta`]。
pub fn prepare_plugin_from_link(
    input: &str,
    plugins_root: &Path,
    host_api: &str,
    host_capstan: &str,
) -> Result<PendingPluginInstall, PkgError> {
    let parsed = parse_source(input)?;
    match &parsed {
        ParsedSource::Direct { url, kind } => {
            if *kind != PackageKind::Plugin {
                return Err(PkgError::UnknownKind(
                    "插件安装只接受 .capstan-pkg 直链或独立插件仓库链接".to_owned(),
                ));
            }
            prepare_plugin_from_download(
                input,
                url,
                Provider::Direct,
                None,
                None,
                None,
                plugins_root,
                host_api,
                host_capstan,
            )
        }
        ParsedSource::Repo(repo) => {
            let api_url = repo.release_api_url().ok_or_else(|| {
                PkgError::UnsupportedUrl(format!(
                    "平台 {} 不支持 Release 查询，请改用 .capstan-pkg 直链或本地包",
                    repo.provider.as_str()
                ))
            })?;
            prepare_plugin_from_release_api(
                input,
                &api_url,
                repo.provider,
                repo.subpath.as_deref(),
                plugins_root,
                host_api,
                host_capstan,
            )
        }
    }
}

/// 通过指定 Release API 地址拉取预编译 `.capstan-pkg`（含可选 `SHA256SUMS` 校验）并暂存。
/// 单独公开以便集成测试使用 `wiremock` 覆盖完整网络与校验流程。
pub fn prepare_plugin_from_release_api(
    source_input: &str,
    release_api_url: &str,
    provider: Provider,
    subpath: Option<&str>,
    plugins_root: &Path,
    host_api: &str,
    host_capstan: &str,
) -> Result<PendingPluginInstall, PkgError> {
    let assets = fetch_release_assets(release_api_url, provider, PackageKind::Plugin)?;
    let expected_sha = match &assets.checksum_url {
        Some(url) => fetch_expected_sha256(url, &assets.asset_name)?,
        None => None,
    };
    prepare_plugin_from_download(
        source_input,
        &assets.download_url,
        provider,
        assets.tag,
        subpath.map(ToOwned::to_owned),
        expected_sha.as_deref(),
        plugins_root,
        host_api,
        host_capstan,
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_plugin_from_download(
    source_input: &str,
    download_url: &str,
    provider: Provider,
    ref_spec: Option<String>,
    subpath: Option<String>,
    expected_sha256: Option<&str>,
    plugins_root: &Path,
    host_api: &str,
    host_capstan: &str,
) -> Result<PendingPluginInstall, PkgError> {
    let staging_root = plugins_root.join(".staging");
    for root in [plugins_root, staging_root.as_path()] {
        fs::create_dir_all(root).map_err(|source| PkgError::Io {
            path: root.to_path_buf(),
            source,
        })?;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let zip_path = staging_root.join(format!("plugin-{stamp}-{}.zip", unique_suffix()));
    if let Err(error) = download(download_url, &zip_path, MAX_PLUGIN_DOWNLOAD_BYTES) {
        let _ = fs::remove_file(&zip_path);
        return Err(error);
    }

    let sha256_verified = if let Some(expected) = expected_sha256 {
        if let Err(error) = verify_sha256(&zip_path, expected) {
            let _ = fs::remove_file(&zip_path);
            return Err(error);
        }
        true
    } else {
        false
    };

    let staged = match stage_zip(
        &zip_path,
        &staging_root,
        PackageKind::Plugin,
        subpath.as_deref(),
        host_api,
        host_capstan,
    ) {
        Ok(staged) => staged,
        Err(error) => {
            let _ = fs::remove_file(&zip_path);
            return Err(error);
        }
    };
    build_pending_plugin(
        staged,
        source_input,
        provider,
        ref_spec,
        subpath,
        sha256_verified,
        Some(zip_path),
        plugins_root,
        host_api,
        host_capstan,
    )
}

/// 两阶段安装的第一步，从本地目录、`.capstan-pkg` 或 `.zip` 暂存插件并计算升级权限 diff。
pub fn prepare_plugin_from_path(
    input: &str,
    plugins_root: &Path,
    host_api: &str,
    host_capstan: &str,
) -> Result<PendingPluginInstall, PkgError> {
    let path = PathBuf::from(input.trim());
    let metadata = fs::metadata(&path).map_err(|source| PkgError::Io {
        path: path.clone(),
        source,
    })?;
    let staging_root = plugins_root.join(".staging");
    fs::create_dir_all(&staging_root).map_err(|source| PkgError::Io {
        path: staging_root.clone(),
        source,
    })?;
    let staged = if metadata.is_dir() {
        stage_local_plugin_dir(&path, &staging_root, host_api, host_capstan)?
    } else {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default();
        if !matches!(extension, "capstan-pkg" | "zip") {
            return Err(PkgError::UnknownKind(format!(
                "本地插件必须是 .capstan-pkg 或 .zip：{}",
                path.display()
            )));
        }
        stage_zip(
            &path,
            &staging_root,
            PackageKind::Plugin,
            None,
            host_api,
            host_capstan,
        )?
    };
    build_pending_plugin(
        staged,
        input,
        Provider::Local,
        None,
        None,
        false,
        None,
        plugins_root,
        host_api,
        host_capstan,
    )
}

fn stage_local_plugin_dir(
    dir: &Path,
    staging_root: &Path,
    host_api: &str,
    host_capstan: &str,
) -> Result<StagedPackage, PkgError> {
    // 若用户选中的是插件仓库根目录（含 manifest.toml 但未在根目录放置编译后的 plugin.wasm），
    // 自动探测 `dist/*.capstan-pkg` 或 `dist/unpacked/`，避免误把整棵源码树当成包体导入。
    let manifest_path = dir.join("manifest.toml");
    let has_direct_entrypoint = manifest_path.is_file()
        && fs::read_to_string(&manifest_path)
            .ok()
            .and_then(|text| capstan_plugin_api::PluginManifest::parse(&text).ok())
            .is_some_and(|manifest| dir.join(&manifest.entrypoint).is_file());

    if !has_direct_entrypoint {
        let dist_dir = dir.join("dist");
        if let Some(pkg_zip) = find_first_plugin_archive(&dist_dir) {
            return stage_zip(
                &pkg_zip,
                staging_root,
                PackageKind::Plugin,
                None,
                host_api,
                host_capstan,
            );
        }
        let unpacked = dist_dir.join("unpacked");
        if unpacked.join("manifest.toml").is_file() {
            return stage_dir(
                &unpacked,
                staging_root,
                PackageKind::Plugin,
                None,
                host_api,
                host_capstan,
            );
        }
        if manifest_path.is_file() && dir.join("Cargo.toml").is_file() {
            return Err(PkgError::MissingRoot(format!(
                "已编译的 plugin.wasm 或 dist/*.capstan-pkg（{} 是插件源码目录）",
                dir.display()
            )));
        }
    }

    stage_dir(
        dir,
        staging_root,
        PackageKind::Plugin,
        None,
        host_api,
        host_capstan,
    )
}

fn find_first_plugin_archive(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut matches: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("capstan-pkg"))
        })
        .collect();
    matches.sort();
    matches
        .into_iter()
        .max_by_key(|path| crate::version_key(path))
}

#[allow(clippy::too_many_arguments)]
fn build_pending_plugin(
    staged: StagedPackage,
    source_input: &str,
    provider: Provider,
    ref_spec: Option<String>,
    subpath: Option<String>,
    sha256_verified: bool,
    temporary: Option<PathBuf>,
    plugins_root: &Path,
    _host_api: &str,
    _host_capstan: &str,
) -> Result<PendingPluginInstall, PkgError> {
    let (id, name, version, permissions) = plugin_summary(&staged.summary)?;
    let (existing_version, permission_delta) =
        inspect_existing_plugin(&plugins_root.join(&id), &permissions);
    let record = SourceRecord {
        schema_version: 1,
        package_id: id.clone(),
        kind: PackageKind::Plugin,
        repo_url: source_input.to_owned(),
        provider,
        ref_spec,
        subpath,
        version: version.clone(),
        sha256: staged.sha256.clone(),
        installed_at_unix: SourceRecord::now_unix(),
        permissions: permissions
            .iter()
            .map(|permission| permission.to_string())
            .collect(),
    };
    Ok(PendingPluginInstall {
        id,
        name,
        version,
        sha256: staged.sha256.clone(),
        sha256_verified,
        source_url: source_input.to_owned(),
        permissions,
        existing_version,
        permission_delta,
        staged,
        record,
        temporary,
        committed: false,
    })
}

pub(super) fn inspect_existing_plugin(
    existing_dir: &Path,
    new_permissions: &PermissionSet,
) -> (Option<String>, Option<PermissionDelta>) {
    let manifest_path = existing_dir.join("manifest.toml");
    let Ok(source) = fs::read_to_string(&manifest_path) else {
        return (None, None);
    };
    let Ok(manifest) = PluginManifest::parse(&source) else {
        return (None, None);
    };
    let version = manifest.version.to_string();
    // 权限比较只依赖旧清单声明的权限，不做宿主与 API 版本校验：
    // 旧插件即使与当前宿主版本不兼容，也要能展示升级时的权限差异。
    let delta = PermissionSet::from_spec(&manifest.permissions)
        .ok()
        .map(|old_permissions| new_permissions.delta_from(&old_permissions));
    (Some(version), delta)
}

/// 两阶段安装的第二步，用户确认权限卡后原子提交到 `plugins/<id>/`，升级失败自动回滚。
pub fn commit_prepared_plugin(
    mut pending: PendingPluginInstall,
    plugins_root: &Path,
) -> Result<InstalledPlugin, PkgError> {
    let path = finish_plugin_install(
        &pending.staged,
        plugins_root,
        &pending.record,
        pending.temporary.as_deref(),
    )?;
    pending.committed = true;
    Ok(InstalledPlugin {
        id: pending.id.clone(),
        name: pending.name.clone(),
        version: pending.version.clone(),
        path,
        permissions: pending.permissions.clone(),
    })
}

pub(super) fn read_installed_plugin_id(plugin_dir: &Path) -> Option<String> {
    let source = fs::read_to_string(plugin_dir.join("manifest.toml")).ok()?;
    let manifest = PluginManifest::parse(&source).ok()?;
    Some(manifest.id.as_str().to_owned())
}

/// 从仓库链接或 `.capstan-pkg` 直链直接安装插件（一步式封装，暂存后立即提交）。
pub fn install_plugin_from_link(
    input: &str,
    plugins_root: &Path,
    host_api: &str,
    host_capstan: &str,
) -> Result<InstalledPlugin, PkgError> {
    let pending = prepare_plugin_from_link(input, plugins_root, host_api, host_capstan)?;
    commit_prepared_plugin(pending, plugins_root)
}

/// 从本地目录、`.capstan-pkg` 或 `.zip` 直接安装插件（一步式封装，暂存后立即提交）。
pub fn install_plugin_from_path(
    input: &str,
    plugins_root: &Path,
    host_api: &str,
    host_capstan: &str,
) -> Result<InstalledPlugin, PkgError> {
    let pending = prepare_plugin_from_path(input, plugins_root, host_api, host_capstan)?;
    commit_prepared_plugin(pending, plugins_root)
}

fn plugin_summary(
    summary: &PackageSummary,
) -> Result<(String, String, String, PermissionSet), PkgError> {
    match summary {
        PackageSummary::Plugin {
            id,
            name,
            version,
            permissions,
        } => Ok((
            id.as_str().to_owned(),
            name.clone(),
            version.clone(),
            permissions.clone(),
        )),
        PackageSummary::Theme { .. } => Err(PkgError::UnknownKind(
            "链接指向主题包，不能按插件安装".to_owned(),
        )),
    }
}

/// 仓库归档里没有 `capstan-repo.toml` 时按单插件安装，在解压树里找包根并提交。
/// 仅测试使用，生产安装必须走 [`prepare_plugin_from_link`] 的两阶段权限确认。
#[cfg(test)]
pub(super) fn install_single_plugin_from_tree(
    extracted: &Path,
    plugins_root: &Path,
    repo: &RepoRef,
    repo_url: &str,
    ref_spec: Option<String>,
    host_api: &str,
    host_capstan: &str,
) -> Result<InstalledPlugin, PkgError> {
    let root = find_package_root(extracted, repo.subpath.as_deref(), "manifest.toml")?;
    let staged = stage_local_plugin_dir(
        &root,
        &plugins_root.join(".staging"),
        host_api,
        host_capstan,
    )?;
    commit_staged_plugin(
        &staged,
        plugins_root,
        repo.provider,
        repo_url,
        ref_spec,
        repo.subpath.clone(),
    )
}

/// 把已验收的暂存插件提交进 `plugins/<id>/` 并写入来源信息。
/// 仅测试使用，生产安装统一走 [`commit_prepared_plugin`] 的两阶段流程。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn commit_staged_plugin(
    staged: &StagedPackage,
    plugins_root: &Path,
    provider: Provider,
    repo_url: &str,
    ref_spec: Option<String>,
    subpath: Option<String>,
) -> Result<InstalledPlugin, PkgError> {
    let (id, name, version, permissions) = plugin_summary(&staged.summary)?;
    let record = SourceRecord {
        schema_version: 1,
        package_id: id.clone(),
        kind: PackageKind::Plugin,
        repo_url: repo_url.to_owned(),
        provider,
        ref_spec,
        subpath,
        version: version.clone(),
        sha256: staged.sha256.clone(),
        installed_at_unix: SourceRecord::now_unix(),
        permissions: permissions
            .iter()
            .map(|permission| permission.to_string())
            .collect(),
    };
    let path = finish_plugin_install(staged, plugins_root, &record, None)?;
    Ok(InstalledPlugin {
        id,
        name,
        version,
        path,
        permissions,
    })
}

fn finish_plugin_install(
    staged: &StagedPackage,
    plugins_root: &Path,
    record: &SourceRecord,
    temporary: Option<&Path>,
) -> Result<PathBuf, PkgError> {
    let id = staged.summary.id().to_owned();
    let dest = plugins_root.join(&id);
    ensure_no_downgrade(&dest, record.provider, staged.summary.version())?;
    let backup = if dest.exists() {
        // 备份名带进程内唯一后缀，避免两个并发安装共用同一个 `.bak` 目录互相删除对方备份。
        let backup = plugins_root.join(format!(".{id}.bak-{}", unique_suffix()));
        fs::rename(&dest, &backup).map_err(|source| PkgError::Io {
            path: dest.clone(),
            source,
        })?;
        Some(backup)
    } else {
        None
    };
    let result = commit_with_source(staged, plugins_root, record);
    if let Some(temporary) = temporary {
        let _ = fs::remove_file(temporary);
    }
    match result {
        Ok(path) => {
            if let Some(backup) = backup {
                let _ = fs::remove_dir_all(backup);
            }
            Ok(path)
        }
        Err(error) => {
            if let Some(backup) = backup {
                let _ = fs::rename(backup, &dest);
            }
            Err(error)
        }
    }
}
