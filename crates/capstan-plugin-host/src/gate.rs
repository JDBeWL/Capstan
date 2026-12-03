//! 权限门控。所有宿主能力（HTTP、媒体 CDN、凭据、存储、播放控制）都必须先经过这里，
//! 不允许插件直接拿到 `reqwest::Client` 或文件句柄。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use capstan_plugin_api::{Permission, PermissionSet};
use url::Url;

use crate::error::HostError;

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

    /// 校验插件通过 `host-http` 主动发起的 API 请求：
    /// - 仅允许 `http` / `https`；
    /// - 公网地址必须命中 `network` 域名白名单；
    /// - 回环/链路本地/私网地址默认一律拦截（防 SSRF），仅在显式授予 `network.private` 时放行。
    pub fn authorize_url(&self, raw: &str) -> Result<Url, HostError> {
        let url = parse_http_url(&self.plugin, raw)?;
        let host = extract_host(&self.plugin, raw, &url)?;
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
        Ok(url)
    }

    /// 校验插件返回的音频流 / 封面地址（由宿主音频与封面引擎拉取）：
    /// - 支持 `network` 白名单、`media_domains` 通配白名单，或 `media_cdn = true` 的公网 CDN 拉取；
    /// - 无论是否开启 `media_cdn`，回环/链路本地/私网地址都强制防 SSRF 拦截，
    ///   除非插件显式获得 `network.private` 权限（面向局域网自建服如 Navidrome / Jellyfin）。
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
        if !self.permissions.allows_media_host(host) {
            return Err(HostError::NetworkDenied {
                plugin: self.plugin.clone(),
                url: raw.to_owned(),
            });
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
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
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
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || is_cgnat
        || is_benchmark
}

fn is_private_or_local_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_private_or_local_ipv4(mapped);
    }
    let segments = ip.segments();
    let is_unique_local = (segments[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segments[0] & 0xffc0) == 0xfe80;
    ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || is_unique_local || is_link_local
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
}
