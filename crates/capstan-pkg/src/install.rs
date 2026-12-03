//! 主题包安装：从仓库链接或包直链下载 ZIP，走统一的安全解压与验收，再原子替换到
//! 用户数据目录的 `themes/`。网络层只在这里使用阻塞 `reqwest`，调用方应放到后台线程。
//!
//! 更新策略：先把旧目录改名为 `.bak`，新包提交成功后再删备份；提交失败则恢复旧目录，
//! 保证「检查更新失败」不会把已安装主题弄丢。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::error::PkgError;
use crate::index::RepoIndex;
use crate::safe_zip::{ExtractLimits, extract_zip, find_package_root};
use crate::source::SourceRecord;
use crate::stage::{commit_with_source, stage_dir, stage_zip};
use crate::url::{PackageKind, ParsedSource, Provider, parse_source};

/// 主题包下载体积上限。
pub const MAX_THEME_DOWNLOAD_BYTES: u64 = 32 * 1024 * 1024;

/// 安装完成后的摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledTheme {
    pub id: String,
    pub version: String,
    pub path: PathBuf,
}

/// 从用户粘贴的链接安装或更新主题包。
///
/// 支持仓库主页、Tag/Release、Monorepo 子目录与 `.capstan-theme` 直链。
/// 仓库链接优先用源码归档 ZIP（无需 Release 资产）；找不到 `main` 时自动尝试 `master`。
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
            let refs: Vec<String> = match (&repo.git_ref, &repo.release_tag) {
                (Some(reference), _) | (_, Some(reference)) => vec![reference.clone()],
                _ => vec!["main".to_owned(), "master".to_owned()],
            };
            let urls = refs
                .iter()
                .map(|reference| repo.archive_url(reference))
                .collect();
            (
                repo.provider,
                repo.git_ref.clone().or_else(|| repo.release_tag.clone()),
                repo.subpath.clone(),
                urls,
            )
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
    let zip_path = staging_root.join(format!("download-{stamp}.zip"));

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

    let staged = stage_zip(
        &zip_path,
        &staging_root,
        PackageKind::Theme,
        subpath.as_deref(),
        "0.1.0",
        "0.9.0",
    )?;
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

/// 从仓库链接安装仓库内声明的全部主题包。
///
/// 仓库根目录有 `capstan-repo.toml` 时按索引批量安装其中的 `kind = "theme"` 条目；
/// 没有索引时退回单包安装，行为与 [`install_theme_from_link`] 一致。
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
    let work = std::env::temp_dir().join(format!("capstan-repo-{stamp}"));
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
        if let Some(index_path) = find_named(&extracted, "capstan-repo.toml", 0) {
            let source = fs::read_to_string(&index_path).map_err(|source| PkgError::Io {
                path: index_path.clone(),
                source,
            })?;
            let index = RepoIndex::parse(&source)?;
            let mut installed = Vec::new();
            let reference = repo.git_ref.clone().or_else(|| repo.release_tag.clone());
            for entry in index
                .packages
                .iter()
                .filter(|entry| entry.kind == PackageKind::Theme)
            {
                let root = find_package_root(&extracted, Some(&entry.path), "theme.toml")?;
                installed.push(install_dir(
                    &root,
                    themes_root,
                    repo.provider,
                    input,
                    reference.clone(),
                    Some(entry.path.clone()),
                )?);
            }
            if installed.is_empty() {
                return Err(PkgError::MissingRoot("仓库索引里没有主题包".to_owned()));
            }
            Ok(installed)
        } else {
            let root = find_package_root(&extracted, repo.subpath.as_deref(), "theme.toml")?;
            Ok(vec![install_dir(
                &root,
                themes_root,
                repo.provider,
                input,
                repo.git_ref.clone().or_else(|| repo.release_tag.clone()),
                repo.subpath.clone(),
            )?])
        }
    })();
    let _ = fs::remove_dir_all(&work);
    result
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
            "0.9.0",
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
            "0.9.0",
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
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("Capstan/ThemeInstaller")
        .build()
        .map_err(|error| PkgError::Network(error.to_string()))?;
    let mut response = client
        .get(url)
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
    let copied =
        std::io::copy(&mut response.by_ref().take(max_bytes + 1), &mut file).map_err(|source| {
            PkgError::Io {
                path: dest.to_path_buf(),
                source,
            }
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

    use super::{MAX_THEME_DOWNLOAD_BYTES, download, install_theme_from_path};
    use crate::error::PkgError;
    use crate::source::SourceRecord;

    const THEME: &str = r##"
schema_version = 1
id = "test.local"
name = "Local"
version = "1.0.0"

[palettes.light]
signal = "#335eea"
"##;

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
}
