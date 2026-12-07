//! 权限门控。所有宿主能力（HTTP、媒体 CDN、凭据、存储、播放控制）都必须先经过这里，
//! 不允许插件直接拿到 `reqwest::Client` 或文件句柄。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use capstan_plugin_api::{Permission, PermissionSet};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use url::Url;

use crate::error::HostError;

/// DNS 解析结果缓存时长，避免对同一封面/媒体域名在 UI 热路径重复解析。
const DNS_CACHE_TTL: Duration = Duration::from_secs(60);
const DNS_CACHE_LIMIT: usize = 256;

struct DnsEntry {
    checked_at: Instant,
    /// 只缓存「解析成功且结论明确」的结果；解析失败不能当成公网地址缓存。
    blocked_ip: Option<IpAddr>,
}

static DNS_CACHE: OnceLock<Mutex<HashMap<String, DnsEntry>>> = OnceLock::new();

#[derive(Clone, Debug)]
pub struct PermissionGate {
    plugin: String,
    permissions: PermissionSet,
}

impl PermissionGate {
    #[must_use]
    pub fn new(plugin: impl Into<String>, permissions: PermissionSet) -> Self {
        Self {
            plugin: plugin.into(),
            permissions,
        }
    }

    #[must_use]
    pub fn permissions(&self) -> &PermissionSet {
        &self.permissions
    }

    #[must_use]
    pub fn allows(&self, permission: Permission) -> bool {
        self.permissions.contains(permission)
    }

    pub fn require(&self, permission: Permission) -> Result<(), HostError> {
        if self.allows(permission) {
            Ok(())
        } else {
            Err(HostError::PermissionDenied {
                plugin: self.plugin.clone(),
                permission,
            })
        }
    }

    /// 校验插件通过 `host-http` 主动发起的 API 请求。仅允许 `http` 与 `https`；公网地址
    /// 必须命中 `network` 域名白名单；回环、链路本地与私网地址默认一律拦截以防 SSRF，
    /// 仅在显式授予 `network.private` 时放行。
    pub fn authorize_url(&self, raw: &str) -> Result<Url, HostError> {
        let url = parse_http_url(&self.plugin, raw)?;
        let host = extract_host(&self.plugin, raw, &url)?;
        // 顺序很重要：IP 字面量判定是纯字符串运算，不需要解析；权限与白名单必须
        // 在任何 DNS 查询之前完成，否则零权限插件就能用子域名编码把数据外泄出去。
        if is_private_or_local_host(host) {
            self.require(Permission::PrivateNetwork)?;
            return Ok(url);
        }
        self.require(Permission::Network)?;
        if !self.permissions.allows_host(host) {
            return Err(HostError::NetworkDenied {
                plugin: self.plugin.clone(),
                url: raw.to_owned(),
            });
        }
        // 已获授权的域名再做一次解析结果复核，拦截公网域名 A 记录指向内网的写法；
        // 兼容代理软件 TUN Fake-IP（198.18.0.0/15 与 fc00::/18），不误杀正常公网域名。
        if !self.permissions.allows_private_network()
            && let Some(blocked_ip) = resolves_to_private_or_local(host)
        {
            return Err(HostError::Network(format!(
                "域名 {host} 解析到非公网地址 {blocked_ip}，已按防 SSRF 策略拦截（若使用代理 TUN 或 hosts 请检查分流规则）"
            )));
        }
        Ok(url)
    }

    /// 校验插件返回的音频流与封面地址，由宿主音频及封面引擎拉取。支持 `network` 白名单、
    /// `media_domains` 通配白名单，或 `media_cdn = true` 的公网 CDN 拉取。回环、链路本地
    /// 与私网地址一律按 SSRF 拦截，除非插件显式获得 `network.private` 权限访问局域网自建服务。
    pub fn authorize_media_url(&self, raw: &str) -> Result<Url, HostError> {
        let url = parse_http_url(&self.plugin, raw)?;
        let host = extract_host(&self.plugin, raw, &url)?;
        if is_private_or_local_host(host) {
            if self.permissions.allows_private_network() {
                return Ok(url);
            }
            return Err(HostError::NetworkDenied {
                plugin: self.plugin.clone(),
                url: raw.to_owned(),
            });
        }
        // 域名白名单同样先于 DNS，只有被授权的媒体域名才允许解析。
        if !self.permissions.allows_media_host(host) {
            return Err(HostError::NetworkDenied {
                plugin: self.plugin.clone(),
                url: raw.to_owned(),
            });
        }
        if !self.permissions.allows_private_network()
            && let Some(blocked_ip) = resolves_to_private_or_local(host)
        {
            return Err(HostError::Network(format!(
                "媒体域名 {host} 解析到非公网地址 {blocked_ip}，已按防 SSRF 策略拦截（若使用代理 TUN 或 hosts 请检查分流规则）"
            )));
        }
        Ok(url)
    }
}

fn parse_http_url(plugin: &str, raw: &str) -> Result<Url, HostError> {
    let url = Url::parse(raw).map_err(|error| HostError::Network(error.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(HostError::NetworkDenied {
            plugin: plugin.to_owned(),
            url: raw.to_owned(),
        });
    }
    Ok(url)
}

fn extract_host<'a>(plugin: &str, raw: &str, url: &'a Url) -> Result<&'a str, HostError> {
    url.host_str().ok_or_else(|| HostError::NetworkDenied {
        plugin: plugin.to_owned(),
        url: raw.to_owned(),
    })
}

/// 判断主机名或 IP 字面量是否指向本机、链路本地、局域网或内网保留段（SSRF 拦截基础）。
#[must_use]
pub fn is_private_or_local_host(host: &str) -> bool {
    let trimmed = normalize_host(host);
    if trimmed.is_empty() {
        return true;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return is_private_or_local_ip(ip);
    }
    if trimmed == "localhost"
        || trimmed.ends_with(".home.arpa")
        || !trimmed.contains('.')
        || matches!(
            trimmed.rsplit('.').next(),
            Some("localhost" | "local" | "internal" | "lan")
        )
    {
        return true;
    }
    false
}

/// 在字面量判定之外再做一次 DNS 解析：插件把自己的公网域名 A 记录指向回环/内网时，
/// 仅比对字符串无法发现，必须在放行前检查解析结果。
///
/// 只应由已通过权限与白名单校验的调用方使用，否则会变成零权限 DNS 外泄通道。
fn resolves_to_private_or_local(host: &str) -> Option<IpAddr> {
    let normalized = normalize_host(host);
    // 已是 IP 字面量时上面的判定已经覆盖，无需再走一次解析。
    if normalized.is_empty() || normalized.parse::<IpAddr>().is_ok() {
        return None;
    }
    let cache = DNS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(entries) = cache.lock()
        && let Some(entry) = entries.get(&normalized)
        && entry.checked_at.elapsed() < DNS_CACHE_TTL
    {
        return entry.blocked_ip;
    }
    // 解析失败交给真正的连接阶段报错，这里不额外拦截，避免离线时误伤全部公网域名；
    // 关键是不能把“失败”当作“公网”缓存 60 秒，后续连接期还有 [`PublicOnlyResolver`]
    // 对每个实际连接地址做二次过滤。
    let Ok(addrs) = (normalized.as_str(), 0u16).to_socket_addrs() else {
        return None;
    };
    let mut blocked_ip = None;
    let mut any = false;
    for addr in addrs {
        any = true;
        if !is_allowed_resolved_ip(addr.ip()) {
            blocked_ip = Some(addr.ip());
            break;
        }
    }
    if !any {
        return None;
    }
    if let Ok(mut entries) = cache.lock() {
        if entries.len() >= DNS_CACHE_LIMIT {
            entries.clear();
        }
        entries.insert(
            normalized,
            DnsEntry {
                checked_at: Instant::now(),
                blocked_ip,
            },
        );
    }
    blocked_ip
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// 判断 IPv4 / IPv6 地址是否属于非公网范围（含 IPv4-mapped IPv6 与 CGNAT 100.64.0.0/10）。
#[must_use]
pub fn is_private_or_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_or_local_ipv4(v4),
        IpAddr::V6(v6) => is_private_or_local_ipv6(v6),
    }
}

fn is_private_or_local_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    let is_benchmark = octets[0] == 198 && matches!(octets[1], 18 | 19);
    // 0.0.0.0/8 整段都是“本网络”，不只是 0.0.0.0 本身。
    let is_this_network = octets[0] == 0;
    // 192.0.0.0/24 是 IETF 协议专用段，常被内网设备误用。
    let is_ietf_protocol = octets[0] == 192 && octets[1] == 0 && octets[2] == 0;
    // 240.0.0.0/4（含 255.255.255.255）永远不是可路由公网地址。
    let is_reserved = octets[0] >= 240;
    ip.is_loopback()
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
        || is_reserved
}

fn is_private_or_local_ipv6(ip: Ipv6Addr) -> bool {
    // `to_ipv4` 同时覆盖 IPv4-mapped（::ffff:a.b.c.d）与已废弃的 IPv4-compatible
    // 形式（::a.b.c.d）；后者可被用来绕过只检查 mapped 前缀的实现。
    if let Some(v4) = ip.to_ipv4() {
        return is_private_or_local_ipv4(v4);
    }
    let segments = ip.segments();
    let is_unique_local = (segments[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segments[0] & 0xffc0) == 0xfe80;
    let is_site_local = (segments[0] & 0xffc0) == 0xfec0;
    let is_documentation = segments[0] == 0x2001 && segments[1] == 0x0db8;
    // NAT64 64:ff9b::/96 内嵌一个 IPv4 地址。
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
        return is_private_or_local_ipv4(v4);
    }
    // 6to4 2002::/16 把 IPv4 放在第 2、3 段。
    if segments[0] == 0x2002 {
        let v4 = Ipv4Addr::new(
            (segments[1] >> 8) as u8,
            segments[1] as u8,
            (segments[2] >> 8) as u8,
            segments[2] as u8,
        );
        if is_private_or_local_ipv4(v4) {
            return true;
        }
    }
    // Teredo 2001:0000::/32 的客户端地址通常映射到私有 IPv4，整段按非公网处理。
    let is_teredo = segments[0] == 0x2001 && segments[1] == 0;
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_unique_local
        || is_link_local
        || is_site_local
        || is_documentation
        || is_teredo
}

/// 只有可路由的公网单播地址才返回 `true`。字面量 IP 校验严格使用这一判定。
#[must_use]
pub fn is_public_ip(ip: IpAddr) -> bool {
    !is_private_or_local_ip(ip)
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
            let resolved = tokio_blocking_resolve(&host)
                .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })?;
            if resolved.is_empty() {
                return Err("域名没有解析到任何地址".into());
            }
            if let Some(blocked) = resolved
                .iter()
                .find(|addr| !is_allowed_resolved_ip(addr.ip()))
            {
                return Err(format!(
                    "域名 {host} 解析到非公网地址 {}，已拦截（若使用代理 TUN 或 hosts 请检查分流规则）",
                    blocked.ip()
                )
                .into());
            }
            Ok(Box::new(resolved.into_iter()) as Addrs)
        })
    }
}

fn tokio_blocking_resolve(host: &str) -> std::io::Result<Vec<SocketAddr>> {
    // `reqwest::blocking` 在自己的运行时线程上轮询该 future；这里同步解析一次，
    // 与预检行为一致，避免额外引入异步 DNS 依赖。
    (host, 0u16).to_socket_addrs().map(Iterator::collect)
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use capstan_plugin_api::{PermissionSet, PermissionSpec};

    use super::{PermissionGate, is_private_or_local_host, is_private_or_local_ip};
    use crate::error::HostError;

    fn gate(spec: &PermissionSpec) -> PermissionGate {
        PermissionGate::new(
            "com.example.test",
            PermissionSet::from_spec(spec).expect("权限声明"),
        )
    }

    #[test]
    fn only_whitelisted_https_hosts_pass() {
        let gate = gate(&PermissionSpec {
            network: vec!["*.example.com".to_owned()],
            ..PermissionSpec::default()
        });
        assert!(gate.authorize_url("https://api.example.com/v1").is_ok());
        assert!(gate.authorize_url("https://example.com/v1").is_err());
        assert!(
            gate.authorize_url("https://evil.example.com.evil/v1")
                .is_err()
        );
        assert!(gate.authorize_url("file:///etc/passwd").is_err());
        assert!(gate.authorize_url("http://127.0.0.1:8080").is_err());
    }

    #[test]
    fn missing_network_permission_is_not_bypassed_by_a_domain_match() {
        let gate = gate(&PermissionSpec::default());
        let error = gate
            .authorize_url("https://api.example.com")
            .expect_err("无网络权限必须拒绝");
        assert!(matches!(error, HostError::PermissionDenied { .. }));
    }

    #[test]
    fn media_cdn_allows_public_streams_but_blocks_ssrf_targets() {
        let gate = gate(&PermissionSpec {
            network: vec!["music.163.com".to_owned()],
            media_cdn: true,
            ..PermissionSpec::default()
        });
        assert!(
            gate.authorize_media_url("https://m801.music.126.net/song.flac")
                .is_ok(),
            "公网媒体 CDN 应放行"
        );
        for blocked in [
            "http://127.0.0.1:4533/rest/stream",
            "http://[::1]:4533/rest/stream",
            "http://[::ffff:127.0.0.1]/secret",
            "http://169.254.169.254/latest/meta-data",
            "http://192.168.1.10:4533/stream",
            "http://10.0.0.5/stream",
            "http://localhost:8080/audio",
            "http://nas.local/music.flac",
        ] {
            assert!(
                gate.authorize_media_url(blocked).is_err(),
                "SSRF 目标 {blocked} 必须拦截"
            );
        }
        assert!(
            gate.authorize_url("https://m801.music.126.net/api")
                .is_err(),
            "media_cdn 不能绕过 host-http 的 API 白名单"
        );
    }

    #[test]
    fn explicit_private_network_permission_unlocks_lan_self_hosted_servers() {
        let gate = gate(&PermissionSpec {
            allow_private_network: true,
            ..PermissionSpec::default()
        });
        assert!(
            gate.authorize_url("http://192.168.1.20:4533/rest/ping")
                .is_ok()
        );
        assert!(
            gate.authorize_media_url("http://nas.local:4533/rest/stream")
                .is_ok()
        );
        assert!(is_private_or_local_host("100.64.0.1"));
        assert!(!is_private_or_local_ip(
            "1.1.1.1".parse::<IpAddr>().expect("公网 IP")
        ));
    }

    #[test]
    fn resolved_tun_fake_ip_is_allowed_while_literals_and_real_lan_stay_blocked() {
        use super::is_allowed_resolved_ip;

        // Clash / Mihomo / sing-box / Surge TUN Fake-IP 段对域名解析结果放行。
        for fake in [
            "198.18.0.1",
            "198.19.255.254",
            "::ffff:198.18.0.12",
            "fc00::1",
            "fc00:3fff::1",
        ] {
            let ip: IpAddr = fake.parse().expect("合法 IP");
            assert!(
                is_allowed_resolved_ip(ip),
                "TUN Fake-IP {fake} 应对域名解析结果放行"
            );
            assert!(
                is_private_or_local_host(fake),
                "字面量 URL {fake} 仍必须被拦截"
            );
        }

        // 真实回环、私网、云元数据、CGNAT、真实 IPv6 ULA（fd00::/8）与越界 fc00 必须继续拦截。
        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fc00:4000::1",
            "fe80::1",
        ] {
            let ip: IpAddr = blocked.parse().expect("合法 IP");
            assert!(
                !is_allowed_resolved_ip(ip),
                "非公网地址 {blocked} 不得被放行"
            );
        }
    }
}
