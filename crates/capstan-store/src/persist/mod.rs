//! JSON 持久化层，找数据目录 → 读文件 → 读不懂退默认 → 建目录 → 写临时文件 → rename 覆盖。
//! 数据目录只读、文件被外部改坏都只记日志，不阻塞启动。

mod cache;
mod error;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use capstan_analysis::TrackAnalysis;
use capstan_core::{Collections, FileStamp, Track, TrackId};
use rusqlite::Connection;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::store::{self, StoreError};

pub use cache::{
    COVER_SUBDIR, CacheScope, CacheUsage, ClearReport, Migration, STREAM_SUBDIR,
    clear as clear_cache, cover_dir, migrate, root as cache_root, set_root as set_cache_root,
    stream_dir, usage as cache_usage,
};
pub use error::PersistError;

const APP_DIR: &str = "Capstan";
/// 改名前的老目录。里面是用户唯一的曲库索引与设置，首次启动时整体迁移过来。
const LEGACY_DIR: &str = "Lyre";

/// 后台写线程合并连续写入的窗口。UI 线程只入队，磁盘延迟不进入输入路径。
const COALESCE_WINDOW: Duration = Duration::from_millis(150);
/// 退出前等待后台刷盘的耐心上限；正常情况下一个 rename 就结束。
/// 必须大于 [`crate::store::BUSY_TIMEOUT`]，否则一次等锁就能把刷盘预算耗尽，
/// 退出时明明还有时间落盘却直接放弃。
const FLUSH_TIMEOUT: Duration = Duration::from_secs(8);
/// `SQLITE_BUSY` 后的初始退避重试间隔。不能回到阻塞 `recv()` 等新写入，否则重试永不触发。
const DB_RETRY_BACKOFF: Duration = Duration::from_millis(100);
/// 指数退避的上限，避免长时间占用写线程空转。
const DB_RETRY_BACKOFF_MAX: Duration = Duration::from_secs(2);
/// 单个任务对瞬态锁冲突的最大重试次数。超限丢弃并报错，防止永久刷日志。
const DB_MAX_RETRIES: u32 = 8;

/// 各平台用户数据目录的父目录；环境变量缺失时返回 `None`。
fn base_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
        })
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
    }
}

/// 各平台用户数据目录。首次调用时接管改名前的目录，之后走缓存。
/// 每次落盘都去 stat 一遍不值得。
pub fn data_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let base = base_dir()?;
        let dir = base.join(APP_DIR);
        if !dir.exists() {
            adopt_legacy(&base.join(LEGACY_DIR), &dir);
        }
        Some(dir)
    })
    .clone()
}

/// 把改名前的数据目录整体迁移到新名字下。`rename` 同卷是原子的；跨卷或目标被占用时退回
/// 复制，复制失败就删掉半成品，留待下次启动重试。宁可重来，也不要一半曲库。
fn adopt_legacy(from: &Path, to: &Path) {
    if to.exists() || !from.is_dir() {
        return;
    }
    if fs::rename(from, to).is_ok() {
        log::info!("数据目录已迁移到 {}", to.display());
        return;
    }
    match copy_tree(from, to) {
        Ok(()) => log::info!("数据目录已复制到 {}", to.display()),
        Err(err) => {
            let _ = fs::remove_dir_all(to);
            log::warn!("迁移 {} 失败（下次重试）：{err}", from.display());
        }
    }
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// 先写同名 `.tmp` 再 `rename` 覆盖。`fs::write` 是原地截断，写到一半崩溃会留下半份 JSON，
/// 而加载器把读不懂的文件当空状态，下一次落盘就会覆盖原有数据。
pub fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    // 唯一临时名，多个进程与线程同时写同一文件时不会互相覆盖半个文件。
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        ".{}.{}.{seq}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = (|| -> io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        // 不清稿就 rename，掉电后会得到长度正确但内容为零的 JSON。
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// 数据目录下的 `file`；没有可用数据目录时返回 `None`。
fn path_of(file: &str) -> Option<PathBuf> {
    data_dir().map(|dir| dir.join(file))
}

/// 读 JSON。`Ok(None)` 专指「文件不存在」；其余 IO 与解析失败以 `Err` 返回。
fn load<T: DeserializeOwned>(file: &str) -> Result<Option<T>, PersistError> {
    let Some(path) = path_of(file) else {
        return Err(PersistError::NoDataDir);
    };
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(PersistError::Io { path, source }),
    };
    Ok(Some(serde_json::from_str(&text)?))
}

/// 读 JSON；任何失败都退回 `Default` 并记日志，刻意的吞错。
pub fn load_or_default<T: DeserializeOwned + Default>(file: &str) -> T {
    match load::<T>(file) {
        Ok(Some(value)) => value,
        Ok(None) => T::default(),
        Err(err) => {
            log::warn!("读取 {file} 失败，使用默认值：{err}");
            T::default()
        }
    }
}

/// 读 JSON，失败一律视为「没有」；「没有」本身即合法状态，如上次播放位置。
pub fn load_or_none<T: DeserializeOwned>(file: &str) -> Option<T> {
    match load::<T>(file) {
        Ok(value) => value,
        Err(err) => {
            log::warn!("读取 {file} 失败，已忽略：{err}");
            None
        }
    }
}

/// 写 JSON，带缩进；条目可能上千的 `library.json` 走 [`save_compact_lossy`]。
/// 值交给后台写线程，调用线程不序列化，也不访问磁盘。
pub fn save_lossy<T: Serialize + Send + 'static>(file: &'static str, value: T) {
    writer().enqueue_save(file, value, render_pretty);
}

/// 写 JSON，采用紧凑格式、不带缩进。`library.json` 整库条目可能上千，缩进会让文件膨胀数倍。
pub fn save_compact_lossy<T: Serialize + Send + 'static>(file: &'static str, value: T) {
    writer().enqueue_save(file, value, render_compact);
}

/// 曲库快照入 SQLite。写线程保留上一份快照，只对变化、新增与删除的曲目落库。
/// 万首曲库改一个标签时，不再逐行 SELECT 与 JSON 序列化整库。
pub fn save_library(tracks: Arc<Vec<Track>>, import_seq: Vec<TrackId>) {
    writer().save_library(tracks, import_seq);
}

/// 对比两份曲库快照，返回需要 upsert 的 `(曲目, 导入序号)` 与需要删除的 id。
fn track_delta(
    old: &[Track],
    old_seq: &[TrackId],
    new: &[Track],
    new_seq: &[TrackId],
) -> (Vec<(Track, i64)>, Vec<TrackId>) {
    let old_by_id: HashMap<TrackId, &Track> = old.iter().map(|track| (track.id, track)).collect();
    let old_pos: HashMap<TrackId, usize> = old_seq
        .iter()
        .enumerate()
        .map(|(pos, id)| (*id, pos))
        .collect();
    let new_by_id: HashMap<TrackId, &Track> = new.iter().map(|track| (track.id, track)).collect();

    let mut upserts = Vec::new();
    for (pos, id) in new_seq.iter().enumerate() {
        let Some(track) = new_by_id.get(id).copied() else {
            continue;
        };
        let content_changed = old_by_id.get(id).is_none_or(|old| *old != track);
        let order_changed = old_pos.get(id) != Some(&pos);
        if content_changed || order_changed {
            let Ok(pos) = i64::try_from(pos) else {
                continue;
            };
            upserts.push((track.clone(), pos));
        }
    }
    let new_kept: HashSet<TrackId> = new_seq.iter().copied().collect();
    let deletes = old
        .iter()
        .filter(|track| !new_kept.contains(&track.id))
        .map(|track| track.id)
        .collect();
    (upserts, deletes)
}

pub fn save_likes(ids: Vec<TrackId>) {
    writer().enqueue_db(
        DbKey::Likes,
        Box::new(move |conn| store::write_likes(conn, &ids)),
    );
}

pub fn save_follows(names: Vec<String>) {
    writer().enqueue_db(
        DbKey::Follows,
        Box::new(move |conn| store::write_follows(conn, &names)),
    );
}

pub fn save_recents(ids: Vec<TrackId>) {
    writer().enqueue_db(
        DbKey::Recents,
        Box::new(move |conn| store::write_recents(conn, &ids)),
    );
}

pub fn save_collections(collections: Collections) {
    writer().enqueue_db(
        DbKey::Collections,
        Box::new(move |conn| store::write_collections(conn, &collections)),
    );
}

pub fn save_analysis(id: TrackId, analysis: Arc<TrackAnalysis>) {
    writer().enqueue_db(
        DbKey::Analysis(id),
        Box::new(move |conn| store::write_analysis(conn, id, &analysis)),
    );
}

/// 清掉曲库里已经没有的分析行。曲库为空时不调用，避免把整表误删。
pub fn prune_analysis<S: std::hash::BuildHasher + Send + 'static>(known: HashSet<TrackId, S>) {
    if known.is_empty() {
        return;
    }
    writer().enqueue_db(
        DbKey::PruneAnalysis,
        Box::new(move |conn| store::prune_analysis(conn, &known)),
    );
}

/// 等后台线程把已入队的写入落盘。退出前调用；平时不阻塞 UI。
pub fn flush() {
    if let Some(writer) = WRITER.get() {
        writer.flush();
    }
}

/// 累计落盘次数与字节数，验收写入放大时读它。
pub fn write_stats() -> (u64, u64) {
    WRITER.get().map_or((0, 0), |writer| {
        (
            writer.stats.writes.load(Ordering::Relaxed),
            writer.stats.bytes.load(Ordering::Relaxed),
        )
    })
}

static WRITER: OnceLock<Arc<Writer>> = OnceLock::new();

fn writer() -> &'static Writer {
    WRITER
        .get_or_init(|| Arc::new(Writer::start(None)))
        .as_ref()
}

#[derive(Default)]
struct Stats {
    writes: AtomicU64,
    bytes: AtomicU64,
}

type LibrarySnapshot = (Arc<Vec<Track>>, Vec<TrackId>);

pub(crate) struct Writer {
    /// `None` = 写线程没起来，退化为调用线程同步写；极罕见，但比 panic 或静默丢写强。
    tx: Option<Sender<Command>>,
    root: Option<PathBuf>,
    stats: Arc<Stats>,
    /// 上一次成功落库的曲库快照，用于 O(Δ) 增量写入。
    library_cache: Arc<Mutex<Option<LibrarySnapshot>>>,
    /// 后台写线程。`Drop` 时断开通道并等它把剩余队列排空，不能直接丢弃句柄。
    worker: Option<thread::JoinHandle<()>>,
}

/// 持久化句柄的数据目录与写线程都由装配层创建后注入，不再依赖进程级单例。
/// `Clone` 是廉价的；测试可直接指向 `TempDir`。
#[derive(Clone)]
pub struct PersistenceHandle {
    root: Arc<PathBuf>,
    writer: Arc<Writer>,
}

impl PersistenceHandle {
    /// 在指定根目录建立句柄。不会触碰真实用户数据目录。
    pub fn open(root: PathBuf) -> Result<Self, PersistError> {
        fs::create_dir_all(&root).map_err(|source| PersistError::Io {
            path: root.clone(),
            source,
        })?;
        let writer = Writer::start(Some(root.clone()));
        Ok(Self {
            root: Arc::new(root),
            writer: Arc::new(writer),
        })
    }

    /// 生产入口，把句柄的写线程安装为进程级共享写入器。设置、队列、简历等旧 JSON API
    /// 仍通过自由函数写入，必须和曲库 SQLite 共用同一条 `capstan-persist` 线程，否则
    /// 一次启动会留下两个写线程与两套队列；测试与隔离根目录的调用方改用 [`Self::open`]。
    pub fn open_shared(root: PathBuf) -> Result<Self, PersistError> {
        let handle = Self::open(root)?;
        if WRITER.set(Arc::clone(&handle.writer)).is_err() {
            log::warn!("持久化写入器已初始化，open_shared 句柄将保持独立写线程");
        }
        Ok(handle)
    }

    pub fn data_dir(&self) -> &Path {
        &self.root
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join(store::DB_FILE)
    }

    pub fn flush(&self) {
        self.writer.flush();
    }

    pub fn save_library(&self, tracks: Arc<Vec<Track>>, import_seq: Vec<TrackId>) {
        self.writer.save_library(tracks, import_seq);
    }

    pub fn save_likes(&self, ids: Vec<TrackId>) {
        self.writer.enqueue_db(
            DbKey::Likes,
            Box::new(move |conn| store::write_likes(conn, &ids)),
        );
    }

    pub fn save_follows(&self, names: Vec<String>) {
        self.writer.enqueue_db(
            DbKey::Follows,
            Box::new(move |conn| store::write_follows(conn, &names)),
        );
    }

    pub fn save_recents(&self, ids: Vec<TrackId>) {
        self.writer.enqueue_db(
            DbKey::Recents,
            Box::new(move |conn| store::write_recents(conn, &ids)),
        );
    }

    pub fn save_collections(&self, collections: Collections) {
        self.writer.enqueue_db(
            DbKey::Collections,
            Box::new(move |conn| store::write_collections(conn, &collections)),
        );
    }

    pub fn save_analysis(&self, id: TrackId, analysis: Arc<TrackAnalysis>) {
        self.writer.enqueue_db(
            DbKey::Analysis(id),
            Box::new(move |conn| store::write_analysis(conn, id, &analysis)),
        );
    }

    pub fn prune_analysis<S: std::hash::BuildHasher + Send + 'static>(
        &self,
        known: HashSet<TrackId, S>,
    ) {
        if known.is_empty() {
            return;
        }
        self.writer.enqueue_db(
            DbKey::PruneAnalysis,
            Box::new(move |conn| store::prune_analysis(conn, &known)),
        );
    }

    /// 启动时一次读事务加载所有 SQLite 状态。
    pub fn load_bootstrap(&self) -> store::Bootstrap {
        let path = self.db_path();
        if !path.is_file() {
            return store::Bootstrap::default();
        }
        match store::Store::open_read(&path).and_then(|store| store.load_bootstrap()) {
            Ok(bootstrap) => bootstrap,
            Err(err) => {
                log::warn!("读取 SQLite 启动快照失败：{err}");
                store::Bootstrap::default()
            }
        }
    }

    /// 建库建表。失败只记日志，界面继续以内存状态运行。
    pub fn init(&self) {
        match store::Store::open(&self.db_path()) {
            Ok(store) => {
                // 启动维护时清掉没有曲目认领的封面索引与分析行，避免它们长期占空间。
                if let Err(err) = store.prune_orphans() {
                    log::warn!("清理 SQLite 孤儿行失败：{err}");
                }
            }
            Err(err) => log::warn!("初始化 SQLite 曲库失败（本次运行不落盘）：{err}"),
        }
    }

    /// 分析 worker 复用的只读连接。
    pub fn open_reader(&self) -> Option<store::Store> {
        let path = self.db_path();
        if !path.is_file() {
            return None;
        }
        match store::Store::open_read(&path) {
            Ok(store) => Some(store),
            Err(err) => {
                log::warn!("打开 SQLite 只读连接失败：{err}");
                None
            }
        }
    }

    /// 分析 worker 与启动恢复共用的批量读取。
    pub fn load_analysis_batch(
        &self,
        tracks: &[(TrackId, FileStamp)],
    ) -> Vec<(TrackId, Arc<TrackAnalysis>)> {
        let Some(store) = self.open_reader() else {
            return Vec::new();
        };
        match store.load_analysis_batch(tracks) {
            Ok(loaded) => loaded,
            Err(err) => {
                log::warn!("读取 SQLite 分析缓存失败：{err}");
                Vec::new()
            }
        }
    }

    /// 冷启动一次性把封面索引全部读进内存，避免每次 miss 都重新打开一次数据库。
    pub fn cover_index_entries(&self) -> Vec<store::CoverIndexRow> {
        let Some(store) = self.open_reader() else {
            return Vec::new();
        };
        match store::cover_index_load_all_in(store.connection()) {
            Ok(entries) => entries,
            Err(err) => {
                log::warn!("读取 SQLite 封面索引失败：{err}");
                Vec::new()
            }
        }
    }

    pub fn cover_index_lookup(
        &self,
        id: TrackId,
        modified: Option<u64>,
        size: Option<u64>,
    ) -> Option<u64> {
        let path = self.db_path();
        if !path.is_file() {
            return None;
        }
        let store = store::Store::open_read(&path).ok()?;
        store::cover_index_lookup_in(store.connection(), id, modified, size).ok()?
    }

    pub fn cover_index_record(
        &self,
        id: TrackId,
        modified: Option<u64>,
        size: Option<u64>,
        hash: u64,
    ) {
        // 走写线程而不是每次 `Store::open`。后者会补列、建索引，一次封面 miss 就变成
        // 一次完整建库流程，也是全表重写的放大器。
        self.writer.enqueue_db(
            DbKey::CoverIndex(id),
            Box::new(move |conn| {
                store::cover_index_record_in(conn, id, modified, size, hash).map(|()| 0)
            }),
        );
    }

    /// 清空 SQLite 封面内容哈希索引，供主动清理封面缓存时同步失效旧映射。
    pub fn clear_cover_index(&self) {
        // 先排空前面的逐条记录，避免队列里「新记录 + 清空」无序执行后留下旧行。
        // 这是用户主动清缓存的低频路径，短暂阻塞可以接受。
        self.writer.flush();
        self.writer.enqueue_db(
            DbKey::CoverIndexClear,
            Box::new(store::clear_cover_index_in),
        );
    }
}

enum Command {
    Save(SaveJob),
    Db(DbJob),
    Remove(&'static str),
    Flush(Sender<()>),
}

type SaveTask = Box<dyn FnOnce(Option<&Path>) -> Result<usize, PersistError> + Send>;

struct SaveJob {
    file: &'static str,
    apply: SaveTask,
}

impl SaveJob {
    fn file(&self) -> &'static str {
        self.file
    }
}

/// 同一个键的后一次写入覆盖前一次，避免短时间内的连续操作把同一批数据重复落盘。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum DbKey {
    Tracks,
    Analysis(TrackId),
    Likes,
    Follows,
    Collections,
    Recents,
    PruneAnalysis,
    CoverIndex(TrackId),
    CoverIndexClear,
}

/// `FnMut` 而非 `FnOnce`，任务在事务提交成功前不能被消耗掉，失败时还要重试。
type DbTask = Box<dyn FnMut(&Connection) -> Result<usize, StoreError> + Send>;

struct DbJob {
    key: DbKey,
    apply: DbTask,
    /// 事务提交成功后才执行；用于把内存快照推进到与磁盘一致的状态。
    on_commit: Option<Box<dyn FnOnce() + Send>>,
    /// 已因瞬态错误失败的次数，用于指数退避与上限控制；同一键的新写入会重置它。
    attempts: u32,
}

/// 仅 `SQLITE_BUSY` / `SQLITE_LOCKED` 值得退避重试。约束冲突、磁盘满、只读库、
/// 库损坏与 JSON 序列化错误都是永久性失败，无限重试只会刷爆日志。
fn is_transient_sqlite_error(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

fn is_transient_store_error(err: &StoreError) -> bool {
    matches!(err, StoreError::Sqlite(source) if is_transient_sqlite_error(source))
}

impl Writer {
    fn start(root: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        let stats = Arc::new(Stats::default());
        let worker_stats = Arc::clone(&stats);
        let worker_root = root.clone();
        let spawned = thread::Builder::new()
            .name("capstan-persist".to_owned())
            .spawn(move || run_writer(&rx, worker_root.as_deref(), &worker_stats));
        match spawned {
            Ok(worker) => Self {
                tx: Some(tx),
                root,
                stats,
                library_cache: Arc::new(Mutex::new(None)),
                worker: Some(worker),
            },
            Err(err) => {
                log::error!("持久化线程启动失败，改用同步写入：{err}");
                Self {
                    tx: None,
                    root,
                    stats,
                    library_cache: Arc::new(Mutex::new(None)),
                    worker: None,
                }
            }
        }
    }

    /// 曲库快照入 SQLite。写线程保留上一份快照，只对变化、新增与删除的曲目落库。
    fn save_library(&self, tracks: Arc<Vec<Track>>, import_seq: Vec<TrackId>) {
        let cache = Arc::clone(&self.library_cache);
        let commit_cache = Arc::clone(&self.library_cache);
        let committed_tracks = Arc::clone(&tracks);
        let committed_seq = import_seq.clone();
        self.enqueue_db_with_commit(
            DbKey::Tracks,
            Box::new(move |conn| {
                let previous = cache.lock().unwrap_or_else(PoisonError::into_inner);
                match previous.as_ref() {
                    // 首次写入（本次运行还没写过曲库）走完整路径，它本身会与库内行比对，未变则不写。
                    None => store::write_tracks(conn, &tracks, &import_seq),
                    Some((old_tracks, old_seq)) => {
                        let (upserts, deletes) =
                            track_delta(old_tracks, old_seq, &tracks, &import_seq);
                        store::write_track_delta(conn, &upserts, &deletes)
                    }
                }
            }),
            // 只有 COMMIT 成功才能推进快照；否则下一次增量 diff 会以未提交的状态为基线，
            // 回滚后的变更将永久丢失。
            Box::new(move || {
                *commit_cache.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some((committed_tracks, committed_seq));
            }),
        );
    }

    fn enqueue_save<T: Serialize + Send + 'static>(
        &self,
        file: &'static str,
        value: T,
        render: fn(&T) -> serde_json::Result<String>,
    ) {
        let job = SaveJob {
            file,
            apply: Box::new(move |root| {
                let Some(path) = path_for(root, file) else {
                    return Err(PersistError::NoDataDir);
                };
                if let Some(parent) = path.parent()
                    && let Err(source) = fs::create_dir_all(parent)
                {
                    return Err(PersistError::Io { path, source });
                }
                let text = render(&value)?;
                write_atomic(&path, &text).map_err(|source| PersistError::Io { path, source })?;
                Ok(text.len())
            }),
        };
        match &self.tx {
            // 接收端已退出，即进程处于收尾阶段，此时只能放弃本次写入，不得卡住退出路径。
            Some(tx) => {
                let _ = tx.send(Command::Save(job));
            }
            None => match (job.apply)(self.root.as_deref()) {
                Ok(bytes) => {
                    self.stats.writes.fetch_add(1, Ordering::Relaxed);
                    self.stats.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
                }
                Err(err) => log::warn!("写入 {file} 失败：{err}"),
            },
        }
    }

    fn enqueue_db(&self, key: DbKey, apply: DbTask) {
        self.enqueue_db_with_commit(key, apply, Box::new(|| {}));
    }

    fn enqueue_db_with_commit(
        &self,
        key: DbKey,
        apply: DbTask,
        on_commit: Box<dyn FnOnce() + Send>,
    ) {
        let mut job = DbJob {
            key,
            apply,
            on_commit: Some(on_commit),
            attempts: 0,
        };
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::Db(job));
        } else {
            let Some(path) = db_path_for(self.root.as_deref()) else {
                log::warn!("没有可用的数据目录，数据库写入被丢弃");
                return;
            };
            match store::Store::open(&path) {
                Ok(store) => {
                    let conn = store.connection();
                    // 回退路径也必须整批成事务，`write_likes` 之类先清表再插入，
                    // 中途失败不能把清空后的半截数据留在库里。
                    let result = (|| -> Result<usize, store::StoreError> {
                        conn.execute_batch("BEGIN IMMEDIATE")?;
                        let bytes = (job.apply)(conn)?;
                        conn.execute_batch("COMMIT")?;
                        Ok(bytes)
                    })();
                    match result {
                        Ok(bytes) => {
                            self.stats.writes.fetch_add(1, Ordering::Relaxed);
                            self.stats.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
                            if let Some(on_commit) = job.on_commit.take() {
                                on_commit();
                            }
                        }
                        Err(err) => {
                            let _ = conn.execute_batch("ROLLBACK");
                            log::warn!("写入数据库失败：{err}");
                        }
                    }
                }
                Err(err) => log::warn!("打开数据库失败：{err}"),
            }
        }
    }

    fn remove(&self, file: &'static str) {
        match &self.tx {
            Some(tx) => {
                let _ = tx.send(Command::Remove(file));
            }
            None => remove_at(self.root.as_deref(), file),
        }
    }

    fn flush(&self) {
        let Some(tx) = &self.tx else {
            return;
        };
        let (done, wait) = mpsc::channel();
        if tx.send(Command::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(FLUSH_TIMEOUT);
        }
    }
}

/// 写线程不持有进程生命周期。句柄释放时必须主动收尾，否则最后一批写入会随通道断开
/// 一起丢掉。这里先断开通道（后台线程收到 `Disconnected` 后有界排空队列），再等它退出。
/// 等待上限由 `flush_pending_db` 的 `FLUSH_TIMEOUT` 决定，不会无限阻塞。
impl Drop for Writer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// 后台单写线程。JSON 按文件、SQLite 按逻辑键合并，窗口结束统一落盘。
fn run_writer(rx: &Receiver<Command>, root: Option<&Path>, stats: &Stats) {
    let mut pending: HashMap<&'static str, SaveJob> = HashMap::new();
    let mut pending_db: HashMap<DbKey, DbJob> = HashMap::new();
    let mut db: Option<store::Store> = None;
    let mut retry_at: Option<Instant> = None;
    // 瞬态锁冲突的当前退避间隔，成功后重置；避免固定 100ms 空转。
    let mut retry_backoff = DB_RETRY_BACKOFF;

    'writer: loop {
        let first = if let Some(deadline) = retry_at.take() {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(command) => command,
                Err(RecvTimeoutError::Timeout) => {
                    // 事务仍被其他连接占用，按指数退避定时重试，不能阻塞等新写入。
                    if apply_pending_db(&mut db, root, &mut pending_db, stats) {
                        retry_backoff = (retry_backoff * 2).min(DB_RETRY_BACKOFF_MAX);
                        retry_at = Some(Instant::now() + retry_backoff);
                    } else {
                        retry_backoff = DB_RETRY_BACKOFF;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    // 通道已断开，不会再有新命令；把剩余任务退避重试到排空为止。
                    apply_pending(&mut pending, root, stats);
                    flush_pending_db(&mut db, root, &mut pending_db, stats);
                    return;
                }
            }
        } else {
            let Ok(command) = rx.recv() else {
                apply_pending(&mut pending, root, stats);
                flush_pending_db(&mut db, root, &mut pending_db, stats);
                return;
            };
            command
        };
        match first {
            Command::Save(job) => {
                pending.insert(job.file(), job);
            }
            Command::Db(job) => {
                pending_db.insert(job.key, job);
            }
            Command::Remove(file) => {
                remove_at(root, file);
                // 退避倒计时已被 `take()` 消费；若仍有待写任务必须重新挂上定时器，
                // 否则会永久阻塞在 `rx.recv()` 上不再重试。
                if !pending_db.is_empty() {
                    retry_at = Some(Instant::now() + retry_backoff);
                }
                continue;
            }
            Command::Flush(done) => {
                apply_pending(&mut pending, root, stats);
                flush_pending_db(&mut db, root, &mut pending_db, stats);
                let _ = done.send(());
                // 有界 flush 仍失败时同样要保留退避定时器，不能丢掉残留任务。
                if !pending_db.is_empty() {
                    retry_at = Some(Instant::now() + retry_backoff);
                }
                continue;
            }
        }

        let deadline = Instant::now() + COALESCE_WINDOW;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(Command::Save(job)) => {
                    pending.insert(job.file(), job);
                }
                Ok(Command::Db(job)) => {
                    pending_db.insert(job.key, job);
                }
                Ok(Command::Remove(file)) => {
                    pending.remove(file);
                    remove_at(root, file);
                }
                Ok(Command::Flush(done)) => {
                    apply_pending(&mut pending, root, stats);
                    flush_pending_db(&mut db, root, &mut pending_db, stats);
                    let _ = done.send(());
                    if !pending_db.is_empty() {
                        retry_at = Some(Instant::now() + retry_backoff);
                    }
                    continue 'writer;
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    apply_pending(&mut pending, root, stats);
                    flush_pending_db(&mut db, root, &mut pending_db, stats);
                    return;
                }
            }
        }
        apply_pending(&mut pending, root, stats);
        if apply_pending_db(&mut db, root, &mut pending_db, stats) {
            retry_backoff = (retry_backoff * 2).min(DB_RETRY_BACKOFF_MAX);
            retry_at = Some(Instant::now() + retry_backoff);
        } else {
            retry_backoff = DB_RETRY_BACKOFF;
        }
    }
}

/// 退出或显式 flush 时的有界重试，按指数退避反复尝试，直到队列排空或耗尽
/// `FLUSH_TIMEOUT`。仍失败时留下明确日志，不静默丢写。
fn flush_pending_db(
    slot: &mut Option<store::Store>,
    root: Option<&Path>,
    pending: &mut HashMap<DbKey, DbJob>,
    stats: &Stats,
) {
    let deadline = Instant::now() + FLUSH_TIMEOUT;
    let mut backoff = DB_RETRY_BACKOFF;
    loop {
        if !apply_pending_db(slot, root, pending, stats) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(backoff.min(remaining));
        backoff = (backoff * 2).min(DB_RETRY_BACKOFF_MAX);
    }
    log::error!("数据库持续被占用，仍有 {} 项写入未能落盘", pending.len());
}

fn apply_pending(pending: &mut HashMap<&'static str, SaveJob>, root: Option<&Path>, stats: &Stats) {
    for (file, job) in pending.drain() {
        match (job.apply)(root) {
            Ok(bytes) => {
                stats.writes.fetch_add(1, Ordering::Relaxed);
                stats.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
            }
            Err(err) => log::warn!("写入 {file} 失败（本次不持久化）：{err}"),
        }
    }
}

/// 给整批待写任务累计一次瞬态失败，超限的直接放弃，返回是否仍有任务值得重试。
/// 事务控制语句（`BEGIN`/`SAVEPOINT`/`RELEASE`/`COMMIT`）与 `Store::open` 都可能
/// 因外部进程锁库而失败，同样计入 `DB_MAX_RETRIES`；漏计会让共享写线程永久空转，
/// JSON 落盘也随之停摆。
fn count_transient_failure(pending: &mut HashMap<DbKey, DbJob>, context: &str) -> bool {
    pending.retain(|key, job| {
        job.attempts += 1;
        if job.attempts >= DB_MAX_RETRIES {
            log::error!(
                "数据库{context}连续瞬态失败 {} 次，放弃写入 {key:?}",
                job.attempts
            );
            false
        } else {
            true
        }
    });
    !pending.is_empty()
}

fn apply_pending_db(
    slot: &mut Option<store::Store>,
    root: Option<&Path>,
    pending: &mut HashMap<DbKey, DbJob>,
    stats: &Stats,
) -> bool {
    if pending.is_empty() {
        return false;
    }
    if slot.is_none() {
        let Some(path) = db_path_for(root) else {
            log::warn!("没有可用的数据目录，数据库写入被丢弃");
            pending.clear();
            return false;
        };
        match store::Store::open(&path) {
            Ok(store) => *slot = Some(store),
            Err(err) => {
                if is_transient_store_error(&err) {
                    // 外部进程短暂锁库不应把整批写入丢掉，按重试上限退避重试。
                    log::warn!("打开数据库遇到瞬态锁冲突，保留队列重试：{err}");
                    return count_transient_failure(pending, "打开");
                }
                log::warn!("打开数据库失败，本次数据库写入被丢弃：{err}");
                pending.clear();
                return false;
            }
        }
    }
    let Some(db) = slot.as_ref() else {
        return false;
    };
    if let Err(err) = db.connection().execute_batch("BEGIN IMMEDIATE") {
        // 瞬态 SQLITE_BUSY 不应丢掉整批写入；保留队列，由退避定时器重试。
        // 但必须累计重试次数，否则外部进程持续锁库会让写线程永久空转，
        // 同线程的 settings/resume/queue JSON 落盘全部被饿死。
        if is_transient_sqlite_error(&err) {
            log::warn!("数据库事务开启失败，保留队列重试：{err}");
            return count_transient_failure(pending, "事务开启");
        }
        // 只读库、磁盘满、库损坏等永久性错误重试也不会成功，直接丢弃本批并报错。
        log::error!(
            "数据库事务开启遇到永久性错误，丢弃 {} 项写入：{err}",
            pending.len()
        );
        pending.clear();
        return false;
    }

    // 不先 `drain`，因为任务只有在事务真正提交成功后才从队列移除。否则单个 job 的
    // 瞬态失败或 COMMIT 失败会让已经取出的写入永久丢失，内存与磁盘彻底分叉。
    let mut keys: Vec<DbKey> = pending.keys().copied().collect();
    keys.sort_by_key(|key| (db_key_phase(key), format!("{key:?}")));

    let mut writes = 0u64;
    let mut bytes = 0u64;
    // 本事务内成功写入、等待 COMMIT 确认的任务。提交成功后才移除并执行 `on_commit`。
    let mut applied: Vec<DbKey> = Vec::new();
    // 永久失败或超过重试上限的任务，循环结束后统一从队列移除。
    let mut give_up: Vec<DbKey> = Vec::new();
    for (index, key) in keys.into_iter().enumerate() {
        let savepoint = format!("capstan_job_{index}");
        let Some(job) = pending.get_mut(&key) else {
            continue;
        };
        if let Err(err) = db
            .connection()
            .execute_batch(&format!("SAVEPOINT {savepoint}"))
        {
            if is_transient_sqlite_error(&err) {
                job.attempts += 1;
                if job.attempts >= DB_MAX_RETRIES {
                    log::error!(
                        "数据库保存点创建连续瞬态失败 {} 次，放弃写入 {key:?}：{err}",
                        job.attempts
                    );
                    give_up.push(key);
                } else {
                    log::warn!("数据库保存点创建失败 {key:?}，稍后重试：{err}");
                }
            } else {
                log::error!("数据库保存点创建失败且不可恢复 {key:?}，放弃该写入：{err}");
                give_up.push(key);
            }
            continue;
        }
        match (job.apply)(db.connection()) {
            Ok(size) => {
                // 释放保存点失败意味着该 job 无法确认落盘，不能推进内存快照。
                if let Err(err) = db
                    .connection()
                    .execute_batch(&format!("RELEASE {savepoint}"))
                {
                    log::warn!("数据库保存点释放失败 {key:?}：{err}");
                    let _ = db
                        .connection()
                        .execute_batch(&format!("ROLLBACK TO {savepoint}"));
                    let _ = db
                        .connection()
                        .execute_batch(&format!("RELEASE {savepoint}"));
                    if is_transient_sqlite_error(&err) {
                        job.attempts += 1;
                        if job.attempts >= DB_MAX_RETRIES {
                            log::error!(
                                "数据库保存点释放连续瞬态失败 {} 次，放弃写入 {key:?}：{err}",
                                job.attempts
                            );
                            give_up.push(key);
                        } else {
                            log::warn!("数据库保存点释放失败 {key:?}，稍后重试：{err}");
                        }
                    } else {
                        log::error!("数据库保存点释放失败且不可恢复 {key:?}，放弃该写入：{err}");
                        give_up.push(key);
                    }
                    continue;
                }
                writes += 1;
                bytes += size as u64;
                applied.push(key);
            }
            Err(err) => {
                // 局部失败只回滚该 job。`write_likes` 之类先 DELETE 再 INSERT 的写法
                // 不会把清空后的半截数据提交进库。
                log::warn!("写入数据库 {key:?} 失败，已回滚该任务：{err}");
                let _ = db
                    .connection()
                    .execute_batch(&format!("ROLLBACK TO {savepoint}"));
                let _ = db
                    .connection()
                    .execute_batch(&format!("RELEASE {savepoint}"));
                if is_transient_store_error(&err) {
                    job.attempts += 1;
                    if job.attempts >= DB_MAX_RETRIES {
                        log::error!(
                            "写入数据库 {key:?} 连续瞬态失败 {} 次，放弃：{err}",
                            job.attempts
                        );
                        give_up.push(key);
                    }
                } else {
                    // 约束冲突、磁盘满、只读库、库损坏与 JSON 错误重试也不会成功。
                    log::error!("写入数据库 {key:?} 遇到永久性错误，放弃重试：{err}");
                    give_up.push(key);
                }
            }
        }
    }
    match db.connection().execute_batch("COMMIT") {
        Ok(()) => {
            stats.writes.fetch_add(writes, Ordering::Relaxed);
            stats.bytes.fetch_add(bytes, Ordering::Relaxed);
            // 提交成功才移除已落盘的任务，并推进内存快照。
            for key in applied {
                if let Some(job) = pending.remove(&key)
                    && let Some(on_commit) = job.on_commit
                {
                    on_commit();
                }
            }
        }
        Err(err) => {
            let _ = db.connection().execute_batch("ROLLBACK");
            // 整批回滚，`applied` 里的任务同样没有落盘，按错误类型决定保留重试或丢弃。
            if is_transient_sqlite_error(&err) {
                // 提交持续被锁也要计入重试上限，否则会永久退避重试。
                log::warn!("数据库事务提交失败，已回滚并保留队列重试：{err}");
                let _ = count_transient_failure(pending, "事务提交");
            } else {
                log::error!(
                    "数据库事务提交遇到永久性错误，已回滚并丢弃本批 {} 项写入：{err}",
                    pending.len()
                );
                pending.clear();
            }
        }
    }
    // 永久失败或超限的任务不推进内存快照，直接从队列移除，避免无限重试。
    for key in give_up {
        pending.remove(&key);
    }
    // 还有没成功的任务就让调用方退避重试。
    !pending.is_empty()
}

/// 清表、裁剪类任务必须先于增量写入执行。
fn db_key_phase(key: &DbKey) -> u8 {
    match key {
        DbKey::CoverIndexClear | DbKey::PruneAnalysis => 0,
        _ => 1,
    }
}

fn remove_at(root: Option<&Path>, file: &'static str) {
    let Some(path) = path_for(root, file) else {
        return;
    };
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => log::warn!("删除 {file} 失败：{err}"),
    }
}

fn render_pretty<T: Serialize>(value: &T) -> serde_json::Result<String> {
    serde_json::to_string_pretty(value)
}

fn render_compact<T: Serialize>(value: &T) -> serde_json::Result<String> {
    serde_json::to_string(value)
}

/// 删除一个文件，不存在视为成功。失败只记日志。
pub fn remove_lossy(file: &'static str) {
    writer().remove(file);
}

/// 数据目录下的文件；测试用 `root` 覆盖，生产回落到 [`data_dir`]。
fn path_for(root: Option<&Path>, file: &str) -> Option<PathBuf> {
    match root {
        Some(root) => Some(root.join(file)),
        None => path_of(file),
    }
}

fn db_path_for(root: Option<&Path>) -> Option<PathBuf> {
    match root {
        Some(root) => Some(root.join(store::DB_FILE)),
        None => store::db_path(),
    }
}

#[cfg(test)]
mod tests;
