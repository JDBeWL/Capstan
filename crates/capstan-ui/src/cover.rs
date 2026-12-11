//! 封面缓存，按封面内容哈希与缩放档位去重，解码时在软件内缩到界面尺寸。
//! 必须在软件内缩放。gpui 的 Windows 渲染器按原始尺寸上传图集，纹理固定 `MipLevels: 1` 且不生成 mip 链。
//! LRU 淘汰会连带清掉指向它的槽位，观察方发现图没了就重新请求。

use std::cell::Cell;
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use capstan_audio::UrlGuard;
use capstan_core::TrackId;
use capstan_plugin_host::PluginHostManager;

use crate::platform::*;

mod disk;
mod watch;
use disk::*;
pub(crate) use watch::CoverWatch;

/// 缩放档位，即位图长边的像素数。相邻两档差 1.33～1.5 倍，任一档落到槽位后 GPU 最多再缩 1.5 倍。
const BUCKETS: [u32; 9] = [64, 96, 128, 192, 256, 384, 512, 768, 1024];

/// 最高档位，也是「没匹配到任何档」时的兜底，用于高 DPI 大尺寸歌词页封面。
pub const MAX_BUCKET: u32 = 1024;
/// 任务栏缩略图使用的固定档位，兼顾清晰度与单张位图显存占用。
pub const TASKBAR_BUCKET: u32 = 512;
const _: () = assert!(MAX_BUCKET == BUCKETS[BUCKETS.len() - 1]);

/// 界面槽位尺寸（逻辑像素）→ 该取哪一档。`scale` 是窗口缩放因子，由根视图每帧写入缓存。
/// 档位按真实缩放折算，相邻档本身相差 1.5 倍，故取到的档最多再大 1.5 倍。
/// 固定按 1.5 倍取档会在 100% 缩放下为每张封面多占四倍像素。
pub fn bucket_for(size: f32, scale: f32) -> u32 {
    let need = (size * scale.max(0.0)).ceil().max(1.0) as u32;
    *BUCKETS
        .iter()
        .find(|bucket| **bucket >= need)
        .unwrap_or(&MAX_BUCKET)
}

/// 常驻位图的默认字节预算（256 MB），足以同时容纳本地曲库与流媒体插件页的高清封面，
/// 避免在线歌单与推荐流触发 LRU 反复淘汰重解码。具体上限由设置中的统一缓存预算同步调整。
const MAX_BYTES: usize = 256 * 1024 * 1024;

/// 同时在解码的封面数上限。解码要按原尺寸分配一次 RGBA（库里最大的一张是 1366×1366 ≈ 7.5MB）。
/// 名额用异步信号量发放，等待者挂起而不占线程，也不靠定时重试。
const MAX_CONCURRENT_DECODES: usize = 4;

/// 一张位图的身份由封面内容哈希与档位共同确定。同一张封面的不同档位要各自缓存、各自淘汰。
type ImageId = (u64, u32);

/// 缓存里的一条位图，连同它占的字节数。字节数在解码时算好存着，淘汰时不必回头问 gpui 要尺寸。
/// `last_used` 是单调递增的使用时刻。取图就刷新，淘汰时挑最小的那张。
struct Cached {
    image: Arc<RenderImage>,
    bytes: usize,
    last_used: Cell<u64>,
}

/// 已解码位图的内容表，键与 [`Cached`] 相同。后台解码线程在解之前先查它：
/// 同一张封面的另一首曲目、另一个槽位不必再读一遍图、再缩一遍尺寸。
/// 只存 `Weak`。缓存淘汰后位图就该跟着消失，不能因为查表多留一份强引用。
type SharedImages = Arc<Mutex<HashMap<ImageId, Weak<RenderImage>>>>;

enum Slot {
    Loading,
    Ready(ImageId),
    /// 确认没有内嵌封面，或解码失败。
    Missing,
}

/// 一次封面加载的结果。必须区分「确定没有」或「坏图」与「网络等暂时失败」：
/// 后者若写成 `Slot::Missing` 会被永久钉死，网络恢复后也不再重试。
pub(in crate::cover) enum LoadResult {
    Ready(Decoded),
    Missing,
    Transient,
}

/// 远程封面暂时失败后的重试冷却，避免每帧都重新发起请求。
const REMOTE_RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_secs(15);

/// 缓存槽位的键。曲目内嵌封面按 `TrackId`，歌单封面按图片路径的哈希（借 `TrackId::from_path`）。
/// 两者必须是不同变体，否则给歌单设封面可能命中某首曲目的图。档位也是键的一部分。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoverKey {
    Track(TrackId, u32),
    File(TrackId, u32),
    /// 远程封面。`TrackId` 由 URL 派生，网络下载由后续封面加载器处理。
    Remote(TrackId, u32),
}

impl CoverKey {
    /// 这张图代表哪首曲目或哪个图片文件。视图用它在封面完成时判断要不要重绘。
    pub fn track_id(self) -> TrackId {
        match self {
            Self::Track(id, _) | Self::File(id, _) | Self::Remote(id, _) => id,
        }
    }

    /// 位图档位。任务栏只关心最高档，拿事件时可先按它过滤。
    pub const fn bucket(self) -> u32 {
        match self {
            Self::Track(_, bucket) | Self::File(_, bucket) | Self::Remote(_, bucket) => bucket,
        }
    }

    /// 远程封面键。
    #[must_use]
    pub fn remote(url: &str, bucket: u32) -> Self {
        Self::Remote(TrackId::from_remote(url), bucket)
    }
}

/// 封面缓存的事件。整页 observe 会在每张图解码完成后触发，首页与搜索页改为仅关注自身所需的那几张。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoverCacheEvent {
    Ready(CoverKey),
    Evicted(Vec<CoverKey>),
    Cleared,
}

impl EventEmitter<CoverCacheEvent> for CoverCache {}

#[derive(Default)]
struct EvictedCovers {
    images: Vec<Arc<RenderImage>>,
    keys: Vec<CoverKey>,
}

impl EvictedCovers {
    fn release(self, cx: &mut Context<CoverCache>) -> bool {
        if self.images.is_empty() {
            return false;
        }
        for image in self.images {
            cx.drop_image(image, None);
        }
        cx.emit(CoverCacheEvent::Evicted(self.keys));
        true
    }
}

pub struct CoverCache {
    slots: HashMap<CoverKey, Slot>,
    images: HashMap<ImageId, Cached>,
    /// 每张去重后的图被哪些槽位引用，淘汰时照它清槽。
    holders: HashMap<ImageId, Vec<CoverKey>>,
    /// 后台解码线程共用的内容表，见 [`SharedImages`]。
    registry: SharedImages,
    /// LRU 时钟，只在 UI 线程推进。
    clock: Cell<u64>,
    /// `images` 里所有位图的字节数之和，与它同步增减。淘汰判断看这个数。
    bytes: usize,
    /// 字节预算，默认 [`MAX_BYTES`]。
    limit: usize,
    /// 窗口缩放因子。根视图每帧写入，取档时乘在逻辑尺寸上。
    /// 默认 1.0，首帧尚未写入时按 100% 取档，宁可小一档也不多占四倍像素。
    scale: Cell<f32>,
    /// 磁盘二级缓存目录；`None` 时只走内存。
    cache_dir: Option<Arc<PathBuf>>,
    /// 曲目指纹到内容哈希的轻量索引，冷启动时免打开音频容器。
    index: Arc<CoverIndex>,
    /// 缓存清空代次；清空前发出的异步解码完成后若代次不匹配则丢弃，避免旧图回写。
    generation: u64,
    /// 远程封面暂时失败后的重试时刻。到点前不再发起请求，也不会被写成 `Missing`。
    retry_after: HashMap<CoverKey, Instant>,
    /// 插件宿主。远程封面若来自插件，必须经它的媒体权限门控再拉取，
    /// 否则任意插件都能用 `cover_url` 向白名单外的地址发请求外泄数据。
    plugin_host: Option<Arc<PluginHostManager>>,
}

impl Default for CoverCache {
    fn default() -> Self {
        Self::new(None, None, None)
    }
}

impl CoverCache {
    /// 建立缓存。`cache_dir` 指向独立目录（如数据目录下的 `cover-cache/`），
    /// 与用户自建歌单封面所在的 `covers/` 隔离，可随时安全清空。
    /// `plugin_host` 用于给插件来源的远程封面套上媒体权限门控。
    pub fn new(
        cache_dir: Option<PathBuf>,
        persistence: Option<crate::persist::PersistenceHandle>,
        plugin_host: Option<Arc<PluginHostManager>>,
    ) -> Self {
        let index = match &cache_dir {
            // 索引在后台线程载入，加载完成前查不到就按 Miss 走正常缩略图解码，不阻塞首帧。
            Some(dir) => CoverIndex::load_async(dir.clone(), persistence),
            None => Arc::new(CoverIndex::default()),
        };
        if let Some(dir) = &cache_dir {
            // 容量清理放到后台，不阻塞启动。
            let dir = dir.clone();
            let _ = std::thread::Builder::new()
                .name("cover-cache-prune".to_owned())
                .spawn(move || prune_cache(&dir));
        }
        Self {
            slots: HashMap::new(),
            images: HashMap::new(),
            holders: HashMap::new(),
            registry: Arc::new(Mutex::new(HashMap::new())),
            clock: Cell::new(0),
            bytes: 0,
            limit: MAX_BYTES,
            scale: Cell::new(1.0),
            cache_dir: cache_dir.map(Arc::new),
            index,
            generation: 0,
            retry_after: HashMap::new(),
            plugin_host,
        }
    }
    /// 窗口缩放因子。根视图每帧调用；只写一个 `Cell`，不触发重绘。
    pub fn set_scale(&self, scale: f32) {
        if scale > 0.0 {
            self.scale.set(scale);
        }
    }

    /// 换磁盘缓存目录。已解码的位图留在内存里继续用，只把二级缓存与索引改指新位置；
    /// 迁移由调用方在切目录之前做完，这里不做任何文件搬运。
    pub fn set_cache_dir(
        &mut self,
        dir: Option<PathBuf>,
        persistence: Option<crate::persist::PersistenceHandle>,
        cx: &mut Context<Self>,
    ) {
        let index = match &dir {
            Some(dir) => CoverIndex::load_async(dir.clone(), persistence),
            None => Arc::new(CoverIndex::default()),
        };
        if let Some(dir) = &dir {
            let dir = dir.clone();
            let _ = std::thread::Builder::new()
                .name("cover-cache-prune".to_owned())
                .spawn(move || prune_cache(&dir));
        }
        self.cache_dir = dir.map(Arc::new);
        self.index = index;
        cx.notify();
    }

    /// 清空内存与显存中的封面位图、槽位及内容索引，并通知可见视图按需重新加载。
    /// 调用方须先完成磁盘缓存与数据库索引清理，避免重建出的索引仍命中已删除文件。
    pub fn clear(
        &mut self,
        dir: Option<PathBuf>,
        persistence: Option<crate::persist::PersistenceHandle>,
        cx: &mut Context<Self>,
    ) {
        let dropped = self.clear_memory(dir, persistence);
        for image in dropped {
            cx.drop_image(image, None);
        }
        cx.emit(CoverCacheEvent::Cleared);
        cx.notify();
    }

    fn clear_memory(
        &mut self,
        dir: Option<PathBuf>,
        persistence: Option<crate::persist::PersistenceHandle>,
    ) -> Vec<Arc<RenderImage>> {
        self.generation = self.generation.wrapping_add(1);
        let dropped: Vec<Arc<RenderImage>> = self
            .images
            .drain()
            .map(|(_, cached)| cached.image)
            .collect();
        self.slots.clear();
        self.holders.clear();
        self.retry_after.clear();
        self.bytes = 0;
        self.registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let index = match &dir {
            Some(dir) => CoverIndex::load_async(dir.clone(), persistence),
            None => Arc::new(CoverIndex::default()),
        };
        self.cache_dir = dir.map(Arc::new);
        self.index = index;
        dropped
    }

    /// 调整封面内存与磁盘缩略图缓存上限（由统一缓存设置驱动）。
    pub fn set_budget(&mut self, mem_bytes: usize, disk_bytes: u64, cx: &mut Context<Self>) {
        self.limit = mem_bytes.max(32 * 1024 * 1024);
        set_disk_budget(disk_bytes);
        if self.evict().release(cx) {
            cx.notify();
        }
    }

    /// 逻辑尺寸到档位的换算。缓存内所有查询与请求都经它计算，键与档位因此始终一致。
    fn bucket(&self, size: f32) -> u32 {
        bucket_for(size, self.scale.get())
    }

    /// 把槽位置为「加载中」。只有真正从「无请求」变为「加载中」才返回 `true`，
    /// 同一键重复请求（已在加载、已就绪或已确认缺失）返回 `false`。
    /// 调用方据此避免反复 `notify` 触发整张列表的无效重绘；加载完成回填时仍会通知。
    fn begin_loading(&mut self, key: CoverKey) -> bool {
        if self.slots.contains_key(&key) {
            return false;
        }
        self.slots.insert(key, Slot::Loading);
        true
    }

    /// 远程封面瞬态失败后进入冷却；到点前不再发起请求，避免每帧重试。
    fn cooling_down(&mut self, key: &CoverKey) -> bool {
        match self.retry_after.get(key) {
            Some(deadline) if Instant::now() < *deadline => true,
            Some(_) => {
                self.retry_after.remove(key);
                false
            }
            None => false,
        }
    }

    /// 插件来源的远程封面门控。非插件来源返回 `None`，沿用默认公网 SSRF 策略。
    /// 插件授权了 `network.private` 时同步放行局域网解析，否则 Navidrome/Jellyfin
    /// 这类局域网插件的封面会全部加载失败。
    fn plugin_guard(&self, plugin_id: Option<&str>) -> Option<UrlGuard> {
        let plugin_id = plugin_id?.to_owned();
        let host = Arc::clone(self.plugin_host.as_ref()?);
        let allows_private = host.plugin_allows_private_network(&plugin_id);
        Some(
            UrlGuard::new(move |url: &str| {
                host.authorize_plugin_media_url(&plugin_id, url)
                    .map_err(|error| error.to_string())
            })
            .allowing_private_network(allows_private),
        )
    }

    /// 远程 URL 封面是否已就绪。
    pub fn ready_remote(&self, url: &str, size: f32) -> Option<Arc<RenderImage>> {
        self.slot(CoverKey::remote(url, self.bucket(size)))
    }

    /// 远程 URL 封面的跨档位兜底图，在目标档位加载中或失败时复用已解码档位。
    pub fn fallback_ready_remote(&self, url: &str, size: f32) -> Option<Arc<RenderImage>> {
        let id = TrackId::from_remote(url);
        self.best_ready_for(self.bucket(size), |bucket| CoverKey::Remote(id, bucket))
    }

    /// 远程 URL 封面是否正在下载或解码中。
    pub fn is_remote_loading(&self, url: &str, size: f32) -> bool {
        matches!(
            self.slots.get(&CoverKey::remote(url, self.bucket(size))),
            Some(Slot::Loading)
        )
    }

    /// 远程 URL 封面是否已确认缺失或拉取失败。
    pub fn is_remote_missing(&self, url: &str, size: f32) -> bool {
        matches!(
            self.slots.get(&CoverKey::remote(url, self.bucket(size))),
            Some(Slot::Missing)
        )
    }

    /// 按曲目来源自动选择本地标签或远程封面 URL 拉取封面。
    pub fn request_track(
        &mut self,
        track: &capstan_core::Track,
        size: f32,
        cx: &mut Context<Self>,
    ) {
        self.request_track_bucket(track, self.bucket(size), cx);
    }

    /// 按指定像素档位拉取曲目封面，绕过窗口缩放换算（供任务栏缩略图等固定档位调用方使用）。
    pub fn request_track_bucket(
        &mut self,
        track: &capstan_core::Track,
        bucket: u32,
        cx: &mut Context<Self>,
    ) {
        if let Some(url) = track.cover_url() {
            let plugin_id = track.plugin_origin().map(|(id, _)| id.to_owned());
            self.request_track_remote_bucket(
                plugin_id.as_deref(),
                track.id,
                url.to_owned(),
                bucket,
                cx,
            );
        } else if track.has_any_cover()
            && (!track.path.as_os_str().is_empty() || track.external_cover.is_some())
        {
            // 内嵌封面缺失时用目录里的外置图兜底；两者都没有才落到占位图。
            self.request_local_bucket(
                track.id,
                track.path.clone(),
                track.has_cover,
                track.external_cover.clone(),
                bucket,
                cx,
            );
        }
    }

    /// 按需下载并缓存一张远程封面（按 URL 归档）。`plugin_id` 非空时走插件的媒体权限门控。
    pub fn request_remote(
        &mut self,
        plugin_id: Option<&str>,
        url: String,
        size: f32,
        cx: &mut Context<Self>,
    ) {
        if url.trim().is_empty() {
            return;
        }
        let key = CoverKey::remote(&url, self.bucket(size));
        if self.cooling_down(&key) || !self.begin_loading(key) {
            return;
        }
        cx.notify();

        let bucket = bucket_of(&key);
        let generation = self.generation;
        let registry = Arc::clone(&self.registry);
        let index = Arc::clone(&self.index);
        let cache_dir = self.cache_dir.clone();
        let guard = self.plugin_guard(plugin_id);
        Self::decode_later(
            key,
            generation,
            registry,
            index,
            cache_dir,
            move |registry, index, dir| {
                load_remote(&url, bucket, registry, index, dir, guard.as_ref())
            },
            cx,
        );
    }

    /// 按曲目槽位拉取远程封面，便于所有按 `TrackId` 查封面的视图透明复用。
    pub fn request_track_remote(
        &mut self,
        plugin_id: Option<&str>,
        id: TrackId,
        url: String,
        size: f32,
        cx: &mut Context<Self>,
    ) {
        self.request_track_remote_bucket(plugin_id, id, url, self.bucket(size), cx);
    }

    fn request_track_remote_bucket(
        &mut self,
        plugin_id: Option<&str>,
        id: TrackId,
        url: String,
        bucket: u32,
        cx: &mut Context<Self>,
    ) {
        if url.trim().is_empty() {
            return;
        }
        let key = CoverKey::Track(id, bucket);
        if self.cooling_down(&key) || !self.begin_loading(key) {
            return;
        }
        cx.notify();

        let generation = self.generation;
        let registry = Arc::clone(&self.registry);
        let index = Arc::clone(&self.index);
        let cache_dir = self.cache_dir.clone();
        let guard = self.plugin_guard(plugin_id);
        Self::decode_later(
            key,
            generation,
            registry,
            index,
            cache_dir,
            move |registry, index, dir| {
                load_remote(&url, bucket, registry, index, dir, guard.as_ref())
            },
            cx,
        );
    }

    /// 歌单等独立图片文件是否已就绪。`size` 是界面槽位的逻辑像素边长。
    pub fn ready_file(&self, path: &Path, size: f32) -> Option<Arc<RenderImage>> {
        self.slot(CoverKey::File(TrackId::from_path(path), self.bucket(size)))
    }

    /// 独立图片文件的跨档位兜底图。
    pub fn fallback_ready_file(&self, path: &Path, size: f32) -> Option<Arc<RenderImage>> {
        let id = TrackId::from_path(path);
        self.best_ready_for(self.bucket(size), |bucket| CoverKey::File(id, bucket))
    }

    fn slot(&self, key: CoverKey) -> Option<Arc<RenderImage>> {
        match self.slots.get(&key)? {
            Slot::Ready(image) => {
                let cached = self.images.get(image)?;
                self.touch(*image);
                Some(Arc::clone(&cached.image))
            }
            _ => None,
        }
    }

    /// 目标档位尚未就绪时，从同一封面的其他已解码档位挑选最接近的一张兜底。
    /// 优先取高于目标的最小档，其次取低于目标的最大档。
    fn best_ready_for(
        &self,
        target: u32,
        key_of: impl Fn(u32) -> CoverKey,
    ) -> Option<Arc<RenderImage>> {
        for &bucket in BUCKETS.iter().filter(|&&b| b > target) {
            if let Some(image) = self.slot(key_of(bucket)) {
                return Some(image);
            }
        }
        for &bucket in BUCKETS.iter().rev().filter(|&&b| b < target) {
            if let Some(image) = self.slot(key_of(bucket)) {
                return Some(image);
            }
        }
        None
    }

    /// 按需加载一个图片文件。
    pub fn request_file(&mut self, path: PathBuf, size: f32, cx: &mut Context<Self>) {
        let key = CoverKey::File(TrackId::from_path(&path), self.bucket(size));
        if !self.begin_loading(key) {
            return;
        }
        cx.notify();

        let bucket = bucket_of(&key);
        let generation = self.generation;
        let registry = Arc::clone(&self.registry);
        let index = Arc::clone(&self.index);
        let cache_dir = self.cache_dir.clone();
        Self::decode_later(
            key,
            generation,
            registry,
            index,
            cache_dir,
            move |registry, index, dir| {
                load_file(&path, bucket, registry, index, dir)
                    .map_or(LoadResult::Missing, LoadResult::Ready)
            },
            cx,
        );
    }

    /// 一条已解码位图，按槽位键取。任务栏缩略图借用缓存里的同一份图，不重新解码。
    pub fn ready_key(&self, key: CoverKey) -> Option<Arc<RenderImage>> {
        self.slot(key)
    }

    /// 指定槽位键是否已被确认缺失或解码失败。
    pub fn is_missing_key(&self, key: CoverKey) -> bool {
        matches!(self.slots.get(&key), Some(Slot::Missing))
    }

    /// 已解码好的封面；取不到时返回 `None` 由调用方退化成占位图。
    /// 命中会刷新使用时刻，但不触发重绘。
    pub fn ready(&self, id: TrackId, size: f32) -> Option<Arc<RenderImage>> {
        self.slot(CoverKey::Track(id, self.bucket(size)))
    }

    /// 目标档位未命中时，从同一曲目的其余已解码档位取最接近的一张，避免窗口缩放时闪回占位块。
    pub fn fallback_ready(&self, id: TrackId, size: f32) -> Option<Arc<RenderImage>> {
        self.best_ready_for(self.bucket(size), |bucket| CoverKey::Track(id, bucket))
    }

    /// 这张封面是否已经被确认「没有」，用来区分「还在加载」和「确实没有封面」。
    pub fn is_missing(&self, id: TrackId, size: f32) -> bool {
        self.is_missing_key(CoverKey::Track(id, self.bucket(size)))
    }

    /// 按需加载本地曲目的内嵌封面。已缓存或已在加载中时直接返回，可反复调用。
    pub fn request(&mut self, id: TrackId, path: PathBuf, size: f32, cx: &mut Context<Self>) {
        self.request_local_bucket(id, path, true, None, self.bucket(size), cx);
    }

    /// 按需加载本地曲目的封面（支持内嵌封面以及 CUE/TLMC 目录外置封面回退）。
    pub fn request_local(
        &mut self,
        id: TrackId,
        path: PathBuf,
        has_embedded: bool,
        external: Option<PathBuf>,
        size: f32,
        cx: &mut Context<Self>,
    ) {
        self.request_local_bucket(id, path, has_embedded, external, self.bucket(size), cx);
    }

    fn request_local_bucket(
        &mut self,
        id: TrackId,
        path: PathBuf,
        has_embedded: bool,
        external: Option<PathBuf>,
        bucket: u32,
        cx: &mut Context<Self>,
    ) {
        if !has_embedded && external.is_none() {
            return;
        }
        if has_embedded && path.as_os_str().is_empty() && external.is_none() {
            return;
        }
        let key = CoverKey::Track(id, bucket);
        if !self.begin_loading(key) {
            return;
        }
        cx.notify();

        let generation = self.generation;
        let registry = Arc::clone(&self.registry);
        let index = Arc::clone(&self.index);
        let cache_dir = self.cache_dir.clone();
        Self::decode_later(
            key,
            generation,
            registry,
            index,
            cache_dir,
            move |registry, index, dir| {
                load(
                    &path,
                    has_embedded,
                    external.as_deref(),
                    bucket,
                    registry,
                    index,
                    dir,
                )
                .map_or(LoadResult::Missing, LoadResult::Ready)
            },
            cx,
        );
    }

    /// 后台解码。先排一个解码名额，再丢进线程池。
    fn decode_later(
        key: CoverKey,
        generation: u64,
        registry: SharedImages,
        index: Arc<CoverIndex>,
        cache_dir: Option<Arc<PathBuf>>,
        decode: impl FnOnce(&SharedImages, &CoverIndex, Option<&Path>) -> LoadResult + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        // `App::background_executor()` 返回引用，必须 clone 出所有权值才能带进 `'static` 任务。
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let slot = DecodeSlot::acquire().await;
            let result = executor
                .spawn(async move {
                    decode(
                        &registry,
                        &index,
                        cache_dir.as_ref().map(|dir| dir.as_path()),
                    )
                })
                .await;
            drop(slot);
            this.update(cx, |cache, cx| {
                if cache.generation != generation {
                    return;
                }
                // 淘汰要一路做到显存。gpui 按 `ImageId` 把上传过的图固定在图集里，
                // 不调 `drop_image` 就不释放。
                let evicted = match result {
                    LoadResult::Ready(decoded) => cache.store_key(key, Some(decoded)),
                    LoadResult::Missing => cache.store_key(key, None),
                    // 网络等暂时失败时，不写死成 Missing，冷却后再重试。
                    LoadResult::Transient => {
                        cache.note_transient(key);
                        EvictedCovers::default()
                    }
                };
                cx.emit(CoverCacheEvent::Ready(key));
                evicted.release(cx);
                // 仍为读取加载状态的观察方保留整体通知。
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 远程封面暂时失败时，移除 Loading 槽并设置冷却，避免永久钉死或每帧重试。
    fn note_transient(&mut self, key: CoverKey) {
        self.slots.remove(&key);
        self.retry_after
            .insert(key, Instant::now() + REMOTE_RETRY_BACKOFF);
    }

    /// 存一张解码产物，返回被淘汰的位图供调用方归还显存。`App::drop_image` 要 `&mut App`。
    fn store_key(&mut self, key: CoverKey, decoded: Option<Decoded>) -> EvictedCovers {
        let Some(decoded) = decoded else {
            self.slots.insert(key, Slot::Missing);
            return EvictedCovers::default();
        };
        let image = decoded.image();

        // 同一张封面的多个槽位共用一份位图，第二次遇到只补引用，不重新上传也不重复计字节。
        // 后台已经按内容哈希查过一遍，走到这里还是 `Shared` 的说明另一路解码先完成了。
        if !self.images.contains_key(&image) {
            let (bitmap, bytes) = decoded.into_parts();
            self.remember(image, &bitmap);
            self.images.insert(
                image,
                Cached {
                    image: bitmap,
                    bytes,
                    last_used: Cell::new(0),
                },
            );
            self.bytes += bytes;
        }
        self.touch(image);
        // 这一格改指别的图了，就从旧图的引用里摘掉，否则淘汰旧图会连累这一格。
        if let Some(Slot::Ready(previous)) = self.slots.insert(key, Slot::Ready(image))
            && previous != image
            && let Some(held) = self.holders.get_mut(&previous)
        {
            held.retain(|item| *item != key);
        }
        let held = self.holders.entry(image).or_default();
        if !held.contains(&key) {
            held.push(key);
        }
        self.evict()
    }

    fn touch(&self, image: ImageId) {
        let tick = self.clock.get().wrapping_add(1);
        self.clock.set(tick);
        if let Some(cached) = self.images.get(&image) {
            cached.last_used.set(tick);
        }
    }

    /// 把已缓存的位图登记到后台线程能看到的内容表里。
    fn remember(&self, image: ImageId, bitmap: &Arc<RenderImage>) {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        registry.insert(image, Arc::downgrade(bitmap));
    }

    /// 超预算就从最久没用的开始淘汰，返回被淘汰的位图供调用方归还显存。
    /// 至少留一张。全清空的话下一帧同一格又会重新请求，变成「解码与淘汰」的死循环。
    fn evict(&mut self) -> EvictedCovers {
        let mut evicted = EvictedCovers::default();
        while self.bytes > self.limit && self.images.len() > 1 {
            let Some(oldest) = self
                .images
                .iter()
                .min_by_key(|(_, cached)| cached.last_used.get())
                .map(|(image, _)| *image)
            else {
                break;
            };
            self.drop_image(oldest, &mut evicted);
        }
        evicted
    }

    /// 丢一张位图，连带清掉指向它的槽位；否则留下「说是 Ready 却取不到图」的悬空引用。
    fn drop_image(&mut self, image: ImageId, evicted: &mut EvictedCovers) {
        let Some(cached) = self.images.remove(&image) else {
            return;
        };
        self.bytes -= cached.bytes;
        self.registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&image);
        if let Some(held) = self.holders.remove(&image) {
            for key in &held {
                self.slots.remove(key);
            }
            evicted.keys.extend(held);
        }
        evicted.images.push(cached.image);
    }
}

/// 封面字节 → gpui 要的 BGRA 帧，长边缩到 `bucket`。EXIF 方向在这里转正。
/// 第二个返回值是这张位图的字节数，缓存预算按它算。
fn decode_bgra(bytes: &[u8], bucket: u32) -> Option<(image::Frame, usize)> {
    use image::ImageDecoder as _;

    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut full = image::DynamicImage::from_decoder(decoder).ok()?;

    // 顺序对齐 gpui，先按 EXIF 转正，再缩到这一档的尺寸。
    full.apply_orientation(orientation);
    // `thumbnail` 是面积型重采样，不会放大，小于这一档的图原样返回。
    let thumbnail = full.thumbnail(bucket, bucket);

    let mut bgra = thumbnail.into_rgba8();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let bytes = bgra.as_raw().len();
    Some((image::Frame::new(bgra), bytes))
}

/// FNV-1a。只用来做缓存键，不需要抗碰撞强度，但需要跨进程稳定。
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests;
