//! 供各网络客户端复用的 SSRF 守卫与公网 DNS 解析器。
//!
//! 音频流、歌词、插件网络与安装器此前各自维护一份等价实现，IPv6 NAT64 策略还不一致。
//! 这里收敛为单一判定：NAT64（`64:ff9b::/96`）按嵌入的 IPv4 地址判断，
//! 既不会在 IPv6-only/TUN 网络里误杀正常公网访问，也仍拦截嵌入内网地址的绕过写法。

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// 只有可路由的公网单播地址才返回 `true`。字面量 IP 校验严格使用这一判定。
#[must_use]
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

/// [`is_public_ip`] 的反向表述，供需要「非公网」语义的调用方复用。
#[must_use]
pub fn is_private_or_local_ip(ip: IpAddr) -> bool {
    !is_public_ip(ip)
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    let is_benchmark = octets[0] == 198 && matches!(octets[1], 18 | 19);
    // 0.0.0.0/8 整段都是“本网络”，不只是 0.0.0.0 本身。
    let is_this_network = octets[0] == 0;
    // 192.0.0.0/24 是 IETF 协议专用段，常被内网设备误用。
    let is_ietf_protocol = octets[0] == 192 && octets[1] == 0 && octets[2] == 0;
    // 240.0.0.0/4（含 255.255.255.255）永远不是可路由公网地址。
    let is_reserved = octets[0] >= 240;
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || is_cgnat
        || is_benchmark
        || is_this_network
        || is_ietf_protocol
        || is_reserved)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    // `to_ipv4` 同时覆盖 IPv4-mapped（::ffff:a.b.c.d）与已废弃的 IPv4-compatible
    // 形式（::a.b.c.d）；后者可被用来绕过只检查 mapped 前缀的实现。
    if let Some(v4) = ip.to_ipv4() {
        return is_public_ipv4(v4);
    }
    let segments = ip.segments();
    let is_unique_local = (segments[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segments[0] & 0xffc0) == 0xfe80;
    let is_site_local = (segments[0] & 0xffc0) == 0xfec0;
    let is_documentation = segments[0] == 0x2001 && segments[1] == 0x0db8;
    // NAT64 64:ff9b::/96 内嵌一个 IPv4 地址，按内嵌地址判定而不是整段拦截。
    let nat64_v4 = (segments[0] == 0x0064
        && segments[1] == 0xff9b
        && segments[2] == 0
        && segments[3] == 0
        && segments[4] == 0
        && segments[5] == 0)
        .then(|| {
            Ipv4Addr::new(
                (segments[6] >> 8) as u8,
                segments[6] as u8,
                (segments[7] >> 8) as u8,
                segments[7] as u8,
            )
        });
    if let Some(v4) = nat64_v4 {
        return is_public_ipv4(v4);
    }
    // 6to4 2002::/16 已废弃，且可嵌入内网 IPv4；整段按非公网处理。
    let is_six_to_four = segments[0] == 0x2002;
    // Teredo 2001:0000::/32 的客户端地址通常映射到私有 IPv4，整段按非公网处理。
    let is_teredo = segments[0] == 0x2001 && segments[1] == 0;
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_unique_local
        || is_link_local
        || is_site_local
        || is_documentation
        || is_six_to_four
        || is_teredo)
}

/// 代理软件 TUN Fake-IP 虚拟网段（Clash / Mihomo / sing-box / Surge 默认使用
/// IPv4 `198.18.0.0/15` 与 IPv6 `fc00::/18`）。仅对域名 DNS 解析结果放行，
/// 字面量 URL（如 `http://198.18.0.1/`）仍会被拦截；真实局域网 IPv6 ULA（`fd00::/8`）
/// 与回环/私网/链路本地段不受影响。
#[must_use]
pub fn is_tun_fake_ip(ip: IpAddr) -> bool {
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

/// DNS 解析结果放行判定：允许公网单播与 TUN Fake-IP，仍严格拒绝回环、私网、
/// 链路本地、CGNAT 与真实 ULA（`fd00::/8`）。
#[must_use]
pub fn is_allowed_resolved_ip(ip: IpAddr) -> bool {
    is_public_ip(ip) || is_tun_fake_ip(ip)
}

/// 请求出口复核选项。
#[derive(Clone, Copy, Debug, Default)]
pub struct GuardOptions {
    /// 调用方已授予局域网/回环访问权限（插件 `network.private`）时跳过 DNS 公网判定。
    /// 权限与白名单校验仍由调用方在任何 DNS 查询之前完成。
    pub allow_private_network: bool,
}

/// 是否跟随系统代理。默认开启，对应设置项 `network.follow_system_proxy`。
///
/// 各客户端只在构建时读取：关闭后会在 `ClientBuilder` 上显式 `.no_proxy()`。
/// 运行中切换需要重启应用才能让已缓存的客户端生效。
pub fn follow_system_proxy() -> bool {
    FOLLOW_SYSTEM_PROXY.load(Ordering::Relaxed)
}

/// 设置是否跟随系统代理；应在任何网络客户端首次构建之前调用。
pub fn set_follow_system_proxy(enabled: bool) {
    FOLLOW_SYSTEM_PROXY.store(enabled, Ordering::Relaxed);
}

static FOLLOW_SYSTEM_PROXY: AtomicBool = AtomicBool::new(true);

/// 复核失败原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardError {
    /// URL 本身不合法（非 http/https、缺少主机名等）。
    InvalidUrl(String),
    /// 主机或解析结果指向非公网地址。
    Blocked(String),
}

impl fmt::Display for GuardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(reason) | Self::Blocked(reason) => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for GuardError {}

/// 判断主机名或 IP 字面量是否指向本机、链路本地、局域网或内网保留段。
///
/// 纯字符串判定，不触发 DNS；调用方应先用它挡掉字面量，再做解析复核。
#[must_use]
pub fn is_private_or_local_host(host: &str) -> bool {
    let host = normalize_host(host);
    if host.is_empty() {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return is_private_or_local_ip(ip);
    }
    host.ends_with(".home.arpa")
        || matches!(
            host.rsplit('.').next(),
            Some("localhost" | "local" | "internal" | "lan")
        )
        || !host.contains('.')
}

/// 对域名做本地 DNS 复核，返回第一个既非公网也非 TUN Fake-IP 的地址。
///
/// - 字面量 IP 返回 `None`（由 [`is_private_or_local_host`] 覆盖）。
/// - 解析失败返回 `None`：P1 保持既有语义，交给连接阶段报错；仅做 5 秒负缓存。
/// - 正向结果缓存 60 秒，避免每次请求、每次重定向都打 DNS。
#[must_use]
pub fn first_blocked_ip(host: &str) -> Option<IpAddr> {
    let normalized = normalize_host(host);
    if normalized.is_empty() || normalized.parse::<IpAddr>().is_ok() {
        return None;
    }
    let cache = DNS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(entries) = cache.lock()
        && let Some(entry) = entries.get(&normalized)
        && entry.checked_at.elapsed() < entry.ttl()
    {
        return entry.blocked_ip;
    }
    let Ok(addrs) = (normalized.as_str(), 0u16).to_socket_addrs() else {
        if let Ok(mut entries) = cache.lock() {
            insert_dns_cache(&mut entries, normalized, None, true);
        }
        return None;
    };
    let mut any = false;
    let mut blocked_ip = None;
    for addr in addrs {
        any = true;
        if !is_allowed_resolved_ip(addr.ip()) {
            blocked_ip = Some(addr.ip());
            break;
        }
    }
    // 空解析结果与解析失败同样不做 60 秒正向缓存。
    let failed = !any;
    if let Ok(mut entries) = cache.lock() {
        insert_dns_cache(&mut entries, normalized, blocked_ip, failed);
    }
    blocked_ip
}

/// 请求发送前的统一复核：协议、字面量主机与本地 DNS 解析结果。
///
/// 代理模式下连接期 DNS 复核不可用，调用方必须在首跳与每次重定向发送前调用本函数。
pub fn check_url(raw: &str, options: GuardOptions) -> Result<(), GuardError> {
    let url = reqwest::Url::parse(raw)
        .map_err(|error| GuardError::InvalidUrl(format!("无效地址：{error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(GuardError::InvalidUrl("只允许 http/https 地址".to_owned()));
    }
    let host = url
        .host_str()
        .ok_or_else(|| GuardError::InvalidUrl("地址缺少主机名".to_owned()))?;
    if options.allow_private_network {
        return Ok(());
    }
    if is_private_or_local_host(host) {
        return Err(GuardError::Blocked(format!("非公网主机 {host}")));
    }
    if let Some(blocked_ip) = first_blocked_ip(host) {
        return Err(GuardError::Blocked(format!(
            "域名 {host} 解析到非公网地址 {blocked_ip}（若使用代理 TUN 或 hosts 请检查分流规则）"
        )));
    }
    Ok(())
}

const DNS_CACHE_TTL: Duration = Duration::from_secs(60);
const DNS_FAILURE_TTL: Duration = Duration::from_secs(5);
const DNS_CACHE_LIMIT: usize = 256;

struct DnsEntry {
    checked_at: Instant,
    blocked_ip: Option<IpAddr>,
    failed: bool,
}

impl DnsEntry {
    fn ttl(&self) -> Duration {
        if self.failed {
            DNS_FAILURE_TTL
        } else {
            DNS_CACHE_TTL
        }
    }
}

static DNS_CACHE: OnceLock<Mutex<HashMap<String, DnsEntry>>> = OnceLock::new();

fn insert_dns_cache(
    entries: &mut HashMap<String, DnsEntry>,
    host: String,
    blocked_ip: Option<IpAddr>,
    failed: bool,
) {
    // 缓存只服务于预检；连接期 `PublicOnlyResolver` 始终实时解析，防止 DNS Rebinding。
    if entries.len() >= DNS_CACHE_LIMIT && !entries.contains_key(&host) {
        entries.clear();
    }
    entries.insert(
        host,
        DnsEntry {
            checked_at: Instant::now(),
            blocked_ip,
            failed,
        },
    );
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// 连接阶段的 DNS 解析器：在真正建立 TCP 连接前过滤所有非公网地址（兼容 TUN Fake-IP）。
///
/// 仅靠请求前的字符串/DNS 预检无法防住 DNS Rebinding：预检时域名指向公网，
/// `reqwest` 建连时再解析一次可能已变回 `127.0.0.1`。把过滤放在 `Resolve`
/// 内部，预检与建连使用同一套判定，攻击窗口随之消失。
#[derive(Clone, Copy, Debug, Default)]
pub struct PublicOnlyResolver;

impl Resolve for PublicOnlyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            // `reqwest::blocking` 的运行时是单线程的，future 内同步解析会阻塞同一客户端上
            // 的所有并发请求，也让连接/总超时无法在 DNS 阶段生效。解析放到阻塞线程池执行。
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

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use super::{
        GuardOptions, check_url, follow_system_proxy, is_allowed_resolved_ip,
        is_private_or_local_host, is_public_ip, is_tun_fake_ip, set_follow_system_proxy,
    };

    #[test]
    fn blocks_private_and_reserved_ipv4() {
        for ip in [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(10, 0, 0, 1),
            Ipv4Addr::new(172, 16, 0, 1),
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(198, 18, 0, 1),
            Ipv4Addr::BROADCAST,
        ] {
            assert!(!is_public_ip(IpAddr::V4(ip)), "{ip} 应判定为非公网");
        }
        assert!(is_public_ip(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))));
    }

    #[test]
    fn nat64_follows_the_embedded_ipv4() {
        // 64:ff9b::7f00:1 内嵌 127.0.0.1，必须拦截。
        let loopback: Ipv6Addr = "64:ff9b::7f00:1".parse().expect("NAT64 地址");
        assert!(!is_public_ip(IpAddr::V6(loopback)));
        // 64:ff9b::808:808 内嵌 8.8.8.8，应视为公网。
        let public: Ipv6Addr = "64:ff9b::808:808".parse().expect("NAT64 地址");
        assert!(is_public_ip(IpAddr::V6(public)));
    }

    #[test]
    fn tun_fake_ip_is_allowed_only_for_resolution() {
        let fake = IpAddr::V4(Ipv4Addr::new(198, 18, 0, 7));
        assert!(is_tun_fake_ip(fake));
        assert!(is_allowed_resolved_ip(fake));
        assert!(!is_public_ip(fake));
    }

    #[test]
    fn literal_hosts_are_blocked_before_any_dns_query() {
        for raw in [
            "http://127.0.0.1:8080/a",
            "http://[::1]/a",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.5/a",
            "http://0.0.0.0/a",
            "http://localhost/a",
            "http://nas.local/a",
            "http://intranet/a",
            "file:///etc/passwd",
        ] {
            assert!(
                check_url(raw, GuardOptions::default()).is_err(),
                "{raw} 必须在发送前被拦截"
            );
        }
        assert!(check_url("https://1.1.1.1/a", GuardOptions::default()).is_ok());
    }

    #[test]
    fn allow_private_network_skips_only_the_resolution_guard() {
        let options = GuardOptions {
            allow_private_network: true,
        };
        assert!(check_url("http://192.168.1.20:4533/rest/ping", options).is_ok());
        assert!(is_private_or_local_host("[fd00::1]"));
        assert!(!is_private_or_local_host("[2606:4700:4700::1111]"));
    }

    #[test]
    fn proxy_policy_defaults_to_following_the_system_and_can_be_disabled() {
        let original = follow_system_proxy();
        set_follow_system_proxy(true);
        assert!(follow_system_proxy());
        set_follow_system_proxy(false);
        assert!(!follow_system_proxy());
        set_follow_system_proxy(original);
    }
}
