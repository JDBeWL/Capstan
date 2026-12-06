//! 扩展包安装层，负责仓库链接解析、多包索引、安全 ZIP 解压、SHA-256、来源记录与
//! 主题包下载安装。解析与验收不触网，只有 [`install_theme_from_link`] 会在后台线程
//! 发起 HTTP 下载，因此安装核心可被本地 ZIP 与 `wiremock` 完整测试。

pub mod digest;
pub mod error;
pub mod index;
pub mod install;
pub mod release;
pub mod safe_zip;
pub mod source;
pub mod stage;
pub mod url;

pub use digest::{parse_sha256sums, sha256_bytes, sha256_file, sha256_tree, verify_sha256};
pub use error::PkgError;
pub use index::{PackageEntry, REPO_INDEX_FILE, RepoIndex};
pub use install::{
    InstalledPlugin, InstalledTheme, MAX_PLUGIN_DOWNLOAD_BYTES, MAX_THEME_DOWNLOAD_BYTES,
    PendingPluginInstall, PluginUpdateCheck, check_and_prepare_plugin_update,
    commit_prepared_plugin, download, install_plugin_from_link, install_plugin_from_path,
    install_theme_from_link, install_theme_from_path, install_themes_from_link,
    prepare_plugin_from_link, prepare_plugin_from_path, prepare_plugin_from_release_api,
};
pub use release::{ReleaseAssets, fetch_expected_sha256, fetch_release_assets};
pub use safe_zip::{ExtractLimits, ExtractOutcome, ExtractedFile, extract_zip, find_package_root};
pub use source::SourceRecord;
pub use stage::{PackageSummary, StagedPackage, commit, stage_zip};
pub use url::{PackageKind, ParsedSource, Provider, RepoRef, parse_source};

/// 安装器统一的 HTTP 客户端。生产构建强制 HTTPS、限制重定向次数，并拒绝跳向
/// 回环/私网/链路本地地址；测试构建放宽为允许 `wiremock` 的本地 HTTP。
pub(crate) fn http_client() -> reqwest::blocking::ClientBuilder {
    let builder = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .user_agent("Capstan/PackageInstaller")
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.stop();
            }
            let scheme_ok = cfg!(test) || attempt.url().scheme() == "https";
            if !scheme_ok || host_is_private(attempt.url()) {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }));
    if cfg!(test) {
        builder
    } else {
        builder.https_only(true)
    }
}

#[allow(clippy::case_sensitive_file_extension_comparisons)]
fn host_is_private(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return true;
    };
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_multicast()
                    || v4.is_documentation()
                    || v4.octets()[0] == 0
                    || v4.octets()[0] >= 240
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
    }
    let host = host.to_ascii_lowercase();
    host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local")
}

/// 从包文件名提取 `(major, minor, patch)`，用于多版本归档中挑选最新版本。
pub(crate) fn version_key(path: &std::path::Path) -> (u64, u64, u64) {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let mut numbers: Vec<u64> = Vec::new();
    let mut current = 0u64;
    let mut in_number = false;
    for character in stem.chars() {
        if let Some(digit) = character.to_digit(10) {
            current = current.saturating_mul(10).saturating_add(u64::from(digit));
            in_number = true;
        } else if in_number {
            numbers.push(current);
            current = 0;
            in_number = false;
            if numbers.len() == 3 {
                break;
            }
        }
    }
    if in_number && numbers.len() < 3 {
        numbers.push(current);
    }
    (
        numbers.first().copied().unwrap_or(0),
        numbers.get(1).copied().unwrap_or(0),
        numbers.get(2).copied().unwrap_or(0),
    )
}
