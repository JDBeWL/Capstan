//! 媒体 URL 门控、受控重定向、请求头透传与 HTTP 客户端构造。

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{HeaderName, HeaderValue, RANGE};
use url::Url;

use capstan_net_guard::{GuardOptions, PublicOnlyResolver, check_url};

use crate::error::{AudioError, Result};

/// 单次读超时。响应头正常返回后若正文传输中途卡死（TCP 半开连接），`read()` 会
/// 永久阻塞，`CancelReader` 与 `DeadlineReader` 的前置检查等不到下一轮，单线程
/// `AudioLoader` 与退出流程都会被拖死。25 秒远大于正常包间隔，又能及时返回错误。
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(25);
/// 手动跟随 30x 的最大跳数。
pub(super) const MAX_REDIRECTS: usize = 5;

/// 403/410 短链过期时的 URL 续签回调。
#[derive(Clone)]
pub struct UrlRefresher(Arc<dyn Fn() -> Option<String> + Send + Sync>);

impl UrlRefresher {
    pub fn new(f: impl Fn() -> Option<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    pub fn refresh(&self) -> Option<String> {
        (self.0)()
    }
}

impl std::fmt::Debug for UrlRefresher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UrlRefresher(..)")
    }
}

impl PartialEq for UrlRefresher {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for UrlRefresher {}

type UrlCheck = dyn Fn(&str) -> std::result::Result<(), String> + Send + Sync;

/// 媒体 URL 门控回调。宿主在播放线程上复核 HLS 变体、分片与 403 续签地址，把插件
/// 权限校验覆盖到播放列表文本派生出的每个请求地址。`allows_private_network` 必须与
/// 该门控的权限策略一致；插件拿到 `network.private` 时不能挂仅公网 DNS 解析器。
#[derive(Clone)]
pub struct UrlGuard {
    check: Arc<UrlCheck>,
    allows_private_network: bool,
}

impl UrlGuard {
    pub fn new(
        check: impl Fn(&str) -> std::result::Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            check: Arc::new(check),
            allows_private_network: false,
        }
    }

    /// 标记该门控允许访问局域网与回环地址（对应插件权限 `network.private`）。
    #[must_use]
    pub const fn allowing_private_network(mut self, allowed: bool) -> Self {
        self.allows_private_network = allowed;
        self
    }

    /// 门控策略是否放行局域网地址。
    #[must_use]
    pub const fn allows_private_network(&self) -> bool {
        self.allows_private_network
    }

    pub(super) fn check(&self, url: &str) -> Result<()> {
        (self.check)(url).map_err(|reason| AudioError::Network(format!("媒体地址被拒绝：{reason}")))
    }
}

impl std::fmt::Debug for UrlGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UrlGuard(..)")
    }
}

impl PartialEq for UrlGuard {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.check, &other.check)
            && self.allows_private_network == other.allows_private_network
    }
}

impl Eq for UrlGuard {}

pub(super) fn send_with_refresh(
    client: &Client,
    url: &str,
    headers: &[(String, String)],
    with_range: bool,
    refresh: Option<&UrlRefresher>,
    guard: Option<&UrlGuard>,
) -> Result<Response> {
    let allow_private = guard_allows_private(guard) || cfg!(test);
    let mut current = url.to_owned();
    for attempt in 0..2 {
        let response = send_with_redirects(
            client,
            url,
            &current,
            headers,
            with_range,
            guard,
            allow_private,
        )?;
        if matches!(response.status(), StatusCode::FORBIDDEN | StatusCode::GONE)
            && attempt == 0
            && let Some(refresher) = refresh
            && let Some(next_url) = refresher.refresh()
        {
            current = next_url;
            continue;
        }
        if !response.status().is_success() {
            return Err(AudioError::Network(format!(
                "{current} 返回 HTTP {}",
                response.status()
            )));
        }
        return Ok(response);
    }
    Err(AudioError::Network("HTTP 授权续签失败".to_owned()))
}

/// 受控跟随 301/302/303/307/308。reqwest 关闭了自动重定向，否则 30x 会绕过
/// 插件权限与 SSRF 门控；但完全不跟随又会让 CDN 直链直接报 302 失败。
pub(super) fn send_with_redirects(
    client: &Client,
    origin: &str,
    url: &str,
    headers: &[(String, String)],
    with_range: bool,
    guard: Option<&UrlGuard>,
    allow_private: bool,
) -> Result<Response> {
    let mut current = Url::parse(url).map_err(|error| AudioError::Network(error.to_string()))?;
    for _ in 0..=MAX_REDIRECTS {
        guard_url(guard, current.as_str())?;
        ensure_media_url(&current, allow_private)?;
        let mut request = client.get(current.as_str());
        if with_range {
            request = request.header(RANGE, "bytes=0-");
        }
        request = apply_headers_if_same_origin(request, headers, origin, current.as_str())?;
        let response = request
            .send()
            .map_err(|error| AudioError::Network(error.to_string()))?;
        if matches!(
            response.status(),
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    AudioError::Network(format!(
                        "{current} 返回 HTTP {} 但缺少 Location",
                        response.status().as_u16()
                    ))
                })?;
            let next = current.join(location).map_err(|error| {
                AudioError::Network(format!("无效重定向地址 {location}：{error}"))
            })?;
            if current.scheme() == "https" && next.scheme() != "https" {
                return Err(AudioError::Network(format!(
                    "拒绝 HTTPS 降级重定向：{next}"
                )));
            }
            current = next;
            continue;
        }
        return Ok(response);
    }
    Err(AudioError::Network("HTTP 重定向次数过多".to_owned()))
}

/// 未显式授权局域网时，媒体地址只能指向公网。统一委托 net-guard，字面量与本地
/// DNS 预检都会执行；系统代理生效时解析失败按 fail-closed 处理，避免目标地址
/// 完全由代理端解析时绕过 SSRF 防线。
pub(super) fn ensure_media_url(url: &Url, allow_private: bool) -> Result<()> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(AudioError::Network(format!(
            "只允许 http/https 媒体地址：{url}"
        )));
    }
    if allow_private {
        return Ok(());
    }
    check_url(url.as_str(), GuardOptions::default())
        .map_err(|error| AudioError::Network(format!("媒体地址未通过 SSRF 校验：{error}")))
}

pub(super) fn guard_allows_private(guard: Option<&UrlGuard>) -> bool {
    guard.is_some_and(UrlGuard::allows_private_network)
}

/// 只有同源（scheme + host + 有效端口）才附带调用方提供的认证头。HLS 分片、
/// 403 续签后的新地址可能落到另一个 CDN 域，把 Authorization/Cookie 无条件
/// 透传过去等于把凭据送给任意重定向目标。
pub(super) fn apply_headers_if_same_origin(
    request: RequestBuilder,
    headers: &[(String, String)],
    origin: &str,
    target: &str,
) -> Result<RequestBuilder> {
    if same_origin(origin, target) {
        apply_headers(request, headers)
    } else {
        Ok(request)
    }
}

fn apply_headers(
    mut request: RequestBuilder,
    headers: &[(String, String)],
) -> Result<RequestBuilder> {
    for (name, value) in headers {
        if is_forbidden_header(name) {
            continue;
        }
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| AudioError::Network(format!("无效请求头名称 {name}：{error}")))?;
        let header_value = HeaderValue::from_str(value)
            .map_err(|error| AudioError::Network(format!("无效请求头值 {name}：{error}")))?;
        request = request.header(header_name, header_value);
    }
    Ok(request)
}

/// 与插件宿主保持同一套逐跳头黑名单，`Host` 会绕过虚拟主机判定，
/// `Proxy-Authorization` 会泄露宿主代理凭据，`Range` 由媒体层自行控制。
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

/// 同源判定由 `scheme + host + 有效端口` 组成。认证头只能在同一源内复用。
fn same_origin(left: &str, right: &str) -> bool {
    let (Ok(left), Ok(right)) = (Url::parse(left), Url::parse(right)) else {
        return false;
    };
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
}

/// 远程抓取客户端。默认拒绝非公网解析结果；调用方门控明确允许局域网时
/// 改用一个不带过滤解析器的客户端，否则 `nas.local` 这类域名永远连不上。
pub(super) fn remote_client(allows_private_network: bool) -> Result<&'static Client> {
    static PUBLIC_CLIENT: OnceLock<Client> = OnceLock::new();
    static PRIVATE_CLIENT: OnceLock<Client> = OnceLock::new();
    let slot = if allows_private_network {
        &PRIVATE_CLIENT
    } else {
        &PUBLIC_CLIENT
    };
    if let Some(client) = slot.get() {
        return Ok(client);
    }
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Capstan/MediaInput");
    // 默认跟随系统代理；代理模式下连接期解析器不生效，由 `UrlGuard` 的本地预检兜底。
    // 单测固定直连，避免宿主系统代理影响本地 wiremock 请求。
    if !capstan_net_guard::follow_system_proxy() || cfg!(test) {
        builder = builder.no_proxy();
    }
    if !allows_private_network {
        // 连接期解析结果二次过滤，堵住 DNS Rebinding。
        builder = builder.dns_resolver(Arc::new(PublicOnlyResolver));
    }
    let client = builder
        .build()
        .map_err(|error| AudioError::Network(error.to_string()))?;
    let _ = slot.set(client);
    slot.get()
        .ok_or_else(|| AudioError::Network("无法初始化安全 HTTP 客户端".to_owned()))
}

/// 默认公网 SSRF 策略，字面量检查与 DNS 预检均拒绝非公网地址。
pub(super) fn public_url_guard() -> UrlGuard {
    UrlGuard::new(|raw| check_url(raw, GuardOptions::default()).map_err(|error| error.to_string()))
}

#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub(super) fn guard_url(guard: Option<&UrlGuard>, url: &str) -> Result<()> {
    match guard {
        Some(guard) => guard.check(url),
        None => Ok(()),
    }
}

struct MediaClients {
    public: Client,
    private: Client,
}

static MEDIA_CLIENTS: OnceLock<std::result::Result<MediaClients, String>> = OnceLock::new();

/// 按局域网授权维度复用两个客户端。流式读取与整段下载共用同一套连接池与后台运行时，
/// 不再为两种用途各建一份完全相同的客户端。
pub(super) fn media_client(allow_private: bool) -> Result<&'static Client> {
    let clients = MEDIA_CLIENTS
        .get_or_init(|| build_media_clients().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| AudioError::Network(error.clone()))?;
    Ok(if allow_private {
        &clients.private
    } else {
        &clients.public
    })
}

fn build_media_clients() -> std::result::Result<MediaClients, reqwest::Error> {
    Ok(MediaClients {
        public: build_media_client(STREAM_READ_TIMEOUT, false)?,
        private: build_media_client(STREAM_READ_TIMEOUT, true)?,
    })
}

fn build_media_client(
    timeout: Duration,
    allow_private: bool,
) -> std::result::Result<Client, reqwest::Error> {
    let builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // `reqwest::blocking` 把 `timeout` 施加在响应体的每次 `read()` 上（见其 `Response::read`），
        // 因此这里等价于读超时，半开连接会在窗口内返回错误，而不是永久阻塞。
        .timeout(timeout)
        // 禁止自动跟随重定向，由 `send_with_redirects` 逐跳复核权限与 SSRF 后手动跟随。
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Capstan/MediaInput");
    // 默认跟随系统代理；关闭设置或单测时显式直连。
    let builder = if capstan_net_guard::follow_system_proxy() && !cfg!(test) {
        builder
    } else {
        builder.no_proxy()
    };
    let builder = if allow_private {
        builder
    } else {
        // 连接期解析结果二次过滤，堵住 DNS Rebinding；授权局域网的插件不能挂。
        builder.dns_resolver(Arc::new(PublicOnlyResolver))
    };
    builder.build()
}
