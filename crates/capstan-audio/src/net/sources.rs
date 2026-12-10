//! 媒体源抽象与具体实现，包括本地文件、自定义字节流、HTTP 直播与点播、HLS。

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use capstan_core::TrackId;
use reqwest::StatusCode;
use reqwest::blocking::Response;
use symphonia::core::io::MediaSource;

use crate::error::{AudioError, Result};

use super::cache::{
    MAX_STREAM_DOWNLOAD_BYTES, cache_file, ensure_partial_content_is_complete,
    prune_stream_cache_keeping, stream_cache_budget, stream_to_cache, temp_cache_path,
    touch_cache_file,
};
use super::guard::{
    UrlGuard, UrlRefresher, guard_allows_private, guard_url, media_client, send_with_refresh,
};
use super::hls::materialize_hls;

/// 下载取消检查。返回 `true` 表示这次下载已过期（切歌、新一次加载或退出），应尽快中断。
pub(crate) type CancelCheck<'a> = Option<&'a dyn Fn() -> bool>;

/// 下载进度回调，参数为 `0.0..=1.0` 的已缓冲比例。
pub(crate) type ProgressCallback<'a> = Option<&'a dyn Fn(f32)>;

pub(super) fn is_cancelled(cancel: CancelCheck<'_>) -> bool {
    cancel.is_some_and(|check| check())
}

#[allow(clippy::cast_precision_loss)]
pub(crate) fn download_ratio(done: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    ((done as f64) / (total as f64)).clamp(0.0, 1.0) as f32
}

pub(crate) fn map_stream_error(error: std::io::Error) -> AudioError {
    match error.kind() {
        std::io::ErrorKind::TimedOut => AudioError::Network("远程媒体下载超时".to_owned()),
        // 取消检查在每次 read 前触发，用专门的错误类型与真正的 I/O 失败区分开。
        std::io::ErrorKind::ConnectionAborted => AudioError::Network("下载已取消".to_owned()),
        _ => AudioError::FileOpen(error),
    }
}

/// 包装读取器，在每次读之前检查下载是否已过期。切歌与退出时能把长下载尽快打断。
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

/// 打开媒体源后的结果，携带可选的在途渐进下载与读端中止句柄。
pub(crate) struct OpenedMedia {
    pub(crate) source: Box<dyn MediaSource>,
    pub(crate) download: Option<Arc<crate::progressive::ProgressiveDownload>>,
    pub(crate) reader_abort: Option<crate::progressive::ProgressiveAbort>,
}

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

/// 打开自定义字节流的工厂。每次 `Load` 与重建式 `Seek` 按需打开一份独立读取端。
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

/// 远程与本地媒体入口。缓存目录由调用方决定，避免把网络状态写进 `PathBuf`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaInput {
    Local(PathBuf),
    /// CUE 子轨，同一个音频文件里的一段。`track_id` 让上层事件能区分同一镜像的各条子轨。
    LocalSlice {
        path: PathBuf,
        start: std::time::Duration,
        end: Option<std::time::Duration>,
        track_id: Option<TrackId>,
    },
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

    /// 子轨入口。`start` / `end` 是相对音频文件的区间，`end == None` 表示播到文件尾。
    #[must_use]
    pub fn local_slice(
        path: impl Into<PathBuf>,
        start: std::time::Duration,
        end: Option<std::time::Duration>,
    ) -> Self {
        Self::LocalSlice {
            path: path.into(),
            start,
            end,
            track_id: None,
        }
    }

    /// 给子轨挂上曲目身份，供播放事件与界面高亮对齐。
    #[must_use]
    pub fn with_track_id(mut self, id: Option<TrackId>) -> Self {
        if let Self::LocalSlice { track_id, .. } = &mut self {
            *track_id = id;
        }
        self
    }

    /// 入口的显式曲目身份。整轨本地/远程入口为 `None`，由调用方按路径判定。
    #[must_use]
    pub const fn track_id(&self) -> Option<TrackId> {
        match self {
            Self::LocalSlice { track_id, .. } => *track_id,
            Self::Local(_) | Self::Http { .. } | Self::Hls { .. } | Self::Custom { .. } => None,
        }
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
            Self::Local(_) | Self::LocalSlice { .. } | Self::Custom { .. } => {}
        }
        self
    }

    /// 附加自定义 HTTP 请求头（仅远程输入生效）。
    #[must_use]
    pub fn with_headers(mut self, extra: Vec<(String, String)>) -> Self {
        match &mut self {
            Self::Local(_) | Self::LocalSlice { .. } | Self::Custom { .. } => {}
            Self::Http { headers, .. } | Self::Hls { headers, .. } => *headers = extra,
        }
        self
    }

    /// 附加容器格式提示（如 `"flac"` / `"mp3"` / `"m4a"`），适用于不带扩展名的流媒体接口 URL。
    #[must_use]
    pub fn with_format_hint(mut self, hint: Option<String>) -> Self {
        match &mut self {
            Self::Local(_) | Self::LocalSlice { .. } => {}
            Self::Http { format_hint, .. }
            | Self::Hls { format_hint, .. }
            | Self::Custom { format_hint, .. } => *format_hint = hint,
        }
        self
    }

    /// 标记为直播流（不可 seek、边下边播）。
    #[must_use]
    pub fn with_live(mut self, is_live: bool) -> Self {
        match &mut self {
            Self::Local(_) | Self::LocalSlice { .. } => {}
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
            Self::Local(_) | Self::LocalSlice { .. } | Self::Custom { .. } => {}
        }
        self
    }

    #[must_use]
    pub const fn is_remote(&self) -> bool {
        !matches!(self, Self::Local(_) | Self::LocalSlice { .. })
    }

    #[must_use]
    pub const fn is_live(&self) -> bool {
        match self {
            Self::Local(_) | Self::LocalSlice { .. } => false,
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
            | Self::LocalSlice { .. }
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

    /// 供音频事件与日志使用的路径与定位标识。
    #[must_use]
    pub fn display_path(&self) -> PathBuf {
        match self {
            Self::Local(path) | Self::LocalSlice { path, .. } => path.clone(),
            Self::Http { url, .. } | Self::Hls { url, .. } => PathBuf::from(url),
            Self::Custom { label, .. } => PathBuf::from(label),
        }
    }

    #[must_use]
    pub fn extension(&self) -> Option<&str> {
        let (raw, explicit) = match self {
            Self::Local(path) | Self::LocalSlice { path, .. } => {
                return path.extension().and_then(|ext| ext.to_str());
            }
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
        // 只解析 URL 路径末段，`https://radio.example.com` 的 `.com` 不是音频格式。
        let path = path.split_once("://").map_or(path, |(_, rest)| rest);
        let file = path.rsplit_once('/').map_or("", |(_, file)| file);
        let ext = file.rsplit_once('.')?.1;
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
    /// 返回 `true` 表示这次下载已过期，应立即中断，避免切歌与退出被慢速下载卡住。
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

    /// 内部打开入口，点播 HTTP 支持边缓冲边播放，返回媒体源以及可选的在途下载控制句柄。
    pub(crate) fn open_progressive_hooks(
        &self,
        cancel: Option<&dyn Fn() -> bool>,
        on_progress: Option<&dyn Fn(f32)>,
        prepare_token: Option<crate::progressive::PrepareToken>,
    ) -> Result<OpenedMedia> {
        match self {
            Self::Local(path) | Self::LocalSlice { path, .. } => File::open(path)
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
                live,
                ..
            } => HlsMediaSource::with_headers_and_guard_inner(
                url,
                cache_dir,
                cache_key.as_deref(),
                headers,
                guard.as_ref(),
                cancel,
                on_progress,
                *live,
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
        let client = media_client(allow_private)?;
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
        Self::with_options_and_guard_inner(
            url, cache_dir, None, headers, refresh, guard, cancel, None,
        )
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
        let client = media_client(allow_private)?;
        // 点播首请求不发 `Range: bytes=0-`，部分 CDN 与对象存储对开放式 Range 只回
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
        // 先打开刚下载的文件再按预算淘汰，并显式保护它，否则单曲大于预算时会被立刻淘汰，
        // 紧接着 `from_cache` 报 NotFound。
        let source = Self::from_cache(&cache)?;
        prune_stream_cache_keeping(cache_dir, stream_cache_budget(), Some(&cache));
        Ok(source)
    }

    /// 若服务端未给出 `Content-Length` 且不支持 Range（典型网络电台与直播流），自动切到 `LiveHttpMediaSource`；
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
        // 探测阶段不设总超时，本次响应可能直接作为直播源复用，不能按整段下载处理。
        let client = media_client(allow_private)?;
        let mut response = send_with_refresh(client, url, headers, false, refresh, guard)?;
        ensure_partial_content_is_complete(&response)?;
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
                } => {
                    // `start_progressive` 在预缓冲达到目标后立即返回；若整个文件恰好已经写完，
                    // 它的收尾 1.0 可能因为 `completed` 标志尚未落定而漏报，这里补一次终态。
                    if let Some(report) = on_progress
                        && download.snapshot().ratio >= 1.0
                    {
                        report(1.0);
                    }
                    Ok(OpenedMedia {
                        source,
                        download: Some(download),
                        reader_abort: Some(reader_abort),
                    })
                }
            };
        }
        let has_known_length = response
            .headers()
            .contains_key(reqwest::header::CONTENT_RANGE);
        if !has_known_length && response.status() == StatusCode::OK {
            // 分块传输的有限点播与无限直播都无法从头判定。直接复用这次响应，
            // 不再丢弃后重发，第二次请求会让一次性签名链接作废，也丢失可跳转性。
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
        // 先打开文件再淘汰并保护它，避免大文件刚下载完就被自己的这次淘汰清掉。
        let source = Self::from_cache(&cache)?;
        prune_stream_cache_keeping(cache_dir, stream_cache_budget(), Some(&cache));
        Ok(OpenedMedia {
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
    /// 直播快照的临时文件，析构时删除；点播缓存为 `None`。
    temp: Option<PathBuf>,
}

impl Drop for HlsMediaSource {
    fn drop(&mut self) {
        if let Some(path) = self.temp.take() {
            let _ = fs::remove_file(path);
        }
    }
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
        Self::with_headers_and_guard_inner(
            url, cache_dir, None, headers, guard, cancel, None, false,
        )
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
        live: bool,
    ) -> Result<Self> {
        let key = format!("hls:{}", cache_key.unwrap_or(url));
        // 直播播放列表只是当前时间窗口的快照，不能像点播一样落成永久 `.media` 缓存；
        // 用唯一临时文件，结束时删除，下次播放重新拉取最新片段。
        let cache = if live {
            temp_cache_path(&cache_file(cache_dir, &key))
        } else {
            cache_file(cache_dir, &key)
        };
        if !cache.is_file() {
            guard_url(guard, url)?;
            fs::create_dir_all(cache_dir).map_err(AudioError::FileOpen)?;
            materialize_hls(url, &cache, headers, guard, cancel, on_progress)?;
            if !live {
                // 先打开再按预算淘汰，并保护刚写入的文件，避免大文件被自己这次淘汰清掉。
                let source = BufferedHttpMediaSource::from_cache(&cache)?;
                prune_stream_cache_keeping(cache_dir, stream_cache_budget(), Some(&cache));
                return Ok(Self {
                    file: source.file,
                    len: source.len,
                    pos: 0,
                    temp: None,
                });
            }
        }
        let source = BufferedHttpMediaSource::from_cache(&cache)?;
        Ok(Self {
            file: source.file,
            len: source.len,
            pos: 0,
            temp: live.then_some(cache),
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
