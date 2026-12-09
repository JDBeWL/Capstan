//! 小型远程资源（封面、头像等）的受控抓取。

use std::io::Read;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::blocking::Client;
use url::Url;

use capstan_net_guard::DeadlineReader;

use crate::error::{AudioError, Result};

use super::guard::{
    MAX_REDIRECTS, UrlGuard, apply_headers_if_same_origin, public_url_guard, remote_client,
};

const DEFAULT_MAX_REMOTE_BYTES: usize = 32 * 1024 * 1024;
/// 远程封面与头像等小资源的总截止时间。客户端仍按单次读 25 秒兜底半开连接，
/// 这里再限制整次抓取，避免服务端慢速滴流无限占用调用线程。
const REMOTE_FETCH_DEADLINE: Duration = Duration::from_secs(60);

/// 下载受大小限制的远程二进制资源，如远程封面。使用专用的 `reqwest` 客户端，默认
/// 跟随系统代理，代理主机本身由 `PublicOnlyResolver` 放行；代理模式下连接期的 DNS
/// 复核不生效，改由 `UrlGuard` 的本地预检兜底。
///
/// 默认按公网 SSRF 策略校验，只允许 `http` 与 `https`，拒绝回环、私网、链路本地、
/// 保留段与 IPv4 嵌入型 IPv6。插件或主题提供的封面地址不可信，不能直接交给 `reqwest`。
pub fn fetch_remote_bytes(
    url: &str,
    headers: &[(String, String)],
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let guard = public_url_guard();
    fetch_remote_bytes_guarded(url, headers, max_bytes, &guard)
}

/// 带调用方门控的远程资源拉取。媒体来源需要局域网或自定义策略时使用这一入口。
pub fn fetch_remote_bytes_guarded(
    url: &str,
    headers: &[(String, String)],
    max_bytes: usize,
    guard: &UrlGuard,
) -> Result<Vec<u8>> {
    // 客户端策略必须与调用方门控一致，已授权局域网的门控不能再被公网解析器拦下。
    let client = remote_client(guard.allows_private_network())?;
    fetch_remote_bytes_via(client, url, headers, max_bytes, guard)
}

/// 实际拉取逻辑。`client` 由调用方提供，测试可以用不带公网解析器的本地客户端。
pub(super) fn fetch_remote_bytes_via(
    client: &Client,
    url: &str,
    headers: &[(String, String)],
    max_bytes: usize,
    guard: &UrlGuard,
) -> Result<Vec<u8>> {
    let limit = if max_bytes == 0 {
        DEFAULT_MAX_REMOTE_BYTES
    } else {
        max_bytes
    };
    // 客户端关闭了自动重定向（否则 30x 会绕过门控），但封面与头像的 CDN 直链经常 301/302。
    // 这里逐跳复核门控后手动跟随，避免任意一次重定向都直接失败。
    let origin = Url::parse(url).map_err(|error| AudioError::Network(error.to_string()))?;
    let mut current = origin.clone();
    for _ in 0..=MAX_REDIRECTS {
        guard.check(current.as_str())?;
        let mut request = client.get(current.as_str());
        request =
            apply_headers_if_same_origin(request, headers, origin.as_str(), current.as_str())?;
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
        if !response.status().is_success() {
            return Err(AudioError::Network(format!(
                "{current} 返回 HTTP {}",
                response.status()
            )));
        }
        if response
            .content_length()
            .is_some_and(|len| len > limit as u64)
        {
            return Err(AudioError::Network("远程资源超出大小上限".to_owned()));
        }
        let mut out = Vec::new();
        let mut limited = DeadlineReader::with_timeout(
            response.take((limit as u64).saturating_add(1)),
            REMOTE_FETCH_DEADLINE,
        );
        limited
            .read_to_end(&mut out)
            .map_err(|error| AudioError::Network(error.to_string()))?;
        if out.len() > limit {
            return Err(AudioError::Network("远程资源超出大小上限".to_owned()));
        }
        return Ok(out);
    }
    Err(AudioError::Network("HTTP 重定向次数过多".to_owned()))
}
