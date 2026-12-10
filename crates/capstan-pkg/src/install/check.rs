//! 更新检查与降级拒绝，比较远程包与已安装版本，必要时生成待确认的暂存包。

use std::path::Path;

use semver::Version;

use crate::error::PkgError;
use crate::source::SourceRecord;
use crate::url::Provider;

use super::plugin::{PendingPluginInstall, prepare_plugin_from_link, read_installed_plugin_id};

/// 检查插件更新的结果。
#[derive(Debug)]
pub enum PluginUpdateCheck {
    UpToDate { version: String },
    Available(Box<PendingPluginInstall>),
}

/// 读取已安装插件旁的 `source.json`，检查远程是否有新版本或新包摘要；若有则返回待确认的暂存包。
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

pub(super) fn finalize_plugin_update_check(
    record: &SourceRecord,
    installed_id: Option<&str>,
    pending: PendingPluginInstall,
) -> Result<PluginUpdateCheck, PkgError> {
    // 优先校验已安装目录清单里的真实插件 ID，防止被篡改的 source.json 或劫持的远程包跨目录覆盖其他插件。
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
    let installed = Version::parse(&record.version)
        .map_err(|error| PkgError::Version(format!("{}：{error}", record.version)))?;
    let incoming = Version::parse(&pending.version)
        .map_err(|error| PkgError::Version(format!("{}：{error}", pending.version)))?;
    // 远程回滚或仓库被劫持时会把「新版本」指向旧版，必须在暂存阶段就拒绝降级。
    if incoming < installed {
        return Err(PkgError::Downgrade {
            installed: record.version.clone(),
            incoming: pending.version.clone(),
        });
    }
    // 版本相同但摘要不同视为同版本重新发布，允许更新；完全一致才是已是最新。
    if incoming == installed && pending.sha256.eq_ignore_ascii_case(&record.sha256) {
        let version = pending.version.clone();
        drop(pending);
        return Ok(PluginUpdateCheck::UpToDate { version });
    }
    Ok(PluginUpdateCheck::Available(Box::new(pending)))
}

/// 拒绝远程包把已安装版本降级。同版本重新发布（摘要不同）与正常升级放行；
/// 本地导入属于用户显式覆盖，不做版本比较。
pub(super) fn ensure_no_downgrade(
    dest: &Path,
    provider: Provider,
    incoming: &str,
) -> Result<(), PkgError> {
    if provider == Provider::Local {
        return Ok(());
    }
    let Some(existing) = SourceRecord::load(dest)? else {
        return Ok(());
    };
    let installed = Version::parse(&existing.version)
        .map_err(|error| PkgError::Version(format!("{}：{error}", existing.version)))?;
    let incoming_version = Version::parse(incoming)
        .map_err(|error| PkgError::Version(format!("{incoming}：{error}")))?;
    if incoming_version < installed {
        return Err(PkgError::Downgrade {
            installed: existing.version,
            incoming: incoming_version.to_string(),
        });
    }
    Ok(())
}
