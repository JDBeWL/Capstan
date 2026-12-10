//! 插件宿主 HTTP 代理。请求先过域名白名单，再限制请求体、响应体与超时；
//! 禁止自动重定向，防止 30x 绕过白名单。

use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::error::HostError;
use crate::gate::{PermissionGate, PublicOnlyResolver};
use capstan_net_guard::{DeadlineReader, ProxyAwareResolver};

#[derive(Clone, Debug)]
pub struct HttpLimits {
    pub timeout: Duration,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
}

impl Default for HttpLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(15),
            max_request_bytes: 8 * 1024 * 1024,
            max_response_bytes: 16 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HostRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct HttpProxy {
    gate: PermissionGate,
    client: Client,
    limits: HttpLimits,
    /// 是否显式注入了代理；显式代理下预检一律按代理模式 fail-closed 处理。
    explicit_proxy: bool,
}

impl HttpProxy {
    pub fn new(gate: PermissionGate, limits: HttpLimits) -> Result<Self, HostError> {
        Self::build(gate, limits, None)
    }

    /// 仅供代理集成测试使用，注入显式代理，避免测试进程修改全局环境变量。
    #[doc(hidden)]
    pub fn new_with_proxy(
        gate: PermissionGate,
        limits: HttpLimits,
        proxy_url: &str,
    ) -> Result<Self, HostError> {
        Self::build(gate, limits, Some(proxy_url))
    }

    fn build(
        gate: PermissionGate,
        limits: HttpLimits,
        proxy_url: Option<&str>,
    ) -> Result<Self, HostError> {
        let mut builder = Client::builder()
            .timeout(limits.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Capstan-Plugin-Host/0.1");
        if let Some(proxy_url) = proxy_url {
            let proxy = reqwest::Proxy::all(proxy_url)
                .map_err(|error| HostError::Network(error.to_string()))?;
            // 显式代理优先于系统代理；关掉自动系统匹配，避免宿主代理配置干扰测试。
            builder = builder.no_proxy().proxy(proxy);
        } else if !capstan_net_guard::follow_system_proxy() || cfg!(test) {
            // 默认跟随系统代理。代理模式下连接期解析器不生效，SSRF 防线由
            // `PermissionGate::authorize_url` 的本地预检承担；关闭设置或单测时显式直连。
            builder = builder.no_proxy();
        }
        // 只有拿到 `network.private` 的插件才允许访问局域网服务。未授权时仍挂
        // 仅公网解析器，在连接阶段再拦一次 DNS Rebinding；已授权时不能再挂，
        // 否则 `nas.local` / `navidrome.lan` 这类域名会在建连解析期被无条件拒绝。
        if !gate.permissions().allows_private_network() {
            // 显式代理的主机名（如 `localhost`）也要在建连解析期放行，否则请求
            // 尚未到达代理就会被自身的公网解析器拦截。
            builder = match proxy_url {
                Some(proxy_url) => {
                    builder.dns_resolver(Arc::new(ProxyAwareResolver::from_proxy_url(proxy_url)))
                }
                None => builder.dns_resolver(Arc::new(PublicOnlyResolver)),
            };
        }
        let client = builder
            .build()
            .map_err(|error| HostError::Network(error.to_string()))?;
        Ok(Self {
            gate,
            client,
            limits,
            explicit_proxy: proxy_url.is_some(),
        })
    }

    pub fn fetch(&self, request: HostRequest) -> Result<HostResponse, HostError> {
        // 先校验请求体大小，避免超大请求体还触发阻塞式 DNS 预检。
        if request
            .body
            .as_ref()
            .is_some_and(|body| body.len() > self.limits.max_request_bytes)
        {
            return Err(HostError::BodyTooLarge(format!(
                "请求体超过 {} 字节",
                self.limits.max_request_bytes
            )));
        }
        let proxy_active =
            self.explicit_proxy || (!cfg!(test) && capstan_net_guard::is_system_proxy_active());
        let url = self
            .gate
            .authorize_url_with_proxy(&request.url, proxy_active)?;
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|error| HostError::Network(error.to_string()))?;
        let mut headers = HeaderMap::new();
        for (name, value) in &request.headers {
            if is_forbidden_header(name) {
                continue;
            }
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| HostError::Network(error.to_string()))?;
            let value = HeaderValue::from_str(value)
                .map_err(|error| HostError::Network(error.to_string()))?;
            headers.append(name, value);
        }

        let mut builder = self.client.request(method, url).headers(headers);
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        // 从发起请求开始算一个总截止时间，而不是只限制 `read()`。`reqwest` 的
        // `.timeout()` 仅约束单次读写，服务端先拖 15s 响应头、再慢速滴流正文时，
        // 单次超时会被反复重置，一次插件 HTTP 调用可占用 60s，突破 18s 的 WASM
        // epoch 预算，且宿主阻塞调用无法被 epoch 中断。
        let deadline = Instant::now() + self.limits.timeout;
        let response = builder
            .send()
            .map_err(|error| HostError::Network(error.to_string()))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    value.to_str().unwrap_or_default().to_owned(),
                )
            })
            .collect();
        let mut body = Vec::new();
        let mut reader = DeadlineReader::new(
            response.take(self.limits.max_response_bytes as u64 + 1),
            deadline,
        );
        reader
            .read_to_end(&mut body)
            .map_err(|error| HostError::Network(error.to_string()))?;
        if body.len() > self.limits.max_response_bytes {
            return Err(HostError::BodyTooLarge(format!(
                "响应体超过 {} 字节",
                self.limits.max_response_bytes
            )));
        }
        Ok(HostResponse {
            status,
            headers,
            body,
        })
    }
}

/// 插件不能覆写的逐跳与路由头。`Host` 会绕过虚拟主机与 SNI 判定，
/// `Proxy-Authorization` 会泄露宿主代理凭据，`Content-Length`/`Transfer-Encoding`
/// 与 reqwest 自身算出的长度冲突时可能造成请求边界歧义。
fn is_forbidden_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "proxy-authorization"
            | "proxy-connection"
            | "transfer-encoding"
            | "content-length"
            | "connection"
            | "upgrade"
            | "te"
            | "trailer"
            | "expect"
            | "range"
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use capstan_plugin_api::{PermissionSet, PermissionSpec};

    use super::{HostRequest, HttpLimits, HttpProxy};
    use crate::error::HostError;
    use crate::gate::PermissionGate;

    fn proxy(network: &[&str]) -> HttpProxy {
        let spec = PermissionSpec {
            network: network.iter().map(|value| (*value).to_owned()).collect(),
            ..PermissionSpec::default()
        };
        HttpProxy::new(
            PermissionGate::new(
                "com.example.test",
                PermissionSet::from_spec(&spec).expect("权限"),
            ),
            HttpLimits {
                timeout: Duration::from_secs(2),
                max_request_bytes: 1024,
                max_response_bytes: 1024,
            },
        )
        .expect("代理")
    }

    #[test]
    fn blocks_a_host_outside_the_whitelist_before_sending() {
        let proxy = proxy(&["allowed.example.com"]);
        let error = proxy
            .fetch(HostRequest {
                method: "GET".to_owned(),
                url: "https://blocked.example.com/".to_owned(),
                headers: Vec::new(),
                body: None,
            })
            .expect_err("应拒绝");
        assert!(matches!(error, HostError::NetworkDenied { .. }));
    }

    #[test]
    fn private_network_permission_can_reach_lan_domains_by_name() {
        let runtime = tokio::runtime::Runtime::new().expect("运行时");
        let server = runtime.block_on(wiremock::MockServer::start());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::path("/ping"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"pong"))
                .mount(&server)
                .await;
        });
        let port = server.address().port();

        let spec = PermissionSpec {
            allow_private_network: true,
            ..PermissionSpec::default()
        };
        let proxy = HttpProxy::new(
            PermissionGate::new(
                "com.example.test",
                PermissionSet::from_spec(&spec).expect("权限"),
            ),
            HttpLimits {
                timeout: Duration::from_secs(5),
                max_request_bytes: 1024,
                max_response_bytes: 1024,
            },
        )
        .expect("代理");

        let response = proxy
            .fetch(HostRequest {
                method: "GET".to_owned(),
                // 无条件挂 PublicOnlyResolver 会让 `localhost` 在建连解析期被拦截。
                url: format!("http://localhost:{port}/ping"),
                headers: Vec::new(),
                body: None,
            })
            .expect("拿到 network.private 后应能访问局域网域名");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"pong");
    }

    #[test]
    fn enforces_request_size_limit() {
        let proxy = proxy(&["allowed.example.com"]);
        let error = proxy
            .fetch(HostRequest {
                method: "POST".to_owned(),
                url: "https://allowed.example.com/upload".to_owned(),
                headers: Vec::new(),
                body: Some(vec![0; 2048]),
            })
            .expect_err("应拒绝超大请求体");
        assert!(matches!(error, HostError::BodyTooLarge(_)));
    }
}
