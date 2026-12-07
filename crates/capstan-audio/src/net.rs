//! 远程媒体输入。点播 HTTP 与 HLS 落成可 seek 的本地磁盘缓存（带 LRU 容量清理与原子写），
//! 直播/未知长度流直接边下边播，不阻断也不占满内存。

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderName, HeaderValue, RANGE};
use symphonia::core::io::MediaSource;
use url::Url;

use crate::error::{AudioError, Result};

/// 默认流媒体磁盘缓存上限（768 MB，占默认 1 GB 统一缓存预算的 75%），超出后按最近修改时间淘汰到 75%。
pub const STREAM_CACHE_BUDGET: u64 = 768 * 1024 * 1024;
const DEFAULT_MAX_REMOTE_BYTES: usize = 32 * 1024 * 1024;
/// 单条远程媒体落盘硬上限（1 GiB）。缓存预算管总量，这里防止单个异常响应或
/// 无限流在预算核算之前就把磁盘写满。
pub const MAX_STREAM_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
/// VOD 下载的总时限。直播流走无总超时的客户端，避免长时间播放被切断。
const STREAM_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// 单次下载/拼接的整体截止时间，防止慢速滴流绕过单请求超时。
const STREAM_DOWNLOAD_DEADLINE: Duration = Duration::from_secs(600);
/// m3u8 文本上限；正常播放列表远小于此值。
const MAX_HLS_PLAYLIST_BYTES: usize = 2 * 1024 * 1024;
/// 单个 HLS 播放列表允许的分片数。
const MAX_HLS_SEGMENTS: usize = 4096;
/// 手动跟随 30x 的最大跳数。
const MAX_REDIRECTS: usize = 5;
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static ACTIVE_STREAM_BUDGET: AtomicU64 = AtomicU64::new(STREAM_CACHE_BUDGET);

/// 动态调整流媒体磁盘缓存预算（由设置面板的统一缓存上限驱动）。
pub fn set_stream_cache_budget(bytes: u64) {
    ACTIVE_STREAM_BUDGET.store(bytes.max(64 * 1024 * 1024), Ordering::Relaxed);
}

/// 当前生效的流媒体磁盘缓存预算。
#[must_use]
pub fn stream_cache_budget() -> u64 {
    ACTIVE_STREAM_BUDGET.load(Ordering::Relaxed)
}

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

/// 下载取消检查。返回 `true` 表示这次下载已过期（切歌、新一次加载或退出），应尽快中断。
type CancelCheck<'a> = Option<&'a dyn Fn() -> bool>;

fn is_cancelled(cancel: CancelCheck<'_>) -> bool {
    cancel.is_some_and(|check| check())
}

/// 媒体 URL 门控回调。宿主在播放线程上用它复核 HLS 变体/分片与 403 续签地址，
/// 把插件权限校验覆盖到播放列表文本派生出的每一个请求地址。
///
/// `allows_private_network` 必须与构造该门控的权限策略一致：插件拿到
/// `network.private` 时，抓取客户端不能再挂仅公网 DNS 解析器。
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

    /// 标记该门控允许访问局域网/回环地址（对应插件权限 `network.private`）。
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

    fn check(&self, url: &str) -> Result<()> {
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

/// 插件自定义字节流（例如 `custom-byte-stream`）的最小抽象。
/// 宿主把它适配为 Symphonia 的 `MediaSource`，上层无需直接依赖 Symphonia 类型。
pub trait ByteStreamSource: Read + Seek + Send {
    fn is_seekable(&self) -> bool;

    fn byte_len(&self) -> Option<u64>;
}

struct ByteStreamAdapter {
    inner: std::sync::Mutex<Box<dyn ByteStreamSource>>,
    seekable: bool,
    byte_len: Option<u64>,
}

impl ByteStreamAdapter {
    fn new(source: Box<dyn ByteStreamSource>) -> Self {
        let seekable = source.is_seekable();
        let byte_len = source.byte_len();
        Self {
            inner: std::sync::Mutex::new(source),
            seekable,
            byte_len,
        }
    }
}

impl Read for ByteStreamAdapter {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .read(buf)
    }
}

impl Seek for ByteStreamAdapter {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .seek(pos)
    }
}

impl MediaSource for ByteStreamAdapter {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.byte_len
    }
}

/// 打开自定义字节流的工厂。每次 `Load` / 重建式 `Seek` 按需打开一份独立读取端。
#[derive(Clone)]
pub struct CustomSourceFactory(Arc<dyn Fn() -> Result<Box<dyn ByteStreamSource>> + Send + Sync>);

impl CustomSourceFactory {
    pub fn new(
        open: impl Fn() -> Result<Box<dyn ByteStreamSource>> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(open))
    }

    pub fn open(&self) -> Result<Box<dyn ByteStreamSource>> {
        (self.0)()
    }
}

impl std::fmt::Debug for CustomSourceFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CustomSourceFactory(..)")
    }
}

impl PartialEq for CustomSourceFactory {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for CustomSourceFactory {}

/// 远程/本地媒体入口。缓存目录由调用方决定，避免把网络状态写进 `PathBuf`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaInput {
    Local(PathBuf),
    Http {
        url: String,
        cache_dir: PathBuf,
        headers: Vec<(String, String)>,
        format_hint: Option<String>,
        live: bool,
        refresh: Option<UrlRefresher>,
        guard: Option<UrlGuard>,
    },
    Hls {
        url: String,
        cache_dir: PathBuf,
        headers: Vec<(String, String)>,
        format_hint: Option<String>,
        live: bool,
        guard: Option<UrlGuard>,
    },
    Custom {
        label: String,
        format_hint: Option<String>,
        live: bool,
        factory: CustomSourceFactory,
    },
}

impl MediaInput {
    #[must_use]
    pub fn local(path: impl Into<PathBuf>) -> Self {
        Self::Local(path.into())
    }

    #[must_use]
    pub fn http(url: impl Into<String>, cache_dir: impl Into<PathBuf>) -> Self {
        Self::Http {
            url: url.into(),
            cache_dir: cache_dir.into(),
            headers: Vec::new(),
            format_hint: None,
            live: false,
            refresh: None,
            guard: None,
        }
    }

    #[must_use]
    pub fn hls(url: impl Into<String>, cache_dir: impl Into<PathBuf>) -> Self {
        Self::Hls {
            url: url.into(),
            cache_dir: cache_dir.into(),
            headers: Vec::new(),
            format_hint: None,
            live: false,
            guard: None,
        }
    }

    #[must_use]
    pub fn custom(
        label: impl Into<String>,
        format_hint: Option<String>,
        live: bool,
        factory: CustomSourceFactory,
    ) -> Self {
        Self::Custom {
            label: label.into(),
            format_hint,
            live,
            factory,
        }
    }

    /// 附加自定义 HTTP 请求头（仅远程输入生效）。
    #[must_use]
    pub fn with_headers(mut self, extra: Vec<(String, String)>) -> Self {
        match &mut self {
            Self::Local(_) | Self::Custom { .. } => {}
            Self::Http { headers, .. } | Self::Hls { headers, .. } => *headers = extra,
        }
        self
    }

    /// 附加容器格式提示（如 `"flac"` / `"mp3"` / `"m4a"`），适用于不带扩展名的流媒体接口 URL。
    #[must_use]
    pub fn with_format_hint(mut self, hint: Option<String>) -> Self {
        match &mut self {
            Self::Local(_) => {}
            Self::Http { format_hint, .. }
            | Self::Hls { format_hint, .. }
            | Self::Custom { format_hint, .. } => *format_hint = hint,
        }
        self
    }

    /// 标记为直播流（不可 seek、边下边播）。
    #[must_use]
    pub const fn with_live(mut self, is_live: bool) -> Self {
        match &mut self {
            Self::Local(_) => {}
            Self::Http { live, .. } | Self::Hls { live, .. } | Self::Custom { live, .. } => {
                *live = is_live;
            }
        }
        self
    }

    /// 绑定 403/410 短链续签回调（仅 HTTP 输入生效）。
    #[must_use]
    pub fn with_refresh(mut self, refresher: UrlRefresher) -> Self {
        if let Self::Http { refresh, .. } = &mut self {
            *refresh = Some(refresher);
        }
        self
    }

    /// 绑定媒体 URL 门控（覆盖 HLS 播放列表、变体、分片与续签地址）。
    #[must_use]
    pub fn with_url_guard(mut self, guard: UrlGuard) -> Self {
        match &mut self {
            Self::Http { guard: slot, .. } | Self::Hls { guard: slot, .. } => {
                *slot = Some(guard);
            }
            Self::Local(_) | Self::Custom { .. } => {}
        }
        self
    }

    #[must_use]
    pub const fn is_remote(&self) -> bool {
        !matches!(self, Self::Local(_))
    }

    #[must_use]
    pub const fn is_live(&self) -> bool {
        match self {
            Self::Local(_) => false,
            Self::Http { live, .. } | Self::Hls { live, .. } | Self::Custom { live, .. } => *live,
        }
    }

    /// 供音频事件与日志使用的路径/定位标识。
    #[must_use]
    pub fn display_path(&self) -> PathBuf {
        match self {
            Self::Local(path) => path.clone(),
            Self::Http { url, .. } | Self::Hls { url, .. } => PathBuf::from(url),
            Self::Custom { label, .. } => PathBuf::from(label),
        }
    }

    #[must_use]
    pub fn extension(&self) -> Option<&str> {
        let (raw, explicit) = match self {
            Self::Local(path) => return path.extension().and_then(|ext| ext.to_str()),
            Self::Http {
                url, format_hint, ..
            }
            | Self::Hls {
                url, format_hint, ..
            } => (url.as_str(), format_hint.as_deref()),
            Self::Custom { format_hint, .. } => {
                return format_hint
                    .as_deref()
                    .map(|hint| hint.trim().trim_start_matches('.'))
                    .filter(|hint| !hint.is_empty());
            }
        };
        if let Some(hint) = explicit
            .map(|hint| hint.trim().trim_start_matches('.'))
            .filter(|hint| !hint.is_empty())
        {
            return Some(hint);
        }
        let path = raw.split(['?', '#']).next().unwrap_or(raw);
        let ext = path.rsplit('/').next()?.rsplit_once('.')?.1;
        (!ext.is_empty()).then_some(ext)
    }

    /// 打开一个媒体源。点播远程输入落盘缓存并支持 seek；直播流直接边下边播。
    pub fn open(&self) -> Result<Box<dyn MediaSource>> {
        self.open_with_cancel(None)
    }

    /// 打开媒体源，并在远程下载过程中周期性检查 `cancel`。
    /// 返回 `true` 表示这次下载已过期，应立即中断，避免切歌/退出被慢速下载卡住。
    pub fn open_with_cancel(
        &self,
        cancel: Option<&dyn Fn() -> bool>,
    ) -> Result<Box<dyn MediaSource>> {
        match self {
            Self::Local(path) => File::open(path)
                .map(|file| Box::new(file) as Box<dyn MediaSource>)
                .map_err(AudioError::FileOpen),
            Self::Http {
                url,
                cache_dir,
                headers,
                live,
                refresh,
                guard,
                ..
            } => {
                if *live {
                    LiveHttpMediaSource::open(url, headers, refresh.as_ref(), guard.as_ref())
                        .map(|source| Box::new(source) as Box<dyn MediaSource>)
                } else {
                    BufferedHttpMediaSource::open_maybe_live(
                        url,
                        cache_dir,
                        headers,
                        refresh.as_ref(),
                        guard.as_ref(),
                        cancel,
                    )
                }
            }
            Self::Hls {
                url,
                cache_dir,
                headers,
                guard,
                ..
            } => HlsMediaSource::with_headers_and_guard(
                url,
                cache_dir,
                headers,
                guard.as_ref(),
                cancel,
            )
            .map(|source| Box::new(source) as Box<dyn MediaSource>),
            Self::Custom { factory, .. } => factory
                .open()
                .map(|source| Box::new(ByteStreamAdapter::new(source)) as Box<dyn MediaSource>),
        }
    }
}

/// 不可 seek 的 HTTP 直播流媒体源，直接从响应体顺序读取，不把无限流装入内存。
pub struct LiveHttpMediaSource {
    response: Response,
}

impl LiveHttpMediaSource {
    pub fn open(
        url: &str,
        headers: &[(String, String)],
        refresh: Option<&UrlRefresher>,
        guard: Option<&UrlGuard>,
    ) -> Result<Self> {
        guard_url(guard, url)?;
        // 直播流不能设总超时，否则长播会被 reqwest 从中间切断。
        let allow_private = guard_allows_private(guard) || cfg!(test);
        let client = media_client(false, allow_private)?;
        let response = send_with_refresh(client, url, headers, false, refresh, guard)?;
        Ok(Self { response })
    }
}

impl Read for LiveHttpMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.response.read(buf)
    }
}

impl Seek for LiveHttpMediaSource {
    fn seek(&mut self, _pos: SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "live stream is not seekable",
        ))
    }
}

impl MediaSource for LiveHttpMediaSource {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// 带 Range 请求、自定义头、403/410 续签与磁盘缓存的 HTTP 媒体源。
pub struct BufferedHttpMediaSource {
    file: File,
    len: u64,
    pos: u64,
}

impl BufferedHttpMediaSource {
    pub fn new(url: &str, cache_dir: &Path) -> Result<Self> {
        Self::with_options(url, cache_dir, &[], None)
    }

    /// `refresh` 在首次请求返回 403/410 时调用，返回新的 URL；只重试一次。
    pub fn with_refresh(
        url: &str,
        cache_dir: &Path,
        refresh: Option<&Arc<dyn Fn() -> String + Send + Sync>>,
    ) -> Result<Self> {
        let wrapped = refresh.map(|func| {
            let func = Arc::clone(func);
            UrlRefresher::new(move || Some(func()))
        });
        Self::with_options(url, cache_dir, &[], wrapped.as_ref())
    }

    pub fn with_options(
        url: &str,
        cache_dir: &Path,
        headers: &[(String, String)],
        refresh: Option<&UrlRefresher>,
    ) -> Result<Self> {
        Self::with_options_and_guard(url, cache_dir, headers, refresh, None, None)
    }

    pub fn with_options_and_guard(
        url: &str,
        cache_dir: &Path,
        headers: &[(String, String)],
        refresh: Option<&UrlRefresher>,
        guard: Option<&UrlGuard>,
        cancel: CancelCheck<'_>,
    ) -> Result<Self> {
        guard_url(guard, url)?;
        fs::create_dir_all(cache_dir).map_err(AudioError::FileOpen)?;
        let cache = cache_file(cache_dir, url);
        if !cache.is_file() {
            let allow_private = guard_allows_private(guard) || cfg!(test);
            let client = media_client(true, allow_private)?;
            // 点播首请求不发 `Range: bytes=0-`：部分 CDN/对象存储对开放式 Range 只回
            // 首个分片（`206` + 部分 `Content-Range`），后续 `stream_to_cache` 会把这一小段
            // 当成完整文件落盘，造成静默截断。普通 GET 拿到的 `Content-Length` 就足以判断长度。
            let mut response = send_with_refresh(client, url, headers, false, refresh, guard)?;
            stream_to_cache(&mut response, &cache, MAX_STREAM_DOWNLOAD_BYTES, cancel)?;
            prune_stream_cache(cache_dir, stream_cache_budget());
        }
        Self::from_cache(&cache)
    }

    /// 若服务端未给出 `Content-Length` 且不支持 Range（典型网络电台/直播流），自动切到 `LiveHttpMediaSource`。
    fn open_maybe_live(
        url: &str,
        cache_dir: &Path,
        headers: &[(String, String)],
        refresh: Option<&UrlRefresher>,
        guard: Option<&UrlGuard>,
        cancel: CancelCheck<'_>,
    ) -> Result<Box<dyn MediaSource>> {
        guard_url(guard, url)?;
        fs::create_dir_all(cache_dir).map_err(AudioError::FileOpen)?;
        let cache = cache_file(cache_dir, url);
        if cache.is_file() {
            return Self::from_cache(&cache).map(|source| Box::new(source) as Box<dyn MediaSource>);
        }
        let allow_private = guard_allows_private(guard) || cfg!(test);
        // 探测阶段用无总超时的流客户端：下面可能直接把这次响应当成直播源复用，
        // 若用带 300s 总超时的下载客户端，长时间播放会被从中切断。
        let client = media_client(false, allow_private)?;
        let mut response = send_with_refresh(client, url, headers, false, refresh, guard)?;
        let has_known_length = response.content_length().is_some()
            || response
                .headers()
                .contains_key(reqwest::header::CONTENT_RANGE);
        if !has_known_length && response.status() == StatusCode::OK {
            // 分块传输的有限点播与无限直播都无法从头判定。直接复用这次响应，
            // 不再丢弃后重发：第二次请求会让一次性签名链接作废，也丢失可跳转性。
            return Ok(Box::new(LiveHttpMediaSource { response }) as Box<dyn MediaSource>);
        }
        stream_to_cache(&mut response, &cache, MAX_STREAM_DOWNLOAD_BYTES, cancel)?;
        // 缓存预算由设置面板驱动，不能写死默认值，否则设置项对点播路径无效。
        prune_stream_cache(cache_dir, stream_cache_budget());
        Self::from_cache(&cache).map(|source| Box::new(source) as Box<dyn MediaSource>)
    }

    fn from_cache(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(AudioError::FileOpen)?;
        let len = file.metadata().map_err(AudioError::FileOpen)?.len();
        Ok(Self { file, len, pos: 0 })
    }
}

impl Read for BufferedHttpMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.file.read(buf)?;
        self.pos = self.pos.saturating_add(read as u64);
        Ok(read)
    }
}

impl Seek for BufferedHttpMediaSource {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let next = self.file.seek(pos)?;
        self.pos = next;
        Ok(next)
    }
}

impl MediaSource for BufferedHttpMediaSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

/// HLS 媒体源。先解析播放列表并把当前片段原子拼接成一个可 seek 的缓存文件。
pub struct HlsMediaSource {
    file: File,
    len: u64,
    pos: u64,
}

impl HlsMediaSource {
    pub fn new(url: &str, cache_dir: &Path) -> Result<Self> {
        Self::with_headers(url, cache_dir, &[])
    }

    pub fn with_headers(url: &str, cache_dir: &Path, headers: &[(String, String)]) -> Result<Self> {
        Self::with_headers_and_guard(url, cache_dir, headers, None, None)
    }

    pub fn with_headers_and_guard(
        url: &str,
        cache_dir: &Path,
        headers: &[(String, String)],
        guard: Option<&UrlGuard>,
        cancel: CancelCheck<'_>,
    ) -> Result<Self> {
        guard_url(guard, url)?;
        fs::create_dir_all(cache_dir).map_err(AudioError::FileOpen)?;
        let cache = cache_file(cache_dir, &format!("hls:{url}"));
        if !cache.is_file() {
            materialize_hls(url, &cache, headers, guard, cancel)?;
            prune_stream_cache(cache_dir, stream_cache_budget());
        }
        let source = BufferedHttpMediaSource::from_cache(&cache)?;
        Ok(Self {
            file: source.file,
            len: source.len,
            pos: 0,
        })
    }
}

impl Read for HlsMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.file.read(buf)?;
        self.pos = self.pos.saturating_add(read as u64);
        Ok(read)
    }
}

impl Seek for HlsMediaSource {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let next = self.file.seek(pos)?;
        self.pos = next;
        Ok(next)
    }
}

impl MediaSource for HlsMediaSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

/// 下载受大小限制的远程二进制资源（如远程封面），复用工作区 `reqwest` 与系统代理。
///
/// 默认按公网 SSRF 策略校验：只允许 `http`/`https`，拒绝回环、私网、链路本地、
/// 保留段与 IPv4 嵌入型 IPv6，并使用连接期 DNS 复核的专用客户端。插件或主题
/// 提供的封面地址不可信，不能直接交给 `reqwest`。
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
    // 客户端策略必须与调用方门控一致：已授权局域网的门控不能再被公网解析器拦下。
    let client = remote_client(guard.allows_private_network())?;
    fetch_remote_bytes_via(client, url, headers, max_bytes, guard)
}

/// 实际拉取逻辑。`client` 由调用方提供，测试可以用不带公网解析器的本地客户端。
fn fetch_remote_bytes_via(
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
    // 客户端关闭了自动重定向（否则 30x 会绕过门控），但封面/头像的 CDN 直链经常 301/302。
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
        let mut limited = response.take((limit as u64).saturating_add(1));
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

/// 按最近修改时间淘汰超出 `budget` 的 `.media` 缓存文件。
pub fn prune_stream_cache(dir: &Path, budget: u64) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total = 0u64;
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "media") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        total = total.saturating_add(metadata.len());
        files.push((modified, metadata.len(), path));
    }
    if total <= budget {
        return;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    let target = budget / 4 * 3;
    for (_, size, path) in files {
        if total <= target {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Playlist {
    Master(Vec<Url>),
    Media(Vec<Url>),
}

fn parse_playlist(base: &Url, text: &str) -> Result<Playlist> {
    let mut variants = Vec::new();
    let mut segments = Vec::new();
    let mut expect_variant = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-STREAM-INF") {
            expect_variant = true;
            continue;
        }
        if line.starts_with("#EXT-X-KEY") {
            return Err(AudioError::Unsupported("加密 HLS".to_owned()));
        }
        if line.starts_with('#') {
            continue;
        }
        let url = base
            .join(line)
            .map_err(|error| AudioError::Network(error.to_string()))?;
        if expect_variant {
            variants.push(url);
            expect_variant = false;
        } else {
            segments.push(url);
        }
    }
    if variants.is_empty() {
        Ok(Playlist::Media(segments))
    } else {
        Ok(Playlist::Master(variants))
    }
}

fn materialize_hls(
    url: &str,
    cache: &Path,
    headers: &[(String, String)],
    guard: Option<&UrlGuard>,
    cancel: CancelCheck<'_>,
) -> Result<()> {
    let allow_private = guard_allows_private(guard) || cfg!(test);
    let client = media_client(true, allow_private)?;
    let deadline = Instant::now() + STREAM_DOWNLOAD_DEADLINE;
    let base = Url::parse(url).map_err(|error| AudioError::Network(error.to_string()))?;
    let mut current = base;
    for _ in 0..2 {
        if is_cancelled(cancel) {
            return Err(AudioError::Network("下载已取消".to_owned()));
        }
        guard_url(guard, current.as_str())?;
        let response = send_with_redirects(
            client,
            url,
            current.as_str(),
            headers,
            false,
            guard,
            allow_private,
        )?;
        if !response.status().is_success() {
            return Err(AudioError::Network(format!(
                "{current} 返回 HTTP {}",
                response.status()
            )));
        }
        // 相对分片地址要以重定向后的最终地址为基准解析。
        let effective = response.url().clone();
        let mut text = String::new();
        response
            .take(MAX_HLS_PLAYLIST_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .map_err(|error| AudioError::Network(error.to_string()))?;
        if text.len() > MAX_HLS_PLAYLIST_BYTES {
            return Err(AudioError::Network(format!(
                "HLS 播放列表超过 {MAX_HLS_PLAYLIST_BYTES} 字节上限"
            )));
        }
        match parse_playlist(&effective, &text)? {
            Playlist::Master(variants) => {
                current = variants
                    .into_iter()
                    .next()
                    .ok_or_else(|| AudioError::Network("HLS master 没有变体".to_owned()))?;
            }
            Playlist::Media(segments) => {
                if segments.is_empty() {
                    return Err(AudioError::Network("HLS 播放列表没有片段".to_owned()));
                }
                if segments.len() > MAX_HLS_SEGMENTS {
                    return Err(AudioError::Network(format!(
                        "HLS 分片数 {} 超过 {MAX_HLS_SEGMENTS} 上限",
                        segments.len()
                    )));
                }
                let tmp = temp_cache_path(cache);
                let write_result = (|| -> Result<()> {
                    let mut out = File::create(&tmp).map_err(AudioError::FileOpen)?;
                    let mut written = 0u64;
                    for segment in segments {
                        if Instant::now() >= deadline {
                            return Err(AudioError::Network("HLS 下载超时".to_owned()));
                        }
                        // 每个分片之间检查一次：切歌/退出时不必等整份 HLS 拼完。
                        if is_cancelled(cancel) {
                            return Err(AudioError::Network("下载已取消".to_owned()));
                        }
                        // 分片地址来自播放列表文本，必须逐个过权限与 SSRF 门控。
                        let resp = send_with_redirects(
                            client,
                            url,
                            segment.as_str(),
                            headers,
                            false,
                            guard,
                            allow_private,
                        )?;
                        if !resp.status().is_success() {
                            return Err(AudioError::Network(format!(
                                "{segment} 返回 HTTP {}",
                                resp.status()
                            )));
                        }
                        if resp.content_length().is_some_and(|len| {
                            written.saturating_add(len) > MAX_STREAM_DOWNLOAD_BYTES
                        }) {
                            return Err(AudioError::Network(format!(
                                "HLS 分片总量超过 {MAX_STREAM_DOWNLOAD_BYTES} 字节上限"
                            )));
                        }
                        let remaining = MAX_STREAM_DOWNLOAD_BYTES.saturating_sub(written);
                        let mut reader = CancelReader {
                            inner: DeadlineReader {
                                inner: resp.take(remaining.saturating_add(1)),
                                deadline,
                            },
                            cancel,
                        };
                        let copied =
                            std::io::copy(&mut reader, &mut out).map_err(map_stream_error)?;
                        written = written.saturating_add(copied);
                        if written > MAX_STREAM_DOWNLOAD_BYTES {
                            return Err(AudioError::Network(format!(
                                "HLS 分片总量超过 {MAX_STREAM_DOWNLOAD_BYTES} 字节上限"
                            )));
                        }
                    }
                    out.flush().map_err(AudioError::FileOpen)?;
                    Ok(())
                })();
                if let Err(err) = write_result {
                    let _ = fs::remove_file(&tmp);
                    return Err(err);
                }
                if let Err(err) = fs::rename(&tmp, cache) {
                    let _ = fs::remove_file(&tmp);
                    return Err(AudioError::FileOpen(err));
                }
                return Ok(());
            }
        }
    }
    Err(AudioError::Network("HLS 播放列表层级过深".to_owned()))
}

fn send_with_refresh(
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
fn send_with_redirects(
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

/// 未显式授权局域网时，媒体地址只能指向公网。IP 字面量在这里拦；域名交给
/// 客户端的 [`PublicOnlyResolver`] 在建连时复核。
fn ensure_media_url(url: &Url, allow_private: bool) -> Result<()> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(AudioError::Network(format!(
            "只允许 http/https 媒体地址：{url}"
        )));
    }
    if allow_private {
        return Ok(());
    }
    let host = url
        .host_str()
        .ok_or_else(|| AudioError::Network("媒体地址缺少主机名".to_owned()))?;
    if host_is_private_literal(host) {
        return Err(AudioError::Network(format!(
            "媒体地址指向非公网主机：{host}"
        )));
    }
    Ok(())
}

fn guard_allows_private(guard: Option<&UrlGuard>) -> bool {
    guard.is_some_and(UrlGuard::allows_private_network)
}

/// 读操作前检查整体截止时间，防止慢速滴流绕过单请求超时。
struct DeadlineReader<R> {
    inner: R,
    deadline: Instant,
}

impl<R: Read> Read for DeadlineReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if Instant::now() >= self.deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "远程媒体下载超时",
            ));
        }
        self.inner.read(buf)
    }
}

fn map_stream_error(error: std::io::Error) -> AudioError {
    match error.kind() {
        std::io::ErrorKind::TimedOut => AudioError::Network("远程媒体下载超时".to_owned()),
        // 取消检查在每次 read 前触发，用专门的错误类型与真正的 I/O 失败区分开。
        std::io::ErrorKind::ConnectionAborted => AudioError::Network("下载已取消".to_owned()),
        _ => AudioError::FileOpen(error),
    }
}

/// 包装读取器，在每次读之前检查下载是否已过期。切歌/退出时能把长下载尽快打断。
struct CancelReader<'a, R> {
    inner: R,
    cancel: CancelCheck<'a>,
}

impl<R: Read> Read for CancelReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if is_cancelled(self.cancel) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "下载已取消",
            ));
        }
        self.inner.read(buf)
    }
}

fn stream_to_cache(
    response: &mut Response,
    cache: &Path,
    limit: u64,
    cancel: CancelCheck<'_>,
) -> Result<()> {
    let tmp = temp_cache_path(cache);
    let deadline = Instant::now() + STREAM_DOWNLOAD_DEADLINE;
    let result = (|| -> Result<()> {
        let declared = response.content_length();
        if declared.is_some_and(|len| len > limit) {
            return Err(AudioError::Network(format!(
                "远程媒体超过 {limit} 字节上限"
            )));
        }
        let mut out = File::create(&tmp).map_err(AudioError::FileOpen)?;
        let mut reader = CancelReader {
            inner: DeadlineReader {
                inner: response.take(limit.saturating_add(1)),
                deadline,
            },
            cancel,
        };
        let copied = std::io::copy(&mut reader, &mut out).map_err(map_stream_error)?;
        out.flush().map_err(AudioError::FileOpen)?;
        if copied > limit {
            return Err(AudioError::Network(format!(
                "远程媒体超过 {limit} 字节上限"
            )));
        }
        // 服务端声明了长度就必须收满，否则说明连接提前中断或被分片响应截断。
        // 不校验会把残缺文件原子重命名成 `.media`，之后一直当作完整缓存复用。
        if let Some(expected) = declared
            && copied != expected
        {
            return Err(AudioError::Network(format!(
                "远程媒体传输不完整：期望 {expected} 字节，实际 {copied} 字节"
            )));
        }
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, cache) {
        let _ = fs::remove_file(&tmp);
        return Err(AudioError::FileOpen(err));
    }
    Ok(())
}

/// 只有同源（scheme + host + 有效端口）才附带调用方提供的认证头。HLS 分片、
/// 403 续签后的新地址可能落到另一个 CDN 域，把 Authorization/Cookie 无条件
/// 透传过去等于把凭据送给任意重定向目标。
fn apply_headers_if_same_origin(
    request: reqwest::blocking::RequestBuilder,
    headers: &[(String, String)],
    origin: &str,
    target: &str,
) -> Result<reqwest::blocking::RequestBuilder> {
    if same_origin(origin, target) {
        apply_headers(request, headers)
    } else {
        Ok(request)
    }
}

fn apply_headers(
    mut request: reqwest::blocking::RequestBuilder,
    headers: &[(String, String)],
) -> Result<reqwest::blocking::RequestBuilder> {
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

/// 与插件宿主保持同一套逐跳头黑名单：`Host` 会绕过虚拟主机判定，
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

/// 同源判定：`scheme + host + 有效端口`。认证头只能在同一源内复用。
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
fn remote_client(allows_private_network: bool) -> Result<&'static Client> {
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
        // 禁用系统代理：否则配置的 HTTP 代理会绕过 `PublicOnlyResolver` 的建连复核直达内网。
        .no_proxy()
        .user_agent("Capstan/MediaInput");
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

/// 默认公网 SSRF 策略：字面量 + DNS 预检均拒绝非公网地址。
fn public_url_guard() -> UrlGuard {
    UrlGuard::new(|raw| {
        let url = Url::parse(raw).map_err(|error| format!("无效地址：{error}"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("只允许 http/https".to_owned());
        }
        let host = url.host_str().ok_or_else(|| "地址缺少主机名".to_owned())?;
        if host_is_private_literal(host) {
            return Err(format!("非公网主机 {host}"));
        }
        if let Some(blocked_ip) = resolves_to_non_public(host) {
            return Err(format!(
                "域名 {host} 解析到非公网地址 {blocked_ip}（若使用代理 TUN 或 hosts 请检查分流规则）"
            ));
        }
        Ok(())
    })
}

#[allow(clippy::case_sensitive_file_extension_comparisons)]
fn host_is_private_literal(host: &str) -> bool {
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
        return !is_public_ip(ip);
    }
    trimmed == "localhost"
        || trimmed.ends_with(".localhost")
        || trimmed.ends_with(".local")
        || trimmed.ends_with(".internal")
        || trimmed.ends_with(".home.arpa")
        || trimmed.ends_with(".lan")
        || !trimmed.contains('.')
}

fn resolves_to_non_public(host: &str) -> Option<IpAddr> {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.parse::<IpAddr>().is_ok() {
        return None;
    }
    let Ok(addrs) = (host, 0u16).to_socket_addrs() else {
        return None;
    };
    addrs
        .into_iter()
        .map(|addr| addr.ip())
        .find(|ip| !is_allowed_resolved_ip(*ip))
}

/// 代理软件 TUN Fake-IP 虚拟网段（IPv4 `198.18.0.0/15` 与 IPv6 `fc00::/18`）。
/// 仅对域名解析结果放行，字面量 IP 仍由 [`is_public_ip`] 严格拦截。
fn is_tun_fake_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 198 && matches!(o[1], 18 | 19)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4() {
                let o = v4.octets();
                return o[0] == 198 && matches!(o[1], 18 | 19);
            }
            let s = v6.segments();
            s[0] == 0xfc00 && (s[1] & 0xc000) == 0
        }
    }
}

fn is_allowed_resolved_ip(ip: IpAddr) -> bool {
    is_public_ip(ip) || is_tun_fake_ip(ip)
}

/// 连接阶段的 DNS 解析器：只要有一个地址既非公网又非 TUN Fake-IP 就拒绝整个域名。
#[derive(Clone, Copy, Debug, Default)]
struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            // 解析放到阻塞线程池：`reqwest::blocking` 跑在单线程 `current_thread` 运行时上，
            // 在 future 里直接 `to_socket_addrs` 会卡死整个共享客户端的并发请求，
            // 也会让连接/总超时在 DNS 阶段失效。
            let resolve_host = host.clone();
            let addrs: Vec<SocketAddr> = tokio::task::spawn_blocking(move || {
                (resolve_host.as_str(), 0u16)
                    .to_socket_addrs()
                    .map(std::iter::Iterator::collect::<Vec<_>>)
            })
            .await
            .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })?
            .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })?;
            if addrs.is_empty() {
                return Err("域名没有解析到任何地址".into());
            }
            if let Some(blocked) = addrs.iter().find(|addr| !is_allowed_resolved_ip(addr.ip())) {
                return Err(format!(
                    "域名 {host} 解析到非公网地址 {}，已拦截（若使用代理 TUN 或 hosts 请检查分流规则）",
                    blocked.ip()
                )
                .into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// 与 `capstan-plugin-host` 的判定保持一致的非公网地址集合。
fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            let cgnat = o[0] == 100 && (o[1] & 0b1100_0000) == 64;
            let benchmark = o[0] == 198 && matches!(o[1], 18 | 19);
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || cgnat
                || benchmark
                || o[0] == 0
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || o[0] >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let s = v6.segments();
            let ula = (s[0] & 0xfe00) == 0xfc00;
            let link_local = (s[0] & 0xffc0) == 0xfe80;
            let site_local = (s[0] & 0xffc0) == 0xfec0;
            let documentation = s[0] == 0x2001 && s[1] == 0x0db8;
            let teredo = s[0] == 0x2001 && s[1] == 0;
            let nat64 = s[0] == 0x0064
                && s[1] == 0xff9b
                && s[2] == 0
                && s[3] == 0
                && s[4] == 0
                && s[5] == 0;
            let six_to_four = s[0] == 0x2002;
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || ula
                || link_local
                || site_local
                || documentation
                || teredo
                || nat64
                || six_to_four)
        }
    }
}

fn guard_url(guard: Option<&UrlGuard>, url: &str) -> Result<()> {
    match guard {
        Some(guard) => guard.check(url),
        None => Ok(()),
    }
}

struct MediaClients {
    public_stream: Client,
    public_download: Client,
    private_stream: Client,
    private_download: Client,
}

static MEDIA_CLIENTS: OnceLock<std::result::Result<MediaClients, String>> = OnceLock::new();

/// 按「是否 VOD 下载 + 是否授权局域网」复用四个客户端。旧实现每次开远程轨
/// 都新建 `reqwest::blocking::Client`，重复建连接池与内部运行时。
fn media_client(download: bool, allow_private: bool) -> Result<&'static Client> {
    let clients = MEDIA_CLIENTS
        .get_or_init(|| build_media_clients().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| AudioError::Network(error.clone()))?;
    Ok(match (download, allow_private) {
        (true, true) => &clients.private_download,
        (true, false) => &clients.public_download,
        (false, true) => &clients.private_stream,
        (false, false) => &clients.public_stream,
    })
}

fn build_media_clients() -> std::result::Result<MediaClients, reqwest::Error> {
    Ok(MediaClients {
        public_stream: build_media_client(None, false)?,
        public_download: build_media_client(Some(STREAM_DOWNLOAD_TIMEOUT), false)?,
        private_stream: build_media_client(None, true)?,
        private_download: build_media_client(Some(STREAM_DOWNLOAD_TIMEOUT), true)?,
    })
}

fn build_media_client(
    total_timeout: Option<Duration>,
    allow_private: bool,
) -> std::result::Result<Client, reqwest::Error> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // 禁止自动跟随重定向：由 `send_with_redirects` 逐跳复核权限与 SSRF 后手动跟随。
        .redirect(reqwest::redirect::Policy::none())
        // 禁用系统代理：否则代理会绕过 `PublicOnlyResolver` 直连内网目标。
        .no_proxy()
        .user_agent("Capstan/MediaInput");
    if let Some(timeout) = total_timeout {
        builder = builder.timeout(timeout);
    }
    if !allow_private {
        // 连接期解析结果二次过滤，堵住 DNS Rebinding；授权局域网的插件不能挂。
        builder = builder.dns_resolver(Arc::new(PublicOnlyResolver));
    }
    builder.build()
}

fn temp_cache_path(cache: &Path) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = cache
        .file_name()
        .map_or_else(|| "media".to_owned(), |n| n.to_string_lossy().into_owned());
    cache.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()))
}

/// 跨版本稳定的 FNV-1a 缓存键，避免 `DefaultHasher` 随 Rust 升级失效。
fn cache_file(dir: &Path, key: &str) -> PathBuf {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    dir.join(format!("{hash:016x}.media"))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, SeekFrom};

    use super::{
        BufferedHttpMediaSource, HlsMediaSource, LiveHttpMediaSource, MediaInput, Playlist,
        UrlRefresher, parse_playlist, prune_stream_cache,
    };
    use symphonia::core::io::MediaSource;
    use url::Url;

    #[test]
    fn parses_master_and_media_playlists() {
        let base = Url::parse("https://example.test/hls/master.m3u8").unwrap();
        let master = parse_playlist(
            &base,
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\nlow/index.m3u8\n",
        )
        .unwrap();
        assert_eq!(
            master,
            Playlist::Master(vec![
                Url::parse("https://example.test/hls/low/index.m3u8").unwrap()
            ])
        );

        let media = parse_playlist(
            &base,
            "#EXTM3U\n#EXTINF:4,\nseg0.aac\n#EXTINF:4,\nseg1.aac\n#EXT-X-ENDLIST\n",
        )
        .unwrap();
        assert_eq!(
            media,
            Playlist::Media(vec![
                Url::parse("https://example.test/hls/seg0.aac").unwrap(),
                Url::parse("https://example.test/hls/seg1.aac").unwrap()
            ])
        );
    }

    #[test]
    fn media_input_keeps_local_and_remote_separate() {
        let local = MediaInput::local("/music/a.flac");
        assert_eq!(local.extension(), Some("flac"));
        assert!(!local.is_remote());
        let remote =
            MediaInput::http("https://example.test/a.mp3?token=x", "/tmp/cache").with_live(true);
        assert_eq!(remote.extension(), Some("mp3"));
        assert!(remote.is_remote());
        assert!(remote.is_live());
        assert_ne!(local, remote);
    }

    #[test]
    fn hls_materializes_master_and_segments() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::path("/master.m3u8"))
                .respond_with(
                    wiremock::ResponseTemplate::new(200).set_body_string(
                        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\n/media.m3u8\n",
                    ),
                )
                .mount(&server)
                .await;
            wiremock::Mock::given(wiremock::matchers::path("/media.m3u8"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(
                    "#EXTM3U\n#EXTINF:1,\n/seg0.ts\n#EXTINF:1,\n/seg1.ts\n#EXT-X-ENDLIST\n",
                ))
                .mount(&server)
                .await;
            wiremock::Mock::given(wiremock::matchers::path("/seg0.ts"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"AA"))
                .mount(&server)
                .await;
            wiremock::Mock::given(wiremock::matchers::path("/seg1.ts"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"BB"))
                .mount(&server)
                .await;
        });
        let mut source =
            HlsMediaSource::new(&format!("{}/master.m3u8", server.uri()), temp.path()).unwrap();
        let mut body = Vec::new();
        source.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"AABB");
    }

    #[test]
    fn hls_segments_are_rejected_by_url_guard() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::path("/master.m3u8"))
                .respond_with(
                    wiremock::ResponseTemplate::new(200)
                        .set_body_string("#EXTM3U\n#EXTINF:1,\n/internal-seg.ts\n#EXT-X-ENDLIST\n"),
                )
                .mount(&server)
                .await;
        });
        let guard = super::UrlGuard::new(|url: &str| {
            if url.contains("/internal-seg") {
                Err("内网分片".to_owned())
            } else {
                Ok(())
            }
        });
        let result = HlsMediaSource::with_headers_and_guard(
            &format!("{}/master.m3u8", server.uri()),
            temp.path(),
            &[],
            Some(&guard),
            None,
        );
        let error = result.err().expect("分片地址必须经过门控");
        assert!(error.to_string().contains("内网分片"), "{error}");
    }

    #[test]
    fn http_source_refreshes_after_403_and_410() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        let old = format!("{}/old", server.uri());
        let gone = format!("{}/gone", server.uri());
        let new = format!("{}/new", server.uri());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .and(wiremock::matchers::path("/old"))
                .respond_with(wiremock::ResponseTemplate::new(403))
                .mount(&server)
                .await;
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .and(wiremock::matchers::path("/gone"))
                .respond_with(wiremock::ResponseTemplate::new(410))
                .mount(&server)
                .await;
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .and(wiremock::matchers::path("/new"))
                .and(wiremock::matchers::header("x-token", "abc"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"fresh"))
                .mount(&server)
                .await;
        });
        let next_target = new.clone();
        let refresher = UrlRefresher::new(move || Some(next_target.clone()));
        let headers = vec![("x-token".to_owned(), "abc".to_owned())];

        let mut source_403 =
            BufferedHttpMediaSource::with_options(&old, temp.path(), &headers, Some(&refresher))
                .unwrap();
        let mut body = Vec::new();
        source_403.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"fresh");

        let mut source_410 =
            BufferedHttpMediaSource::with_options(&gone, temp.path(), &headers, Some(&refresher))
                .unwrap();
        let mut body2 = Vec::new();
        source_410.read_to_end(&mut body2).unwrap();
        assert_eq!(body2, b"fresh");
    }

    #[test]
    fn live_http_source_streams_without_seeking() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::path("/live"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"radio-pcm"))
                .mount(&server)
                .await;
        });
        let mut source =
            LiveHttpMediaSource::open(&format!("{}/live", server.uri()), &[], None, None).unwrap();
        assert!(!source.is_seekable());
        assert_eq!(source.byte_len(), None);
        assert!(source.seek(SeekFrom::Start(0)).is_err());
        let mut body = Vec::new();
        source.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"radio-pcm");
    }

    #[test]
    fn http_source_reads_a_cached_body_and_seeks() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .respond_with(
                    wiremock::ResponseTemplate::new(206)
                        .insert_header("content-range", "bytes 0-3/4")
                        .set_body_bytes(b"data"),
                )
                .mount(&server)
                .await;
        });
        let url = format!("{}/audio.mp3", server.uri());
        let mut source = BufferedHttpMediaSource::new(&url, temp.path()).unwrap();
        let mut body = Vec::new();
        source.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"data");
        source.seek(SeekFrom::Start(1)).unwrap();
        let mut one = [0u8; 2];
        source.read_exact(&mut one).unwrap();
        assert_eq!(&one, b"at");
    }

    #[test]
    fn stream_cache_prunes_oldest_entries_beyond_budget() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("0000000000000001.media");
        let second = temp.path().join("0000000000000002.media");
        std::fs::write(&first, vec![1u8; 100]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&second, vec![2u8; 100]).unwrap();

        prune_stream_cache(temp.path(), 140);
        assert!(!first.exists(), "最旧的缓存应当被淘汰");
        assert!(second.exists(), "较新的缓存应当保留");
    }

    #[test]
    fn default_public_guard_blocks_ssrf_targets() {
        let guard = super::public_url_guard();
        for url in [
            "http://127.0.0.1:8080/a",
            "http://[::1]/a",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.5/a",
            "http://0.0.0.0/a",
            "file:///etc/passwd",
            "http://localhost/a",
        ] {
            assert!(guard.check(url).is_err(), "{url} 必须被拦截");
        }
        // 公网 IP 字面量不触发 DNS，可确定放行。
        assert!(guard.check("https://1.1.1.1/a").is_ok());
    }

    #[test]
    fn fetch_remote_bytes_enforces_size_limit() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::path("/small"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"hello"))
                .mount(&server)
                .await;
            wiremock::Mock::given(wiremock::matchers::path("/big"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(vec![0u8; 64]))
                .mount(&server)
                .await;
        });
        let client = super::media_client(true, true).unwrap();
        let allow_all = super::UrlGuard::new(|_| Ok(()));
        let ok = super::fetch_remote_bytes_via(
            client,
            &format!("{}/small", server.uri()),
            &[],
            16,
            &allow_all,
        )
        .unwrap();
        assert_eq!(ok, b"hello");
        assert!(
            super::fetch_remote_bytes_via(
                client,
                &format!("{}/big", server.uri()),
                &[],
                16,
                &allow_all,
            )
            .is_err()
        );
    }

    #[test]
    fn private_guarded_fetch_can_reach_lan_domains_by_name() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::path("/cover"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"img"))
                .mount(&server)
                .await;
        });
        let port = server.address().port();
        let url = format!("http://localhost:{port}/cover");
        let allow_all = super::UrlGuard::new(|_| Ok(()));

        let error = super::fetch_remote_bytes_guarded(&url, &[], 16, &allow_all)
            .expect_err("未授权局域网的抓取应被公网解析器拦下");
        assert!(
            matches!(error, super::AudioError::Network(_)),
            "应报网络错误，而不是别的失败：{error}"
        );

        let lan_guard = allow_all.allowing_private_network(true);
        let bytes = super::fetch_remote_bytes_guarded(&url, &[], 16, &lan_guard)
            .expect("拿到 network.private 后应能抓取局域网域名");
        assert_eq!(bytes, b"img");
    }

    #[test]
    fn custom_byte_stream_input_opens_reads_and_respects_format_hint() {
        struct MemSource(std::io::Cursor<Vec<u8>>);
        impl Read for MemSource {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(buf)
            }
        }
        impl Seek for MemSource {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.0.seek(pos)
            }
        }
        impl super::ByteStreamSource for MemSource {
            fn is_seekable(&self) -> bool {
                true
            }
            fn byte_len(&self) -> Option<u64> {
                Some(self.0.get_ref().len() as u64)
            }
        }

        let factory = super::CustomSourceFactory::new(|| {
            Ok(Box::new(MemSource(std::io::Cursor::new(
                b"fLaC1234".to_vec(),
            ))))
        });
        let input = MediaInput::custom(
            "plugin://demo/track-1",
            Some(".flac".to_owned()),
            false,
            factory,
        );
        assert!(input.is_remote());
        assert!(!input.is_live());
        assert_eq!(input.extension(), Some("flac"));
        let mut source = input.open().unwrap();
        assert!(source.is_seekable());
        assert_eq!(source.byte_len(), Some(8));
        let mut bytes = Vec::new();
        source.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"fLaC1234");
    }

    #[test]
    fn media_urls_reject_private_literals_without_permission() {
        for raw in [
            "http://127.0.0.1/x",
            "http://[::1]/x",
            "http://[::ffff:127.0.0.1]/x",
            "http://100.64.0.1/x",
            "http://169.254.169.254/latest/meta-data",
        ] {
            let url = url::Url::parse(raw).expect("测试 URL");
            assert!(
                super::ensure_media_url(&url, false).is_err(),
                "{raw} 未授权局域网时必须被拒绝"
            );
            assert!(
                super::ensure_media_url(&url, true).is_ok(),
                "{raw} 拿到授权后应放行"
            );
        }
        let ftp = url::Url::parse("ftp://example.test/x").expect("测试 URL");
        assert!(
            super::ensure_media_url(&ftp, true).is_err(),
            "只允许 http/https"
        );
        let public = url::Url::parse("http://1.1.1.1/x").expect("测试 URL");
        assert!(super::ensure_media_url(&public, false).is_ok());
    }

    #[test]
    fn remote_media_follows_cdn_redirects() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::path("/start"))
                .respond_with(
                    wiremock::ResponseTemplate::new(302).insert_header("location", "/final"),
                )
                .mount(&server)
                .await;
            wiremock::Mock::given(wiremock::matchers::path("/final"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"redirected"))
                .mount(&server)
                .await;
        });

        let url = format!("{}/start", server.uri());
        let mut source = BufferedHttpMediaSource::new(&url, temp.path()).unwrap();
        let mut body = Vec::new();
        source.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"redirected", "CDN 302 应被受控跟随");
    }

    #[test]
    fn redirect_loops_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::path("/loop"))
                .respond_with(
                    wiremock::ResponseTemplate::new(302).insert_header("location", "/loop"),
                )
                .mount(&server)
                .await;
        });

        let Err(error) =
            BufferedHttpMediaSource::new(&format!("{}/loop", server.uri()), temp.path())
        else {
            panic!("重定向环必须失败");
        };
        assert!(error.to_string().contains("重定向"), "{error}");
    }

    #[test]
    fn stream_cache_rejects_bodies_over_the_byte_limit() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::path("/big"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(vec![0u8; 64]))
                .mount(&server)
                .await;
        });

        let client = super::media_client(true, true).unwrap();
        let mut response = client.get(format!("{}/big", server.uri())).send().unwrap();
        let cache = temp.path().join("x.media");
        let error =
            super::stream_to_cache(&mut response, &cache, 16, None).expect_err("超过上限必须中止");
        assert!(error.to_string().contains("上限"), "{error}");
        assert!(!cache.exists(), "超限不应留下缓存文件");
        assert!(
            std::fs::read_dir(temp.path()).unwrap().next().is_none(),
            "超限不应留下临时文件"
        );
    }

    #[test]
    fn hls_playlists_with_too_many_segments_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        let mut playlist = String::from("#EXTM3U\n");
        for _ in 0..=super::MAX_HLS_SEGMENTS {
            playlist.push_str("#EXTINF:1,\nseg.ts\n");
        }
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::path("/many.m3u8"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(playlist))
                .mount(&server)
                .await;
        });

        let Err(error) =
            HlsMediaSource::with_headers(&format!("{}/many.m3u8", server.uri()), temp.path(), &[])
        else {
            panic!("超过分片数上限必须失败");
        };
        assert!(error.to_string().contains("分片数"), "{error}");
    }
}
