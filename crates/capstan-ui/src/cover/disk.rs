//! 封面缩略图的磁盘二级缓存、索引与解码限流。

use std::borrow::Cow;

use super::*;

pub(super) const DISK_BUDGET: u64 = 256 * 1024 * 1024;
static ACTIVE_DISK_BUDGET: AtomicU64 = AtomicU64::new(DISK_BUDGET);

pub(super) fn set_disk_budget(bytes: u64) {
    ACTIVE_DISK_BUDGET.store(bytes.max(64 * 1024 * 1024), Ordering::Relaxed);
}

fn disk_budget() -> u64 {
    ACTIVE_DISK_BUDGET.load(Ordering::Relaxed)
}
/// 缩略图文件头，`CTH1` + 宽高。
pub(super) const THUMB_MAGIC: &[u8; 4] = b"CTH1";
pub(super) static THUMB_SEQ: AtomicU64 = AtomicU64::new(0);
/// 写入计数，每 64 张触发一次后台预算清理，长时间运行也不会无限增长。
pub(super) static THUMB_WRITES: AtomicU64 = AtomicU64::new(0);

/// 一个解码名额。`Drop` 归还，所以解码中途 panic 也不会把名额漏掉。
pub(super) struct DecodeSlot;

/// 进程级令牌池。后台池是共享的，几个 `CoverCache` 各限各的等于没限。
pub(super) struct DecodePermits {
    tx: async_channel::Sender<()>,
    rx: async_channel::Receiver<()>,
}

pub(super) static DECODE_PERMITS: OnceLock<DecodePermits> = OnceLock::new();

pub(super) fn decode_permits() -> &'static DecodePermits {
    DECODE_PERMITS.get_or_init(|| {
        let (tx, rx) = async_channel::bounded(MAX_CONCURRENT_DECODES);
        for _ in 0..MAX_CONCURRENT_DECODES {
            let _ = tx.try_send(());
        }
        DecodePermits { tx, rx }
    })
}

impl DecodeSlot {
    pub(super) async fn acquire() -> Self {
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
pub(super) fn bucket_of(key: &CoverKey) -> u32 {
    match key {
        CoverKey::Track(_, bucket) | CoverKey::File(_, bucket) | CoverKey::Remote(_, bucket) => {
            *bucket
        }
    }
}

/// 后台线程的产物。`Shared` 表示内容表里已经有同一张解好的图，只补引用；
/// `Fresh` 才是这一路新解出来的。字节数与位图一起带回来，因为 `RenderImage` 拿到
/// `frame` 之后就问不到尺寸了。
pub(super) enum Decoded {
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
    pub(super) fn image(&self) -> ImageId {
        match self {
            Self::Fresh { image, .. } | Self::Shared { image, .. } => *image,
        }
    }

    /// 拆成位图与字节数。`Fresh` 在这一步才建 `RenderImage`，避免缓存里已有同一张图时无谓创建。
    pub(super) fn into_parts(self) -> (Arc<RenderImage>, usize) {
        match self {
            Self::Fresh { frame, bytes, .. } => (Arc::new(RenderImage::new([frame])), bytes),
            Self::Shared { bitmap, bytes, .. } => (bitmap, bytes),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct IndexEntry {
    modified: Option<u64>,
    size: Option<u64>,
    hash: u64,
}

/// 曲目指纹 → 封面内容哈希的轻量索引。冷启动命中时可直接读磁盘缩略图，
/// 不必打开音频容器、解内嵌大图。生产环境以 SQLite 为源，启动时在后台线程一次性载入内存；
/// `index.log` 仅作为无数据库场景（临时目录或测试）的旧格式兜底。
#[derive(Default)]
pub(super) struct CoverIndex {
    /// 无数据库场景（临时目录或测试）下的旧格式追加日志。生产环境为 `None`，只写 SQLite。
    path: Option<PathBuf>,
    entries: Mutex<HashMap<TrackId, IndexEntry>>,
    /// 真实数据目录下同步写 SQLite `cover_index`；临时目录或测试为 `None`。
    persistence: Option<crate::persist::PersistenceHandle>,
}

/// 无数据库场景（临时目录或测试）下索引追加日志的位置；生产环境为 `None`，只写 SQLite。
fn index_log_path(
    dir: &Path,
    persistence: Option<&crate::persist::PersistenceHandle>,
) -> Option<PathBuf> {
    persistence.is_none().then(|| dir.join("index.log"))
}

/// 读索引条目。有数据库时读整张 SQLite `cover_index`，无数据库时回退旧格式追加日志。
fn read_entries(
    dir: &Path,
    persistence: Option<&crate::persist::PersistenceHandle>,
) -> HashMap<TrackId, IndexEntry> {
    let mut entries = HashMap::new();
    if let Some(persistence) = persistence {
        // 冷启动一次性载入，之后 `lookup` 只查内存，不再每次打开数据库。
        for (id, modified, size, hash) in persistence.cover_index_entries() {
            entries.insert(
                id,
                IndexEntry {
                    modified,
                    size,
                    hash,
                },
            );
        }
        // 有数据库时，即便当前为空，也不再读取遗留日志，避免旧哈希让已失效的图继续命中。
        return entries;
    }
    if let Ok(text) = std::fs::read_to_string(dir.join("index.log")) {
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
    entries
}

impl CoverIndex {
    /// 同步载入（测试等需要确定性完成的场景）。生产入口走 [`Self::load_async`]。
    #[cfg(test)]
    pub(super) fn load(dir: &Path, persistence: Option<crate::persist::PersistenceHandle>) -> Self {
        if std::fs::create_dir_all(dir).is_err() {
            return Self::default();
        }
        let entries = read_entries(dir, persistence.as_ref());
        Self {
            path: index_log_path(dir, persistence.as_ref()),
            entries: Mutex::new(entries),
            persistence,
        }
    }

    /// 后台载入索引时立即返回空表，由后台线程读完整张 SQLite `cover_index` 后回填。
    /// 回填完成前 [`Self::lookup`] 一律按 Miss 处理，缩略图走正常解码链路；
    /// 启动首帧与切换缓存目录都不会在 UI 线程同步读整表。
    pub(super) fn load_async(
        dir: PathBuf,
        persistence: Option<crate::persist::PersistenceHandle>,
    ) -> Arc<Self> {
        let index = Arc::new(Self {
            path: index_log_path(&dir, persistence.as_ref()),
            entries: Mutex::new(HashMap::new()),
            persistence: persistence.clone(),
        });
        let worker = Arc::clone(&index);
        // 线程起不来就保持空索引，全部按 Miss 处理，功能不受影响。
        let _ = std::thread::Builder::new()
            .name("cover-index-load".to_owned())
            .spawn(move || {
                if std::fs::create_dir_all(&dir).is_err() {
                    return;
                }
                let loaded = read_entries(&dir, persistence.as_ref());
                if loaded.is_empty() {
                    return;
                }
                let mut entries = worker
                    .entries
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for (id, entry) in loaded {
                    // 回填期间解码线程可能已写入更新的指纹，旧快照不得覆盖它。
                    entries.entry(id).or_insert(entry);
                }
            });
        index
    }

    pub(super) fn lookup(
        &self,
        id: TrackId,
        modified: Option<u64>,
        size: Option<u64>,
    ) -> Option<u64> {
        // 索引已在启动时完整载入内存，热路径不再触碰 SQLite。
        let entry = *self
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)?;
        // 指纹两边都必须有值才算命中；拿不准就老实重新读音频。
        (entry.modified == modified && entry.size == size).then_some(entry.hash)
    }

    pub(super) fn record(&self, id: TrackId, modified: Option<u64>, size: Option<u64>, hash: u64) {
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
        // 仅无数据库场景维护追加日志；生产环境以 SQLite 为唯一持久化，停止双写。
        let Some(path) = &self.path else {
            return;
        };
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
pub(super) fn file_stamp(path: &Path) -> Option<(Option<u64>, Option<u64>)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|since| since.as_millis() as u64);
    Some((modified, Some(metadata.len())))
}

/// 读内嵌封面或外置封面、EXIF 转正、降采样、转成 BGRA；整段在后台线程上跑。
/// 当 `has_embedded` 为 `false` 时直接走外置图（`cover.jpg` / `Scans/bk01.jpg`），
/// 避免打开几百 MB 的 CUE 整轨镜像去反复探空标签。
pub(super) fn load(
    path: &Path,
    has_embedded: bool,
    external: Option<&Path>,
    bucket: u32,
    registry: &SharedImages,
    index: &CoverIndex,
    cache_dir: Option<&Path>,
) -> Option<Decoded> {
    if !has_embedded {
        return external.and_then(|file| load_file(file, bucket, registry, index, cache_dir));
    }

    let id = TrackId::from_path(path);
    let stamp = file_stamp(path);
    if let (Some((modified, size)), Some(dir)) = (stamp, cache_dir)
        && let Some(hash) = index.lookup(id, modified, size)
        && let Some(decoded) = load_thumb(dir, hash, bucket, registry)
    {
        return Some(decoded);
    }

    // 内嵌封面读取失败时仍可回退到目录里的外置图。
    let Some(cover) = capstan_core::read_cover(path).ok().flatten() else {
        return external.and_then(|file| load_file(file, bucket, registry, index, cache_dir));
    };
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
pub(super) fn load_file(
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

/// 去掉网易云旧缓存遗留的固定尺寸参数（`param=...`），统一按歌曲原封面拉取一次再本地按档位缩放。
pub(super) fn canonical_remote_cover_url(url: &str) -> Cow<'_, str> {
    let (without_frag, frag) = url
        .split_once('#')
        .map_or((url, None), |(base, f)| (base, Some(f)));
    let Some(rest) = without_frag
        .strip_prefix("https://")
        .or_else(|| without_frag.strip_prefix("http://"))
    else {
        return Cow::Borrowed(url);
    };
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .split(':')
        .next()
        .unwrap_or("");
    let lower_host = host.to_ascii_lowercase();
    if lower_host != "music.126.net" && !lower_host.ends_with(".music.126.net") {
        return Cow::Borrowed(url);
    }

    let Some((base, query)) = without_frag.split_once('?') else {
        return Cow::Borrowed(url);
    };
    let mut removed = false;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let key = pair.split_once('=').map_or(*pair, |(k, _)| k);
            if key.eq_ignore_ascii_case("param") {
                removed = true;
                false
            } else {
                true
            }
        })
        .collect();
    if !removed {
        return Cow::Borrowed(url);
    }
    let mut out = if kept.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    if let Some(frag) = frag {
        out.push('#');
        out.push_str(frag);
    }
    Cow::Owned(out)
}

/// 拉取远程封面原图一次并缓存原图与各档位缩略图；后续切换其他显示档位直接由本地原图缩放，不重复请求网络。
/// `guard` 为插件来源时携带媒体权限门控，避免无权限插件借 `cover_url` 向白名单外地址外泄。
pub(super) fn load_remote(
    url: &str,
    bucket: u32,
    registry: &SharedImages,
    index: &CoverIndex,
    cache_dir: Option<&Path>,
    guard: Option<&capstan_audio::UrlGuard>,
) -> LoadResult {
    const MAX_REMOTE_COVER_BYTES: usize = 16 * 1024 * 1024;
    let fetch_url = canonical_remote_cover_url(url);
    let id = TrackId::from_remote(&fetch_url);
    if let Some(dir) = cache_dir
        && let Some(hash) = index.lookup(id, None, None)
    {
        if let Some(decoded) = load_thumb(dir, hash, bucket, registry) {
            return LoadResult::Ready(decoded);
        }
        if let Ok(source_bytes) = std::fs::read(source_path(dir, hash))
            && let Some(decoded) = load_bytes(&source_bytes, bucket, registry)
        {
            if let Decoded::Fresh { frame, .. } = &decoded {
                write_thumb(dir, hash, bucket, frame);
            }
            return LoadResult::Ready(decoded);
        }
    }

    let fetch = |target: &str| match guard {
        Some(guard) => {
            capstan_audio::fetch_remote_bytes_guarded(target, &[], MAX_REMOTE_COVER_BYTES, guard)
        }
        None => capstan_audio::fetch_remote_bytes(target, &[], MAX_REMOTE_COVER_BYTES),
    };
    // 拉取失败多为网络瞬断或超时，不能当成「确认没有封面」永久缓存。
    let Some(bytes) = fetch(fetch_url.as_ref()).ok().or_else(|| {
        (fetch_url.as_ref() != url)
            .then(|| fetch(url).ok())
            .flatten()
    }) else {
        return LoadResult::Transient;
    };
    // 拿到了字节却解不出图，是确定性的坏图，可以标记缺失。
    let Some(decoded) = load_bytes(&bytes, bucket, registry) else {
        return LoadResult::Missing;
    };
    if let Some(dir) = cache_dir {
        let hash = fnv1a(&bytes);
        index.record(id, None, None, hash);
        write_source(dir, hash, &bytes);
        if let Decoded::Fresh { frame, .. } = &decoded {
            write_thumb(dir, hash, bucket, frame);
        }
    }
    LoadResult::Ready(decoded)
}

/// 远程封面原图缓存文件名，供不同显示档位在本地复用与缩放。
pub(super) fn source_path(dir: &Path, hash: u64) -> PathBuf {
    dir.join(format!("{hash:016x}.src"))
}

/// 写入远程封面原图字节；同内容哈希已存在时直接复用。
pub(super) fn write_source(dir: &Path, hash: u64, bytes: &[u8]) {
    let path = source_path(dir, hash);
    if path.exists() {
        return;
    }
    let seq = THUMB_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{hash:016x}.{}.{seq}.src.tmp", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() {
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

/// 磁盘缩略图文件名。同一张专辑的多首曲目共享同一个内容哈希，只落一份。
pub(super) fn thumb_path(dir: &Path, hash: u64, bucket: u32) -> PathBuf {
    dir.join(format!("{hash:016x}_{bucket}.thumb"))
}

/// 写缩略图，格式为 `CTH1`、宽高与 BGRA。先写临时文件再 rename，崩溃不会留下半张图。
pub(super) fn write_thumb(dir: &Path, hash: u64, bucket: u32, frame: &image::Frame) {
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
pub(super) fn load_thumb(
    dir: &Path,
    hash: u64,
    bucket: u32,
    registry: &SharedImages,
) -> Option<Decoded> {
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
    // 尺寸来自磁盘上的缓存文件，损坏后可能大到乘法溢出（debug 下直接 panic）。
    let expected = usize::try_from(width)
        .ok()
        .zip(usize::try_from(height).ok())
        .and_then(|(width, height)| width.checked_mul(height))
        .and_then(|pixels| pixels.checked_mul(4))?;
    if pixels.len() != expected {
        return None;
    }
    let frame = image::Frame::new(image::RgbaImage::from_raw(width, height, pixels)?);
    Some(Decoded::Fresh {
        image,
        bytes: expected,
        frame,
    })
}

/// 磁盘预算清理。按最近修改时间删最旧的缩略图，冷启动不影响用户数据。
pub(super) fn prune_cache(dir: &Path) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total = 0u64;
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path
            .extension()
            .is_none_or(|ext| ext != "thumb" && ext != "src")
        {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        total += metadata.len();
        files.push((modified, metadata.len(), path));
    }
    let budget = disk_budget();
    if total <= budget {
        return;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    let target = budget / 4 * 3;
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
pub(super) fn load_bytes(bytes: &[u8], bucket: u32, registry: &SharedImages) -> Option<Decoded> {
    let image = (super::fnv1a(bytes), bucket);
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

    let (frame, bytes) = super::decode_bgra(bytes, bucket)?;
    Some(Decoded::Fresh {
        image,
        frame,
        bytes,
    })
}
