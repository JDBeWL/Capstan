//! 远程媒体输入。点播 HTTP 与 HLS 落成可 seek 的本地磁盘缓存（带 LRU 容量清理与原子写），
//! 直播/未知长度流直接边下边播，不阻断也不占满内存。

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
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

use capstan_net_guard::{DeadlineReader, GuardOptions, PublicOnlyResolver, check_url};

/// 默认流媒体磁盘缓存上限（768 MB，占默认 1 GB 统一缓存预算的 75%），超出后按最近修改时间淘汰到 75%。
pub const STREAM_CACHE_BUDGET: u64 = 768 * 1024 * 1024;
const DEFAULT_MAX_REMOTE_BYTES: usize = 32 * 1024 * 1024;
/// 单条远程媒体落盘硬上限（1 GiB）。缓存预算管总量，这里防止单个异常响应或
/// 无限流在预算核算之前就把磁盘写满。
pub const MAX_STREAM_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
/// 远程封面/头像等小资源的总截止时间。客户端仍按单次读 25 秒兜底半开连接，
/// 这里再限制整次抓取，避免服务端慢速滴流无限占用调用线程。
const REMOTE_FETCH_DEADLINE: Duration = Duration::from_secs(60);
/// 单次读超时。远端响应头正常返回后若在正文传输中途卡死（TCP 半开连接），
/// 没有读超时时 `read()` 会永久阻塞，`CancelReader` / `DeadlineReader` 的前置检查
/// 永远等不到下一轮，单线程 `AudioLoader` 与退出流程都会被拖死。25 秒远大于
/// 正常直播/点播的包间隔，又能在半开连接上及时返回错误。
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(25);
/// 单次下载/拼接的整体截止时间，防止慢速滴流绕过单请求超时。
pub(crate) const STREAM_DOWNLOAD_DEADLINE: Duration = Duration::from_secs(600);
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
pub(crate) type CancelCheck<'a> = Option<&'a dyn Fn() -> bool>;

/// 下载进度回调，参数为 `0.0..=1.0` 的已缓冲比例。
pub(crate) type ProgressCallback<'a> = Option<&'a dyn Fn(f32)>;

fn is_cancelled(cancel: CancelCheck<'_>) -> bool {
    cancel.is_some_and(|check| check())
}

#[allow(clippy::cast_precision_loss)]
pub(crate) fn download_ratio(done: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    ((done as f64) / (total as f64)).clamp(0.0, 1.0) as f32
}

/// 打开媒体源后的结果，携带可选的在途渐进下载与读端中止句柄。
pub(crate) struct OpenedMedia {
    pub(crate) source: Box<dyn MediaSource>,
    pub(crate) download: Option<Arc<crate::progressive::ProgressiveDownload>>,
    pub(crate) reader_abort: Option<crate::progressive::ProgressiveAbort>,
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
        cache_key: Option<String>,
        headers: Vec<(String, String)>,
        format_hint: Option<String>,
        live: bool,
        refresh: Option<UrlRefresher>,
        guard: Option<UrlGuard>,
    },
    Hls {
        url: String,
        cache_dir: PathBuf,
        cache_key: Option<String>,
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
            cache_key: None,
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
            cache_key: None,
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

    /// 指定稳定的磁盘缓存键（仅 HTTP/HLS 生效），避免每次请求返回的临时签名 URL 导致缓存失效。
    #[must_use]
    pub fn with_cache_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        let trimmed = key.trim();
        let value = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        match &mut self {
            Self::Http { cache_key, .. } | Self::Hls { cache_key, .. } => *cache_key = value,
            Self::Local(_) | Self::Custom { .. } => {}
        }
        self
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

    /// 返回该点播远程入口对应的磁盘缓存文件路径；本地文件、直播流与自定义流无落盘文件。
    #[must_use]
    pub fn cached_file_path(&self) -> Option<PathBuf> {
        match self {
            Self::Http {
                url,
                cache_dir,
                cache_key,
                live: false,
                ..
            } => Some(cache_file(cache_dir, cache_key.as_deref().unwrap_or(url))),
            Self::Hls {
                url,
                cache_dir,
                cache_key,
                live: false,
                ..
            } => {
                let raw = cache_key.as_deref().unwrap_or(url);
                Some(cache_file(cache_dir, &format!("hls:{raw}")))
            }
            Self::Local(_)
            | Self::Custom { .. }
            | Self::Http { live: true, .. }
            | Self::Hls { live: true, .. } => None,
        }
    }

    /// 磁盘上是否已有完整落盘的流媒体缓存文件。
    #[must_use]
    pub fn is_cached(&self) -> bool {
        self.cached_file_path().is_some_and(|path| path.is_file())
    }

    /// 本次打开是否需要走网络缓冲（本地文件与已命中磁盘缓存的远程点播均无需显示「缓冲中」）。
    #[must_use]
    pub fn needs_buffering(&self) -> bool {
        self.is_remote() && !self.is_cached()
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

    /// 若本入口存在仍在途的渐进下载任务，将其立即中止并唤醒等待中的读端。
    pub(crate) fn cancel_progressive_download(&self) {
        if let Some(path) = self.cached_file_path() {
            crate::progressive::cancel_for_path(&path);
        }
    }

    /// 打开一个媒体源。点播远程输入落盘缓存并支持 seek；直播流直接边下边播。
    pub fn open(&self) -> Result<Box<dyn MediaSource>> {
        self.open_with_hooks(None, None)
    }

    /// 打开媒体源，并在远程下载过程中周期性检查 `cancel`。
    /// 返回 `true` 表示这次下载已过期，应立即中断，避免切歌/退出被慢速下载卡住。
    pub fn open_with_cancel(
        &self,
        cancel: Option<&dyn Fn() -> bool>,
    ) -> Result<Box<dyn MediaSource>> {
        self.open_with_hooks(cancel, None)
    }

    /// 打开媒体源，同时支持下载取消检查与缓冲进度上报（`0.0..=1.0`）。
    pub fn open_with_hooks(
        &self,
        cancel: Option<&dyn Fn() -> bool>,
        on_progress: Option<&dyn Fn(f32)>,
    ) -> Result<Box<dyn MediaSource>> {
        self.open_progressive_hooks(cancel, on_progress, None)
            .map(|opened| opened.source)
    }

    /// 内部打开入口：点播 HTTP 支持边缓冲边播放，返回媒体源以及可选的在途下载控制句柄。
    pub(crate) fn open_progressive_hooks(
        &self,
        cancel: Option<&dyn Fn() -> bool>,
        on_progress: Option<&dyn Fn(f32)>,
        prepare_token: Option<crate::progressive::PrepareToken>,
    ) -> Result<OpenedMedia> {
        match self {
            Self::Local(path) => File::open(path)
                .map(|file| OpenedMedia {
                    source: Box::new(file) as Box<dyn MediaSource>,
                    download: None,
                    reader_abort: None,
                })
                .map_err(AudioError::FileOpen),
            Self::Http {
                url,
                cache_dir,
                cache_key,
                headers,
                live,
                refresh,
                guard,
                ..
            } => {
                if *live {
                    LiveHttpMediaSource::open(url, headers, refresh.as_ref(), guard.as_ref()).map(
                        |source| OpenedMedia {
                            source: Box::new(source) as Box<dyn MediaSource>,
                            download: None,
                            reader_abort: None,
                        },
                    )
                } else {
                    BufferedHttpMediaSource::open_maybe_live(
                        url,
                        cache_dir,
                        cache_key.as_deref(),
                        headers,
                        refresh.as_ref(),
                        guard.as_ref(),
                        cancel,
                        on_progress,
                        prepare_token,
                    )
                }
            }
            Self::Hls {
                url,
                cache_dir,
                cache_key,
                headers,
                guard,
                ..
            } => HlsMediaSource::with_headers_and_guard_inner(
                url,
                cache_dir,
                cache_key.as_deref(),
                headers,
                guard.as_ref(),
                cancel,
                on_progress,
            )
            .map(|source| OpenedMedia {
                source: Box::new(source) as Box<dyn MediaSource>,
                download: None,
                reader_abort: None,
            }),
            Self::Custom { factory, .. } => factory.open().map(|source| OpenedMedia {
                source: Box::new(ByteStreamAdapter::new(source)) as Box<dyn MediaSource>,
                download: None,
                reader_abort: None,
            }),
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
        Self::with_options_and_guard_inner(url, cache_dir, None, headers, refresh, guard, cancel, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn with_options_and_guard_inner(
        url: &str,
        cache_dir: &Path,
        cache_key: Option<&str>,
        headers: &[(String, String)],
        refresh: Option<&UrlRefresher>,
        guard: Option<&UrlGuard>,
        cancel: CancelCheck<'_>,
        on_progress: ProgressCallback<'_>,
    ) -> Result<Self> {
        let cache = cache_file(cache_dir, cache_key.unwrap_or(url));
        if cache.is_file() {
            return Self::from_cache(&cache);
        }
        guard_url(guard, url)?;
        fs::create_dir_all(cache_dir).map_err(AudioError::FileOpen)?;
        let allow_private = guard_allows_private(guard) || cfg!(test);
        let client = media_client(true, allow_private)?;
        // 点播首请求不发 `Range: bytes=0-`：部分 CDN/对象存储对开放式 Range 只回
        // 首个分片（`206` + 部分 `Content-Range`），后续 `stream_to_cache` 会把这一小段
        // 当成完整文件落盘，造成静默截断。普通 GET 拿到的 `Content-Length` 就足以判断长度。
        let mut response = send_with_refresh(client, url, headers, false, refresh, guard)?;
        stream_to_cache(
            &mut response,
            &cache,
            MAX_STREAM_DOWNLOAD_BYTES,
            cancel,
            on_progress,
        )?;
        prune_stream_cache(cache_dir, stream_cache_budget());
        Self::from_cache(&cache)
    }

    /// 若服务端未给出 `Content-Length` 且不支持 Range（典型网络电台/直播流），自动切到 `LiveHttpMediaSource`；
    /// 已知长度的点播流启动渐进式后台下载（首包预热后立即开播，后台继续下满转正为磁盘缓存）。
    #[allow(clippy::too_many_arguments)]
    fn open_maybe_live(
        url: &str,
        cache_dir: &Path,
        cache_key: Option<&str>,
        headers: &[(String, String)],
        refresh: Option<&UrlRefresher>,
        guard: Option<&UrlGuard>,
        cancel: CancelCheck<'_>,
        on_progress: ProgressCallback<'_>,
        prepare_token: Option<crate::progressive::PrepareToken>,
    ) -> Result<OpenedMedia> {
        let cache = cache_file(cache_dir, cache_key.unwrap_or(url));
        if cache.is_file() {
            // 磁盘上已有完整落盘文件时直接本地打开，不做任何网络请求或 DNS 校验，断网也能秒播。
            return Self::from_cache(&cache).map(|source| OpenedMedia {
                source: Box::new(source) as Box<dyn MediaSource>,
                download: None,
                reader_abort: None,
            });
        }
        if let Some((source, download, reader_abort)) =
            crate::progressive::attach_in_flight(&cache, prepare_token.clone())
        {
            return Ok(OpenedMedia {
                source,
                download: Some(download),
                reader_abort: Some(reader_abort),
            });
        }
        guard_url(guard, url)?;
        fs::create_dir_all(cache_dir).map_err(AudioError::FileOpen)?;
        let allow_private = guard_allows_private(guard) || cfg!(test);
        // 探测阶段用无总超时的流客户端：下面可能直接把这次响应当成直播源复用，
        // 若用带 300s 总超时的下载客户端，长时间播放会被从中切断。
        let client = media_client(false, allow_private)?;
        let mut response = send_with_refresh(client, url, headers, false, refresh, guard)?;
        if let Some(total_len) = response.content_length().filter(|&len| len > 0) {
            return match crate::progressive::start_progressive(
                response,
                cache_dir,
                &cache,
                total_len,
                cancel,
                on_progress,
                prepare_token,
            )? {
                crate::progressive::ProgressiveStart::Cached(source) => Ok(OpenedMedia {
                    source,
                    download: None,
                    reader_abort: None,
                }),
                crate::progressive::ProgressiveStart::Streaming {
                    source,
                    download,
                    reader_abort,
                } => Ok(OpenedMedia {
                    source,
                    download: Some(download),
                    reader_abort: Some(reader_abort),
                }),
            };
        }
        let has_known_length = response
            .headers()
            .contains_key(reqwest::header::CONTENT_RANGE);
        if !has_known_length && response.status() == StatusCode::OK {
            // 分块传输的有限点播与无限直播都无法从头判定。直接复用这次响应，
            // 不再丢弃后重发：第二次请求会让一次性签名链接作废，也丢失可跳转性。
            return Ok(OpenedMedia {
                source: Box::new(LiveHttpMediaSource { response }) as Box<dyn MediaSource>,
                download: None,
                reader_abort: None,
            });
        }
        stream_to_cache(
            &mut response,
            &cache,
            MAX_STREAM_DOWNLOAD_BYTES,
            cancel,
            on_progress,
        )?;
        // 缓存预算由设置面板驱动，不能写死默认值，否则设置项对点播路径无效。
        prune_stream_cache(cache_dir, stream_cache_budget());
        Self::from_cache(&cache).map(|source| OpenedMedia {
            source: Box::new(source) as Box<dyn MediaSource>,
            download: None,
            reader_abort: None,
        })
    }

    pub(crate) fn from_cache(path: &Path) -> Result<Self> {
        touch_cache_file(path);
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
        Self::with_headers_and_guard_inner(url, cache_dir, None, headers, guard, cancel, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn with_headers_and_guard_inner(
        url: &str,
        cache_dir: &Path,
        cache_key: Option<&str>,
        headers: &[(String, String)],
        guard: Option<&UrlGuard>,
        cancel: CancelCheck<'_>,
        on_progress: ProgressCallback<'_>,
    ) -> Result<Self> {
        let key = format!("hls:{}", cache_key.unwrap_or(url));
        let cache = cache_file(cache_dir, &key);
        if !cache.is_file() {
            guard_url(guard, url)?;
            fs::create_dir_all(cache_dir).map_err(AudioError::FileOpen)?;
            materialize_hls(url, &cache, headers, guard, cancel, on_progress)?;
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

/// 下载受大小限制的远程二进制资源（如远程封面）。使用专用的 `reqwest` 客户端：
/// 默认跟随系统代理，代理主机本身由 `PublicOnlyResolver` 放行；代理模式下连接期
/// 的 DNS 复核不生效，改由 `UrlGuard` 的本地预检兜底。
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
    on_progress: ProgressCallback<'_>,
) -> Result<()> {
    let allow_private = guard_allows_private(guard) || cfg!(test);
    let client = media_client(true, allow_private)?;
    let deadline = Instant::now() + STREAM_DOWNLOAD_DEADLINE;
    let base = Url::parse(url).map_err(|error| AudioError::Network(error.to_string()))?;
    let mut current = base;
    for _ in 0..2 {
        if Instant::now() >= deadline {
            return Err(AudioError::Network("HLS 下载超时".to_owned()));
        }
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
        let mut playlist_reader = CancelReader {
            inner: DeadlineReader::new(response.take(MAX_HLS_PLAYLIST_BYTES as u64 + 1), deadline),
            cancel,
        };
        playlist_reader
            .read_to_string(&mut text)
            .map_err(map_stream_error)?;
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
                let total_segments = segments.len() as u64;
                let write_result = (|| -> Result<()> {
                    let mut out = File::create(&tmp).map_err(AudioError::FileOpen)?;
                    let mut written = 0u64;
                    for (index, segment) in segments.into_iter().enumerate() {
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
                            inner: DeadlineReader::new(
                                resp.take(remaining.saturating_add(1)),
                                deadline,
                            ),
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
                        if let Some(report) = on_progress {
                            report(download_ratio((index as u64) + 1, total_segments));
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

/// 未显式授权局域网时，媒体地址只能指向公网。统一委托 net-guard：字面量与本地
/// DNS 预检都会执行；系统代理生效时解析失败按 fail-closed 处理，避免目标地址
/// 完全由代理端解析时绕过 SSRF 防线。
fn ensure_media_url(url: &Url, allow_private: bool) -> Result<()> {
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

fn guard_allows_private(guard: Option<&UrlGuard>) -> bool {
    guard.is_some_and(UrlGuard::allows_private_network)
}

pub(crate) fn map_stream_error(error: std::io::Error) -> AudioError {
    match error.kind() {
        std::io::ErrorKind::TimedOut => AudioError::Network("远程媒体下载超时".to_owned()),
        // 取消检查在每次 read 前触发，用专门的错误类型与真正的 I/O 失败区分开。
        std::io::ErrorKind::ConnectionAborted => AudioError::Network("下载已取消".to_owned()),
        _ => AudioError::FileOpen(error),
    }
}

/// 包装读取器，在每次读之前检查下载是否已过期。切歌/退出时能把长下载尽快打断。
pub(crate) struct CancelReader<'a, R> {
    pub(crate) inner: R,
    pub(crate) cancel: CancelCheck<'a>,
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
    on_progress: ProgressCallback<'_>,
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
            inner: DeadlineReader::new(response.take(limit.saturating_add(1)), deadline),
            cancel,
        };
        let mut buf = vec![0u8; 64 * 1024];
        let mut copied = 0u64;
        let mut last_ratio = -1.0f32;
        let mut last_emit = Instant::now();
        loop {
            let read = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(map_stream_error(err)),
            };
            out.write_all(&buf[..read]).map_err(AudioError::FileOpen)?;
            copied = copied.saturating_add(read as u64);
            if copied > limit {
                return Err(AudioError::Network(format!(
                    "远程媒体超过 {limit} 字节上限"
                )));
            }
            if let (Some(report), Some(expected)) = (on_progress, declared.filter(|&len| len > 0)) {
                let ratio = download_ratio(copied, expected);
                let now = Instant::now();
                if last_ratio < 0.0
                    || (ratio - last_ratio) >= 0.02
                    || now.duration_since(last_emit) >= Duration::from_millis(120)
                {
                    last_ratio = ratio;
                    last_emit = now;
                    report(ratio);
                }
            }
        }
        out.flush().map_err(AudioError::FileOpen)?;
        // 服务端声明了长度就必须收满，否则说明连接提前中断或被分片响应截断。
        // 不校验会把残缺文件原子重命名成 `.media`，之后一直当作完整缓存复用。
        if let Some(expected) = declared
            && copied != expected
        {
            return Err(AudioError::Network(format!(
                "远程媒体传输不完整：期望 {expected} 字节，实际 {copied} 字节"
            )));
        }
        if let (Some(report), Some(_)) = (on_progress, declared.filter(|&len| len > 0))
            && last_ratio < 1.0
        {
            report(1.0);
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

/// 命中流媒体磁盘缓存时刷新修改时间，使 `prune_stream_cache` 按真实 LRU 而非写入顺序淘汰。
fn touch_cache_file(path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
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

/// 默认公网 SSRF 策略：字面量 + DNS 预检均拒绝非公网地址。
fn public_url_guard() -> UrlGuard {
    UrlGuard::new(|raw| check_url(raw, GuardOptions::default()).map_err(|error| error.to_string()))
}

#[allow(clippy::case_sensitive_file_extension_comparisons)]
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
        public_stream: build_media_client(STREAM_READ_TIMEOUT, false)?,
        // 下载客户端同样按单次读 25 秒兜底：300 秒会让半开连接把切歌/退出拖住 5 分钟；
        // 总时长由外层 `DeadlineReader` 控制。
        public_download: build_media_client(STREAM_READ_TIMEOUT, false)?,
        private_stream: build_media_client(STREAM_READ_TIMEOUT, true)?,
        private_download: build_media_client(STREAM_READ_TIMEOUT, true)?,
    })
}

fn build_media_client(
    timeout: Duration,
    allow_private: bool,
) -> std::result::Result<Client, reqwest::Error> {
    let builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // `reqwest::blocking` 把 `timeout` 施加在响应体的每次 `read()` 上（见其 `Response::read`），
        // 因此这里等价于读超时：半开连接会在窗口内返回错误，而不是永久阻塞。
        .timeout(timeout)
        // 禁止自动跟随重定向：由 `send_with_redirects` 逐跳复核权限与 SSRF 后手动跟随。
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

pub(crate) fn temp_cache_path(cache: &Path) -> PathBuf {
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
        let error = super::stream_to_cache(&mut response, &cache, 16, None, None)
            .expect_err("超过上限必须中止");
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

    #[test]
    fn stable_cache_key_hits_disk_across_changing_signed_urls_and_reports_progress() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(wiremock::MockServer::start());
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let hits_clone = std::sync::Arc::clone(&hits);
        let payload = vec![0x5Au8; 128 * 1024];
        let payload_resp = payload.clone();
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .respond_with(move |_req: &wiremock::Request| {
                    hits_clone.fetch_add(1, Ordering::SeqCst);
                    wiremock::ResponseTemplate::new(200).set_body_bytes(payload_resp.clone())
                })
                .mount(&server)
                .await;
        });

        let first = MediaInput::http(format!("{}/cdn1/song?sig=aaa", server.uri()), temp.path())
            .with_cache_key("plugin-http:v1:community.netease:song:42:flac:999:240000");
        assert!(!first.is_cached());
        assert!(first.needs_buffering());

        let ratios = std::cell::RefCell::new(Vec::new());
        let mut source = first
            .open_with_hooks(None, Some(&|ratio| ratios.borrow_mut().push(ratio)))
            .unwrap();
        let mut body = Vec::new();
        source.read_to_end(&mut body).unwrap();
        assert_eq!(body, payload);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let recorded = ratios.into_inner();
        assert!(!recorded.is_empty(), "首次网络下载应上报缓冲进度");
        assert!((recorded.last().copied().unwrap_or(0.0) - 1.0).abs() < f32::EPSILON);

        // 换一条带不同签名的新短链，使用同一稳定 cache_key：应直接命中磁盘且不再请求网络或显示缓冲中。
        let second = MediaInput::http(format!("{}/cdn2/song?sig=bbb", server.uri()), temp.path())
            .with_cache_key("plugin-http:v1:community.netease:song:42:flac:999:240000");
        assert!(second.is_cached());
        assert!(!second.needs_buffering());

        let second_ratios = std::cell::RefCell::new(Vec::new());
        let mut second_source = second
            .open_with_hooks(None, Some(&|ratio| second_ratios.borrow_mut().push(ratio)))
            .unwrap();
        let mut second_body = Vec::new();
        second_source.read_to_end(&mut second_body).unwrap();
        assert_eq!(second_body, payload);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "命中稳定缓存键时不得再次请求网络"
        );
        assert!(
            second_ratios.into_inner().is_empty(),
            "命中磁盘缓存时不应上报下载进度"
        );
    }

    #[test]
    fn stream_cache_hit_refreshes_mtime_for_lru() {
        let temp = tempfile::tempdir().unwrap();
        let older = super::cache_file(temp.path(), "song-a");
        let newer = super::cache_file(temp.path(), "song-b");
        std::fs::write(&older, vec![1u8; 80]).unwrap();
        std::fs::write(&newer, vec![2u8; 80]).unwrap();

        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let mid = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(past)
            .unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&newer)
            .unwrap()
            .set_modified(mid)
            .unwrap();

        // 重新打开 song-a 应刷新其修改时间，随后淘汰预算应先清掉未被重播的 song-b。
        let _source = BufferedHttpMediaSource::from_cache(&older).unwrap();
        prune_stream_cache(temp.path(), 120);
        assert!(older.is_file(), "刚刚重播命中的缓存应被保留");
        assert!(!newer.is_file(), "更久未访问的缓存应先被淘汰");
    }
}
