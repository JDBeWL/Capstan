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

/// 默认 `RequestControl` 没有截止时间，但响应体读取仍必须有总时长兜底；
/// 调用方给了更早的截止时间时以调用方为准。
#[test]
fn slow_response_is_cut_by_the_request_deadline() {
    let server = TestServer::start();
    Mock::given(path("/slow-drip"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("{}")
                .set_delay(Duration::from_millis(800)),
        )
        .mount_sync(&server);
    let client = HttpClient::for_test(&server.uri());
    let control = RequestControl::with_deadline(Instant::now() + Duration::from_millis(100));
    let started = Instant::now();
    let result = client.bytes_with_control(
        LyricProvider::QqMusic,
        client.client.get(format!("{}/slow-drip", server.uri())),
        SEARCH_CAP,
        &control,
    );
    assert!(matches!(result, Err(LyricsError::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(1));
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
        "https://shc.y.qq.com/soso/fcgi-bin/search_for_qq_cp"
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

/// `host_str()` 对 IPv6 返回 `[::1]`，直接调 `parse::<IpAddr>()` 必然失败，
/// 使整段 IPv6 重定向过滤从未生效。
#[test]
fn bracketed_ipv6_and_embedded_ipv4_targets_are_private() {
    for raw in [
        "https://[::1]/x",
        "https://[fe80::1]/x",
        "https://[fc00::1]/x",
        "https://[::ffff:127.0.0.1]/x",
        "https://[::ffff:10.0.0.5]/x",
        "https://[64:ff9b::7f00:1]/x",
        "https://[2002:7f00:1::]/x",
    ] {
        assert!(
            check_url(raw, GuardOptions::default()).is_err(),
            "{raw} 必须判为非公网"
        );
    }
    for raw in ["https://[2606:4700:4700::1111]/x", "https://1.1.1.1/x"] {
        assert!(
            check_url(raw, GuardOptions::default()).is_ok(),
            "{raw} 应判定为公网"
        );
    }
    assert!(check_url("https://100.64.0.1/x", GuardOptions::default()).is_err());
}
