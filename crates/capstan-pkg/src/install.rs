//! 主题包安装。从仓库链接或包直链下载 ZIP，经统一的安全解压与验收后原子替换到
//! 用户数据目录的 `themes/`；网络层只在这里使用阻塞 `reqwest`，调用方应放到后台线程。
//! 更新时旧目录先改名为 `.bak`，提交成功后再删备份，失败则恢复，不会弄丢已安装主题。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use capstan_net_guard::DeadlineReader;

use crate::digest::verify_sha256;
use crate::error::PkgError;
use crate::index::RepoIndex;
use crate::release::{fetch_expected_sha256, fetch_release_assets};
use crate::safe_zip::{ExtractLimits, extract_zip, find_package_root};
use crate::source::SourceRecord;
use crate::stage::{StagedPackage, commit_with_source, stage_dir, stage_zip};
use crate::url::{PackageKind, ParsedSource, Provider, RepoRef, parse_source};
use capstan_plugin_api::{PermissionDelta, PermissionSet, PluginManifest};

/// 进程内递增序号，与 PID 一起拼进临时目录/文件名，避免同一纳秒内的并发安装互相覆盖。
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_suffix() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// 主题包下载体积上限。
pub const MAX_THEME_DOWNLOAD_BYTES: u64 = 32 * 1024 * 1024;

/// 单次包下载的总截止时间。客户端 `.timeout()` 只限制单次 `read()`，
/// 服务端慢速滴流仍可无限占用安装线程，这里再控总时长。
const PACKAGE_DOWNLOAD_DEADLINE: Duration = Duration::from_secs(300);
/// 插件包下载体积上限。
pub const MAX_PLUGIN_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// 安装完成后的摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledTheme {
    pub id: String,
    pub version: String,
    pub path: PathBuf,
}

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
    staged: StagedPackage,
    record: SourceRecord,
    temporary: Option<PathBuf>,
    committed: bool,
}

impl PendingPluginInstall {
    #[must_use]
    pub fn is_upgrade(&self) -> bool {
        self.existing_version.is_some()
    }

    /// 是否需要因为新增敏感权限/域名而在升级时二次弹窗确认。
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

/// 检查插件更新的结果。
#[derive(Debug)]
pub enum PluginUpdateCheck {
    UpToDate { version: String },
    Available(Box<PendingPluginInstall>),
}

/// 从用户粘贴的链接安装或更新主题包。支持仓库主页、Tag、Release、Monorepo 子目录
/// 与 `.capstan-theme` 直链；仓库链接优先用源码归档 ZIP，无需 Release 资产，
/// 找不到 `main` 时自动尝试 `master`。
pub fn install_theme_from_link(
    input: &str,
    themes_root: &Path,
) -> Result<InstalledTheme, PkgError> {
    let parsed = parse_source(input)?;
    let (provider, ref_spec, subpath, download_urls) = match &parsed {
        ParsedSource::Direct { url, kind } => {
            if *kind != PackageKind::Theme {
                return Err(PkgError::UnknownKind(
                    "插件包安装要等插件宿主上线；当前只支持 .capstan-theme".to_owned(),
                ));
            }
            (Provider::Direct, None, None, vec![url.clone()])
        }
        ParsedSource::Repo(repo) => {
            let mut urls = Vec::new();
            let mut resolved_ref = repo.git_ref.clone().or_else(|| repo.release_tag.clone());
            // 主题包优先尝试 Release 的 `.capstan-theme` 资产；无 Release 时自动回退分支源码归档。
            if repo.subpath.is_none()
                && repo.git_ref.is_none()
                && let Some(api_url) = repo.release_api_url()
                && let Ok(assets) =
                    fetch_release_assets(&api_url, repo.provider, PackageKind::Theme)
            {
                urls.push(assets.download_url);
                if resolved_ref.is_none() {
                    resolved_ref = assets.tag;
                }
            }
            let refs: Vec<String> = match (&repo.git_ref, &repo.release_tag) {
                (Some(reference), _) | (_, Some(reference)) => vec![reference.clone()],
                _ => vec!["main".to_owned(), "master".to_owned()],
            };
            urls.extend(refs.iter().map(|reference| repo.archive_url(reference)));
            (repo.provider, resolved_ref, repo.subpath.clone(), urls)
        }
    };

    fs::create_dir_all(themes_root).map_err(|source| PkgError::Io {
        path: themes_root.to_path_buf(),
        source,
    })?;
    let staging_root = themes_root.join(".staging");
    fs::create_dir_all(&staging_root).map_err(|source| PkgError::Io {
        path: staging_root.clone(),
        source,
    })?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let zip_path = staging_root.join(format!("download-{stamp}-{}.zip", unique_suffix()));

    let mut last_error = None;
    for url in download_urls {
        match download(&url, &zip_path, MAX_THEME_DOWNLOAD_BYTES) {
            Ok(()) => {
                last_error = None;
                break;
            }
            Err(error) => last_error = Some(error),
        }
    }
    if let Some(error) = last_error {
        let _ = fs::remove_file(&zip_path);
        return Err(error);
    }

    let staged = match stage_zip(
        &zip_path,
        &staging_root,
        PackageKind::Theme,
        subpath.as_deref(),
        "0.1.0",
        capstan_theme::THEME_HOST_COMPAT,
    ) {
        Ok(staged) => staged,
        Err(error) => {
            // 暂存失败时下载的 ZIP 还留在 `.staging/`，不删就会在反复重试里越堆越多。
            let _ = fs::remove_file(&zip_path);
            return Err(error);
        }
    };
    let record = SourceRecord {
        schema_version: 1,
        package_id: staged.summary.id().to_owned(),
        kind: PackageKind::Theme,
        repo_url: input.to_owned(),
        provider,
        ref_spec,
        subpath,
        version: staged.summary.version().to_owned(),
        sha256: staged.sha256.clone(),
        installed_at_unix: SourceRecord::now_unix(),
        permissions: Vec::new(),
    };
    finish_install(&staged, themes_root, &record, Some(&zip_path))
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

/// 两阶段安装（第一步）：从本地目录、`.capstan-pkg` 或 `.zip` 暂存插件并计算升级权限 diff。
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
    // 文件名形如 `name-0.2.2.capstan-pkg`；按版本号降序选最新，而不是字典序把 v0.1.0 装回去。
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

fn inspect_existing_plugin(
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
    // 权限比较只依赖旧清单声明的权限，不做宿主/API 版本校验：
    // 旧插件即使与当前宿主版本不兼容，也要能展示升级时的权限差异。
    let delta = PermissionSet::from_spec(&manifest.permissions)
        .ok()
        .map(|old_permissions| new_permissions.delta_from(&old_permissions));
    (Some(version), delta)
}

/// 两阶段安装（第二步）：用户确认权限卡后原子提交到 `plugins/<id>/`（升级失败自动回滚）。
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

/// 读取已安装插件旁的 `source.json`，检查远端是否有新版本或新包摘要；若有则返回待确认的暂存包。
pub fn check_and_prepare_plugin_update(
    plugin_dir: &Path,
    plugins_root: &Path,
    host_api: &str,
    host_capstan: &str,
) -> Result<PluginUpdateCheck, PkgError> {
    let record = SourceRecord::load(plugin_dir)?.ok_or_else(|| {
        PkgError::MissingRoot("该插件缺少 source.json 溯源记录，无法自动检查更新".to_owned())
    })?;
    if record.provider == Provider::Local {
        return Err(PkgError::UnsupportedUrl(
            "本地导入的插件没有远端仓库地址，请重新选择本地新包覆盖安装".to_owned(),
        ));
    }
    let installed_id = read_installed_plugin_id(plugin_dir);
    let pending = prepare_plugin_from_link(&record.repo_url, plugins_root, host_api, host_capstan)?;
    finalize_plugin_update_check(&record, installed_id.as_deref(), pending)
}

fn read_installed_plugin_id(plugin_dir: &Path) -> Option<String> {
    let source = fs::read_to_string(plugin_dir.join("manifest.toml")).ok()?;
    let manifest = PluginManifest::parse(&source).ok()?;
    Some(manifest.id.as_str().to_owned())
}

fn finalize_plugin_update_check(
    record: &SourceRecord,
    installed_id: Option<&str>,
    pending: PendingPluginInstall,
) -> Result<PluginUpdateCheck, PkgError> {
    // 优先校验已安装目录清单里的真实插件 ID，防止被篡改的 source.json 或劫持的远端包跨目录覆盖其他插件。
    let expected_id = installed_id.unwrap_or(record.package_id.as_str());
    if record.package_id != expected_id {
        return Err(PkgError::PackageIdMismatch {
            expected: expected_id.to_owned(),
            actual: record.package_id.clone(),
        });
    }
    if pending.id != expected_id {
        return Err(PkgError::PackageIdMismatch {
            expected: expected_id.to_owned(),
            actual: pending.id.clone(),
        });
    }
    if pending.version == record.version && pending.sha256.eq_ignore_ascii_case(&record.sha256) {
        let version = pending.version.clone();
        drop(pending);
        return Ok(PluginUpdateCheck::UpToDate { version });
    }
    Ok(PluginUpdateCheck::Available(Box::new(pending)))
}

/// 从仓库链接或 `.capstan-pkg` 直链直接安装插件（一步式封装：暂存后立即提交）。
pub fn install_plugin_from_link(
    input: &str,
    plugins_root: &Path,
    host_api: &str,
    host_capstan: &str,
) -> Result<InstalledPlugin, PkgError> {
    let pending = prepare_plugin_from_link(input, plugins_root, host_api, host_capstan)?;
    commit_prepared_plugin(pending, plugins_root)
}

/// 从本地目录、`.capstan-pkg` 或 `.zip` 直接安装插件（一步式封装：暂存后立即提交）。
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
    summary: &crate::stage::PackageSummary,
) -> Result<(String, String, String, PermissionSet), PkgError> {
    match summary {
        crate::stage::PackageSummary::Plugin {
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
        crate::stage::PackageSummary::Theme { .. } => Err(PkgError::UnknownKind(
            "链接指向主题包，不能按插件安装".to_owned(),
        )),
    }
}

/// 仓库归档里没有 `capstan-repo.toml` 时按单插件安装：在解压树里找包根并提交。
/// 仅测试使用：生产安装必须走 [`prepare_plugin_from_link`] 的两阶段权限确认。
#[cfg(test)]
fn install_single_plugin_from_tree(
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
/// 仅测试使用：生产安装统一走 [`commit_prepared_plugin`] 的两阶段流程。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn commit_staged_plugin(
    staged: &crate::stage::StagedPackage,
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
    staged: &crate::stage::StagedPackage,
    plugins_root: &Path,
    record: &SourceRecord,
    temporary: Option<&Path>,
) -> Result<PathBuf, PkgError> {
    let id = staged.summary.id().to_owned();
    let dest = plugins_root.join(&id);
    let backup = if dest.exists() {
        let backup = plugins_root.join(format!(".{id}.bak"));
        let _ = fs::remove_dir_all(&backup);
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

/// 从仓库链接安装仓库内声明的全部主题包。根目录有 `capstan-repo.toml` 时，
/// 按索引批量安装 `kind = "theme"` 条目；没有索引时退回单包安装，
/// 行为与 [`install_theme_from_link`] 一致。
pub fn install_themes_from_link(
    input: &str,
    themes_root: &Path,
) -> Result<Vec<InstalledTheme>, PkgError> {
    let parsed = parse_source(input)?;
    let ParsedSource::Repo(repo) = &parsed else {
        return install_theme_from_link(input, themes_root).map(|theme| vec![theme]);
    };

    let refs: Vec<String> = match (&repo.git_ref, &repo.release_tag) {
        (Some(reference), _) | (_, Some(reference)) => vec![reference.clone()],
        _ => vec!["main".to_owned(), "master".to_owned()],
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let work = std::env::temp_dir().join(format!("capstan-repo-{stamp}-{}", unique_suffix()));
    fs::create_dir_all(&work).map_err(|source| PkgError::Io {
        path: work.clone(),
        source,
    })?;
    let zip_path = work.join("repo.zip");

    let mut last_error = None;
    for reference in refs {
        match download(
            &repo.archive_url(&reference),
            &zip_path,
            MAX_THEME_DOWNLOAD_BYTES,
        ) {
            Ok(()) => {
                last_error = None;
                break;
            }
            Err(error) => last_error = Some(error),
        }
    }
    if let Some(error) = last_error {
        let _ = fs::remove_dir_all(&work);
        return Err(error);
    }

    let extracted = work.join("repo");
    let result = (|| {
        extract_zip(
            &zip_path,
            &extracted,
            &ExtractLimits::for_kind(PackageKind::Theme),
        )?;
        install_themes_from_extracted_tree(&extracted, repo, input, themes_root)
    })();
    let _ = fs::remove_dir_all(&work);
    result
}

fn normalize_repo_subpath(raw: &str) -> String {
    raw.trim().replace('\\', "/").trim_matches('/').to_owned()
}

fn entry_matches_subpath(entry_path: &str, subpath: &str) -> bool {
    let entry = normalize_repo_subpath(entry_path);
    let target = normalize_repo_subpath(subpath);
    if target.is_empty() {
        return true;
    }
    entry == target
        || entry
            .strip_prefix(&target)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn install_themes_from_extracted_tree(
    extracted: &Path,
    repo: &RepoRef,
    input: &str,
    themes_root: &Path,
) -> Result<Vec<InstalledTheme>, PkgError> {
    let reference = repo.git_ref.clone().or_else(|| repo.release_tag.clone());
    if let Some(index_path) = find_named(extracted, "capstan-repo.toml", 0) {
        let source = fs::read_to_string(&index_path).map_err(|source| PkgError::Io {
            path: index_path.clone(),
            source,
        })?;
        let index = RepoIndex::parse(&source)?;
        let matching_entries: Vec<_> = index
            .packages
            .iter()
            .filter(|entry| entry.kind == PackageKind::Theme)
            .filter(|entry| {
                repo.subpath
                    .as_deref()
                    .is_none_or(|subpath| entry_matches_subpath(&entry.path, subpath))
            })
            .collect();
        if !matching_entries.is_empty() {
            let mut installed = Vec::new();
            for entry in matching_entries {
                let root = find_package_root(extracted, Some(&entry.path), "theme.toml")?;
                installed.push(install_dir(
                    &root,
                    themes_root,
                    repo.provider,
                    input,
                    reference.clone(),
                    Some(entry.path.clone()),
                )?);
            }
            return Ok(installed);
        }
        // 未指定子目录且索引里没有任何主题包时直接报错；指定了子目录但索引未收录时，
        // 回退按单包路径查找该子目录（若子目录无效则由 find_package_root 报错）。
        if repo.subpath.is_none() {
            return Err(PkgError::MissingRoot("仓库索引里没有主题包".to_owned()));
        }
    }
    let root = find_package_root(extracted, repo.subpath.as_deref(), "theme.toml")?;
    Ok(vec![install_dir(
        &root,
        themes_root,
        repo.provider,
        input,
        reference,
        repo.subpath.clone(),
    )?])
}

fn find_named(root: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    if depth > 4 {
        return None;
    }
    let candidate = root.join(name);
    if candidate.is_file() {
        return Some(candidate);
    }
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let dir_name = entry.file_name();
        if dir_name.to_string_lossy().starts_with('.') {
            continue;
        }
        if let Some(found) = find_named(&entry.path(), name, depth + 1) {
            return Some(found);
        }
    }
    None
}

/// 从本地目录或 `.capstan-theme` / `.zip` 文件安装。
/// 目录会先复制进隔离暂存区，失败不会动原目录。
pub fn install_theme_from_path(
    input: &str,
    themes_root: &Path,
) -> Result<InstalledTheme, PkgError> {
    let path = PathBuf::from(input.trim());
    install_dir(&path, themes_root, Provider::Local, input, None, None)
}

/// 安装一个已落地的目录，并写入来源信息。
fn install_dir(
    path: &Path,
    themes_root: &Path,
    provider: Provider,
    repo_url: &str,
    ref_spec: Option<String>,
    subpath: Option<String>,
) -> Result<InstalledTheme, PkgError> {
    let metadata = fs::metadata(path).map_err(|source| PkgError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    fs::create_dir_all(themes_root).map_err(|source| PkgError::Io {
        path: themes_root.to_path_buf(),
        source,
    })?;
    let staging_root = themes_root.join(".staging");
    fs::create_dir_all(&staging_root).map_err(|source| PkgError::Io {
        path: staging_root.clone(),
        source,
    })?;
    let staged = if metadata.is_dir() {
        stage_dir(
            path,
            &staging_root,
            PackageKind::Theme,
            subpath.as_deref(),
            "0.1.0",
            capstan_theme::THEME_HOST_COMPAT,
        )?
    } else {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default();
        if !matches!(extension, "capstan-theme" | "zip") {
            return Err(PkgError::UnknownKind(format!(
                "本地文件必须是 .capstan-theme 或 .zip：{}",
                path.display()
            )));
        }
        stage_zip(
            path,
            &staging_root,
            PackageKind::Theme,
            subpath.as_deref(),
            "0.1.0",
            capstan_theme::THEME_HOST_COMPAT,
        )?
    };
    let record = SourceRecord {
        schema_version: 1,
        package_id: staged.summary.id().to_owned(),
        kind: PackageKind::Theme,
        repo_url: repo_url.to_owned(),
        provider,
        ref_spec,
        subpath,
        version: staged.summary.version().to_owned(),
        sha256: staged.sha256.clone(),
        installed_at_unix: SourceRecord::now_unix(),
        permissions: Vec::new(),
    };
    finish_install(&staged, themes_root, &record, None)
}

fn finish_install(
    staged: &crate::stage::StagedPackage,
    themes_root: &Path,
    record: &SourceRecord,
    temporary: Option<&Path>,
) -> Result<InstalledTheme, PkgError> {
    let id = staged.summary.id().to_owned();
    let version = staged.summary.version().to_owned();
    let dest = themes_root.join(&id);
    let backup = if dest.exists() {
        let backup = themes_root.join(format!(".{id}.bak"));
        let _ = fs::remove_dir_all(&backup);
        fs::rename(&dest, &backup).map_err(|source| PkgError::Io {
            path: dest.clone(),
            source,
        })?;
        Some(backup)
    } else {
        None
    };

    let result = commit_with_source(staged, themes_root, record);
    if let Some(temporary) = temporary {
        let _ = fs::remove_file(temporary);
    }
    match result {
        Ok(path) => {
            if let Some(backup) = backup {
                let _ = fs::remove_dir_all(backup);
            }
            Ok(InstalledTheme { id, version, path })
        }
        Err(error) => {
            if let Some(backup) = backup {
                let _ = fs::rename(backup, &dest);
            }
            Err(error)
        }
    }
}

/// 下载到本地文件，超过上限立即中止，避免大文件或无限流占满磁盘。
pub fn download(url: &str, dest: &Path, max_bytes: u64) -> Result<(), PkgError> {
    // 仓库 Release JSON 里的下载地址不可信，首跳也要过与重定向相同的校验。
    let url = crate::parse_download_url(url, cfg!(test))?;
    let client = crate::http_client()?;
    let mut response = client
        .get(url.as_str())
        .send()
        .map_err(|error| PkgError::Network(error.to_string()))?;
    if !response.status().is_success() {
        return Err(PkgError::Network(format!(
            "{url} 返回 HTTP {}",
            response.status()
        )));
    }
    let mut file = fs::File::create(dest).map_err(|source| PkgError::Io {
        path: dest.to_path_buf(),
        source,
    })?;
    let mut reader = DeadlineReader::with_timeout(
        response.by_ref().take(max_bytes + 1),
        PACKAGE_DOWNLOAD_DEADLINE,
    );
    let copied = std::io::copy(&mut reader, &mut file).map_err(|source| PkgError::Io {
        path: dest.to_path_buf(),
        source,
    })?;
    if copied > max_bytes {
        let _ = fs::remove_file(dest);
        return Err(PkgError::ZipLimit(format!("下载超过 {max_bytes} 字节上限")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{
        MAX_THEME_DOWNLOAD_BYTES, download, inspect_existing_plugin, install_plugin_from_path,
        install_theme_from_path,
    };
    use crate::error::PkgError;
    use crate::source::SourceRecord;
    use capstan_plugin_api::{PermissionSet, PermissionSpec};

    #[test]
    fn permission_delta_survives_an_incompatible_old_manifest() {
        let temp = tempfile::tempdir().expect("临时目录");
        let dir = temp.path().join("com.example.old");
        fs::create_dir_all(&dir).expect("目录");
        fs::write(
            dir.join("manifest.toml"),
            r#"
schema_version = 1
id = "com.example.old"
name = "Old"
version = "1.0.0"
min_capstan_version = "9.0.0"
entrypoint = "plugin.wasm"

[permissions]
storage = true
"#,
        )
        .expect("清单");
        let new_permissions = PermissionSet::from_spec(&PermissionSpec {
            storage: true,
            secrets: true,
            ..PermissionSpec::default()
        })
        .expect("新权限");
        let (version, delta) = inspect_existing_plugin(&dir, &new_permissions);
        assert_eq!(version.as_deref(), Some("1.0.0"));
        assert!(
            delta.is_some_and(|delta| delta.requires_confirmation()),
            "旧清单宿主版本不兼容也必须能算出新增权限"
        );
    }

    const THEME: &str = r##"
schema_version = 1
id = "test.local"
name = "Local"
version = "1.0.0"

[palettes.light]
signal = "#335eea"
"##;

    const PLUGIN: &str = r#"
schema_version = 1
id = "com.example.test"
name = "Test Plugin"
version = "1.0.0"
api_version = "0.1.0"
entrypoint = "plugin.wasm"

[permissions]
network = ["api.example.com"]
storage = true
"#;

    #[test]
    fn installs_and_upgrades_a_plugin_directory_with_permission_metadata() {
        let temp = tempfile::tempdir().expect("临时目录");
        let source = temp.path().join("my-plugin");
        fs::create_dir_all(&source).expect("建源目录");
        fs::write(source.join("manifest.toml"), PLUGIN).expect("写清单");
        fs::write(source.join("plugin.wasm"), b"\0asm").expect("写入口");
        let plugins = temp.path().join("plugins");

        let installed =
            install_plugin_from_path(source.to_str().expect("路径"), &plugins, "0.1.0", "0.9.0")
                .expect("插件应能安装");
        assert_eq!(installed.id, "com.example.test");
        assert_eq!(installed.name, "Test Plugin");
        assert!(installed.permissions.allows_host("api.example.com"));
        assert!(installed.path.join("source.json").is_file());
        let record = SourceRecord::load(&installed.path)
            .expect("读取来源")
            .expect("应有 source.json");
        assert_eq!(record.kind, crate::url::PackageKind::Plugin);
        assert!(
            record
                .permissions
                .iter()
                .any(|p| p == "network(*.api.example.com)" || p.contains("network"))
        );

        fs::write(
            source.join("manifest.toml"),
            PLUGIN.replace("version = \"1.0.0\"", "version = \"1.1.0\""),
        )
        .expect("改版本");
        let updated =
            install_plugin_from_path(source.to_str().expect("路径"), &plugins, "0.1.0", "0.9.0")
                .expect("重复安装应视为升级");
        assert_eq!(updated.version, "1.1.0");
        assert!(!plugins.join(".com.example.test.bak").exists());
    }

    #[test]
    fn rejects_a_bad_scheme_without_panicking() {
        let temp = tempfile::tempdir().expect("临时目录");
        let error = download(
            "not-a-url",
            &temp.path().join("x.zip"),
            MAX_THEME_DOWNLOAD_BYTES,
        )
        .expect_err("非法 URL 必须报错");
        assert!(matches!(error, PkgError::Network(_)), "{error}");
    }

    #[test]
    fn installs_and_updates_a_local_directory() {
        let temp = tempfile::tempdir().expect("临时目录");
        let source = temp.path().join("my-theme");
        fs::create_dir_all(&source).expect("建源目录");
        fs::write(source.join("theme.toml"), THEME).expect("写清单");
        fs::create_dir_all(source.join("assets")).expect("建资产目录");
        fs::write(source.join("assets/bg.png"), b"png").expect("写资产");
        let themes = temp.path().join("themes");

        let installed = install_theme_from_path(source.to_str().expect("路径"), &themes)
            .expect("本地目录应能安装");
        assert_eq!(installed.id, "test.local");
        assert!(installed.path.join("theme.toml").is_file());
        assert!(
            installed.path.join("assets/bg.png").is_file(),
            "嵌套资产目录必须原样复制"
        );
        let record = SourceRecord::load(&installed.path)
            .expect("读取来源")
            .expect("应有 source.json");
        assert_eq!(record.provider, crate::url::Provider::Local);

        fs::write(
            source.join("theme.toml"),
            THEME.replace("version = \"1.0.0\"", "version = \"1.1.0\""),
        )
        .expect("改版本");
        let updated = install_theme_from_path(source.to_str().expect("路径"), &themes)
            .expect("重复安装应视为升级");
        assert_eq!(updated.version, "1.1.0");
        assert!(updated.path.join("theme.toml").is_file());
        assert!(
            !themes.join(".test.local.bak").exists(),
            "升级成功后备份目录不能残留"
        );
    }

    fn build_plugin_zip_bytes(manifest: &str) -> Vec<u8> {
        use std::io::{Cursor, Write};
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer
                .start_file("manifest.toml", options)
                .expect("manifest");
            writer.write_all(manifest.as_bytes()).expect("write");
            writer.start_file("plugin.wasm", options).expect("wasm");
            writer.write_all(b"\0asm").expect("write");
            writer.finish().expect("finish");
        }
        cursor.into_inner()
    }

    #[tokio::test]
    async fn release_api_downloads_verifies_sha256sums_and_computes_upgrade_permission_delta() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let v1_bytes = build_plugin_zip_bytes(PLUGIN);
        let v1_sha = crate::digest::sha256_bytes(&v1_bytes);
        let v1_sums = format!("{v1_sha}  demo.capstan-pkg\n");

        let release_v1 = serde_json::json!({
            "tag_name": "v1.0.0",
            "assets": [
                {
                    "name": "demo.capstan-pkg",
                    "browser_download_url": format!("{}/downloads/v1/demo.capstan-pkg", server.uri()),
                },
                {
                    "name": "SHA256SUMS",
                    "browser_download_url": format!("{}/downloads/v1/SHA256SUMS", server.uri()),
                }
            ]
        });

        Mock::given(method("GET"))
            .and(path("/api/v1/release"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_v1))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/downloads/v1/demo.capstan-pkg"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(v1_bytes))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/downloads/v1/SHA256SUMS"))
            .respond_with(ResponseTemplate::new(200).set_body_string(v1_sums))
            .mount(&server)
            .await;

        let temp = tempfile::tempdir().expect("临时目录");
        let plugins = temp.path().join("plugins");
        let api_v1 = format!("{}/api/v1/release", server.uri());
        let plugins_for_v1 = plugins.clone();
        let pending_v1 = tokio::task::spawn_blocking(move || {
            super::prepare_plugin_from_release_api(
                "https://github.com/example/demo",
                &api_v1,
                crate::url::Provider::GitHub,
                None,
                &plugins_for_v1,
                "0.1.0",
                "0.9.0",
            )
        })
        .await
        .expect("join")
        .expect("v1 应通过 SHA256SUMS 校验并暂存");
        assert!(pending_v1.sha256_verified);
        assert!(!pending_v1.is_upgrade());
        super::commit_prepared_plugin(pending_v1, &plugins).expect("提交 v1");

        // v2 新增 secrets 与新域名，必须触发 permission_delta.requires_confirmation()
        let plugin_v2 = r#"
schema_version = 1
id = "com.example.test"
name = "Test Plugin"
version = "1.1.0"
api_version = "0.1.0"
entrypoint = "plugin.wasm"

[permissions]
network = ["api.example.com", "cdn.example.com"]
storage = true
secrets = true
"#;
        let v2_bytes = build_plugin_zip_bytes(plugin_v2);
        let release_v2 = serde_json::json!({
            "tag_name": "v1.1.0",
            "assets": [
                {
                    "name": "demo.capstan-pkg",
                    "browser_download_url": format!("{}/downloads/v2/demo.capstan-pkg", server.uri()),
                }
            ]
        });
        Mock::given(method("GET"))
            .and(path("/api/v2/release"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_v2))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/downloads/v2/demo.capstan-pkg"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(v2_bytes))
            .mount(&server)
            .await;

        let api_v2 = format!("{}/api/v2/release", server.uri());
        let plugins_for_v2 = plugins.clone();
        let pending_v2 = tokio::task::spawn_blocking(move || {
            super::prepare_plugin_from_release_api(
                "https://github.com/example/demo",
                &api_v2,
                crate::url::Provider::GitHub,
                None,
                &plugins_for_v2,
                "0.1.0",
                "0.9.0",
            )
        })
        .await
        .expect("join")
        .expect("v2 暂存");
        assert_eq!(pending_v2.existing_version.as_deref(), Some("1.0.0"));
        assert!(pending_v2.requires_permission_reconfirm());
        // 模拟用户取消确认：Drop 必须清理暂存目录
        let staged_dir = pending_v2.staged.staging_dir.clone();
        drop(pending_v2);
        assert!(!staged_dir.exists(), "取消确认卡后必须自动清理暂存目录");
    }

    #[tokio::test]
    async fn release_api_rejects_sha256_mismatch_and_missing_pkg_asset() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let bytes = build_plugin_zip_bytes(PLUGIN);
        let bad_sums = format!("{}  demo.capstan-pkg\n", "0".repeat(64));
        let release_bad = serde_json::json!({
            "tag_name": "v1.0.0",
            "assets": [
                {
                    "name": "demo.capstan-pkg",
                    "browser_download_url": format!("{}/bad/demo.capstan-pkg", server.uri()),
                },
                {
                    "name": "SHA256SUMS",
                    "browser_download_url": format!("{}/bad/SHA256SUMS", server.uri()),
                }
            ]
        });
        let release_empty = serde_json::json!({
            "tag_name": "v1.0.0",
            "assets": []
        });
        Mock::given(method("GET"))
            .and(path("/api/bad"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_bad))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/bad/demo.capstan-pkg"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/bad/SHA256SUMS"))
            .respond_with(ResponseTemplate::new(200).set_body_string(bad_sums))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/empty"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_empty))
            .mount(&server)
            .await;

        let temp = tempfile::tempdir().expect("临时目录");
        let plugins = temp.path().join("plugins");

        let api_bad = format!("{}/api/bad", server.uri());
        let p1 = plugins.clone();
        let mismatch = tokio::task::spawn_blocking(move || {
            super::prepare_plugin_from_release_api(
                "https://github.com/example/demo",
                &api_bad,
                crate::url::Provider::GitHub,
                None,
                &p1,
                "0.1.0",
                "0.9.0",
            )
        })
        .await
        .expect("join")
        .expect_err("摘要不匹配必须拒绝");
        assert!(matches!(mismatch, PkgError::DigestMismatch { .. }));

        let api_empty = format!("{}/api/empty", server.uri());
        let missing = tokio::task::spawn_blocking(move || {
            super::prepare_plugin_from_release_api(
                "https://github.com/example/demo",
                &api_empty,
                crate::url::Provider::GitHub,
                None,
                &plugins,
                "0.1.0",
                "0.9.0",
            )
        })
        .await
        .expect("join")
        .expect_err("缺预编译资产必须拒绝");
        assert!(
            missing.to_string().contains(".capstan-pkg"),
            "报错应明确提示缺少预编译 .capstan-pkg：{missing}"
        );
    }

    #[test]
    fn a_repo_without_an_index_falls_back_to_single_plugin_install() {
        // 独立插件仓库的归档里没有 `capstan-repo.toml`，必须按文档退回单插件安装。
        let temp = tempfile::tempdir().expect("临时目录");
        let tree = temp.path().join("repo");
        let root = tree.join("demo-plugin-main");
        fs::create_dir_all(&root).expect("包根");
        fs::write(
            root.join("manifest.toml"),
            PLUGIN.replace("com.example.test", "com.example.repo"),
        )
        .expect("清单");
        fs::write(root.join("plugin.wasm"), b"\0asm").expect("入口");
        let plugins = temp.path().join("plugins");
        let repo = crate::url::RepoRef {
            provider: crate::url::Provider::GitHub,
            host: "github.com".to_owned(),
            repo: "owner/demo".to_owned(),
            git_ref: Some("main".to_owned()),
            subpath: None,
            release_tag: None,
        };

        let installed = super::install_single_plugin_from_tree(
            &tree,
            &plugins,
            &repo,
            "https://github.com/owner/demo",
            Some("main".to_owned()),
            "0.1.0",
            "0.9.0",
        )
        .expect("无索引时应按单插件安装");
        assert_eq!(installed.id, "com.example.repo");
        let record = SourceRecord::load(&installed.path)
            .expect("读取来源")
            .expect("应有 source.json");
        assert_eq!(record.repo_url, "https://github.com/owner/demo");
        assert_eq!(record.ref_spec.as_deref(), Some("main"));
    }

    #[test]
    fn local_plugin_repo_directory_uses_dist_archive_and_ignores_target_dir() {
        let manifest = r#"
schema_version = 1
id = "com.example.demo"
name = "Demo"
version = "1.0.0"
api_version = "0.1.0"
entrypoint = "plugin.wasm"
"#;
        let temp = tempfile::tempdir().expect("临时目录");
        let repo = temp.path().join("capstan-plugin-demo");
        let dist = repo.join("dist");
        let target = repo.join("target");
        fs::create_dir_all(&dist).expect("dist");
        fs::create_dir_all(&target).expect("target");
        fs::write(repo.join("Cargo.toml"), "[package]\nname=\"demo\"\n").expect("Cargo.toml");
        fs::write(repo.join("manifest.toml"), manifest).expect("manifest");
        // 放一个占空间的伪构建产物，验证不会误触发包体积上限
        fs::write(target.join("huge.bin"), vec![0u8; 1024 * 1024]).expect("target");
        let pkg_path = dist.join("demo-v1.0.0.capstan-pkg");
        {
            let file = fs::File::create(&pkg_path).expect("zip");
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.toml", opts).expect("start");
            std::io::Write::write_all(&mut zip, manifest.as_bytes()).expect("write");
            zip.start_file("plugin.wasm", opts).expect("start wasm");
            std::io::Write::write_all(&mut zip, b"\0asm\x01\0\0\0").expect("write wasm");
            zip.finish().expect("finish");
        }

        let plugins = temp.path().join("plugins");
        let pending =
            super::prepare_plugin_from_path(&repo.to_string_lossy(), &plugins, "0.1.0", "0.9.0")
                .expect("选择带 dist/*.capstan-pkg 的插件仓库目录应直接解析成功");
        assert_eq!(pending.id, "com.example.demo");
        assert_eq!(pending.version, "1.0.0");
    }

    #[test]
    fn plugin_update_check_rejects_mismatched_package_id_and_cleans_staging() {
        let temp = tempfile::tempdir().expect("临时目录");
        let source = temp.path().join("other-plugin");
        fs::create_dir_all(&source).expect("源目录");
        fs::write(
            source.join("manifest.toml"),
            PLUGIN
                .replace("com.example.test", "com.example.hijacked")
                .replace("version = \"1.0.0\"", "version = \"2.0.0\""),
        )
        .expect("清单");
        fs::write(source.join("plugin.wasm"), b"\0asm").expect("入口");

        let plugins = temp.path().join("plugins");
        let pending =
            super::prepare_plugin_from_path(&source.to_string_lossy(), &plugins, "0.1.0", "0.9.0")
                .expect("应能暂存远端包");
        let staging_dir = pending.staged.staging_dir.clone();
        assert!(staging_dir.exists());

        let record = SourceRecord {
            schema_version: 1,
            package_id: "com.example.original".to_owned(),
            kind: crate::url::PackageKind::Plugin,
            repo_url: "https://github.com/example/original".to_owned(),
            provider: crate::url::Provider::GitHub,
            ref_spec: None,
            subpath: None,
            version: "1.0.0".to_owned(),
            sha256: "0".repeat(64),
            installed_at_unix: 0,
            permissions: Vec::new(),
        };

        let error =
            super::finalize_plugin_update_check(&record, Some("com.example.original"), pending)
                .expect_err("远端更新包 ID 与当前插件不一致时必须拒绝");
        assert!(matches!(
            error,
            PkgError::PackageIdMismatch {
                ref expected,
                ref actual
            } if expected == "com.example.original" && actual == "com.example.hijacked"
        ));
        assert!(
            !staging_dir.exists(),
            "拒绝更新后必须通过 Drop 自动清理暂存目录"
        );
    }

    #[test]
    fn install_themes_from_indexed_repo_respects_subpath() {
        let temp = tempfile::tempdir().expect("临时目录");
        let extracted = temp.path().join("extracted");
        let repo_root = extracted.join("themes-repo-main");
        let alpha = repo_root.join("themes").join("alpha");
        let beta = repo_root.join("themes").join("beta");
        let unlisted = repo_root.join("themes").join("unlisted");
        fs::create_dir_all(&alpha).expect("alpha");
        fs::create_dir_all(&beta).expect("beta");
        fs::create_dir_all(&unlisted).expect("unlisted");

        fs::write(
            repo_root.join("capstan-repo.toml"),
            r#"
schema_version = 1

[[packages]]
id = "test.alpha"
kind = "theme"
path = "themes/alpha"

[[packages]]
id = "test.beta"
kind = "theme"
path = "themes/beta"
"#,
        )
        .expect("写索引");
        fs::write(
            alpha.join("theme.toml"),
            THEME.replace("test.local", "test.alpha"),
        )
        .expect("alpha");
        fs::write(
            beta.join("theme.toml"),
            THEME.replace("test.local", "test.beta"),
        )
        .expect("beta");
        fs::write(
            unlisted.join("theme.toml"),
            THEME.replace("test.local", "test.unlisted"),
        )
        .expect("unlisted");

        let make_repo = |subpath: Option<&str>| crate::url::RepoRef {
            provider: crate::url::Provider::GitHub,
            host: "github.com".to_owned(),
            repo: "owner/themes-repo".to_owned(),
            git_ref: Some("main".to_owned()),
            subpath: subpath.map(str::to_owned),
            release_tag: None,
        };

        // 1. 指定子目录时，即使存在 capstan-repo.toml 也只安装该子目录主题。
        let only_alpha_dir = temp.path().join("themes-alpha");
        let installed_alpha = super::install_themes_from_extracted_tree(
            &extracted,
            &make_repo(Some("themes/alpha")),
            "https://github.com/owner/themes-repo/tree/main/themes/alpha",
            &only_alpha_dir,
        )
        .expect("应仅安装指定子目录主题");
        let ids: Vec<&str> = installed_alpha.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["test.alpha"]);

        // 2. 子目录未列入索引但本身是合法主题目录时，回退单包安装。
        let unlisted_dir = temp.path().join("themes-unlisted");
        let installed_unlisted = super::install_themes_from_extracted_tree(
            &extracted,
            &make_repo(Some("themes/unlisted")),
            "https://github.com/owner/themes-repo/tree/main/themes/unlisted",
            &unlisted_dir,
        )
        .expect("未列入索引的合法子目录应回退单包安装");
        let ids: Vec<&str> = installed_unlisted.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["test.unlisted"]);

        // 3. 子目录不存在时直接报错，不得静默安装全仓主题。
        let missing_dir = temp.path().join("themes-missing");
        assert!(
            super::install_themes_from_extracted_tree(
                &extracted,
                &make_repo(Some("themes/missing")),
                "https://github.com/owner/themes-repo/tree/main/themes/missing",
                &missing_dir,
            )
            .is_err()
        );

        // 4. 未指定子目录时保持安装索引内全部主题。
        let all_dir = temp.path().join("themes-all");
        let installed_all = super::install_themes_from_extracted_tree(
            &extracted,
            &make_repo(None),
            "https://github.com/owner/themes-repo",
            &all_dir,
        )
        .expect("无子目录时应安装索引全部主题");
        let mut all_ids: Vec<&str> = installed_all.iter().map(|t| t.id.as_str()).collect();
        all_ids.sort_unstable();
        assert_eq!(all_ids, ["test.alpha", "test.beta"]);
    }
}
