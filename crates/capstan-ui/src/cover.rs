//! 封面缓存，按封面内容哈希与缩放档位去重，解码时在软件内缩到界面尺寸。
//! 必须在软件内缩放。gpui 的 Windows 渲染器按原始尺寸上传图集，纹理固定 `MipLevels: 1` 且不生成 mip 链。
//! LRU 淘汰会连带清掉指向它的槽位，观察方发现图没了就重新请求。

use std::cell::Cell;
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use capstan_core::TrackId;

use crate::platform::*;

/// 缩放档位，即位图长边的像素数。相邻两档差 1.33 倍，任一档落到槽位后 GPU 最多再缩 2.3 倍。
const BUCKETS: [u32; 7] = [64, 96, 128, 192, 256, 384, 512];

/// 最高档位，也是「没匹配到任何档」时的兜底。任务栏缩略图也取这一档。
pub const MAX_BUCKET: u32 = 512;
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

/// 常驻位图的字节预算，不是张数。最高一档 512×512 BGRA 是 1MB，最低一档 64×64 只有 16KB。
/// 32MB 按本仓库曲库的量级定，约百张封面、每档各一张，全装得下还有余量。
const MAX_BYTES: usize = 32 * 1024 * 1024;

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

/// 缓存槽位的键。曲目内嵌封面按 `TrackId`，歌单封面按图片路径的哈希（借 `TrackId::from_path`）。
/// 两者必须是不同变体，否则给歌单设封面可能命中某首曲目的图。档位也是键的一部分。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoverKey {
    Track(TrackId, u32),
    File(TrackId, u32),
}

impl CoverKey {
    /// 这张图代表哪首曲目或哪个图片文件。视图用它在封面完成时判断要不要重绘。
    pub fn track_id(self) -> TrackId {
        match self {
            Self::Track(id, _) | Self::File(id, _) => id,
        }
    }

    /// 位图档位。任务栏只关心最高档，拿事件时可先按它过滤。
    pub const fn bucket(self) -> u32 {
        match self {
            Self::Track(_, bucket) | Self::File(_, bucket) => bucket,
        }
    }
}

/// 封面缓存的事件。整页 observe 会在每张图解码完成后触发，首页与搜索页改为仅关注自身所需的那几张。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoverCacheEvent {
    Ready(CoverKey),
    /// 有图被预算淘汰，依赖它的视图要重绘并重新请求。
    Evicted,
}

impl EventEmitter<CoverCacheEvent> for CoverCache {}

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
}

impl Default for CoverCache {
    fn default() -> Self {
        Self::new(None, None)
    }
}

impl CoverCache {
    /// 建立缓存。`cache_dir` 指向独立目录（如数据目录下的 `cover-cache/`），
    /// 与用户自建歌单封面所在的 `covers/` 隔离，可随时安全清空。
    pub fn new(
        cache_dir: Option<PathBuf>,
        persistence: Option<crate::persist::PersistenceHandle>,
    ) -> Self {
        let index = Arc::new(match &cache_dir {
            Some(dir) => CoverIndex::load(dir, persistence),
            None => CoverIndex::default(),
        });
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
        }
    }
    /// 窗口缩放因子。根视图每帧调用；只写一个 `Cell`，不触发重绘。
    pub fn set_scale(&self, scale: f32) {
        if scale > 0.0 {
            self.scale.set(scale);
        }
    }

    /// 逻辑尺寸到档位的换算。缓存内所有查询与请求都经它计算，键与档位因此始终一致。
    fn bucket(&self, size: f32) -> u32 {
        bucket_for(size, self.scale.get())
    }

    /// 歌单等独立图片文件是否已就绪。`size` 是界面槽位的逻辑像素边长。
    pub fn ready_file(&self, path: &Path, size: f32) -> Option<Arc<RenderImage>> {
        self.slot(CoverKey::File(TrackId::from_path(path), self.bucket(size)))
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

    /// 按需加载一个图片文件。
    pub fn request_file(&mut self, path: PathBuf, size: f32, cx: &mut Context<Self>) {
        let key = CoverKey::File(TrackId::from_path(&path), self.bucket(size));
        if self.slots.contains_key(&key) {
            return;
        }
        self.slots.insert(key, Slot::Loading);
        cx.notify();

        let bucket = bucket_of(&key);
        let registry = Arc::clone(&self.registry);
        let index = Arc::clone(&self.index);
        let cache_dir = self.cache_dir.clone();
        Self::decode_later(
            key,
            registry,
            index,
            cache_dir,
            move |registry, index, dir| load_file(&path, bucket, registry, index, dir),
            cx,
        );
    }

    /// 一条已解码位图，按槽位键取。任务栏缩略图借用缓存里的同一份图，不重新解码。
    pub fn ready_key(&self, key: CoverKey) -> Option<Arc<RenderImage>> {
        self.slot(key)
    }

    /// 已解码好的封面；取不到时返回 `None` 由调用方退化成占位图。
    /// 命中会刷新使用时刻，但不触发重绘。
    pub fn ready(&self, id: TrackId, size: f32) -> Option<Arc<RenderImage>> {
        self.slot(CoverKey::Track(id, self.bucket(size)))
    }

    /// 这张封面是否已经被确认「没有」，用来区分「还在加载」和「确实没有封面」。
    pub fn is_missing(&self, id: TrackId, size: f32) -> bool {
        matches!(
            self.slots.get(&CoverKey::Track(id, self.bucket(size))),
            Some(Slot::Missing)
        )
    }

    /// 按需加载。已缓存或已在加载中时直接返回，可反复调用。
    pub fn request(&mut self, id: TrackId, path: PathBuf, size: f32, cx: &mut Context<Self>) {
        let key = CoverKey::Track(id, self.bucket(size));
        if self.slots.contains_key(&key) {
            return;
        }
        self.slots.insert(key, Slot::Loading);
        cx.notify();

        let bucket = bucket_of(&key);
        let registry = Arc::clone(&self.registry);
        let index = Arc::clone(&self.index);
        let cache_dir = self.cache_dir.clone();
        Self::decode_later(
            key,
            registry,
            index,
            cache_dir,
            move |registry, index, dir| load(&path, bucket, registry, index, dir),
            cx,
        );
    }

    /// 后台解码。先排一个解码名额，再丢进线程池。
    fn decode_later(
        key: CoverKey,
        registry: SharedImages,
        index: Arc<CoverIndex>,
        cache_dir: Option<Arc<PathBuf>>,
        decode: impl FnOnce(&SharedImages, &CoverIndex, Option<&Path>) -> Option<Decoded>
        + Send
        + 'static,
        cx: &mut Context<Self>,
    ) {
        // `App::background_executor()` 返回引用，必须 clone 出所有权值才能带进 `'static` 任务。
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let slot = DecodeSlot::acquire().await;
            let decoded = executor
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
                // 淘汰要一路做到显存。gpui 按 `ImageId` 把上传过的图固定在图集里，
                // 不调 `drop_image` 就不释放。
                let evicted = cache.store_key(key, decoded);
                let evicted_any = !evicted.is_empty();
                for image in evicted {
                    cx.drop_image(image, None);
                }
                cx.emit(CoverCacheEvent::Ready(key));
                if evicted_any {
                    cx.emit(CoverCacheEvent::Evicted);
                }
                // 仍保留整体通知；列表与侧栏等轻量视图继续 observe，重活由首页与搜索页过滤。
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 存一张解码产物，返回被淘汰的位图供调用方归还显存。`App::drop_image` 要 `&mut App`。
    fn store_key(&mut self, key: CoverKey, decoded: Option<Decoded>) -> Vec<Arc<RenderImage>> {
        let Some(decoded) = decoded else {
            self.slots.insert(key, Slot::Missing);
            return Vec::new();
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
    fn evict(&mut self) -> Vec<Arc<RenderImage>> {
        let mut evicted = Vec::new();
        while self.bytes > self.limit && self.images.len() > 1 {
            let Some(oldest) = self
                .images
                .iter()
                .min_by_key(|(_, cached)| cached.last_used.get())
                .map(|(image, _)| *image)
            else {
                break;
            };
            evicted.extend(self.drop_image(oldest));
        }
        evicted
    }

    /// 丢一张位图，连带清掉指向它的槽位；否则留下「说是 Ready 却取不到图」的悬空引用。
    fn drop_image(&mut self, image: ImageId) -> Option<Arc<RenderImage>> {
        let cached = self.images.remove(&image)?;
        self.bytes -= cached.bytes;
        self.registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&image);
        if let Some(held) = self.holders.remove(&image) {
            for key in held {
                self.slots.remove(&key);
            }
        }
        Some(cached.image)
    }
}

/// 磁盘 L2 的容量预算。缩略图按需重建，清空不会丢用户数据。
const DISK_BUDGET: u64 = 192 * 1024 * 1024;
/// 缩略图文件头，`CTH1` + 宽高。
const THUMB_MAGIC: &[u8; 4] = b"CTH1";
static THUMB_SEQ: AtomicU64 = AtomicU64::new(0);
/// 写入计数，每 64 张触发一次后台预算清理，长时间运行也不会无限增长。
static THUMB_WRITES: AtomicU64 = AtomicU64::new(0);

/// 一个解码名额。`Drop` 归还，所以解码中途 panic 也不会把名额漏掉。
struct DecodeSlot;

/// 进程级令牌池。后台池是共享的，几个 `CoverCache` 各限各的等于没限。
struct DecodePermits {
    tx: async_channel::Sender<()>,
    rx: async_channel::Receiver<()>,
}

static DECODE_PERMITS: OnceLock<DecodePermits> = OnceLock::new();

fn decode_permits() -> &'static DecodePermits {
    DECODE_PERMITS.get_or_init(|| {
        let (tx, rx) = async_channel::bounded(MAX_CONCURRENT_DECODES);
        for _ in 0..MAX_CONCURRENT_DECODES {
            let _ = tx.try_send(());
        }
        DecodePermits { tx, rx }
    })
}

impl DecodeSlot {
    async fn acquire() -> Self {
        // 无令牌时协程挂起，不占线程也不轮询。
        let _ = decode_permits().rx.recv().await;
        Self
    }
}

impl Drop for DecodeSlot {
    fn drop(&mut self) {
        // 令牌数回到上限之前不可能失败；万一失败也只影响并发度，不会死锁。
        let _ = decode_permits().tx.try_send(());
    }
}

/// 从槽位键里取回它的档位。请求路径上键和后台任务的缩放目标必须来自同一处，
/// 否则缓存里会存进一张尺寸对不上的图。
fn bucket_of(key: &CoverKey) -> u32 {
    match key {
        CoverKey::Track(_, bucket) | CoverKey::File(_, bucket) => *bucket,
    }
}

/// 后台线程的产物。`Shared` 表示内容表里已经有同一张解好的图，只补引用；
/// `Fresh` 才是这一路新解出来的。字节数与位图一起带回来，因为 `RenderImage` 拿到
/// `frame` 之后就问不到尺寸了。
enum Decoded {
    Fresh {
        image: ImageId,
        frame: image::Frame,
        bytes: usize,
    },
    Shared {
        image: ImageId,
        bitmap: Arc<RenderImage>,
        bytes: usize,
    },
}

impl Decoded {
    fn image(&self) -> ImageId {
        match self {
            Self::Fresh { image, .. } | Self::Shared { image, .. } => *image,
        }
    }

    /// 拆成位图与字节数。`Fresh` 在这一步才建 `RenderImage`，避免缓存里已有同一张图时无谓创建。
    fn into_parts(self) -> (Arc<RenderImage>, usize) {
        match self {
            Self::Fresh { frame, bytes, .. } => (Arc::new(RenderImage::new([frame])), bytes),
            Self::Shared { bitmap, bytes, .. } => (bitmap, bytes),
        }
    }
}

/// 曲目指纹 → 封面内容哈希的轻量索引。冷启动命中时可直接读磁盘缩略图，
/// 不必打开音频容器、解内嵌大图。索引用追加日志保存，写入是 O(1)。
#[derive(Default)]
struct CoverIndex {
    path: Option<PathBuf>,
    entries: Mutex<HashMap<TrackId, IndexEntry>>,
    /// 真实数据目录下同步写 SQLite `cover_index`；临时目录/测试为 `None`，只走日志。
    persistence: Option<crate::persist::PersistenceHandle>,
}

#[derive(Clone, Copy)]
struct IndexEntry {
    modified: Option<u64>,
    size: Option<u64>,
    hash: u64,
}

impl CoverIndex {
    fn load(dir: &Path, persistence: Option<crate::persist::PersistenceHandle>) -> Self {
        if std::fs::create_dir_all(dir).is_err() {
            return Self::default();
        }
        let path = dir.join("index.log");
        let mut entries = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                let mut parts = line.split_whitespace();
                let (Some(id), Some(modified), Some(size), Some(hash)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let Ok(id) = u64::from_str_radix(id, 16) else {
                    continue;
                };
                let Ok(hash) = u64::from_str_radix(hash, 16) else {
                    continue;
                };
                entries.insert(
                    TrackId(id),
                    IndexEntry {
                        modified: modified.parse().ok(),
                        size: size.parse().ok(),
                        hash,
                    },
                );
            }
        }
        Self {
            path: Some(path),
            entries: Mutex::new(entries),
            persistence,
        }
    }

    fn lookup(&self, id: TrackId, modified: Option<u64>, size: Option<u64>) -> Option<u64> {
        if let Some(persistence) = &self.persistence
            && let Some(hash) = persistence.cover_index_lookup(id, modified, size)
        {
            return Some(hash);
        }
        let entry = *self
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)?;
        // 指纹两边都必须有值才算命中；拿不准就老实重新读音频。
        (entry.modified == modified && entry.size == size).then_some(entry.hash)
    }

    fn record(&self, id: TrackId, modified: Option<u64>, size: Option<u64>, hash: u64) {
        if let Some(persistence) = &self.persistence {
            persistence.cover_index_record(id, modified, size, hash);
        }
        {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            entries.insert(
                id,
                IndexEntry {
                    modified,
                    size,
                    hash,
                },
            );
        }
        let Some(path) = &self.path else {
            return;
        };
        // 追加一行，不重写整份索引。旧行留在文件里，加载时后者覆盖前者。
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(
                file,
                "{id} {} {} {hash:016x}",
                modified.map_or_else(|| "-".to_owned(), |value| value.to_string()),
                size.map_or_else(|| "-".to_owned(), |value| value.to_string()),
            );
        }
    }
}

/// 取文件指纹。读不到就放弃 L2，链路自然回退到直接读音频。
fn file_stamp(path: &Path) -> Option<(Option<u64>, Option<u64>)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|since| since.as_millis() as u64);
    Some((modified, Some(metadata.len())))
}

/// 读内嵌封面、EXIF 转正、降采样、转成 BGRA；整段在后台线程上跑。
/// 先按 `(TrackId, FileStamp)` 查索引，命中就直接读磁盘缩略图，完全跳过音频容器。
fn load(
    path: &Path,
    bucket: u32,
    registry: &SharedImages,
    index: &CoverIndex,
    cache_dir: Option<&Path>,
) -> Option<Decoded> {
    let id = TrackId::from_path(path);
    let stamp = file_stamp(path);
    if let (Some((modified, size)), Some(dir)) = (stamp, cache_dir)
        && let Some(hash) = index.lookup(id, modified, size)
        && let Some(decoded) = load_thumb(dir, hash, bucket, registry)
    {
        return Some(decoded);
    }

    let cover = capstan_core::read_cover(path).ok().flatten()?;
    let decoded = load_bytes(&cover.data, bucket, registry)?;
    if let (Some((modified, size)), Some(dir)) = (stamp, cache_dir) {
        let hash = fnv1a(&cover.data);
        index.record(id, modified, size, hash);
        if let Decoded::Fresh { frame, .. } = &decoded {
            write_thumb(dir, hash, bucket, frame);
        }
    }
    Some(decoded)
}

/// 读一个独立图片文件（歌单封面），字节来自磁盘而不是标签，同样走 L2。
fn load_file(
    path: &Path,
    bucket: u32,
    registry: &SharedImages,
    index: &CoverIndex,
    cache_dir: Option<&Path>,
) -> Option<Decoded> {
    let id = TrackId::from_path(path);
    let stamp = file_stamp(path);
    if let (Some((modified, size)), Some(dir)) = (stamp, cache_dir)
        && let Some(hash) = index.lookup(id, modified, size)
        && let Some(decoded) = load_thumb(dir, hash, bucket, registry)
    {
        return Some(decoded);
    }

    let bytes = std::fs::read(path).ok()?;
    let decoded = load_bytes(&bytes, bucket, registry)?;
    if let (Some((modified, size)), Some(dir)) = (stamp, cache_dir) {
        let hash = fnv1a(&bytes);
        index.record(id, modified, size, hash);
        if let Decoded::Fresh { frame, .. } = &decoded {
            write_thumb(dir, hash, bucket, frame);
        }
    }
    Some(decoded)
}

/// 磁盘缩略图文件名。同一张专辑的多首曲目共享同一个内容哈希，只落一份。
fn thumb_path(dir: &Path, hash: u64, bucket: u32) -> PathBuf {
    dir.join(format!("{hash:016x}_{bucket}.thumb"))
}

/// 写缩略图：`CTH1` + 宽高 + BGRA。先写临时文件再 rename，崩溃不会留下半张图。
fn write_thumb(dir: &Path, hash: u64, bucket: u32, frame: &image::Frame) {
    let buffer = frame.buffer();
    let (width, height) = (buffer.width(), buffer.height());
    let pixels = buffer.as_raw();
    let mut out = Vec::with_capacity(12 + pixels.len());
    out.extend_from_slice(THUMB_MAGIC);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(pixels);

    let path = thumb_path(dir, hash, bucket);
    let seq = THUMB_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".{hash:016x}_{bucket}.{}.{seq}.tmp",
        std::process::id()
    ));
    if std::fs::write(&tmp, &out).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        } else if THUMB_WRITES
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(64)
        {
            let dir = dir.to_path_buf();
            let _ = std::thread::Builder::new()
                .name("cover-cache-prune".to_owned())
                .spawn(move || prune_cache(&dir));
        }
    }
}

/// 读缩略图。损坏或尺寸对不上就返回 `None`，调用方回退到重新解码音频。
fn load_thumb(dir: &Path, hash: u64, bucket: u32, registry: &SharedImages) -> Option<Decoded> {
    let image = (hash, bucket);
    let existing = {
        let registry = registry.lock().unwrap_or_else(PoisonError::into_inner);
        registry.get(&image).and_then(Weak::upgrade)
    };
    if let Some(bitmap) = existing {
        let size = bitmap.as_bytes(0).map_or(0, <[u8]>::len);
        return Some(Decoded::Shared {
            image,
            bitmap,
            bytes: size,
        });
    }

    let data = std::fs::read(thumb_path(dir, hash, bucket)).ok()?;
    if data.len() < 12 || &data[..4] != THUMB_MAGIC {
        return None;
    }
    let width = u32::from_le_bytes(data[4..8].try_into().ok()?);
    let height = u32::from_le_bytes(data[8..12].try_into().ok()?);
    let pixels = data[12..].to_vec();
    if pixels.len() != width as usize * height as usize * 4 {
        return None;
    }
    let frame = image::Frame::new(image::RgbaImage::from_raw(width, height, pixels)?);
    Some(Decoded::Fresh {
        image,
        bytes: width as usize * height as usize * 4,
        frame,
    })
}

/// 磁盘预算清理。按最近修改时间删最旧的缩略图，冷启动不影响用户数据。
fn prune_cache(dir: &Path) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total = 0u64;
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "thumb") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        total += metadata.len();
        files.push((modified, metadata.len(), path));
    }
    if total <= DISK_BUDGET {
        return;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    let target = DISK_BUDGET / 4 * 3;
    for (_, size, path) in files {
        if total <= target {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

/// 封面字节 → 缓存条目。解码前先按内容哈希查内容表。同一张封面被多首曲目引用时，
/// 只有第一路需要真的解码，其余直接共用位图。
fn load_bytes(bytes: &[u8], bucket: u32, registry: &SharedImages) -> Option<Decoded> {
    let image = (fnv1a(bytes), bucket);
    let existing = {
        let registry = registry.lock().unwrap_or_else(PoisonError::into_inner);
        registry.get(&image).and_then(Weak::upgrade)
    };
    if let Some(bitmap) = existing {
        let size = bitmap.as_bytes(0).map_or(0, <[u8]>::len);
        return Some(Decoded::Shared {
            image,
            bitmap,
            bytes: size,
        });
    }

    let (frame, bytes) = decode_bgra(bytes, bucket)?;
    Some(Decoded::Fresh {
        image,
        frame,
        bytes,
    })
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
mod tests {
    #[test]
    fn fnv1a_is_stable_and_distinguishes_inputs() {
        assert_eq!(super::fnv1a(b"cover"), super::fnv1a(b"cover"));
        assert_ne!(super::fnv1a(b"cover-a"), super::fnv1a(b"cover-b"));
        assert_eq!(
            super::fnv1a(b""),
            0xcbf2_9ce4_8422_2325,
            "空输入应当返回偏移基准值"
        );
    }

    #[test]
    fn decoded_cover_is_bgra_not_rgba() {
        use image::GenericImage as _;

        // 源图取 1024 宽，正好落在最高一档，插值不会给逐字节断言带上 ±1 噪声。
        const W: u32 = 1024;
        let mut source = image::DynamicImage::new_rgb8(W, 2);
        for x in 0..W {
            let color = if x < W / 2 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 255, 255])
            };
            source.put_pixel(x, 0, color);
            source.put_pixel(x, 1, color);
        }
        let mut png = Vec::new();
        source
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("编码测试 PNG 不应失败");

        let (frame, bytes) = super::decode_bgra(&png, 512).expect("合法 PNG 应当解得出来");
        let buffer = frame.buffer().as_raw();
        assert_eq!(frame.buffer().width(), 512, "1024×2 应当缩到 512×1");
        assert_eq!(
            bytes,
            buffer.len(),
            "带回来的字节数必须就是这张位图的实际占用，缓存预算全靠它"
        );

        assert_eq!(
            [buffer[0], buffer[1], buffer[2], buffer[3]],
            [0, 0, 255, 255],
            "红色像素的 BGRA 应当是 [0,0,255,255]"
        );
        let blue = 256 * 4;
        assert_eq!(
            [
                buffer[blue],
                buffer[blue + 1],
                buffer[blue + 2],
                buffer[blue + 3]
            ],
            [255, 0, 0, 255],
            "蓝色像素的 BGRA 应当是 [255,0,0,255]"
        );
    }

    #[test]
    fn a_500px_cover_actually_shrinks_to_the_requested_tier() {
        let source = image::DynamicImage::new_rgb8(500, 500);
        let mut png = Vec::new();
        source
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("编码测试 PNG 不应失败");

        for (size, bucket) in [(44.0, 64), (32.0, 64), (200.0, 256)] {
            assert_eq!(
                super::bucket_for(size, 1.0),
                bucket,
                "{size}px 槽位应当取 {bucket} 档"
            );
            let (frame, _) = super::decode_bgra(&png, bucket).expect("合法 PNG 应当解得出来");
            assert_eq!(
                (frame.buffer().width(), frame.buffer().height()),
                (bucket, bucket),
                "{size}px 槽位拿到的位图必须已经缩到 {bucket}，否则又会在 GPU 里被 5 倍以上缩小"
            );
        }
    }

    #[test]
    fn tiers_keep_the_worst_case_minification_under_2_3x() {
        let mut worst = 0f32;
        for pair in super::BUCKETS.windows(2) {
            let (small, large) = (pair[0] as f32, pair[1] as f32);
            assert!(large > small, "档位必须递增");
            worst = worst.max(large / small);
        }
        assert!(
            worst <= 2.3,
            "最坏情况要把 {worst:.2} 倍缩小交给没有 mip 链的双线性，会重新出现色块"
        );
        assert_eq!(super::bucket_for(9999.0, 1.0), 512);
        assert_eq!(super::bucket_for(1.0, 1.0), 64);
        assert_eq!(super::bucket_for(9999.0, 1.5), 512);
    }

    #[test]
    fn each_slot_in_the_layout_maps_to_the_expected_tier() {
        for (label, size, tier) in [
            ("侧栏行", 32.0, 64),
            ("列表行", 40.0, 64),
            ("下一首", 44.0, 64),
            ("迷你条", 56.0, 64),
            ("详情页头图", 180.0, 192),
            ("正在播放", 200.0, 256),
        ] {
            assert_eq!(super::bucket_for(size, 1.0), tier, "{label}（{size}px）");
        }

        // 高 DPI 必须按真实缩放取档，沿用 100% 的档会让文字与细节发糊。
        assert_eq!(super::bucket_for(200.0, 1.25), 256);
        assert_eq!(super::bucket_for(200.0, 1.5), 384);
        assert!(
            super::bucket_for(150.0, 1.0) < super::bucket_for(150.0, 1.5),
            "按真实缩放取档必须比固定 1.5 倍小，否则省不下显存"
        );
    }

    #[test]
    fn the_same_cover_is_cached_per_tier() {
        let id = capstan_core::TrackId::from_path(std::path::Path::new("x.flac"));
        let small = super::bucket_for(44.0, 1.0);
        let large = super::bucket_for(200.0, 1.0);
        assert_ne!(small, large, "44 与 200 应当落在不同档");
        let a = super::CoverKey::Track(id, small);
        let b = super::CoverKey::Track(id, large);
        assert_ne!(a, b);
    }

    fn decoded(hash: u64, bucket: u32) -> super::Decoded {
        let frame = image::Frame::new(image::RgbaImage::from_pixel(
            bucket,
            bucket,
            image::Rgba([0, 0, 0, 255]),
        ));
        let bytes = frame.buffer().as_raw().len();
        super::Decoded::Fresh {
            image: (hash, bucket),
            frame,
            bytes,
        }
    }

    /// 按 `ready_file` 相同的方式造键，淘汰后可以回查同一个槽位。
    fn slot_of(hash: u64, bucket: u32) -> super::CoverKey {
        super::CoverKey::File(
            capstan_core::TrackId::from_path(std::path::Path::new(&format!("{hash}.png"))),
            bucket,
        )
    }

    #[test]
    fn the_budget_is_measured_in_bytes_not_in_bitmaps() {
        let mut cache = super::CoverCache {
            limit: 3 * 1024 * 1024,
            ..Default::default()
        };
        let mut evicted = Vec::new();
        for hash in 0..5u64 {
            evicted.extend(cache.store_key(slot_of(hash, 512), Some(decoded(hash, 512))));
        }

        assert!(
            cache.bytes <= cache.limit,
            "装了 5 张 1MB 之后还占 {}MB，预算没起作用",
            cache.bytes / 1_048_576
        );
        assert_eq!(
            cache.images.len(),
            3,
            "1MB 一张、预算 3MB，应当只留最近三张"
        );
        assert_eq!(
            evicted.len(),
            2,
            "淘汰下来的两张要交给调用方去还显存，不能只从表里摘掉就算完"
        );
        assert!(
            cache
                .ready_file(std::path::Path::new("0.png"), 512.0)
                .is_none(),
            "最旧那张应当已被淘汰，且指向它的槽位一起清掉（否则取图会拿到悬空引用）"
        );
        assert!(
            cache
                .ready_file(std::path::Path::new("4.png"), 512.0)
                .is_some(),
            "刚存进去的那张不该被连累"
        );
    }

    #[test]
    fn one_oversized_bitmap_still_gets_kept() {
        let mut cache = super::CoverCache {
            limit: 1024,
            ..Default::default()
        };
        cache.store_key(slot_of(1, 64), Some(decoded(1, 64)));

        assert_eq!(cache.images.len(), 1, "至少得留一张");
        assert!(
            cache
                .ready_file(std::path::Path::new("1.png"), 32.0)
                .is_some()
        );
    }

    /// 取用要刷新使用时刻，一直显示的那张不能因为别的封面不断解码而被淘汰。
    #[test]
    fn reading_a_cached_bitmap_refreshes_its_lru_turn() {
        let mut cache = super::CoverCache {
            limit: 3 * 1024 * 1024,
            ..Default::default()
        };
        for hash in 0..3u64 {
            cache.store_key(slot_of(hash, 512), Some(decoded(hash, 512)));
        }

        assert!(
            cache
                .ready_file(std::path::Path::new("0.png"), 512.0)
                .is_some(),
            "先确认 0 号确实在缓存里"
        );
        cache.store_key(slot_of(3, 512), Some(decoded(3, 512)));

        assert!(
            cache
                .ready_file(std::path::Path::new("0.png"), 512.0)
                .is_some(),
            "刚读过的那张应当被算作最近使用，不能先淘汰它"
        );
        assert!(
            cache
                .ready_file(std::path::Path::new("1.png"), 512.0)
                .is_none(),
            "最久没用的应当是 1 号"
        );
    }

    /// 同一份封面字节第二次进解码线程时，直接共用缓存里的位图，不再解一遍。
    #[test]
    fn a_second_decode_of_the_same_content_reuses_the_bitmap() {
        let mut cache = super::CoverCache {
            limit: 3 * 1024 * 1024,
            ..Default::default()
        };
        let content = b"same cover bytes";
        let image = (super::fnv1a(content), 512);
        cache.store_key(slot_of(image.0, image.1), Some(decoded(image.0, image.1)));

        // 内容不是合法图片，只要还尝试解码就会失败；能拿到 Shared 就证明解码被跳过了。
        let reused =
            super::load_bytes(content, 512, &cache.registry).expect("应当复用已解码的位图");
        let super::Decoded::Shared {
            image: reused_id,
            bitmap,
            bytes,
        } = reused
        else {
            panic!("同一内容不该再走一次解码");
        };

        let cached = &cache.images[&image];
        assert_eq!(reused_id, image);
        assert!(
            std::sync::Arc::ptr_eq(&bitmap, &cached.image),
            "复用的必须是缓存里那一份位图"
        );
        assert_eq!(bytes, cached.bytes, "复用不能再记一遍字节数");
    }

    /// 冷启动命中索引与磁盘缩略图时，不得打开音频容器。这里故意把文件写成非音频字节，
    /// 只要能拿到图，就证明链路没进 `read_cover`。
    #[test]
    fn a_cold_start_hits_the_disk_thumbnail_without_opening_the_audio_container() {
        let dir = tempfile::tempdir().expect("临时目录");
        let index = super::CoverIndex::load(dir.path(), None);
        let registry: super::SharedImages =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));

        let frame = image::Frame::new(image::RgbaImage::from_pixel(
            64,
            64,
            image::Rgba([1, 2, 3, 255]),
        ));
        let hash = 0x1234_5678;
        super::write_thumb(dir.path(), hash, 64, &frame);

        let path = dir.path().join("track.flac");
        std::fs::write(&path, b"not an audio container").expect("写假音频");
        let (modified, size) = super::file_stamp(&path).expect("取文件指纹");
        index.record(
            capstan_core::TrackId::from_path(&path),
            modified,
            size,
            hash,
        );

        let decoded = super::load(&path, 64, &registry, &index, Some(dir.path()))
            .expect("索引命中时应当直接读磁盘缩略图");
        let super::Decoded::Fresh { frame, .. } = decoded else {
            panic!("冷启动应当是磁盘产物");
        };
        assert_eq!(
            (frame.buffer().width(), frame.buffer().height()),
            (64, 64),
            "缩略图尺寸必须按文件头还原"
        );
    }

    #[test]
    fn the_index_invalidates_when_the_file_stamp_changes() {
        let dir = tempfile::tempdir().expect("临时目录");
        let index = super::CoverIndex::load(dir.path(), None);
        let id = capstan_core::TrackId(7);
        index.record(id, Some(1), Some(2), 0xabc);

        assert_eq!(index.lookup(id, Some(1), Some(2)), Some(0xabc));
        assert_eq!(index.lookup(id, Some(1), Some(3)), None, "大小变化必须失效");
        assert_eq!(
            index.lookup(id, Some(9), Some(2)),
            None,
            "修改时间变化必须失效"
        );

        // 新建实例从追加日志恢复，冷启动才有意义。
        let reloaded = super::CoverIndex::load(dir.path(), None);
        assert_eq!(reloaded.lookup(id, Some(1), Some(2)), Some(0xabc));
    }
}
