//! 权限门控。所有宿主能力（HTTP、媒体 CDN、凭据、存储、播放控制）都必须先经过这里，
//! 不允许插件直接拿到 `reqwest::Client` 或文件句柄。

use capstan_net_guard::{GuardError, is_system_proxy_active, verify_host_resolution_with_proxy};
pub use capstan_net_guard::{
    PublicOnlyResolver, is_private_or_local_host, is_private_or_local_ip, is_tun_fake_ip,
};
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

    /// 校验插件通过 `host-http` 主动发起的 API 请求。仅允许 `http` 与 `https`；公网地址
    /// 必须命中 `network` 域名白名单；回环、链路本地与私网地址默认一律拦截以防 SSRF，
    /// 仅在显式授予 `network.private` 时放行。
    pub fn authorize_url(&self, raw: &str) -> Result<Url, HostError> {
        self.authorize_url_with_proxy(raw, default_proxy_active())
    }

    /// 同 [`Self::authorize_url`]，允许调用方显式指定代理是否生效（用于显式代理或单测直连口径）。
    pub fn authorize_url_with_proxy(
        &self,
        raw: &str,
        proxy_active: bool,
    ) -> Result<Url, HostError> {
        self.authorize_url_with_verifier(raw, |host| {
            verify_host_resolution_with_proxy(host, proxy_active)
        })
    }

    fn authorize_url_with_verifier(
        &self,
        raw: &str,
        verify_dns: impl FnOnce(&str) -> Result<(), GuardError>,
    ) -> Result<Url, HostError> {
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
        // 代理生效时解析失败按 fail-closed 处理：目标由代理端解析，本地是唯一预检点。
        if !self.permissions.allows_private_network() {
            verify_dns(host)
                .map_err(|error| HostError::Network(format!("已按防 SSRF 策略拦截：{error}")))?;
        }
        Ok(url)
    }

    /// 校验插件返回的音频流与封面地址，由宿主音频及封面引擎拉取。支持 `network` 白名单、
    /// `media_domains` 通配白名单，或 `media_cdn = true` 的公网 CDN 拉取。回环、链路本地
    /// 与私网地址一律按 SSRF 拦截，除非插件显式获得 `network.private` 权限访问局域网自建服务。
    pub fn authorize_media_url(&self, raw: &str) -> Result<Url, HostError> {
        self.authorize_media_url_with_proxy(raw, default_proxy_active())
    }

    /// 同 [`Self::authorize_media_url`]，允许调用方显式指定代理是否生效。
    pub fn authorize_media_url_with_proxy(
        &self,
        raw: &str,
        proxy_active: bool,
    ) -> Result<Url, HostError> {
        self.authorize_media_url_with_verifier(raw, |host| {
            verify_host_resolution_with_proxy(host, proxy_active)
        })
    }

    fn authorize_media_url_with_verifier(
        &self,
        raw: &str,
        verify_dns: impl FnOnce(&str) -> Result<(), GuardError>,
    ) -> Result<Url, HostError> {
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
        if !self.permissions.allows_private_network() {
            verify_dns(host)
                .map_err(|error| HostError::Network(format!("已按防 SSRF 策略拦截：{error}")))?;
        }
        Ok(url)
    }
}

/// 单测构建下 HTTP 客户端已显式 `.no_proxy()` 直连，预检口径同步按直连处理，
/// 避免开发者宿主机开启系统代理时导致不可解析的 RFC 2606 测试域名误败；
/// 显式代理场景由 `authorize_*_with_proxy(..., true)` 与 `HttpProxy::new_with_proxy` 强制 fail-closed。
fn default_proxy_active() -> bool {
    !cfg!(test) && is_system_proxy_active()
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
        use capstan_net_guard::is_allowed_resolved_ip;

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

    #[test]
    fn proxy_mode_fails_closed_when_dns_cannot_resolve() {
        use capstan_net_guard::GuardError;

        let gate = gate(&PermissionSpec {
            network: vec!["*.example.invalid".to_owned()],
            media_cdn: true,
            ..PermissionSpec::default()
        });
        let fail_closed = |host: &str| Err(GuardError::Blocked(format!("{host} 无法本地解析")));
        let api_err = gate
            .authorize_url_with_verifier("https://api.example.invalid/v1", fail_closed)
            .expect_err("代理模式下 DNS 复核拒绝时必须拦截 API 请求");
        assert!(matches!(api_err, HostError::Network(_)));

        let media_err = gate
            .authorize_media_url_with_verifier(
                "https://cdn.example.invalid/track.flac",
                fail_closed,
            )
            .expect_err("代理模式下 DNS 复核拒绝时必须拦截媒体请求");
        assert!(matches!(media_err, HostError::Network(_)));
    }
}
