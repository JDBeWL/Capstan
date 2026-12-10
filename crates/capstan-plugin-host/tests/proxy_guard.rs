//! 代理集成测试。证明启用代理后，SSRF 预检仍然在请求发出前生效。
//!
//! 这里通过 `HttpProxy::new_with_proxy` 注入一个本地显式代理，避免测试进程修改
//! 全局环境变量。`new_with_proxy` 与生产环境跟随系统代理时走的是同一套客户端
//! 构建与 `PermissionGate` 预检逻辑。
//!
//! `clippy.toml` 不适用于独立测试 crate，故显式允许 `unwrap` 与 `expect`。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use capstan_plugin_api::{PermissionSet, PermissionSpec};
use capstan_plugin_host::{HostRequest, HttpLimits, HttpProxy, PermissionGate};

#[test]
fn public_targets_go_through_the_proxy() {
    let proxy = FakeProxy::start();
    let http = proxy_client(&["1.1.1.1"], &proxy.url());

    let response = http
        .fetch(request("http://1.1.1.1/proxy-check"))
        .expect("公网目标应成功");
    assert_eq!(response.status, 200);

    let request_line = proxy.next_request();
    assert!(
        request_line.starts_with("GET http://1.1.1.1/proxy-check "),
        "代理应收到绝对地址请求行，实际为：{request_line}"
    );
}

#[test]
fn private_targets_never_reach_the_proxy() {
    let proxy = FakeProxy::start();
    // 白名单包含这些私网主机，确保失败来自预检而不是白名单未命中。
    let http = proxy_client(&["127.0.0.1", "169.254.169.254", "nas.local"], &proxy.url());

    for url in [
        "http://127.0.0.1:9/blocked",
        "http://169.254.169.254/latest/meta-data",
        "http://nas.local/stream",
    ] {
        let error = http
            .fetch(request(url))
            .expect_err("私网目标必须在发送前被拦截");
        assert!(!error.to_string().is_empty());
    }
    assert!(
        proxy.no_request_within(Duration::from_millis(300)),
        "私网目标不应到达代理"
    );
}

#[test]
fn oversized_request_body_is_rejected_before_reaching_proxy() {
    let proxy = FakeProxy::start();
    let spec = PermissionSpec {
        network: vec!["1.1.1.1".to_owned()],
        ..PermissionSpec::default()
    };
    let permissions = PermissionSet::from_spec(&spec).expect("权限规格应合法");
    let gate = PermissionGate::new("com.example.proxy-test", permissions);
    let http = HttpProxy::new_with_proxy(
        gate,
        HttpLimits {
            max_request_bytes: 16,
            ..HttpLimits::default()
        },
        &proxy.url(),
    )
    .expect("应能构建带显式代理的 HTTP 客户端");

    let error = http
        .fetch(HostRequest {
            method: "POST".to_owned(),
            url: "http://1.1.1.1/upload".to_owned(),
            headers: Vec::new(),
            body: Some(vec![0u8; 32]),
        })
        .expect_err("超限请求体必须在发送前拒绝");
    assert!(
        matches!(error, capstan_plugin_host::HostError::BodyTooLarge(_)),
        "应返回 BodyTooLarge，实际为：{error}"
    );
    assert!(
        proxy.no_request_within(Duration::from_millis(300)),
        "超限请求不应到达代理"
    );
}

#[test]
fn proxy_hostname_resolves_past_the_public_only_resolver() {
    let proxy = FakeProxy::start();
    // 生产环境的系统代理常配置成 `http://localhost:7890`。这里刻意用主机名而不是
    // 字面量 IP，让连接期解析器真正解析代理主机；否则 `127.0.0.1` 会在解析期被拦截。
    let proxy_url = format!("http://localhost:{}", proxy.addr.port());
    let http = proxy_client(&["1.1.1.1"], &proxy_url);

    let response = http
        .fetch(request("http://1.1.1.1/proxy-check"))
        .expect("经 localhost 代理应成功");
    assert_eq!(response.status, 200);

    let request_line = proxy.next_request();
    assert!(
        request_line.starts_with("GET http://1.1.1.1/proxy-check "),
        "代理应收到绝对地址请求行，实际为：{request_line}"
    );
}

fn proxy_client(network: &[&str], proxy_url: &str) -> HttpProxy {
    let spec = PermissionSpec {
        network: network.iter().map(|host| (*host).to_owned()).collect(),
        ..PermissionSpec::default()
    };
    let permissions = PermissionSet::from_spec(&spec).expect("权限规格应合法");
    let gate = PermissionGate::new("com.example.proxy-test", permissions);
    HttpProxy::new_with_proxy(gate, HttpLimits::default(), proxy_url)
        .expect("应能构建带显式代理的 HTTP 客户端")
}

fn request(url: &str) -> HostRequest {
    HostRequest {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers: Vec::new(),
        body: None,
    }
}

/// 最小 HTTP 正向代理，记录请求行并返回固定响应。
struct FakeProxy {
    addr: SocketAddr,
    requests: Receiver<String>,
}

impl FakeProxy {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("绑定假代理端口");
        let addr = listener.local_addr().expect("读取假代理地址");
        let (tx, requests) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    break;
                };
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                    }
                    if buffer.len() > 64 * 1024 {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buffer);
                let line = text.lines().next().unwrap_or_default().to_owned();
                let _ = tx.send(line);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
                let _ = stream.flush();
            }
        });
        Self { addr, requests }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn next_request(&self) -> String {
        self.requests
            .recv_timeout(Duration::from_secs(5))
            .expect("假代理未在超时前收到请求")
    }

    fn no_request_within(&self, timeout: Duration) -> bool {
        matches!(
            self.requests.recv_timeout(timeout),
            Err(RecvTimeoutError::Timeout)
        )
    }
}
