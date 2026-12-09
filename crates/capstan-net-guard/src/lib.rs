//! 供各网络客户端复用的 SSRF 守卫与公网 DNS 解析器。
//!
//! 音频流、歌词、插件网络与安装器共用这一份判定，避免各自的等价实现分叉。NAT64
//! （`64:ff9b::/96`）按嵌入的 IPv4 地址判断，既不会在 IPv6-only/TUN 网络里误杀
//! 正常公网访问，也仍拦截嵌入内网地址的绕过写法。

use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// 只有可路由的公网单播地址才返回 `true`。字面量 IP 校验严格使用这一判定。
#[must_use]
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

/// [`is_public_ip`] 的反向表述，供需要「非公网」语义的调用方复用。
#[must_use]
pub fn is_private_or_local_ip(ip: IpAddr) -> bool {
    !is_public_ip(ip)
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    let is_benchmark = octets[0] == 198 && matches!(octets[1], 18 | 19);
    // 0.0.0.0/8 整段都是「本网络」，不只是 0.0.0.0 本身。
    let is_this_network = octets[0] == 0;
    // 192.0.0.0/24 是 IETF 协议专用段，常被内网设备误用。
    let is_ietf_protocol = octets[0] == 192 && octets[1] == 0 && octets[2] == 0;
    // 240.0.0.0/4（含 255.255.255.255）永远不是可路由公网地址。
    let is_reserved = octets[0] >= 240;
    !(ip.is_loopback()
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
        || is_reserved)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    // `to_ipv4` 同时覆盖 IPv4-mapped（::ffff:a.b.c.d）与已废弃的 IPv4-compatible
    // 形式（::a.b.c.d）；后者可被用来绕过只检查 mapped 前缀的实现。
    if let Some(v4) = ip.to_ipv4() {
        return is_public_ipv4(v4);
    }
    let segments = ip.segments();
    // NAT64 64:ff9b::/96 内嵌一个 IPv4 地址，按内嵌地址判定而不是整段拦截。
    // 它不在下面的 2000::/3 白名单里，必须在白名单之前处理。
    if segments[0] == 0x0064
        && segments[1] == 0xff9b
        && segments[2] == 0
        && segments[3] == 0
        && segments[4] == 0
        && segments[5] == 0
    {
        let v4 = Ipv4Addr::new(
            (segments[6] >> 8) as u8,
            segments[6] as u8,
            (segments[7] >> 8) as u8,
            segments[7] as u8,
        );
        return is_public_ipv4(v4);
    }
    // 白名单中，只有 2000::/3 是 IANA 分配的全球单播空间。黑名单容易漏掉
    // 3fff::/20、2001:10::/28、5f00::/16 等保留段，白名单之外一律视为非公网。
    // 回环、未指定、组播、ULA、链路本地、站点本地、Discard-Only、本地 NAT64
    // 等也都落在白名单之外，无需再逐段枚举。
    if (segments[0] & 0xe000) != 0x2000 {
        return false;
    }
    let is_documentation = segments[0] == 0x2001 && segments[1] == 0x0db8;
    let is_benchmarking = segments[0] == 0x2001 && segments[1] == 0x0002;
    // Teredo 2001:0000::/32 的客户端地址通常映射到私有 IPv4，整段按非公网处理。
    let is_teredo = segments[0] == 0x2001 && segments[1] == 0;
    // ORCHID（2001:10::/28）与 ORCHIDv2（2001:20::/28）不是可路由地址。
    let is_orchid = segments[0] == 0x2001 && matches!(segments[1] & 0xfff0, 0x0010 | 0x0020);
    // 6to4 2002::/16 已废弃，且可嵌入内网 IPv4；整段按非公网处理。
    let is_six_to_four = segments[0] == 0x2002;
    // 3fff::/20 是 RFC 9637 预留的文档段。
    let is_documentation_3fff = segments[0] == 0x3fff && (segments[1] & 0xf000) == 0;
    !(is_documentation
        || is_benchmarking
        || is_teredo
        || is_orchid
        || is_six_to_four
        || is_documentation_3fff)
}

/// 代理软件 TUN Fake-IP 虚拟网段，Clash、Mihomo、sing-box、Surge 默认使用 IPv4
/// `198.18.0.0/15` 与 IPv6 `fc00::/18`。仅对域名 DNS 解析结果放行，字面量 URL
/// 如 `http://198.18.0.1/` 仍会被拦截；真实局域网 IPv6 ULA（`fd00::/8`）与回环、
/// 私网、链路本地段不受影响。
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

/// DNS 解析结果放行判定，允许公网单播与 TUN Fake-IP，仍严格拒绝回环、私网、
/// 链路本地、CGNAT 与真实 ULA（`fd00::/8`）。
#[must_use]
pub fn is_allowed_resolved_ip(ip: IpAddr) -> bool {
    is_public_ip(ip) || is_tun_fake_ip(ip)
}

/// 给阻塞读取套一个总截止时间。`reqwest::blocking` 的 `.timeout()` 只限制响应头
/// 等待与单次 `read()`，服务端每隔十余秒发 1 字节即可无限占用调用线程；包装后
/// 每次读前检查总截止时间，慢速滴流会在窗口结束时以 `TimedOut` 失败。
pub struct DeadlineReader<R> {
    inner: R,
    deadline: Instant,
}

impl<R> DeadlineReader<R> {
    #[must_use]
    pub fn with_timeout(inner: R, timeout: Duration) -> Self {
        Self {
            inner,
            deadline: Instant::now() + timeout,
        }
    }

    #[must_use]
    pub fn new(inner: R, deadline: Instant) -> Self {
        Self { inner, deadline }
    }
}

impl<R: Read> Read for DeadlineReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if Instant::now() >= self.deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "远程资源读取超过总截止时间",
            ));
        }
        self.inner.read(buf)
    }
}

/// 请求出口复核选项。
#[derive(Clone, Copy, Debug, Default)]
pub struct GuardOptions {
    /// 调用方已授予局域网与回环访问权限（插件 `network.private`）时跳过 DNS 公网判定。
    /// 权限与白名单校验仍由调用方在任何 DNS 查询之前完成。
    pub allow_private_network: bool,
}

/// 是否跟随系统代理。默认开启，对应设置项 `network.follow_system_proxy`。
///
/// 各客户端只在构建时读取，关闭后会在 `ClientBuilder` 上显式 `.no_proxy()`。
/// 运行中切换需要重启应用才能让已缓存的客户端生效。
pub fn follow_system_proxy() -> bool {
    FOLLOW_SYSTEM_PROXY.load(Ordering::Relaxed)
}

/// 设置是否跟随系统代理；应在任何网络客户端首次构建之前调用。
pub fn set_follow_system_proxy(enabled: bool) {
    FOLLOW_SYSTEM_PROXY.store(enabled, Ordering::Relaxed);
}

static FOLLOW_SYSTEM_PROXY: AtomicBool = AtomicBool::new(true);

/// 复核失败原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardError {
    /// URL 本身不合法（非 http/https、缺少主机名等）。
    InvalidUrl(String),
    /// 主机或解析结果指向非公网地址。
    Blocked(String),
}

impl fmt::Display for GuardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(reason) | Self::Blocked(reason) => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for GuardError {}

/// 判断主机名或 IP 字面量是否指向本机、链路本地、局域网或内网保留段。
///
/// 纯字符串判定，不触发 DNS；调用方应先用它挡掉字面量，再做解析复核。
#[must_use]
pub fn is_private_or_local_host(host: &str) -> bool {
    let host = normalize_host(host);
    if host.is_empty() {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return is_private_or_local_ip(ip);
    }
    host.ends_with(".home.arpa")
        || matches!(
            host.rsplit('.').next(),
            Some("localhost" | "local" | "internal" | "lan")
        )
        || !host.contains('.')
}

/// 对域名做本地 DNS 复核，返回第一个既非公网也非 TUN Fake-IP 的地址。
///
/// 字面量 IP 返回 `None`，由 [`is_private_or_local_host`] 覆盖；解析失败同样返回
/// `None`，仅供只需「字面量 + 已知恶意解析」预检的调用方使用。正向结果缓存 60 秒，
/// 系统代理生效时不缓存正向结果，消除 DNS Rebinding 窗口。
#[must_use]
pub fn first_blocked_ip(host: &str) -> Option<IpAddr> {
    match resolve_host(host, false) {
        DnsVerdict::Blocked(blocked_ip) => Some(blocked_ip),
        DnsVerdict::Public | DnsVerdict::Failed => None,
    }
}

/// 当前是否处于「跟随系统代理且检测到已配置系统代理」模式。
/// 代理模式下目标地址由代理端解析，调用方需要采用 fail-closed 的本地预检策略。
#[must_use]
pub fn is_system_proxy_active() -> bool {
    proxy_resolution_active()
}

/// 域名解析复核（fail-closed 版本）。
///
/// 系统代理生效时目标地址由代理端解析，连接期 [`PublicOnlyResolver`] 复核不到真实
/// 目标 IP，因此本地解析失败必须直接拒绝，而不是放行。
pub fn verify_host_resolution(host: &str) -> Result<(), GuardError> {
    verify_host_resolution_with_proxy(host, proxy_resolution_active())
}

/// 域名解析复核，允许调用方显式指定代理是否生效，例如显式注入代理或测试直连客户端。
///
/// `proxy_active = true` 时目标由代理端解析，本地解析失败按 fail-closed 拒绝，且不
/// 复用或写入公网正向缓存；`proxy_active = false` 时直连模式，连接期
/// [`PublicOnlyResolver`] 仍会做最终复核。
///
/// 残余风险无法消除。跟随系统代理时，连接期解析器只能看到代理主机，无法对真实目标
/// 做 IP 钉扎，代理建连前的短 TTL DNS Rebinding 仍可能把域名指向内网地址。这一段由
/// 代理端行为决定，需要严格隔离时应关闭系统代理直连；这里不做 IP 钉扎，以免为此改造
/// 网络栈。
pub fn verify_host_resolution_with_proxy(host: &str, proxy_active: bool) -> Result<(), GuardError> {
    verdict_result(host, resolve_host(host, proxy_active), proxy_active)
}

fn verdict_result(host: &str, verdict: DnsVerdict, proxy_active: bool) -> Result<(), GuardError> {
    match verdict {
        DnsVerdict::Blocked(blocked_ip) => Err(GuardError::Blocked(format!(
            "域名 {host} 解析到非公网地址 {blocked_ip}（若使用代理 TUN 或 hosts 请检查分流规则）"
        ))),
        DnsVerdict::Failed if proxy_active => Err(GuardError::Blocked(format!(
            "域名 {host} 无法在本地解析，代理模式下无法复核目标地址，已按防 SSRF 策略拒绝"
        ))),
        DnsVerdict::Public | DnsVerdict::Failed => Ok(()),
    }
}

/// 请求发送前的统一复核，包括协议、字面量主机与本地 DNS 解析结果。
///
/// 代理模式下连接期 DNS 复核不可用，调用方必须在首跳与每次重定向发送前调用本函数。
pub fn check_url(raw: &str, options: GuardOptions) -> Result<(), GuardError> {
    let url = reqwest::Url::parse(raw)
        .map_err(|error| GuardError::InvalidUrl(format!("无效地址：{error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(GuardError::InvalidUrl("只允许 http/https 地址".to_owned()));
    }
    let host = url
        .host_str()
        .ok_or_else(|| GuardError::InvalidUrl("地址缺少主机名".to_owned()))?;
    if options.allow_private_network {
        return Ok(());
    }
    if is_private_or_local_host(host) {
        return Err(GuardError::Blocked(format!("非公网主机 {host}")));
    }
    verify_host_resolution(host)
}

const DNS_CACHE_TTL: Duration = Duration::from_secs(60);
const DNS_FAILURE_TTL: Duration = Duration::from_secs(5);
const DNS_CACHE_LIMIT: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DnsVerdict {
    Public,
    Blocked(IpAddr),
    Failed,
}

struct DnsEntry {
    checked_at: Instant,
    verdict: DnsVerdict,
}

impl DnsEntry {
    fn ttl(&self) -> Duration {
        match self.verdict {
            DnsVerdict::Failed => DNS_FAILURE_TTL,
            DnsVerdict::Public | DnsVerdict::Blocked(_) => DNS_CACHE_TTL,
        }
    }
}

static DNS_CACHE: OnceLock<Mutex<HashMap<String, DnsEntry>>> = OnceLock::new();

fn resolve_host(host: &str, proxy_active: bool) -> DnsVerdict {
    resolve_host_with(host, proxy_active, |name| {
        (name, 0u16)
            .to_socket_addrs()
            .map(std::iter::Iterator::collect::<Vec<_>>)
    })
}

fn resolve_host_with<F>(host: &str, proxy_active: bool, lookup: F) -> DnsVerdict
where
    F: FnOnce(&str) -> std::io::Result<Vec<SocketAddr>>,
{
    let normalized = normalize_host(host);
    if normalized.is_empty() || normalized.parse::<IpAddr>().is_ok() {
        return DnsVerdict::Public;
    }
    let cache = DNS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(entries) = cache.lock()
        && let Some(entry) = entries.get(&normalized)
        && entry.checked_at.elapsed() < entry.ttl()
        // 代理模式下不得信任此前直连期间写入的公网正向缓存，防止短 TTL DNS Rebinding。
        && !(proxy_active && entry.verdict == DnsVerdict::Public)
    {
        return entry.verdict;
    }
    let verdict = match lookup(&normalized) {
        Err(_) => DnsVerdict::Failed,
        Ok(addrs) => {
            let mut any = false;
            let mut blocked_ip = None;
            for addr in addrs {
                any = true;
                if !is_allowed_resolved_ip(addr.ip()) {
                    blocked_ip = Some(addr.ip());
                    break;
                }
            }
            match blocked_ip {
                Some(blocked_ip) => DnsVerdict::Blocked(blocked_ip),
                None if any => DnsVerdict::Public,
                None => DnsVerdict::Failed,
            }
        }
    };
    // 代理生效时，本地解析结果只是预检参考，若缓存为「公网」，短 TTL 的
    // DNS Rebinding 域名可以在 60 秒窗口内被代理导向内网，因此不缓存正向结果。
    if !(verdict == DnsVerdict::Public && proxy_active)
        && let Ok(mut entries) = cache.lock()
    {
        insert_dns_cache(&mut entries, normalized, verdict);
    }
    verdict
}

fn insert_dns_cache(entries: &mut HashMap<String, DnsEntry>, host: String, verdict: DnsVerdict) {
    // 缓存只服务于预检；连接期 `PublicOnlyResolver` 始终实时解析，防止 DNS Rebinding。
    if entries.len() >= DNS_CACHE_LIMIT && !entries.contains_key(&host) {
        entries.clear();
    }
    entries.insert(
        host,
        DnsEntry {
            checked_at: Instant::now(),
            verdict,
        },
    );
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// 系统代理列表的短 TTL 缓存，避免每次建连都读注册表或调用 `scutil`，
/// 同时让用户在运行期间开关系统代理后几秒内自动生效。
const PROXY_CACHE_TTL: Duration = Duration::from_secs(5);

struct ProxyCache {
    checked_at: Instant,
    hosts: Vec<String>,
}

/// 系统代理是否实际配置（环境变量、Windows 注册表或 macOS 系统代理）。
/// 只用于决定连接期 DNS 复核能否生效，代理生效时目标地址由代理端解析，本地解析失败必须 fail-closed。
fn proxy_resolution_active() -> bool {
    follow_system_proxy() && !system_proxy_hosts().is_empty()
}

/// 系统代理自身的主机名。代理常配置为 `localhost` 或局域网域名，连接期解析器
/// 必须放行代理主机，否则所有经代理的请求都会在建连前被自己的守卫拦下。
fn system_proxy_hosts() -> Vec<String> {
    static HOSTS: OnceLock<Mutex<Option<ProxyCache>>> = OnceLock::new();
    let cache = HOSTS.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(entry) = guard.as_ref()
        && entry.checked_at.elapsed() < PROXY_CACHE_TTL
    {
        return entry.hosts.clone();
    }
    let hosts = collect_system_proxy_hosts();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(ProxyCache {
            checked_at: Instant::now(),
            hosts: hosts.clone(),
        });
    }
    hosts
}

fn collect_system_proxy_hosts() -> Vec<String> {
    let mut values: Vec<String> = [
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
    ]
    .into_iter()
    .filter_map(|name| std::env::var(name).ok())
    .filter(|value| !value.trim().is_empty())
    .collect();
    values.extend(native_proxy_values());
    proxy_hosts_from_values(values)
}

fn proxy_hosts_from_values<I>(values: I) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    let mut hosts: Vec<String> = Vec::new();
    for value in values {
        // Windows 的 `ProxyServer` 可能是 `http=host:port;https=host:port`。
        for entry in value.split(';') {
            if let Some(host) = proxy_entry_host(entry)
                && !hosts
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&host))
            {
                hosts.push(host);
            }
        }
    }
    hosts
}

/// 从一条代理配置里取出主机名。
///
/// 只在 `=` 左边是裸 scheme（如 Windows 注册表的 `http=host:port`）时才把它当键值
/// 分割；否则整条交给 URL 解析器。按最后一个 `=` 切分会把
/// `http://u:a=b@proxy:8080`、`http://proxy:8080/?x=1` 这类写法的代理主机切丢，
/// 导致代理主机未被豁免、所有经代理的请求被自己的守卫拦下。
fn proxy_entry_host(entry: &str) -> Option<String> {
    let entry = entry.trim();
    if entry.is_empty() {
        return None;
    }
    let entry = match entry.split_once('=') {
        Some((key, proxy)) if !key.contains("://") && !key.contains('@') && !key.contains('/') => {
            proxy.trim()
        }
        _ => entry,
    };
    if entry.is_empty() {
        return None;
    }
    let url = if entry.contains("://") {
        entry.to_owned()
    } else {
        format!("http://{entry}")
    };
    let host = reqwest::Url::parse(&url).ok()?.host_str()?.to_owned();
    Some(normalize_host(&host))
}

#[cfg(windows)]
fn native_proxy_values() -> Vec<String> {
    let Ok(settings) = windows_registry::CURRENT_USER
        .open("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings")
    else {
        return Vec::new();
    };
    if settings.get_u32("ProxyEnable").unwrap_or(0) == 0 {
        return Vec::new();
    }
    settings
        .get_string("ProxyServer")
        .ok()
        .into_iter()
        .collect()
}

#[cfg(target_os = "macos")]
fn native_proxy_values() -> Vec<String> {
    let Ok(output) = std::process::Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_macos_scutil_proxy(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn native_proxy_values() -> Vec<String> {
    Vec::new()
}

/// 解析 macOS `scutil --proxy` 输出，仅收集已启用的 HTTP / HTTPS / SOCKS 代理主机。
#[cfg(any(target_os = "macos", test))]
fn parse_macos_scutil_proxy(output: &str) -> Vec<String> {
    let mut web_enabled = false;
    let mut secure_enabled = false;
    let mut socks_enabled = false;
    let mut web_proxy: Option<String> = None;
    let mut secure_proxy: Option<String> = None;
    let mut socks_proxy: Option<String> = None;

    for line in output.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "HTTPEnable" => web_enabled = value == "1",
            "HTTPSEnable" => secure_enabled = value == "1",
            "SOCKSEnable" => socks_enabled = value == "1",
            "HTTPProxy" if !value.is_empty() => web_proxy = Some(value.to_owned()),
            "HTTPSProxy" if !value.is_empty() => secure_proxy = Some(value.to_owned()),
            "SOCKSProxy" if !value.is_empty() => socks_proxy = Some(value.to_owned()),
            _ => {}
        }
    }

    let mut values = Vec::new();
    if web_enabled && let Some(host) = web_proxy {
        values.push(host);
    }
    if secure_enabled && let Some(host) = secure_proxy {
        values.push(host);
    }
    if socks_enabled && let Some(host) = socks_proxy {
        values.push(host);
    }
    values
}

fn is_proxy_host(host: &str, extra_exempt: &[String]) -> bool {
    let normalized = normalize_host(host);
    if extra_exempt
        .iter()
        .any(|proxy| proxy.eq_ignore_ascii_case(&normalized))
    {
        return true;
    }
    follow_system_proxy()
        && system_proxy_hosts()
            .iter()
            .any(|proxy| proxy.eq_ignore_ascii_case(&normalized))
}

async fn resolve_public_host(
    host: String,
    extra_exempt: Vec<String>,
) -> Result<Addrs, Box<dyn std::error::Error + Send + Sync>> {
    // `reqwest::blocking` 的运行时是单线程的，future 内同步解析会阻塞同一客户端上
    // 的所有并发请求，也让连接与总超时无法在 DNS 阶段生效。解析放到阻塞线程池执行。
    let resolve_host = host.clone();
    let addrs = tokio::task::spawn_blocking(move || -> Result<Vec<SocketAddr>, String> {
        let addrs: Vec<SocketAddr> = (resolve_host.as_str(), 0u16)
            .to_socket_addrs()
            .map(std::iter::Iterator::collect::<Vec<_>>)
            .map_err(|error| error.to_string())?;
        if addrs.is_empty() {
            return Err("域名没有解析到任何地址".to_owned());
        }
        if !is_proxy_host(&resolve_host, &extra_exempt)
            && let Some(blocked) = addrs.iter().find(|addr| !is_allowed_resolved_ip(addr.ip()))
        {
            return Err(format!(
                "域名 {resolve_host} 解析到非公网地址 {}，已拦截（若使用代理 TUN 或 hosts 请检查分流规则）",
                blocked.ip()
            ));
        }
        Ok(addrs)
    })
    .await
    .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })?
    .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { error.into() })?;
    Ok(Box::new(addrs.into_iter()) as Addrs)
}

/// 连接阶段的 DNS 解析器，建立 TCP 连接前过滤所有非公网地址，兼容 TUN Fake-IP。
///
/// 仅靠请求前的字符串或 DNS 预检防不住 DNS Rebinding。预检时域名指向公网，
/// `reqwest` 建连时再解析一次可能已变回 `127.0.0.1`。把过滤放在 `Resolve` 内部后，
/// 预检与建连共用同一套判定，攻击窗口随之消失。系统代理生效时代理主机名本身会被
/// 放行，否则所有经代理的请求都连不上代理。
#[derive(Clone, Copy, Debug, Default)]
pub struct PublicOnlyResolver;

impl Resolve for PublicOnlyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(resolve_public_host(name.as_str().to_owned(), Vec::new()))
    }
}

/// 与 [`PublicOnlyResolver`] 相同，但额外放行显式注入的代理主机（如测试用的本地代理）。
#[derive(Clone, Debug, Default)]
pub struct ProxyAwareResolver {
    exempt_hosts: Vec<String>,
}

impl ProxyAwareResolver {
    #[must_use]
    pub fn new<I, S>(hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            exempt_hosts: hosts
                .into_iter()
                .map(Into::into)
                .map(|host| normalize_host(&host))
                .collect(),
        }
    }

    #[must_use]
    pub fn from_proxy_url(proxy_url: &str) -> Self {
        Self {
            exempt_hosts: proxy_entry_host(proxy_url).into_iter().collect(),
        }
    }
}

impl Resolve for ProxyAwareResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(resolve_public_host(
            name.as_str().to_owned(),
            self.exempt_hosts.clone(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use super::{
        GuardError, GuardOptions, check_url, follow_system_proxy, is_allowed_resolved_ip,
        is_private_or_local_host, is_public_ip, is_tun_fake_ip, parse_macos_scutil_proxy,
        proxy_entry_host, proxy_hosts_from_values, resolve_host_with, set_follow_system_proxy,
        verdict_result,
    };

    #[test]
    fn blocks_private_and_reserved_ipv4() {
        for ip in [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(10, 0, 0, 1),
            Ipv4Addr::new(172, 16, 0, 1),
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(198, 18, 0, 1),
            Ipv4Addr::BROADCAST,
        ] {
            assert!(!is_public_ip(IpAddr::V4(ip)), "{ip} 应判定为非公网");
        }
        assert!(is_public_ip(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))));
    }

    #[test]
    fn nat64_follows_the_embedded_ipv4() {
        // 64:ff9b::7f00:1 内嵌 127.0.0.1，必须拦截。
        let loopback: Ipv6Addr = "64:ff9b::7f00:1".parse().expect("NAT64 地址");
        assert!(!is_public_ip(IpAddr::V6(loopback)));
        // 64:ff9b::808:808 内嵌 8.8.8.8，应视为公网。
        let public: Ipv6Addr = "64:ff9b::808:808".parse().expect("NAT64 地址");
        assert!(is_public_ip(IpAddr::V6(public)));
    }

    #[test]
    fn tun_fake_ip_is_allowed_only_for_resolution() {
        let fake = IpAddr::V4(Ipv4Addr::new(198, 18, 0, 7));
        assert!(is_tun_fake_ip(fake));
        assert!(is_allowed_resolved_ip(fake));
        assert!(!is_public_ip(fake));
    }

    #[test]
    fn special_purpose_ipv6_prefixes_are_not_public() {
        for raw in [
            // RFC 8215 本地 NAT64
            "64:ff9b:1::1",
            // IPv4-translated
            "::ffff:0:0:0",
            // Discard-Only
            "100::1",
            // Benchmarking
            "2001:2::1",
        ] {
            let ip: Ipv6Addr = raw.parse().expect("IPv6 地址");
            assert!(!is_public_ip(IpAddr::V6(ip)), "{raw} 应判定为非公网");
        }
        let public: Ipv6Addr = "2606:4700:4700::1111".parse().expect("公网 IPv6");
        assert!(is_public_ip(IpAddr::V6(public)));
    }

    #[test]
    fn ipv6_public_check_uses_the_global_unicast_whitelist() {
        for raw in [
            // 全球单播 2000::/3 内的正常地址。
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2a00:1450:4001:81b::200e",
        ] {
            let ip: Ipv6Addr = raw.parse().expect("IPv6 地址");
            assert!(is_public_ip(IpAddr::V6(ip)), "{raw} 应判定为公网");
        }
        for raw in [
            // RFC 9637 文档段 3fff::/20。
            "3fff::1",
            "3fff:0:0:1::1",
            // ORCHID / ORCHIDv2。
            "2001:10::1",
            "2001:20::1",
            // 保留段，不在 2000::/3。
            "5f00::1",
            // 6to4、文档、基准测试、Teredo。
            "2002:7f00:1::",
            "2001:db8::1",
            "2001:2::1",
            "2001::1",
        ] {
            let ip: Ipv6Addr = raw.parse().expect("IPv6 地址");
            assert!(!is_public_ip(IpAddr::V6(ip)), "{raw} 应判定为非公网");
        }
    }

    #[test]
    fn deadline_reader_stops_slow_drip_reads() {
        use std::io::Read;
        use std::time::Duration;

        let mut reader =
            super::DeadlineReader::with_timeout(std::io::Cursor::new(vec![0u8; 8]), Duration::ZERO);
        let mut out = [0u8; 1];
        let error = reader.read(&mut out).expect_err("超过总截止时间必须失败");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn parses_proxy_hosts_from_common_configuration_forms() {
        assert_eq!(
            proxy_entry_host("http://localhost:7890").as_deref(),
            Some("localhost")
        );
        assert_eq!(
            proxy_entry_host("127.0.0.1:7890").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            proxy_entry_host("socks5h://proxy.lan:1080").as_deref(),
            Some("proxy.lan")
        );
        assert_eq!(proxy_entry_host("  "), None);

        // Windows 注册表常见写法为 `http=host:port;https=host:port`。
        let hosts =
            proxy_hosts_from_values(["http=localhost:7890;https=localhost:7891".to_owned()]);
        assert_eq!(hosts, ["localhost"]);
    }

    #[test]
    fn proxy_hosts_survive_credentials_and_query_strings() {
        // 密码里带 `=`、URL 带 query 时，不能按 `=` 切分把代理主机切丢。
        let hosts = proxy_hosts_from_values(["http://u:a=b@proxy.lan:8080".to_owned()]);
        assert_eq!(hosts, ["proxy.lan"]);
        let hosts = proxy_hosts_from_values(["http://proxy.lan:8080/path?u=a=b".to_owned()]);
        assert_eq!(hosts, ["proxy.lan"]);
        // Windows 注册表的 `scheme=host:port` 写法仍然正常。
        let hosts =
            proxy_hosts_from_values(["http=proxy.lan:8080;https=proxy.lan:8081".to_owned()]);
        assert_eq!(hosts, ["proxy.lan"]);
        assert_eq!(
            proxy_entry_host("socks5h://user:pa=ss@proxy.lan:1080").as_deref(),
            Some("proxy.lan")
        );
    }

    #[test]
    fn literal_hosts_are_blocked_before_any_dns_query() {
        for raw in [
            "http://127.0.0.1:8080/a",
            "http://[::1]/a",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.5/a",
            "http://0.0.0.0/a",
            "http://localhost/a",
            "http://nas.local/a",
            "http://intranet/a",
            "file:///etc/passwd",
        ] {
            assert!(
                check_url(raw, GuardOptions::default()).is_err(),
                "{raw} 必须在发送前被拦截"
            );
        }
        assert!(check_url("https://1.1.1.1/a", GuardOptions::default()).is_ok());
    }

    #[test]
    fn allow_private_network_skips_only_the_resolution_guard() {
        let options = GuardOptions {
            allow_private_network: true,
        };
        assert!(check_url("http://192.168.1.20:4533/rest/ping", options).is_ok());
        assert!(is_private_or_local_host("[fd00::1]"));
        assert!(!is_private_or_local_host("[2606:4700:4700::1111]"));
    }

    #[test]
    fn proxy_policy_defaults_to_following_the_system_and_can_be_disabled() {
        let original = follow_system_proxy();
        set_follow_system_proxy(true);
        assert!(follow_system_proxy());
        set_follow_system_proxy(false);
        assert!(!follow_system_proxy());
        set_follow_system_proxy(original);
    }

    #[test]
    fn parses_macos_scutil_proxy_output() {
        let sample = r"
<dictionary> {
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : localhost
  HTTPSEnable : 0
  HTTPSPort : 7890
  HTTPSProxy : disabled.proxy.local
  SOCKSEnable : 1
  SOCKSPort : 7891
  SOCKSProxy : 127.0.0.1
}
";
        let values = parse_macos_scutil_proxy(sample);
        assert_eq!(values, ["localhost", "127.0.0.1"]);
        assert_eq!(proxy_hosts_from_values(values), ["localhost", "127.0.0.1"]);
    }

    #[test]
    fn unresolvable_host_fails_closed_only_when_proxy_resolution_is_active() {
        // 使用注入的解析器，避免宿主机开启 TUN Fake-IP（198.18.0.0/15）时劫持真实 DNS。
        let host = "nxdomain.unit-test.example";
        let verdict = resolve_host_with(host, true, |_| Err(std::io::Error::other("nxdomain")));
        let error = verdict_result(host, verdict, true)
            .expect_err("代理模式下无法本地解析的域名必须 fail-closed 拒绝");
        assert!(matches!(error, GuardError::Blocked(_)));

        assert!(
            verdict_result(host, verdict, false).is_ok(),
            "直连模式由连接期解析器兜底，预检不应误杀解析失败"
        );
    }

    #[test]
    fn proxy_mode_does_not_trust_cached_public_dns_verdict() {
        use std::net::SocketAddr;

        let host = "rebind.unit-test.example";
        let first = resolve_host_with(host, false, |_| {
            Ok(vec![SocketAddr::from((Ipv4Addr::new(1, 1, 1, 1), 0))])
        });
        assert!(verdict_result(host, first, false).is_ok());

        // 切入代理模式后不得复用直连阶段写入的公网正向缓存，必须实时重新解析并拦截内网重绑定。
        let second = resolve_host_with(host, true, |_| {
            Ok(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, 0))])
        });
        let error = verdict_result(host, second, true)
            .expect_err("代理模式下必须拦截 DNS Rebinding 到内网的域名");
        assert!(matches!(error, GuardError::Blocked(_)));
    }
}
