use crate::LyricsError;
use crate::provider::LyricProvider;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::redirect::Policy;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use capstan_net_guard::{DeadlineReader, GuardOptions, PublicOnlyResolver, check_url};

const USER_AGENT: &str = "Capstan/0.7.0 (anonymous lyrics client)";
pub(crate) const SEARCH_CAP: usize = 512 * 1024;
pub(crate) const LYRICS_CAP: usize = 2 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// 单次响应体读取的总时长上限。`RequestControl` 没有给出截止时间时用它兜底，
/// 防止服务端慢速滴流长期占住调用线程与 provider 信号量。
const READ_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone, Debug)]
pub struct RequestControl {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

impl RequestControl {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: None,
        }
    }

    pub fn with_deadline(deadline: Instant) -> Self {
        Self {
            deadline: Some(deadline),
            ..Self::new()
        }
    }

    pub fn from_flag(cancelled: Arc<AtomicBool>, deadline: Option<Instant>) -> Self {
        Self {
            cancelled,
            deadline,
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn check(&self) -> Result<(), LyricsError> {
        if self.cancelled.load(Ordering::Acquire)
            || self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            Err(LyricsError::Timeout)
        } else {
            Ok(())
        }
    }

    pub(crate) fn wait(&self, duration: Duration) -> Result<(), LyricsError> {
        let end = Instant::now() + duration;
        loop {
            self.check()?;
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(());
            }
            std::thread::sleep(remaining.min(POLL_INTERVAL));
        }
    }

    pub(crate) fn request_timeout(&self) -> Option<Duration> {
        self.deadline.map(|deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(12))
        })
    }
}

impl Default for RequestControl {
    fn default() -> Self {
        Self::new()
    }
}

/// Provider endpoints. Tests can inject a local mock origin without changing adapter code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    pub qq_music_search: String,
    pub qq_search_fallback: String,
    pub qq_lyric_download: String,
    pub qq_lrc: String,
    pub netease_search: String,
    pub netease_lyric: String,
    pub kugou_search: String,
    pub kugou_song_search: String,
    pub kugou_download: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            qq_music_search: "https://u.y.qq.com/cgi-bin/musicu.fcg".into(),
            // 备用搜索走 `shc.y.qq.com`；`c.y.qq.com` 同路径持续返回 HTTP 500。
            qq_search_fallback: "https://shc.y.qq.com/soso/fcgi-bin/search_for_qq_cp".into(),
            qq_lyric_download: "https://c.y.qq.com/qqmusic/fcgi-bin/lyric_download.fcg".into(),
            qq_lrc: "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg".into(),
            netease_search: "https://music.163.com/api/search/get/web".into(),
            netease_lyric: "https://music.163.com/api/song/lyric/v1".into(),
            kugou_search: "https://lyrics.kugou.com/search".into(),
            // 曲库检索。歌词接口只按音源 hash 索引，得先来这里把 hash 找出来。
            kugou_song_search: "https://mobiles.kugou.com/api/v3/search/song".into(),
            kugou_download: "https://lyrics.kugou.com/download".into(),
        }
    }
}

impl Endpoints {
    pub fn for_test(base: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            qq_music_search: format!("{base}/musicu.fcg"),
            qq_search_fallback: format!("{base}/search_for_qq_cp"),
            qq_lyric_download: format!("{base}/qqmusic/fcgi-bin/lyric_download.fcg"),
            qq_lrc: format!("{base}/lyric/fcgi-bin/fcg_query_lyric_new.fcg"),
            netease_search: format!("{base}/api/search/get/web"),
            netease_lyric: format!("{base}/api/song/lyric/v1"),
            kugou_search: format!("{base}/search"),
            kugou_song_search: format!("{base}/api/v3/search/song"),
            kugou_download: format!("{base}/download"),
        }
    }

    pub fn urls(&self) -> [&str; 9] {
        [
            &self.qq_music_search,
            &self.qq_search_fallback,
            &self.qq_lyric_download,
            &self.qq_lrc,
            &self.netease_search,
            &self.netease_lyric,
            &self.kugou_search,
            &self.kugou_song_search,
            &self.kugou_download,
        ]
    }
}

enum AttemptOutcome {
    Body(Vec<u8>),
    RetryAfter(Duration),
}

#[derive(Debug)]
struct ProviderLimits {
    single_flight: Mutex<()>,
    last_finish: Mutex<Option<Instant>>,
}

#[derive(Debug)]
struct Semaphore {
    permits: Mutex<usize>,
    available: Condvar,
}

impl Semaphore {
    fn new(permits: usize) -> Self {
        Self {
            permits: Mutex::new(permits),
            available: Condvar::new(),
        }
    }

    fn acquire(&self, control: &RequestControl) -> Result<SemaphorePermit<'_>, LyricsError> {
        loop {
            // 取消检查与等待都不能在持锁时做。持着 `permits` 互斥锁
            // `thread::sleep(20ms)` 时，归还许可的线程也会被同一个锁阻塞。
            control.check()?;
            let mut permits = self
                .permits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *permits > 0 {
                *permits -= 1;
                return Ok(SemaphorePermit { semaphore: self });
            }
            // 与归还方共用同一个锁等待，醒来后**重新检查**许可数。只等通知而不复核，
            // 并发归还时通知会丢，调用方得白等满一个 20ms 周期。
            let (guard, _timeout) = self
                .available
                .wait_timeout(permits, POLL_INTERVAL)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            drop(guard);
        }
    }
}

struct SemaphorePermit<'a> {
    semaphore: &'a Semaphore,
}

impl Drop for SemaphorePermit<'_> {
    fn drop(&mut self) {
        let mut permits = self
            .semaphore
            .permits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *permits = permits.saturating_add(1);
        self.semaphore.available.notify_one();
    }
}

fn lock_provider<'a>(
    mutex: &'a Mutex<()>,
    control: &RequestControl,
) -> Result<MutexGuard<'a, ()>, LyricsError> {
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(LyricsError::InvalidPayload(
                    "provider HTTP limiter is poisoned".into(),
                ));
            }
            Err(std::sync::TryLockError::WouldBlock) => control.wait(POLL_INTERVAL)?,
        }
    }
}

/// Shared concurrency limits: three requests globally and one per provider.
#[derive(Debug)]
pub struct Limits {
    global: Arc<Semaphore>,
    providers: [ProviderLimits; 3],
}

/// Blocking HTTP client with retry, throttling, timeout and bounded-response policy.
#[derive(Clone, Debug)]
pub struct HttpClient {
    /// crate 内部共享的底层客户端。对外不暴露，避免调用方绕过 HTTPS、SSRF 预检与限流。
    pub(crate) client: Client,
    pub limits: Arc<Limits>,
    pub endpoints: Endpoints,
    allow_http: bool,
}

impl HttpClient {
    pub fn new() -> Result<Self, LyricsError> {
        Self::with_endpoints(Endpoints::default(), false)
    }

    #[cfg(test)]
    pub fn for_test(base: &str) -> Self {
        Self::for_test_endpoints(Endpoints::for_test(base))
    }

    #[cfg(test)]
    pub(crate) fn for_test_endpoints(endpoints: Endpoints) -> Self {
        Self::with_endpoints(endpoints, true)
            .unwrap_or_else(|error| panic!("cannot build test HTTP client: {error}"))
    }

    fn with_endpoints(endpoints: Endpoints, allow_http: bool) -> Result<Self, LyricsError> {
        let builder = Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            .redirect(Policy::custom(|attempt| {
                let downgrade = attempt.previous().last().is_some_and(|previous| {
                    previous.scheme() == "https" && attempt.url().scheme() != "https"
                });
                // 重定向目标同样不能是内网、回环。歌词 API 被劫持时不能把请求引到本地服务。
                let private = check_url(attempt.url().as_str(), GuardOptions::default()).is_err();
                if downgrade || private || attempt.previous().len() >= 10 {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            // 首跳预检只看到 URL 字面量；建连时再解析一次才能拦住 DNS Rebinding。
            .dns_resolver(Arc::new(PublicOnlyResolver));
        // 默认跟随系统代理；代理模式下连接期解析器不生效，由首跳与重定向的本地预检兜底。
        // 单测固定直连，避免宿主系统代理影响本地请求。
        let client = if capstan_net_guard::follow_system_proxy() && !cfg!(test) {
            builder
        } else {
            builder.no_proxy()
        }
        .build()
        .map_err(|error| {
            LyricsError::InvalidPayload(format!("cannot build HTTP client: {error}"))
        })?;
        Ok(Self {
            client,
            limits: Arc::new(Limits {
                global: Arc::new(Semaphore::new(3)),
                providers: std::array::from_fn(|_| ProviderLimits {
                    single_flight: Mutex::new(()),
                    last_finish: Mutex::new(None),
                }),
            }),
            endpoints,
            allow_http,
        })
    }

    pub fn json<T: DeserializeOwned>(
        &self,
        provider: LyricProvider,
        request: RequestBuilder,
        cap: usize,
    ) -> Result<T, LyricsError> {
        self.json_with_control(provider, request, cap, &RequestControl::new())
    }

    pub fn json_with_control<T: DeserializeOwned>(
        &self,
        provider: LyricProvider,
        request: RequestBuilder,
        cap: usize,
        control: &RequestControl,
    ) -> Result<T, LyricsError> {
        let bytes = self.bytes_with_control(provider, request, cap, control)?;
        control.check()?;
        let text = std::str::from_utf8(&bytes).map_or_else(
            |_| encoding_rs::GB18030.decode_without_bom_handling(&bytes).0,
            std::borrow::Cow::Borrowed,
        );
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| LyricsError::InvalidPayload(format!("invalid JSON: {error}")))?;
        if let Some(error) = business_error(&value) {
            return Err(error);
        }
        serde_json::from_value(value)
            .map_err(|error| LyricsError::InvalidPayload(format!("invalid JSON fields: {error}")))
    }

    #[allow(clippy::needless_pass_by_value)] // Public API accepts an owned RequestBuilder.
    pub fn bytes(
        &self,
        provider: LyricProvider,
        request: RequestBuilder,
        cap: usize,
    ) -> Result<Vec<u8>, LyricsError> {
        self.bytes_with_control(provider, request, cap, &RequestControl::new())
    }

    #[allow(clippy::needless_pass_by_value)] // Public API accepts an owned RequestBuilder.
    pub fn bytes_with_control(
        &self,
        provider: LyricProvider,
        request: RequestBuilder,
        cap: usize,
        control: &RequestControl,
    ) -> Result<Vec<u8>, LyricsError> {
        control.check()?;
        let limits = &self.limits.providers[provider as usize];
        let _single_flight = lock_provider(&limits.single_flight, control)?;
        let _global = self.limits.global.acquire(control)?;
        for attempt in 0..2 {
            control.check()?;
            // 只在读时间戳时持锁，等待放到锁外，`control.wait` 会分段睡眠，
            // 持着 `last_finish` 睡会把并发起来的同源请求一起堵住。
            let wait = {
                let last_finish = limits.last_finish.lock().map_err(|_| {
                    LyricsError::InvalidPayload("provider interval limiter is poisoned".into())
                })?;
                (*last_finish).map_or(Duration::ZERO, |last| {
                    Duration::from_millis(300).saturating_sub(last.elapsed())
                })
            };
            if !wait.is_zero() {
                control.wait(wait)?;
            }
            let result = (|| {
                let request = request.try_clone().ok_or_else(|| {
                    LyricsError::InvalidPayload("request body cannot be retried".into())
                })?;
                let request = match control.request_timeout() {
                    Some(timeout) => request.timeout(timeout),
                    None => request,
                };
                let request = request.build().map_err(|error| {
                    LyricsError::InvalidPayload(format!("cannot build provider request: {error}"))
                })?;
                if !self.allow_http && request.url().scheme() != "https" {
                    return Err(LyricsError::InvalidPayload(
                        "provider endpoint must use HTTPS".into(),
                    ));
                }
                // 重定向策略管不到首跳。直接指向内网的端点必须在这里拒绝。
                if !self.allow_http
                    && check_url(request.url().as_str(), GuardOptions::default()).is_err()
                {
                    return Err(LyricsError::InvalidPayload(
                        "provider endpoint must resolve to a public host".into(),
                    ));
                }
                control.check()?;
                let response = self
                    .client
                    .execute(request)
                    .map_err(|error| map_request_error(&error))?;
                control.check()?;
                match response.status().as_u16() {
                    200..=299 => read_capped(response, cap, control).map(AttemptOutcome::Body),
                    401 | 403 => Err(LyricsError::AuthorizationRequired),
                    404 => Err(LyricsError::NotFound),
                    429 => {
                        let retry_after = response
                            .headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|value| value.to_str().ok())
                            .and_then(|value| value.parse::<u64>().ok());
                        if attempt == 0
                            && let Some(seconds) = retry_after
                            && seconds <= 5
                        {
                            Ok(AttemptOutcome::RetryAfter(Duration::from_secs(seconds)))
                        } else {
                            Err(LyricsError::RateLimited)
                        }
                    }
                    500..=599 if attempt == 0 => {
                        Ok(AttemptOutcome::RetryAfter(Duration::from_millis(500)))
                    }
                    500..=599 => Err(LyricsError::InvalidPayload(format!(
                        "provider returned HTTP {}",
                        response.status().as_u16()
                    ))),
                    status => Err(LyricsError::InvalidPayload(format!(
                        "provider returned HTTP {status}"
                    ))),
                }
            })();
            *limits.last_finish.lock().map_err(|_| {
                LyricsError::InvalidPayload("provider interval limiter is poisoned".into())
            })? = Some(Instant::now());
            control.check()?;
            match result? {
                AttemptOutcome::Body(body) => return Ok(body),
                AttemptOutcome::RetryAfter(backoff) => control.wait(backoff)?,
            }
        }
        Err(LyricsError::InvalidPayload(
            "request retry ended without a response".into(),
        ))
    }
}

fn read_capped(
    response: Response,
    cap: usize,
    control: &RequestControl,
) -> Result<Vec<u8>, LyricsError> {
    control.check()?;
    if response
        .content_length()
        .is_some_and(|length| length > cap as u64)
    {
        return Err(LyricsError::ResponseTooLarge);
    }
    // `reqwest` 的 `.timeout()` 不覆盖响应体读取。服务端每十几秒推送 1 字节就能长期
    // 锁死调用线程与 provider 信号量。这里再套一层总截止时间，滴流到点即失败。
    let deadline = control
        .deadline
        .unwrap_or_else(|| Instant::now() + READ_TIMEOUT);
    let mut reader = DeadlineReader::new(response, deadline);
    let mut bytes = Vec::with_capacity(cap.min(8192));
    let mut sink = CappedSink {
        bytes: &mut bytes,
        cap,
        exceeded: false,
        cancelled: false,
        control,
    };
    if let Err(error) = io::copy(&mut reader, &mut sink) {
        return Err(if sink.exceeded {
            LyricsError::ResponseTooLarge
        } else if sink.cancelled || error.kind() == io::ErrorKind::TimedOut {
            LyricsError::Timeout
        } else {
            LyricsError::Offline
        });
    }
    control.check()?;
    Ok(bytes)
}

struct CappedSink<'a> {
    bytes: &'a mut Vec<u8>,
    cap: usize,
    exceeded: bool,
    cancelled: bool,
    control: &'a RequestControl,
}

impl Write for CappedSink<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.control.check().is_err() {
            self.cancelled = true;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "lyrics request cancelled",
            ));
        }
        if self.bytes.len().saturating_add(data.len()) > self.cap {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "response too large",
            ));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn map_request_error(error: &reqwest::Error) -> LyricsError {
    if error.is_timeout() {
        LyricsError::Timeout
    } else if error.is_connect() {
        LyricsError::Offline
    } else if error.is_builder() {
        LyricsError::InvalidPayload(format!("cannot build provider request: {error}"))
    } else {
        LyricsError::Offline
    }
}

pub(crate) fn business_error(value: &Value) -> Option<LyricsError> {
    let code = value.get("code").and_then(Value::as_i64);
    if matches!(code, Some(401 | 403 | -401 | -403)) {
        return Some(LyricsError::AuthorizationRequired);
    }
    let mut message = String::new();
    collect_business_text(value, &mut message);
    let lowered = message.to_lowercase();
    if lowered.contains("captcha")
        || lowered.contains("验证码")
        || lowered.contains("人机验证")
        || lowered.contains("verify your identity")
    {
        Some(LyricsError::Captcha)
    } else if lowered.contains("unauthorized")
        || lowered.contains("forbidden")
        || lowered.contains("需要登录")
        || lowered.contains("请登录")
        || lowered.contains("授权")
        || lowered.contains("authentication required")
    {
        Some(LyricsError::AuthorizationRequired)
    } else {
        None
    }
}

fn collect_business_text(value: &Value, output: &mut String) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if matches!(
                    key.as_str(),
                    "msg" | "message" | "error" | "errmsg" | "info"
                ) {
                    collect_business_text(value, output);
                }
            }
        }
        Value::String(text) => {
            output.push_str(text);
            output.push(' ');
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests;
