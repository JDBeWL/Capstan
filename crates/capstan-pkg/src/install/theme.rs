//! 主题包安装，从仓库链接、本地目录或压缩包暂存并原子替换到 `themes/` 下。
//! 安装前拒绝远端降级；失败时恢复旧目录备份。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::PkgError;
use crate::index::RepoIndex;
use crate::release::fetch_release_assets;
use crate::safe_zip::{ExtractLimits, extract_zip, find_package_root};
use crate::source::SourceRecord;
use crate::stage::{StagedPackage, commit_with_source, stage_dir, stage_zip};
use crate::url::{PackageKind, ParsedSource, Provider, RepoRef, parse_source};

use super::check::ensure_no_downgrade;
use super::common::unique_suffix;
use super::download::{
    MAX_THEME_DOWNLOAD_BYTES, download, download_checked, expected_sha256_for_release,
};

/// 安装完成后的摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledTheme {
    pub id: String,
    pub version: String,
    pub path: PathBuf,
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
            (Provider::Direct, None, None, vec![(url.clone(), None)])
        }
        ParsedSource::Repo(repo) => {
            let mut downloads: Vec<(String, Option<String>)> = Vec::new();
            let mut resolved_ref = repo.git_ref.clone().or_else(|| repo.release_tag.clone());
            // 主题包优先尝试 Release 的 `.capstan-theme` 资产；无 Release 时自动回退分支源码归档。
            // Release 带有校验文件时先取期望摘要，下载后必须比对，不能静默跳过。
            if repo.subpath.is_none()
                && repo.git_ref.is_none()
                && let Some(api_url) = repo.release_api_url()
                && let Ok(assets) =
                    fetch_release_assets(&api_url, repo.provider, PackageKind::Theme)
            {
                let expected = expected_sha256_for_release(&assets)?;
                downloads.push((assets.download_url, expected));
                if resolved_ref.is_none() {
                    resolved_ref = assets.tag;
                }
            }
            let refs: Vec<String> = match (&repo.git_ref, &repo.release_tag) {
                (Some(reference), _) | (_, Some(reference)) => vec![reference.clone()],
                _ => vec!["main".to_owned(), "master".to_owned()],
            };
            downloads.extend(
                refs.iter()
                    .map(|reference| (repo.archive_url(reference), None)),
            );
            (repo.provider, resolved_ref, repo.subpath.clone(), downloads)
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
    for (url, expected_sha256) in download_urls {
        match download_checked(
            &url,
            expected_sha256.as_deref(),
            &zip_path,
            MAX_THEME_DOWNLOAD_BYTES,
        ) {
            Ok(()) => {
                last_error = None;
                break;
            }
            // 摘要不匹配说明资产被篡改或被劫持，必须中止，不能退回到未校验的分支归档。
            Err(error @ PkgError::DigestMismatch { .. }) => {
                let _ = fs::remove_file(&zip_path);
                return Err(error);
            }
            // 声明了校验的资产下载失败同样不能回退，否则攻击者可用一次失败绕过校验。
            Err(error) if expected_sha256.is_some() => {
                let _ = fs::remove_file(&zip_path);
                return Err(error);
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

pub(super) fn install_themes_from_extracted_tree(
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
pub(super) fn install_dir(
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
    staged: &StagedPackage,
    themes_root: &Path,
    record: &SourceRecord,
    temporary: Option<&Path>,
) -> Result<InstalledTheme, PkgError> {
    let id = staged.summary.id().to_owned();
    let version = staged.summary.version().to_owned();
    let dest = themes_root.join(&id);
    ensure_no_downgrade(&dest, record.provider, &version)?;
    let backup = if dest.exists() {
        // 备份名带进程内唯一后缀，避免并发安装的 `.bak` 目录互相覆盖。
        let backup = themes_root.join(format!(".{id}.bak-{}", unique_suffix()));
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
