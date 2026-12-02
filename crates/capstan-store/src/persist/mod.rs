//! JSON 持久化层，找数据目录 → 读文件 → 读不懂退默认 → 建目录 → 写临时文件 → rename 覆盖。
//! 数据目录只读、文件被外部改坏都只记日志，不阻塞启动。

mod error;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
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

pub use error::PersistError;

const APP_DIR: &str = "Capstan";
/// 改名前的老目录。里面是用户唯一的曲库索引与设置，首次启动时整体迁移过来。
const LEGACY_DIR: &str = "Lyre";

/// 后台写线程合并连续写入的窗口。UI 线程只入队，磁盘延迟不进入输入路径。
const COALESCE_WINDOW: Duration = Duration::from_millis(150);
/// 退出前等待后台刷盘的耐心上限；正常情况下一个 rename 就结束。
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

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
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let tmp = path.with_file_name(format!("{}.tmp", name.to_string_lossy()));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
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
/// 值交给后台写线程，调用线程不序列化也不碰磁盘。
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

static WRITER: OnceLock<Writer> = OnceLock::new();

fn writer() -> &'static Writer {
    WRITER.get_or_init(|| Writer::start(None))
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
}

/// 持久化句柄：数据目录与写线程都由装配层创建后注入，不再依赖进程级单例。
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
            Ok(_) => {}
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

    /// 分析 worker / 启动恢复共用的批量读取。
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
        match store::Store::open(&self.db_path()) {
            Ok(store) => {
                if let Err(err) =
                    store::cover_index_record_in(store.connection(), id, modified, size, hash)
                {
                    log::warn!("写入封面索引失败：{err}");
                }
            }
            Err(err) => log::warn!("打开数据库写入封面索引失败：{err}"),
        }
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
}

type DbTask = Box<dyn FnOnce(&Connection) -> Result<usize, StoreError> + Send>;

struct DbJob {
    key: DbKey,
    apply: DbTask,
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
        if let Err(err) = spawned {
            log::error!("持久化线程启动失败，改用同步写入：{err}");
            return Self {
                tx: None,
                root,
                stats,
                library_cache: Arc::new(Mutex::new(None)),
            };
        }
        Self {
            tx: Some(tx),
            root,
            stats,
            library_cache: Arc::new(Mutex::new(None)),
        }
    }

    /// 曲库快照入 SQLite。写线程保留上一份快照，只对变化、新增与删除的曲目落库。
    fn save_library(&self, tracks: Arc<Vec<Track>>, import_seq: Vec<TrackId>) {
        let cache = Arc::clone(&self.library_cache);
        self.enqueue_db(
            DbKey::Tracks,
            Box::new(move |conn| {
                let mut previous = cache.lock().unwrap_or_else(PoisonError::into_inner);
                let result = match previous.as_ref() {
                    // 首次写入（本次运行还没写过曲库）走完整路径：它本身会与库内行比对，未变则不写。
                    None => store::write_tracks(conn, &tracks, &import_seq),
                    Some((old_tracks, old_seq)) => {
                        let (upserts, deletes) =
                            track_delta(old_tracks, old_seq, &tracks, &import_seq);
                        store::write_track_delta(conn, &upserts, &deletes)
                    }
                };
                if result.is_ok() {
                    *previous = Some((Arc::clone(&tracks), import_seq));
                }
                result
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
        let job = DbJob { key, apply };
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::Db(job));
        } else {
            let Some(path) = db_path_for(self.root.as_deref()) else {
                log::warn!("没有可用的数据目录，数据库写入被丢弃");
                return;
            };
            match store::Store::open(&path) {
                Ok(store) => match (job.apply)(store.connection()) {
                    Ok(bytes) => {
                        self.stats.writes.fetch_add(1, Ordering::Relaxed);
                        self.stats.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
                    }
                    Err(err) => log::warn!("写入数据库失败：{err}"),
                },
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

/// 后台单写线程。JSON 按文件、SQLite 按逻辑键合并，窗口结束统一落盘。
fn run_writer(rx: &Receiver<Command>, root: Option<&Path>, stats: &Stats) {
    let mut pending: HashMap<&'static str, SaveJob> = HashMap::new();
    let mut pending_db: HashMap<DbKey, DbJob> = HashMap::new();
    let mut db: Option<store::Store> = None;

    'writer: loop {
        let Ok(first) = rx.recv() else {
            apply_pending(&mut pending, root, stats);
            apply_pending_db(&mut db, root, &mut pending_db, stats);
            return;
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
                continue;
            }
            Command::Flush(done) => {
                apply_pending(&mut pending, root, stats);
                apply_pending_db(&mut db, root, &mut pending_db, stats);
                let _ = done.send(());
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
                    apply_pending_db(&mut db, root, &mut pending_db, stats);
                    let _ = done.send(());
                    continue 'writer;
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    apply_pending(&mut pending, root, stats);
                    apply_pending_db(&mut db, root, &mut pending_db, stats);
                    return;
                }
            }
        }
        apply_pending(&mut pending, root, stats);
        apply_pending_db(&mut db, root, &mut pending_db, stats);
    }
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

fn apply_pending_db(
    slot: &mut Option<store::Store>,
    root: Option<&Path>,
    pending: &mut HashMap<DbKey, DbJob>,
    stats: &Stats,
) {
    if pending.is_empty() {
        return;
    }
    if slot.is_none() {
        let Some(path) = db_path_for(root) else {
            log::warn!("没有可用的数据目录，数据库写入被丢弃");
            pending.clear();
            return;
        };
        match store::Store::open(&path) {
            Ok(store) => *slot = Some(store),
            Err(err) => {
                log::warn!("打开数据库失败，本次数据库写入被丢弃：{err}");
                pending.clear();
                return;
            }
        }
    }
    let Some(db) = slot.as_ref() else {
        return;
    };
    if let Err(err) = db.connection().execute_batch("BEGIN IMMEDIATE") {
        log::warn!("数据库事务开启失败：{err}");
        pending.clear();
        return;
    }

    let mut writes = 0u64;
    let mut bytes = 0u64;
    for (key, job) in pending.drain() {
        match (job.apply)(db.connection()) {
            Ok(size) => {
                writes += 1;
                bytes += size as u64;
            }
            Err(err) => log::warn!("写入数据库 {key:?} 失败：{err}"),
        }
    }
    if let Err(err) = db.connection().execute_batch("COMMIT") {
        log::warn!("数据库事务提交失败，已回滚：{err}");
        let _ = db.connection().execute_batch("ROLLBACK");
    } else {
        stats.writes.fetch_add(writes, Ordering::Relaxed);
        stats.bytes.fetch_add(bytes, Ordering::Relaxed);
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
mod tests {
    use super::{PersistError, load_or_default, render_compact, render_pretty, write_atomic};
    use std::path::Path;

    /// Windows 的 `rename` 必须能覆盖已存在的目标，否则第二次保存直接写不进去。
    #[test]
    fn write_atomic_replaces_existing_and_leaves_no_temp() {
        let dir = temp_dir("atomic");
        let path = dir.join("state.json");

        write_atomic(&path, "{\"a\":1}").unwrap();
        write_atomic(&path, "{\"a\":2}").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"a\":2}");
        assert!(
            !dir.join("state.json.tmp").exists(),
            "临时文件没被 rename 收走"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 两个渲染器不能接反。小文件靠缩进可 diff，`library.json` 靠紧凑控制体积。
    /// 句柄必须只作用于自己的根目录，测试可以完全不碰真实用户数据。
    #[test]
    fn a_handle_is_bound_to_its_own_root() {
        use super::PersistenceHandle;
        use capstan_core::TrackId;

        let dir = temp_dir("handle-root");
        let handle = PersistenceHandle::open(dir.clone()).expect("建立句柄");
        handle.init();
        handle.save_likes(vec![TrackId(1), TrackId(2)]);
        handle.flush();

        let boot = handle.load_bootstrap();
        assert_eq!(boot.likes, vec![TrackId(1), TrackId(2)]);
        assert!(handle.db_path().is_file(), "数据应落在句柄自己的根目录");

        drop(handle);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pretty_is_indented_and_compact_is_not() {
        let value = vec![1, 2];
        assert_eq!(
            render_pretty(&value).unwrap(),
            "[\n  1,\n  2\n]",
            "pretty 要带缩进"
        );
        assert_eq!(
            render_compact(&value).unwrap(),
            "[1,2]",
            "compact 不该有空白"
        );
    }

    /// 无文件名的路径要在写之前拒绝，否则会写出一个叫 `.tmp` 的文件。
    #[test]
    fn write_atomic_rejects_a_nameless_path() {
        assert!(write_atomic(Path::new(""), "x").is_err());
    }

    /// 坏内容要能被识别成 JSON 错误，而不是被当成 IO 故障。两者的处置方式不同。
    #[test]
    fn corrupt_content_is_reported_as_a_json_error() {
        let parsed: Result<Vec<u32>, _> = serde_json::from_str("这不是 JSON");
        let err = PersistError::from(parsed.unwrap_err());

        assert!(matches!(err, PersistError::Json(_)), "应为 Json：{err}");
    }

    /// 读一个不存在的文件必须静默退默认值而不是 panic，首次启动走的就是这条路径。
    #[test]
    fn a_missing_file_falls_back_to_default() {
        let value: Vec<u32> = load_or_default("mp-next-probe-does-not-exist.json");
        assert!(value.is_empty());
    }

    /// 连续保存同一个文件只落最后一次，删除一首后连续编辑不该把整库重写多遍。
    #[test]
    fn consecutive_saves_to_one_file_are_coalesced() {
        use super::{Writer, render_compact};
        use std::sync::atomic::Ordering;

        let dir = temp_dir("coalesce");
        let writer = Writer::start(Some(dir.clone()));
        for n in 0..5u32 {
            writer.enqueue_save("state.json", vec![n], render_compact);
        }
        writer.flush();

        assert_eq!(
            std::fs::read_to_string(dir.join("state.json")).unwrap(),
            "[4]",
            "合并后落盘的应当是最后一份"
        );
        assert_eq!(
            writer.stats.writes.load(Ordering::Relaxed),
            1,
            "五次入队只该真正写一次"
        );
        assert_eq!(
            writer.stats.bytes.load(Ordering::Relaxed),
            3,
            "字节统计要数真正写出去的 JSON"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn different_files_are_all_written() {
        use super::{Writer, render_compact};
        use std::sync::atomic::Ordering;

        let dir = temp_dir("two-files");
        let writer = Writer::start(Some(dir.clone()));
        writer.enqueue_save("a.json", vec![1u32], render_compact);
        writer.enqueue_save("b.json", vec![2u32], render_compact);
        writer.flush();

        assert_eq!(std::fs::read_to_string(dir.join("a.json")).unwrap(), "[1]");
        assert_eq!(std::fs::read_to_string(dir.join("b.json")).unwrap(), "[2]");
        assert_eq!(writer.stats.writes.load(Ordering::Relaxed), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 删文件与保存同一文件时以最后的动作为准，关掉续播后不能又被一次保存复活。
    #[test]
    fn a_later_remove_cancels_a_pending_save() {
        use super::{Writer, render_compact};

        let dir = temp_dir("save-remove");
        let writer = Writer::start(Some(dir.clone()));
        writer.enqueue_save("resume.json", vec![1u32], render_compact);
        writer.remove("resume.json");
        writer.flush();

        assert!(
            !dir.join("resume.json").exists(),
            "后到的删除必须压过先到的保存"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 各份 store 的载荷形状一变，老用户手上的文件就读不回来了。
    #[test]
    fn seven_store_payload_shapes_stay_unchanged() {
        use capstan_core::{CollectionId, Collections, TrackId};

        // `TrackId` 是单字段元组结构体，落盘为裸数字。
        let ids = vec![TrackId(1), TrackId(999)];
        assert_eq!(render_pretty(&ids).unwrap(), "[\n  1,\n  999\n]");
        assert_eq!(render_compact(&ids).unwrap(), "[1,999]");

        let names = vec!["A".to_owned(), "B".to_owned()];
        assert_eq!(render_pretty(&names).unwrap(), "[\n  \"A\",\n  \"B\"\n]");

        // `next` 不能丢，否则重启后新歌单会复用旧 id。
        let mut collections = Collections::default();
        let first = collections.create("深夜写歌").expect("建一个").id;
        assert_eq!(first, CollectionId(0));
        assert!(render_pretty(&collections).unwrap().contains("\"next\": 1"));
        assert!(render_compact(&collections).unwrap().contains("\"next\":1"));

        // 条目可能上千，`library.json` 用紧凑排版。
        let tracks: Vec<capstan_core::Track> = Vec::new();
        assert_eq!(render_compact(&tracks).unwrap(), "[]");
        assert!(
            !render_compact(&ids).unwrap().contains('\n'),
            "紧凑排版不该有换行"
        );
    }

    /// 改名后老目录必须整体接管，否则用户的曲库等于被清空。
    #[test]
    fn legacy_data_dir_is_adopted_with_nested_files() {
        let dir = temp_dir("legacy");
        let old = dir.join("Lyre");
        let new = dir.join("Capstan");
        std::fs::create_dir_all(old.join("logs")).unwrap();
        std::fs::write(old.join("settings.json"), "{}").unwrap();
        std::fs::write(old.join("logs").join("app.log"), "x").unwrap();

        super::adopt_legacy(&old, &new);

        assert!(new.join("settings.json").exists(), "设置没搬过来");
        assert!(new.join("logs").join("app.log").exists(), "子目录没搬过来");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 新目录已经在用时不能再把老目录并进去，否则两份 library.json 会互相覆盖。
    #[test]
    fn adopt_legacy_never_merges_into_an_existing_dir() {
        let dir = temp_dir("legacy-busy");
        let old = dir.join("Lyre");
        let new = dir.join("Capstan");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("library.json"), "old").unwrap();
        std::fs::write(new.join("library.json"), "new").unwrap();

        super::adopt_legacy(&old, &new);

        assert_eq!(
            std::fs::read_to_string(new.join("library.json")).unwrap(),
            "new",
            "新目录的内容被老目录盖掉了"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mp-next-persist-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
