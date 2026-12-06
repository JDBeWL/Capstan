//! 远程媒体输入。点播 HTTP 与 HLS 落成可 seek 的本地磁盘缓存（带 LRU 容量清理与原子写），
//! 直播/未知长度流直接边下边播，不阻断也不占满内存。

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderName, HeaderValue, RANGE};
use symphonia::core::io::MediaSource;
use url::Url;

use crate::error::{AudioError, Result};

/// 默认流媒体磁盘缓存上限（768 MB，占默认 1 GB 统一缓存预算的 75%），超出后按最近修改时间淘汰到 75%。
pub const STREAM_CACHE_BUDGET: u64 = 768 * 1024 * 1024;
const DEFAULT_MAX_REMOTE_BYTES: usize = 32 * 1024 * 1024;
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static ACTIVE_STREAM_BUDGET: AtomicU64 = AtomicU64::new(STREAM_CACHE_BUDGET);
static REMOTE_FETCH_CLIENT: OnceLock<Client> = OnceLock::new();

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

/// 媒体 URL 门控回调。宿主在播放线程上用它复核 HLS 变体/分片与 403 续签地址，
/// 把插件权限校验覆盖到播放列表文本派生出的每一个请求地址。
#[derive(Clone)]
pub struct UrlGuard(Arc<UrlCheck>);

impl UrlGuard {
    pub fn new(
        check: impl Fn(&str) -> std::result::Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(check))
    }

    fn check(&self, url: &str) -> Result<()> {
        (self.0)(url).map_err(|reason| AudioError::Network(format!("媒体地址被拒绝：{reason}")))
    }
}

impl std::fmt::Debug for UrlGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UrlGuard(..)")
    }
}

impl PartialEq for UrlGuard {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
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
        let client = http_client(None)?;
        let response = send_with_refresh(&client, url, headers, false, refresh, guard)?;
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
        Self::with_options_and_guard(url, cache_dir, headers, refresh, None)
    }

    pub fn with_options_and_guard(
        url: &str,
        cache_dir: &Path,
        headers: &[(String, String)],
        refresh: Option<&UrlRefresher>,
        guard: Option<&UrlGuard>,
    ) -> Result<Self> {
        guard_url(guard, url)?;
        fs::create_dir_all(cache_dir).map_err(AudioError::FileOpen)?;
        let cache = cache_file(cache_dir, url);
        if !cache.is_file() {
            let client = http_client(Some(Duration::from_secs(60)))?;
            let mut response =
                send_with_refresh(&client, url, headers, true, refresh, guard)?;
            stream_to_cache(&mut response, &cache)?;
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
    ) -> Result<Box<dyn MediaSource>> {
        guard_url(guard, url)?;
        fs::create_dir_all(cache_dir).map_err(AudioError::FileOpen)?;
        let cache = cache_file(cache_dir, url);
        if cache.is_file() {
            return Self::from_cache(&cache).map(|source| Box::new(source) as Box<dyn MediaSource>);
        }
        let client = http_client(None)?;
        let mut response = send_with_refresh(&client, url, headers, true, refresh, guard)?;
        let has_known_length = response.content_length().is_some()
            || response
                .headers()
                .contains_key(reqwest::header::CONTENT_RANGE);
        if !has_known_length && response.status() == StatusCode::OK {
            return Ok(Box::new(LiveHttpMediaSource { response }));
        }
        stream_to_cache(&mut response, &cache)?;
        prune_stream_cache(cache_dir, STREAM_CACHE_BUDGET);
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
        Self::with_headers_and_guard(url, cache_dir, headers, None)
    }

    pub fn with_headers_and_guard(
        url: &str,
        cache_dir: &Path,
        headers: &[(String, String)],
        guard: Option<&UrlGuard>,
    ) -> Result<Self> {
        guard_url(guard, url)?;
        fs::create_dir_all(cache_dir).map_err(AudioError::FileOpen)?;
        let cache = cache_file(cache_dir, &format!("hls:{url}"));
        if !cache.is_file() {
            materialize_hls(url, &cache, headers, guard)?;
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
pub fn fetch_remote_bytes(
    url: &str,
    headers: &[(String, String)],
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let limit = if max_bytes == 0 {
        DEFAULT_MAX_REMOTE_BYTES
    } else {
        max_bytes
    };
    let client = shared_remote_client()?;
    let mut request = client.get(url);
    request = apply_headers(request, headers)?;
    let response = request
        .send()
        .map_err(|error| AudioError::Network(error.to_string()))?;
    if !response.status().is_success() {
        return Err(AudioError::Network(format!(
            "{url} 返回 HTTP {}",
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
    Ok(out)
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
) -> Result<()> {
    let client = http_client(Some(Duration::from_secs(60)))?;
    let base = Url::parse(url).map_err(|error| AudioError::Network(error.to_string()))?;
    let mut current = base;
    for _ in 0..2 {
        guard_url(guard, current.as_str())?;
        let request = apply_headers(client.get(current.as_str()), headers)?;
        let response = request
            .send()
            .map_err(|error| AudioError::Network(error.to_string()))?;
        if !response.status().is_success() {
            return Err(AudioError::Network(format!(
                "{current} 返回 HTTP {}",
                response.status()
            )));
        }
        let text = response
            .text()
            .map_err(|error| AudioError::Network(error.to_string()))?;
        match parse_playlist(&current, &text)? {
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
                let tmp = temp_cache_path(cache);
                let write_result = (|| -> Result<()> {
                    let mut out = File::create(&tmp).map_err(AudioError::FileOpen)?;
                    for segment in segments {
                        // 分片地址来自播放列表文本，必须逐个过权限与 SSRF 门控。
                        guard_url(guard, segment.as_str())?;
                        let req = apply_headers(client.get(segment.as_str()), headers)?;
                        let mut resp = req
                            .send()
                            .map_err(|error| AudioError::Network(error.to_string()))?;
                        if !resp.status().is_success() {
                            return Err(AudioError::Network(format!(
                                "{segment} 返回 HTTP {}",
                                resp.status()
                            )));
                        }
                        std::io::copy(&mut resp, &mut out).map_err(AudioError::FileOpen)?;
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
    let mut current = url.to_owned();
    for attempt in 0..2 {
        guard_url(guard, &current)?;
        let mut request = client.get(&current);
        if with_range {
            request = request.header(RANGE, "bytes=0-");
        }
        request = apply_headers(request, headers)?;
        let response = request
            .send()
            .map_err(|error| AudioError::Network(error.to_string()))?;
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

fn stream_to_cache(response: &mut Response, cache: &Path) -> Result<()> {
    let tmp = temp_cache_path(cache);
    let result = (|| -> Result<()> {
        let mut out = File::create(&tmp).map_err(AudioError::FileOpen)?;
        std::io::copy(response, &mut out).map_err(AudioError::FileOpen)?;
        out.flush().map_err(AudioError::FileOpen)?;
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

fn apply_headers(
    mut request: reqwest::blocking::RequestBuilder,
    headers: &[(String, String)],
) -> Result<reqwest::blocking::RequestBuilder> {
    for (name, value) in headers {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| AudioError::Network(format!("无效请求头名称 {name}：{error}")))?;
        let header_value = HeaderValue::from_str(value)
            .map_err(|error| AudioError::Network(format!("无效请求头值 {name}：{error}")))?;
        request = request.header(header_name, header_value);
    }
    Ok(request)
}

fn shared_remote_client() -> Result<&'static Client> {
    if let Some(client) = REMOTE_FETCH_CLIENT.get() {
        return Ok(client);
    }
    let client = http_client(Some(Duration::from_secs(20)))?;
    let _ = REMOTE_FETCH_CLIENT.set(client);
    REMOTE_FETCH_CLIENT
        .get()
        .ok_or_else(|| AudioError::Network("无法初始化共享 HTTP 客户端".to_owned()))
}

fn guard_url(guard: Option<&UrlGuard>, url: &str) -> Result<()> {
    match guard {
        Some(guard) => guard.check(url),
        None => Ok(()),
    }
}

fn http_client(timeout: Option<Duration>) -> Result<Client> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // 禁止自动跟随重定向：公网地址 302 到内网会绕过插件权限与 SSRF 校验。
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Capstan/MediaInput");
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    builder
        .build()
        .map_err(|error| AudioError::Network(error.to_string()))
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
        UrlRefresher, fetch_remote_bytes, parse_playlist, prune_stream_cache,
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
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(
                    "#EXTM3U\n#EXTINF:1,\n/internal-seg.ts\n#EXT-X-ENDLIST\n",
                ))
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
        let ok = fetch_remote_bytes(&format!("{}/small", server.uri()), &[], 16).unwrap();
        assert_eq!(ok, b"hello");
        assert!(fetch_remote_bytes(&format!("{}/big", server.uri()), &[], 16).is_err());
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
}
