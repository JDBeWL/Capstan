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

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
// 本 crate 有一个同名的 `url` 模块（仓库链接解析），必须显式指向外部 crate。
use ::url::Host;

/// 安装器统一的 HTTP 客户端。生产构建强制 HTTPS、限制重定向次数，并在连接阶段
/// 用 [`PublicOnlyResolver`] 复核每次解析结果；测试构建放宽为允许 `wiremock` 的本地 HTTP。
pub(crate) fn http_client() -> reqwest::blocking::ClientBuilder {
    let builder = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .user_agent("Capstan/PackageInstaller")
        // 禁用系统代理：否则配置的 HTTP 代理会绕过 `PublicOnlyResolver` 直连内网目标。
        .no_proxy()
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
        }))
        // 首跳预检只能看到 URL 字面量；建连时再解析一次才能拦住 DNS Rebinding。
        .dns_resolver(Arc::new(PublicOnlyResolver));
    if cfg!(test) {
        builder
    } else {
        builder.https_only(true)
    }
}

/// 校验下载地址的首跳。仓库 Release JSON 里的 `browser_download_url` 不可信，
/// 不能只在重定向回调里检查——指向 `https://127.0.0.1/...` 或 `https://[::1]/...`
/// 的初始地址会直接越过回调。
pub(crate) fn parse_download_url(raw: &str, allow_private: bool) -> Result<reqwest::Url, PkgError> {
    let url = reqwest::Url::parse(raw)
        .map_err(|error| PkgError::Network(format!("无效下载地址：{error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(PkgError::Network(format!(
            "下载地址只允许 http/https：{raw}"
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
    if let Some(blocked_ip) = resolves_to_private(&url) {
        return Err(PkgError::Network(format!(
            "下载地址解析到非公网地址 {blocked_ip}，已拦截（若使用代理 TUN 或 hosts 请检查分流规则）：{raw}"
        )));
    }
    Ok(url)
}

/// 判断主机名或 IP 字面量是否非公网。直接匹配 [`url::Host`] 而不是
/// `host_str().parse::<IpAddr>()`：后者对 IPv6 返回带方括号的 `[::1]`，
/// 解析必然失败，会让整段 IPv6 过滤成为不可达死代码。
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub(crate) fn host_is_private(url: &reqwest::Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => !is_public_ip(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => !is_public_ip(IpAddr::V6(ip)),
        Some(Host::Domain(domain)) => domain_is_private(domain),
        None => true,
    }
}

#[allow(clippy::case_sensitive_file_extension_comparisons)]
fn domain_is_private(domain: &str) -> bool {
    let host = domain.trim_end_matches('.').to_ascii_lowercase();
    host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || host.ends_with(".lan")
        // 无点主机名通常是内网短名，无法在公网解析。
        || !host.contains('.')
}

/// 已通过的域名再做一次解析复核，拦住「公网域名 A 记录指向内网」的写法；
/// 兼容代理软件 TUN Fake-IP（`198.18.0.0/15` 与 `fc00::/18`）。
fn resolves_to_private(url: &reqwest::Url) -> Option<IpAddr> {
    let host = url.host_str()?;
    if !matches!(url.host(), Some(Host::Domain(_))) {
        return None;
    }
    let Ok(addrs) = (host, 0u16).to_socket_addrs() else {
        // 解析失败交给真正的连接阶段报错，不在这里误伤离线环境。
        return None;
    };
    addrs
        .into_iter()
        .map(|addr| addr.ip())
        .find(|ip| !is_allowed_resolved_ip(*ip))
}

/// 与 `capstan-plugin-host` / `capstan-audio` 保持一致的非公网地址集合，
/// 含 CGNAT、IPv4-mapped IPv6、NAT64/6to4/Teredo 等绕过写法。
pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    let benchmark = octets[0] == 198 && matches!(octets[1], 18 | 19);
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || cgnat
        || benchmark
        || octets[0] == 0
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || octets[0] >= 240)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4() {
        return is_public_ipv4(v4);
    }
    let segments = ip.segments();
    let unique_local = (segments[0] & 0xfe00) == 0xfc00;
    let link_local = (segments[0] & 0xffc0) == 0xfe80;
    let site_local = (segments[0] & 0xffc0) == 0xfec0;
    let documentation = segments[0] == 0x2001 && segments[1] == 0x0db8;
    let teredo = segments[0] == 0x2001 && segments[1] == 0;
    let nat64 = segments[0] == 0x0064
        && segments[1] == 0xff9b
        && segments[2] == 0
        && segments[3] == 0
        && segments[4] == 0
        && segments[5] == 0;
    let six_to_four = segments[0] == 0x2002;
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || unique_local
        || link_local
        || site_local
        || documentation
        || teredo
        || nat64
        || six_to_four)
}

/// 代理软件 TUN Fake-IP 虚拟网段（IPv4 `198.18.0.0/15` 与 IPv6 `fc00::/18`）。
/// 仅对域名解析结果放行，字面量 IP 仍由 [`is_public_ip`] 严格拦截。
fn is_tun_fake_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 198 && matches!(octets[1], 18 | 19)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4() {
                let octets = v4.octets();
                return octets[0] == 198 && matches!(octets[1], 18 | 19);
            }
            let segments = v6.segments();
            segments[0] == 0xfc00 && (segments[1] & 0xc000) == 0
        }
    }
}

fn is_allowed_resolved_ip(ip: IpAddr) -> bool {
    is_public_ip(ip) || is_tun_fake_ip(ip)
}

/// 连接阶段的 DNS 解析器：任一解析结果既非公网又非 TUN Fake-IP 即拒绝整个域名。
#[derive(Clone, Copy, Debug, Default)]
struct PublicOnlyResolver;

impl Resolve for PublicOnlyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            // 同步解析会卡住 `reqwest::blocking` 的共享单线程运行时，改到阻塞池执行。
            let resolve_host = host.clone();
            let addrs: Vec<SocketAddr> = tokio::task::spawn_blocking(move || {
                (resolve_host.as_str(), 0u16)
                    .to_socket_addrs()
                    .map(std::iter::Iterator::collect::<Vec<_>>)
            })
            .await
            .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })?
            .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })?;
            if addrs.is_empty() {
                return Err("域名没有解析到任何地址".into());
            }
            if let Some(blocked) = addrs.iter().find(|addr| !is_allowed_resolved_ip(addr.ip())) {
                return Err(format!(
                    "域名 {host} 解析到非公网地址 {}，已拦截（若使用代理 TUN 或 hosts 请检查分流规则）",
                    blocked.ip()
                )
                .into());
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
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

#[cfg(test)]
mod tests {
    use super::{host_is_private, parse_download_url};

    fn url(raw: &str) -> reqwest::Url {
        reqwest::Url::parse(raw).expect("测试 URL")
    }

    /// `host_str()` 对 IPv6 返回带方括号的 `[::1]`，旧实现直接 parse 必然失败，
    /// 导致整段 IPv6 过滤从未生效。这里逐个盯死绕过写法。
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
}
