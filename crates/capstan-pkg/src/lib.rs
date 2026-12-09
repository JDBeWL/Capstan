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

use std::sync::{Arc, OnceLock};

use capstan_net_guard::{
    GuardOptions, PublicOnlyResolver, check_url, follow_system_proxy, is_private_or_local_host,
    verify_host_resolution,
};

/// 安装器统一的 HTTP 客户端。进程内只构建一次，避免每次请求都新建连接池与运行时线程。
pub(crate) fn http_client() -> Result<&'static reqwest::blocking::Client, PkgError> {
    static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            http_client_builder()
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| PkgError::Network(error.clone()))
}

fn http_client_builder() -> reqwest::blocking::ClientBuilder {
    let builder = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .user_agent("Capstan/PackageInstaller")
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.stop();
            }
            let scheme_ok = cfg!(test) || attempt.url().scheme() == "https";
            // 代理模式下连接期 DNS 复核会失效，重定向的每一跳都要在本地重新预检。
            let blocked = check_url(attempt.url().as_str(), GuardOptions::default()).is_err();
            if !scheme_ok || blocked {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        // 首跳预检只能看到 URL 字面量；建连时再解析一次才能拦住 DNS Rebinding。
        .dns_resolver(Arc::new(PublicOnlyResolver));
    // 默认跟随系统代理；关闭设置时退回显式直连。单测固定直连，避免宿主系统代理
    // 把 wiremock 的本地请求带偏；集成测试构建的库不启用 `cfg(test)`，仍可覆盖代理路径。
    let builder = if follow_system_proxy() && !cfg!(test) {
        builder
    } else {
        builder.no_proxy()
    };
    if cfg!(test) {
        builder
    } else {
        builder.https_only(true)
    }
}

/// 校验下载地址的首跳。仓库 Release JSON 里的 `browser_download_url` 不可信，
/// 不能只在重定向回调里检查，因为指向 `https://127.0.0.1/...` 或 `https://[::1]/...`
/// 的初始地址会直接越过回调。
pub(crate) fn parse_download_url(raw: &str, allow_private: bool) -> Result<reqwest::Url, PkgError> {
    let url = reqwest::Url::parse(raw)
        .map_err(|error| PkgError::Network(format!("无效下载地址：{error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(PkgError::Network(format!(
            "下载地址只允许 http/https：{raw}"
        )));
    }
    // URL userinfo 会把凭据写进日志与重定向目标，且常用于伪装主机，一律拒绝。
    if !url.username().is_empty() || url.password().is_some() {
        return Err(PkgError::Network(format!(
            "下载地址不允许包含 userinfo（user:password@host）：{raw}"
        )));
    }
    if allow_private {
        return Ok(url);
    }
    if url.scheme() != "https" {
        return Err(PkgError::Network(format!(
            "生产环境下载地址必须使用 HTTPS：{raw}"
        )));
    }
    if host_is_private(&url) {
        return Err(PkgError::Network(format!("拒绝访问非公网下载地址：{raw}")));
    }
    if let Err(error) = verify_host_resolution(url.host_str().unwrap_or_default()) {
        return Err(PkgError::Network(format!(
            "下载地址未通过 SSRF 校验（{error}）：{raw}"
        )));
    }
    Ok(url)
}

/// 判断主机名或 IP 字面量是否非公网。交给 net-guard 统一判定，
/// 由其 `normalize_host` 处理 IPv6 方括号与大小写，避免这段过滤退化成死代码。
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub(crate) fn host_is_private(url: &reqwest::Url) -> bool {
    url.host()
        .is_none_or(|host| is_private_or_local_host(&host.to_string()))
}

/// 已通过的域名再做一次解析复核，拦住「公网域名 A 记录指向内网」的写法；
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

#[cfg(test)]
mod tests {
    use super::{host_is_private, parse_download_url};

    fn url(raw: &str) -> reqwest::Url {
        reqwest::Url::parse(raw).expect("测试 URL")
    }

    /// `host_str()` 对 IPv6 返回带方括号的 `[::1]`，直接 parse 必然失败，
    /// 导致整段 IPv6 过滤从未生效。这里逐个校验绕过写法。
    #[test]
    fn bracketed_ipv6_and_embedded_ipv4_are_private() {
        for raw in [
            "https://[::1]/x",
            "https://[fe80::1]/x",
            "https://[fc00::1]/x",
            "https://[::ffff:127.0.0.1]/x",
            "https://[::ffff:10.0.0.5]/x",
            "https://[64:ff9b::7f00:1]/x",
            "https://[2002:7f00:1::]/x",
        ] {
            assert!(host_is_private(&url(raw)), "{raw} 必须判为非公网");
        }
        assert!(!host_is_private(&url("https://[2606:4700:4700::1111]/x")));
        assert!(!host_is_private(&url("https://1.1.1.1/x")));
        assert!(host_is_private(&url("https://100.64.0.1/x")));
        assert!(host_is_private(&url("http://nas.local/x")));
        assert!(host_is_private(&url("http://intranet/x")));
    }

    /// 首跳（不是重定向）指向内网时必须直接拒绝。
    #[test]
    fn first_hop_download_urls_cannot_target_private_hosts() {
        for raw in [
            "https://127.0.0.1/x",
            "https://[::1]/x",
            "https://10.0.0.5/x",
            "https://169.254.169.254/latest/meta-data",
            "https://nas.local/x",
            "http://1.1.1.1/x",
            "file:///etc/passwd",
        ] {
            assert!(
                parse_download_url(raw, false).is_err(),
                "{raw} 必须在首跳被拒绝"
            );
        }
        assert!(parse_download_url("https://1.1.1.1/x", false).is_ok());
        // 测试构建允许 wiremock 的本地 HTTP。
        assert!(parse_download_url("http://127.0.0.1:1234/x", true).is_ok());
    }

    /// 下载地址里的 userinfo 会泄漏凭据并常用于伪装主机，必须拒绝。
    #[test]
    fn download_urls_with_userinfo_are_rejected() {
        for raw in [
            "https://user:secret@127.0.0.1/x",
            "https://user@example.com/x",
            "http://user:pass@example.com/x",
        ] {
            assert!(
                parse_download_url(raw, true).is_err(),
                "{raw} 必须拒绝 userinfo"
            );
        }
    }
}
