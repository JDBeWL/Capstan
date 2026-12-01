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

const USER_AGENT: &str = "Capstan/0.7.0 (anonymous lyrics client)";
pub(crate) const SEARCH_CAP: usize = 512 * 1024;
pub(crate) const LYRICS_CAP: usize = 2 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(20);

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
            qq_search_fallback: "https://c.y.qq.com/soso/fcgi-bin/search_for_qq_cp".into(),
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
        control.check()?;
        let mut permits = self
            .permits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *permits == 0 {
            control.wait(POLL_INTERVAL)?;
            permits = self
                .available
                .wait_timeout(permits, POLL_INTERVAL)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        *permits -= 1;
        Ok(SemaphorePermit { semaphore: self })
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
    pub client: Client,
    pub limits: Arc<Limits>,
    pub endpoints: Endpoints,
    allow_http: bool,
}

impl HttpClient {
    pub fn new() -> Result<Self, LyricsError> {
        Self::with_endpoints(Endpoints::default(), false)
    }

    pub fn for_test(base: &str) -> Self {
        Self::for_test_endpoints(Endpoints::for_test(base))
    }

    pub(crate) fn for_test_endpoints(endpoints: Endpoints) -> Self {
        Self::with_endpoints(endpoints, true)
            .unwrap_or_else(|error| panic!("cannot build test HTTP client: {error}"))
    }

    fn with_endpoints(endpoints: Endpoints, allow_http: bool) -> Result<Self, LyricsError> {
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            .redirect(Policy::custom(|attempt| {
                let downgrade = attempt.previous().last().is_some_and(|previous| {
                    previous.scheme() == "https" && attempt.url().scheme() != "https"
                });
                if downgrade || attempt.previous().len() >= 10 {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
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
            {
                let last_finish = limits.last_finish.lock().map_err(|_| {
                    LyricsError::InvalidPayload("provider interval limiter is poisoned".into())
                })?;
                if let Some(last) = *last_finish {
                    let wait = Duration::from_millis(300).saturating_sub(last.elapsed());
                    if !wait.is_zero() {
                        control.wait(wait)?;
                    }
                }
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
    mut response: Response,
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
    let mut bytes = Vec::with_capacity(cap.min(8192));
    let mut sink = CappedSink {
        bytes: &mut bytes,
        cap,
        exceeded: false,
        cancelled: false,
        control,
    };
    if let Err(_error) = response.copy_to(&mut sink) {
        return Err(if sink.exceeded {
            LyricsError::ResponseTooLarge
        } else if sink.cancelled {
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
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    struct TestServer {
        runtime: tokio::runtime::Runtime,
        server: MockServer,
    }

    impl TestServer {
        fn start() -> Self {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            let server = runtime.block_on(MockServer::start());
            Self { runtime, server }
        }

        fn uri(&self) -> String {
            self.server.uri()
        }

        fn requests(&self) -> Vec<wiremock::Request> {
            self.runtime
                .block_on(self.server.received_requests())
                .unwrap()
        }
    }

    trait MountExt {
        fn mount_sync(self, server: &TestServer);
    }

    impl MountExt for Mock {
        fn mount_sync(self, server: &TestServer) {
            server.runtime.block_on(self.mount(&server.server));
        }
    }

    #[test]
    fn cancelled_request_never_reaches_provider() {
        let server = TestServer::start();
        Mock::given(method("GET"))
            .and(path("/cancelled"))
            .respond_with(ResponseTemplate::new(200).set_body_string("unexpected"))
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        let control = RequestControl::new();
        control.cancel();

        let result = client.bytes_with_control(
            LyricProvider::QqMusic,
            client.client.get(format!("{}/cancelled", server.uri())),
            SEARCH_CAP,
            &control,
        );

        assert!(matches!(result, Err(LyricsError::Timeout)));
        assert!(server.requests().is_empty());
    }

    #[test]
    fn queued_request_stops_at_its_deadline_without_being_sent() {
        let server = TestServer::start();
        Mock::given(method("GET"))
            .and(path("/queued"))
            .respond_with(ResponseTemplate::new(200).set_body_string("unexpected"))
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        let idle = RequestControl::new();
        let _first = client.limits.global.acquire(&idle).unwrap();
        let _second = client.limits.global.acquire(&idle).unwrap();
        let _third = client.limits.global.acquire(&idle).unwrap();
        let control = RequestControl::with_deadline(Instant::now() + Duration::from_millis(50));
        let started = Instant::now();

        let result = client.bytes_with_control(
            LyricProvider::QqMusic,
            client.client.get(format!("{}/queued", server.uri())),
            SEARCH_CAP,
            &control,
        );

        assert!(matches!(result, Err(LyricsError::Timeout)));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(server.requests().is_empty());
    }

    #[test]
    fn oversized_response_is_rejected_before_json_parse() {
        let server = TestServer::start();
        Mock::given(method("POST"))
            .and(path("/large"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 600_000]))
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        let err = client
            .bytes(
                LyricProvider::QqMusic,
                client.client.post(format!("{}/large", server.uri())),
                512 * 1024,
            )
            .unwrap_err();
        assert!(matches!(err, LyricsError::ResponseTooLarge));
    }

    #[test]
    fn capped_sink_rejects_cumulative_chunks() {
        let mut bytes = Vec::new();
        let control = RequestControl::new();
        let mut sink = CappedSink {
            bytes: &mut bytes,
            cap: 512 * 1024,
            exceeded: false,
            cancelled: false,
            control: &control,
        };
        assert_eq!(sink.write(&vec![b'x'; 300_000]).unwrap(), 300_000);
        assert!(sink.write(&vec![b'x'; 300_000]).is_err());
        assert!(sink.exceeded);
        assert_eq!(bytes.len(), 300_000);
    }

    #[test]
    fn long_retry_after_is_rejected_without_waiting() {
        let server = TestServer::start();
        Mock::given(path("/limited"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "10"))
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        let started = Instant::now();
        let err = client
            .bytes(
                LyricProvider::Netease,
                client.client.get(format!("{}/limited", server.uri())),
                1024,
            )
            .unwrap_err();
        assert!(matches!(err, LyricsError::RateLimited));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn short_retry_after_retries_once() {
        let server = TestServer::start();
        let arrivals = Arc::new(Mutex::new(Vec::new()));
        let responder_arrivals = Arc::clone(&arrivals);
        Mock::given(path("/limited"))
            .respond_with(move |_: &wiremock::Request| {
                responder_arrivals.lock().unwrap().push(Instant::now());
                ResponseTemplate::new(429).insert_header("Retry-After", "0")
            })
            .up_to_n_times(1)
            .mount_sync(&server);
        let second_arrivals = Arc::clone(&arrivals);
        Mock::given(path("/limited"))
            .respond_with(move |_: &wiremock::Request| {
                second_arrivals.lock().unwrap().push(Instant::now());
                ResponseTemplate::new(200).set_body_string("ok")
            })
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        let body = client
            .bytes(
                LyricProvider::Netease,
                client.client.get(format!("{}/limited", server.uri())),
                1024,
            )
            .unwrap();
        assert_eq!(body, b"ok");
        assert_eq!(server.requests().len(), 2);
        let arrivals = arrivals.lock().unwrap();
        assert_eq!(arrivals.len(), 2);
        assert!(arrivals[1].duration_since(arrivals[0]) >= Duration::from_millis(300));
    }

    #[test]
    fn server_error_retries_once_after_backoff() {
        let server = TestServer::start();
        let arrivals = Arc::new(Mutex::new(Vec::new()));
        let responder_arrivals = Arc::clone(&arrivals);
        Mock::given(path("/flaky"))
            .respond_with(move |_: &wiremock::Request| {
                responder_arrivals.lock().unwrap().push(Instant::now());
                ResponseTemplate::new(503)
            })
            .up_to_n_times(1)
            .mount_sync(&server);
        let second_arrivals = Arc::clone(&arrivals);
        Mock::given(path("/flaky"))
            .respond_with(move |_: &wiremock::Request| {
                second_arrivals.lock().unwrap().push(Instant::now());
                ResponseTemplate::new(200).set_body_string("ok")
            })
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        let started = Instant::now();
        let body = client
            .bytes(
                LyricProvider::Kugou,
                client.client.get(format!("{}/flaky", server.uri())),
                1024,
            )
            .unwrap();
        assert_eq!(body, b"ok");
        assert!(started.elapsed() >= Duration::from_millis(500));
        assert_eq!(server.requests().len(), 2);
        let arrivals = arrivals.lock().unwrap();
        assert_eq!(arrivals.len(), 2);
        assert!(arrivals[1].duration_since(arrivals[0]) >= Duration::from_millis(300));
    }

    #[test]
    fn persistent_server_error_is_not_retried_forever() {
        let server = TestServer::start();
        Mock::given(path("/broken"))
            .respond_with(ResponseTemplate::new(500))
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        assert!(matches!(
            client.bytes(
                LyricProvider::QqMusic,
                client.client.get(format!("{}/broken", server.uri())),
                1024
            ),
            Err(LyricsError::InvalidPayload(_))
        ));
        assert_eq!(server.requests().len(), 2);
    }

    #[test]
    fn http_and_business_errors_are_classified() {
        let server = TestServer::start();
        for (name, status, body) in [
            ("unauthorized", 401, "{}"),
            ("forbidden", 403, "{}"),
            ("missing", 404, "{}"),
        ] {
            Mock::given(path(format!("/{name}")))
                .respond_with(ResponseTemplate::new(status).set_body_string(body))
                .mount_sync(&server);
        }
        Mock::given(path("/auth-code"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"code":401}"#))
            .mount_sync(&server);
        Mock::given(path("/captcha-code"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(r#"{"code":-460,"msg":"请完成验证码"}"#),
            )
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        for (name, expected) in [
            ("unauthorized", "auth"),
            ("forbidden", "auth"),
            ("auth-code", "auth"),
            ("captcha-code", "captcha"),
            ("missing", "missing"),
        ] {
            let result = client.json::<Value>(
                LyricProvider::QqMusic,
                client.client.get(format!("{}/{name}", server.uri())),
                1024,
            );
            let ok = matches!(
                (expected, result),
                ("auth", Err(LyricsError::AuthorizationRequired))
                    | ("captcha", Err(LyricsError::Captcha))
                    | ("missing", Err(LyricsError::NotFound))
            );
            assert!(ok, "{name}");
        }
    }

    #[test]
    fn gb18030_json_is_decoded_when_utf8_is_invalid() {
        let server = TestServer::start();
        let body = b"{\"title\":\"\xc4\xe3\xba\xc3\xca\xc0\xbd\xe7\",\"items\":[]}";
        Mock::given(path("/gb18030-json"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body.to_vec()))
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        let response: Value = client
            .json(
                LyricProvider::QqMusic,
                client.client.get(format!("{}/gb18030-json", server.uri())),
                body.len(),
            )
            .unwrap();
        assert_eq!(response["title"], "你好世界");
        assert_eq!(response["items"], serde_json::json!([]));
    }

    #[test]
    fn invalid_json_is_an_invalid_payload() {
        let server = TestServer::start();
        Mock::given(path("/json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        assert!(matches!(
            client.json::<Value>(
                LyricProvider::QqMusic,
                client.client.get(format!("{}/json", server.uri())),
                1024
            ),
            Err(LyricsError::InvalidPayload(_))
        ));
    }

    #[test]
    fn timeout_and_connection_errors_are_distinct() {
        let server = TestServer::start();
        Mock::given(path("/slow"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("{}")
                    .set_delay(Duration::from_millis(250)),
            )
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        let fast = Client::builder()
            .timeout(Duration::from_millis(40))
            .build()
            .unwrap();
        let client = HttpClient {
            client: fast,
            ..client
        };
        assert!(matches!(
            client.json::<Value>(
                LyricProvider::QqMusic,
                client.client.get(format!("{}/slow", server.uri())),
                1024
            ),
            Err(LyricsError::Timeout)
        ));

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let client = HttpClient::for_test(&server.uri());
        assert!(matches!(
            client.bytes(
                LyricProvider::QqMusic,
                client.client.get(format!("http://{address}/")),
                1024
            ),
            Err(LyricsError::Offline)
        ));
    }

    #[derive(Default)]
    struct Traffic {
        starts: Mutex<Vec<Instant>>,
        active: AtomicUsize,
        maximum: AtomicUsize,
    }

    impl Traffic {
        fn record_start(&self) {
            self.starts.lock().unwrap().push(Instant::now());
        }

        fn enter(&self) {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.maximum.fetch_max(active, Ordering::SeqCst);
        }

        fn leave(&self) {
            self.active.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct TrafficGuard(Arc<Traffic>);

    impl Drop for TrafficGuard {
        fn drop(&mut self) {
            self.0.leave();
        }
    }

    #[test]
    fn same_provider_requests_are_single_flight_and_spaced() {
        let server = TestServer::start();
        let traffic = Arc::new(Traffic::default());
        let responder_traffic = Arc::clone(&traffic);
        Mock::given(path("/serial"))
            .respond_with(move |_: &wiremock::Request| {
                responder_traffic.record_start();
                responder_traffic.enter();
                let response = ResponseTemplate::new(200)
                    .set_body_string("{}")
                    .set_delay(Duration::from_millis(120));
                let _guard = TrafficGuard(Arc::clone(&responder_traffic));
                response
            })
            .mount_sync(&server);
        let client = HttpClient::for_test(&server.uri());
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let server = &server;
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let client = &client;
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    client
                        .bytes(
                            LyricProvider::QqMusic,
                            client.client.get(format!("{}/serial", server.uri())),
                            1024,
                        )
                        .unwrap();
                });
            }
            barrier.wait();
        });
        let starts = traffic.starts.lock().unwrap();
        assert_eq!(starts.len(), 2);
        assert!(
            starts[1].duration_since(starts[0]) >= Duration::from_millis(290),
            "{:?}",
            starts.iter().map(Instant::elapsed).collect::<Vec<_>>()
        );
        assert_eq!(traffic.maximum.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn production_endpoints_are_https_and_test_endpoints_are_injectable() {
        let endpoints = Endpoints::default();
        for endpoint in endpoints.urls() {
            assert!(endpoint.starts_with("https://"), "{endpoint}");
        }
        let test = Endpoints::for_test("http://127.0.0.1:1234");
        assert_eq!(test.qq_music_search, "http://127.0.0.1:1234/musicu.fcg");
        assert_eq!(
            test.qq_search_fallback,
            "http://127.0.0.1:1234/search_for_qq_cp"
        );
        assert_eq!(
            test.qq_lyric_download,
            "http://127.0.0.1:1234/qqmusic/fcgi-bin/lyric_download.fcg"
        );
        assert_eq!(
            test.qq_lrc,
            "http://127.0.0.1:1234/lyric/fcgi-bin/fcg_query_lyric_new.fcg"
        );
        assert_eq!(test.kugou_download, "http://127.0.0.1:1234/download");
        assert_eq!(endpoints.urls().len(), 9);
        assert_eq!(
            endpoints.qq_search_fallback,
            "https://c.y.qq.com/soso/fcgi-bin/search_for_qq_cp"
        );
        assert_eq!(
            endpoints.qq_lyric_download,
            "https://c.y.qq.com/qqmusic/fcgi-bin/lyric_download.fcg"
        );
        assert_eq!(
            endpoints.qq_lrc,
            "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg"
        );
    }
}
