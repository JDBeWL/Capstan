//! SQLite 持久化。曲库、分析缓存、收藏、关注、最近播放与自建歌单都放在一个库里。
//! 写入由 [`crate::persist`] 的单写线程统一执行，读侧另开只读连接，渲染路径不碰 SQL；
//! 曲库按 id 增量 upsert，分析结果按曲目单行覆盖，设置与队列等小文件仍走 JSON。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use capstan_analysis::{ANALYSIS_VERSION, TrackAnalysis};
use capstan_core::{Collections, FileStamp, Track, TrackId};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use crate::persist;

pub const DB_FILE: &str = "capstan.db";
/// 库结构版本。v3 增加 `album_artist` / `disc_no` / `year` 三列，
/// 用于社团隔离与多碟排序；旧库在 `Store::open` 里原地补列并回填。
const SCHEMA_VERSION: i64 = 3;
/// 等锁上限。必须小于 [`crate::persist`] 的刷盘超时，否则退出前一次等锁就会
/// 耗尽刷盘预算，让明明能落盘的写入被放弃。
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS tracks (
    id          INTEGER PRIMARY KEY NOT NULL,
    path        TEXT NOT NULL UNIQUE,
    import_seq  INTEGER NOT NULL,
    payload     TEXT NOT NULL,
    source_kind TEXT NOT NULL DEFAULT 'local',
    source_url  TEXT,
    is_live     INTEGER NOT NULL DEFAULT 0,
    title       TEXT NOT NULL DEFAULT '',
    artist      TEXT,
    album       TEXT,
    duration_ms INTEGER,
    stamp_mtime INTEGER,
    stamp_size  INTEGER,
    bpm_tag     REAL,
    album_artist TEXT,
    disc_no     INTEGER,
    year        INTEGER
);
CREATE TABLE IF NOT EXISTS analysis_summary (
    track_id     INTEGER PRIMARY KEY NOT NULL,
    version      INTEGER NOT NULL,
    bpm          REAL NOT NULL,
    key_tonic    INTEGER,
    key_mode     INTEGER,
    loudness_lufs REAL,
    stamp_mtime  INTEGER,
    stamp_size   INTEGER
);
CREATE TABLE IF NOT EXISTS analysis_detail (
    track_id INTEGER PRIMARY KEY NOT NULL,
    payload  TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS likes (
    track_id INTEGER PRIMARY KEY NOT NULL
);
CREATE TABLE IF NOT EXISTS follows (
    name TEXT PRIMARY KEY NOT NULL
);
CREATE TABLE IF NOT EXISTS recents (
    track_id INTEGER PRIMARY KEY NOT NULL,
    position INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS collections (
    id      INTEGER PRIMARY KEY CHECK (id = 1),
    payload TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS cover_index (
    track_id INTEGER PRIMARY KEY NOT NULL,
    modified INTEGER,
    size     INTEGER,
    hash     INTEGER NOT NULL
);
";

const INDEXES: &str = r"
CREATE INDEX IF NOT EXISTS tracks_import_seq_idx ON tracks(import_seq);
CREATE INDEX IF NOT EXISTS tracks_artist_idx ON tracks(artist);
CREATE INDEX IF NOT EXISTS tracks_album_idx ON tracks(album);
CREATE INDEX IF NOT EXISTS tracks_album_artist_idx ON tracks(album_artist);
CREATE INDEX IF NOT EXISTS recents_position_idx ON recents(position);
";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("SQLite 操作失败：{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("JSON 处理失败：{0}")]
    Json(#[from] serde_json::Error),
    #[error("创建数据目录 {} 失败：{source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("数据库版本 {found} 与当前版本 {expected} 不匹配")]
    SchemaVersion { found: i64, expected: i64 },
}

/// 数据目录下的数据库路径。没有可用数据目录时返回 `None`。
pub fn db_path() -> Option<PathBuf> {
    persist::data_dir().map(|dir| dir.join(DB_FILE))
}

/// 启动时建库、建表并设置 WAL。失败只记日志，界面继续以内存状态运行。
pub fn init() {
    let Some(path) = db_path() else {
        return;
    };
    match Store::open(&path) {
        Ok(_) => {}
        Err(err) => log::warn!("初始化 SQLite 曲库失败（本次运行不落盘）：{err}"),
    }
}

/// 启动时一次读事务取回的整库状态。避免在 UI 线程连续开关多个连接。
#[derive(Debug, Default)]
pub struct Bootstrap {
    pub tracks: Vec<Track>,
    pub likes: Vec<TrackId>,
    pub follows: Vec<String>,
    pub recents: Vec<TrackId>,
    pub collections: Collections,
}

/// 写线程用的连接。建表、WAL 与 schema 版本检查都在这里完成。
pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| StoreError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // WAL 让后台写与只读连接并行；NORMAL 在掉电时最多丢最后一个事务，
        // 对「重新导入即可恢复」的曲库缓存足够，比 FULL 少一次 fsync。
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        // 高版本库可能含当前代码不认识的约束或列，继续写会把新结构降级覆盖。
        if found > SCHEMA_VERSION {
            return Err(StoreError::SchemaVersion {
                found,
                expected: SCHEMA_VERSION,
            });
        }
        conn.execute_batch(SCHEMA)?;

        // 旧库可能缺少后加的结构化列；先补列，再建依赖这些列的索引。
        // 只有真正补了列才会回填，重复 `open` 不再触发全表重写。
        ensure_track_columns(&conn)?;
        conn.execute_batch(INDEXES)?;
        migrate_legacy_analysis(&conn)?;
        if found < SCHEMA_VERSION {
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        Ok(Self { conn })
    }

    /// 只读查询连接。用读写句柄打开后再设 `query_only`。WAL 库的读者需要能创建、映射
    /// `-shm`，严格只读句柄在最后一个写连接退出后可能读不到任何东西。
    pub fn open_read(path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update(None, "query_only", true)?;
        Ok(Self { conn })
    }

    pub fn load_tracks(&self) -> Result<Vec<Track>, StoreError> {
        read_tracks(&self.conn)
    }

    pub fn load_likes(&self) -> Result<Vec<TrackId>, StoreError> {
        read_likes(&self.conn)
    }

    pub fn load_follows(&self) -> Result<Vec<String>, StoreError> {
        read_follows(&self.conn)
    }

    pub fn load_recents(&self) -> Result<Vec<TrackId>, StoreError> {
        read_recents(&self.conn)
    }

    pub fn load_collections(&self) -> Result<Collections, StoreError> {
        read_collections(&self.conn)
    }

    /// 一次只读事务取回启动所需的所有表，保证各表来自同一快照。
    pub fn load_bootstrap(&self) -> Result<Bootstrap, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let bootstrap = Bootstrap {
            tracks: read_tracks(&tx)?,
            likes: read_likes(&tx)?,
            follows: read_follows(&tx)?,
            recents: read_recents(&tx)?,
            collections: read_collections(&tx)?,
        };
        tx.commit()?;
        Ok(bootstrap)
    }

    /// 按 id 取一条分析结果，并校验算法版本与文件指纹。
    pub fn load_analysis(&self, id: TrackId, stamp: FileStamp) -> Option<TrackAnalysis> {
        let payload: Option<String> = self
            .conn
            .query_row(
                "SELECT d.payload FROM analysis_summary s
                 JOIN analysis_detail d ON d.track_id = s.track_id
                 WHERE s.track_id = ?1",
                [id_to_sql(id)],
                |row| row.get(0),
            )
            .optional()
            .ok()?;
        let analysis: TrackAnalysis = serde_json::from_str(&payload?).ok()?;
        if analysis.version != ANALYSIS_VERSION || !analysis.stamp.matches(&stamp) {
            return None;
        }
        Some(analysis)
    }

    /// 启动时一次取回所有仍匹配当前曲库的分析结果。不认识的曲目只读 payload 不解析。
    pub fn load_analysis_batch(
        &self,
        tracks: &[(TrackId, FileStamp)],
    ) -> Result<Vec<(TrackId, Arc<TrackAnalysis>)>, StoreError> {
        let known: HashMap<TrackId, FileStamp> = tracks.iter().copied().collect();
        let mut stmt = self.conn.prepare(
            "SELECT s.track_id, d.payload FROM analysis_summary s
             JOIN analysis_detail d ON d.track_id = s.track_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut loaded = Vec::new();
        for row in rows {
            let (raw_id, payload) = row?;
            let id = id_from_sql(raw_id);
            let Some(&stamp) = known.get(&id) else {
                continue;
            };
            let Ok(analysis) = serde_json::from_str::<TrackAnalysis>(&payload) else {
                continue;
            };
            if analysis.version == ANALYSIS_VERSION && analysis.stamp.matches(&stamp) {
                loaded.push((id, Arc::new(analysis)));
            }
        }
        Ok(loaded)
    }

    /// 测试与小批量直接使用；写线程会自己开事务并调用 `write_*`。
    pub fn replace_tracks(
        &mut self,
        tracks: &[Track],
        import_seq: &[TrackId],
    ) -> Result<usize, StoreError> {
        let tx = self.conn.transaction()?;
        let bytes = write_tracks(&tx, tracks, import_seq)?;
        tx.commit()?;
        Ok(bytes)
    }

    pub fn replace_likes(&mut self, ids: &[TrackId]) -> Result<usize, StoreError> {
        let tx = self.conn.transaction()?;
        let bytes = write_likes(&tx, ids)?;
        tx.commit()?;
        Ok(bytes)
    }

    pub fn replace_follows(&mut self, names: &[String]) -> Result<usize, StoreError> {
        let tx = self.conn.transaction()?;
        let bytes = write_follows(&tx, names)?;
        tx.commit()?;
        Ok(bytes)
    }

    pub fn replace_recents(&mut self, ids: &[TrackId]) -> Result<usize, StoreError> {
        let tx = self.conn.transaction()?;
        let bytes = write_recents(&tx, ids)?;
        tx.commit()?;
        Ok(bytes)
    }

    pub fn replace_collections(&mut self, collections: &Collections) -> Result<usize, StoreError> {
        let tx = self.conn.transaction()?;
        let bytes = write_collections(&tx, collections)?;
        tx.commit()?;
        Ok(bytes)
    }

    pub fn replace_analysis(
        &mut self,
        id: TrackId,
        analysis: &TrackAnalysis,
    ) -> Result<usize, StoreError> {
        let tx = self.conn.transaction()?;
        let bytes = write_analysis(&tx, id, analysis)?;
        tx.commit()?;
        Ok(bytes)
    }

    /// 启动维护时删掉没有对应曲目的封面索引与分析行。曲库为空时只清理无主的
    /// `analysis_detail`，避免把整张表当成孤儿误删。
    pub fn prune_orphans(&self) -> Result<usize, StoreError> {
        prune_orphan_rows(&self.conn)
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }
}

/// 打开一个只读分析缓存连接，供分析 worker 在整条生命周期里复用。
pub fn open_reader() -> Option<Store> {
    let path = db_path()?;
    if !path.is_file() {
        return None;
    }
    match Store::open_read(&path) {
        Ok(store) => Some(store),
        Err(err) => {
            log::warn!("打开 SQLite 只读连接失败：{err}");
            None
        }
    }
}

fn read_tracks(conn: &Connection) -> Result<Vec<Track>, StoreError> {
    let mut stmt = conn.prepare("SELECT payload FROM tracks ORDER BY import_seq, id")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut tracks = Vec::new();
    for row in rows {
        let text = row?;
        match serde_json::from_str(&text) {
            Ok(track) => tracks.push(track),
            Err(err) => log::warn!("跳过损坏的曲库条目：{err}"),
        }
    }
    Ok(tracks)
}

fn read_likes(conn: &Connection) -> Result<Vec<TrackId>, StoreError> {
    let mut stmt = conn.prepare("SELECT track_id FROM likes ORDER BY track_id")?;
    let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(id_from_sql(row?));
    }
    Ok(ids)
}

fn read_follows(conn: &Connection) -> Result<Vec<String>, StoreError> {
    let mut stmt = conn.prepare("SELECT name FROM follows ORDER BY name")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut names = Vec::new();
    for row in rows {
        names.push(row?);
    }
    Ok(names)
}

fn read_recents(conn: &Connection) -> Result<Vec<TrackId>, StoreError> {
    let mut stmt = conn.prepare("SELECT track_id FROM recents ORDER BY position")?;
    let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(id_from_sql(row?));
    }
    Ok(ids)
}

fn read_collections(conn: &Connection) -> Result<Collections, StoreError> {
    let payload: Option<String> = conn
        .query_row("SELECT payload FROM collections WHERE id = 1", [], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(payload) = payload else {
        return Ok(Collections::default());
    };
    match serde_json::from_str(&payload) {
        Ok(collections) => Ok(collections),
        Err(err) => {
            log::warn!("跳过损坏的歌单快照，回退为空歌单以保留其余曲库数据：{err}");
            Ok(Collections::default())
        }
    }
}

/// 启动时一次读事务加载曲库、收藏、关注、最近播放与歌单。
pub fn load_bootstrap() -> Bootstrap {
    let Some(path) = db_path() else {
        return Bootstrap::default();
    };
    if !path.is_file() {
        return Bootstrap::default();
    }
    match Store::open_read(&path).and_then(|store| store.load_bootstrap()) {
        Ok(bootstrap) => bootstrap,
        Err(err) => {
            log::warn!("读取 SQLite 启动快照失败：{err}");
            Bootstrap::default()
        }
    }
}

pub fn load_tracks() -> Vec<Track> {
    read_store("曲库")
        .and_then(|store| match store.load_tracks() {
            Ok(tracks) => Some(tracks),
            Err(err) => {
                log::warn!("读取 SQLite 曲库失败：{err}");
                None
            }
        })
        .unwrap_or_default()
}

pub fn load_likes() -> Vec<TrackId> {
    read_store("喜欢")
        .and_then(|store| match store.load_likes() {
            Ok(ids) => Some(ids),
            Err(err) => {
                log::warn!("读取 SQLite 喜欢失败：{err}");
                None
            }
        })
        .unwrap_or_default()
}

pub fn load_follows() -> Vec<String> {
    read_store("关注")
        .and_then(|store| match store.load_follows() {
            Ok(names) => Some(names),
            Err(err) => {
                log::warn!("读取 SQLite 关注失败：{err}");
                None
            }
        })
        .unwrap_or_default()
}

pub fn load_recents() -> Vec<TrackId> {
    read_store("最近播放")
        .and_then(|store| match store.load_recents() {
            Ok(ids) => Some(ids),
            Err(err) => {
                log::warn!("读取 SQLite 最近播放失败：{err}");
                None
            }
        })
        .unwrap_or_default()
}

pub fn load_collections() -> Collections {
    read_store("歌单")
        .and_then(|store| match store.load_collections() {
            Ok(collections) => Some(collections),
            Err(err) => {
                log::warn!("读取 SQLite 歌单失败：{err}");
                None
            }
        })
        .unwrap_or_default()
}

pub fn load_analysis_batch(tracks: &[(TrackId, FileStamp)]) -> Vec<(TrackId, Arc<TrackAnalysis>)> {
    read_store("分析缓存")
        .and_then(|store| match store.load_analysis_batch(tracks) {
            Ok(loaded) => Some(loaded),
            Err(err) => {
                log::warn!("读取 SQLite 分析缓存失败：{err}");
                None
            }
        })
        .unwrap_or_default()
}

fn read_store(what: &str) -> Option<Store> {
    let path = db_path()?;
    if !path.is_file() {
        return None;
    }
    match Store::open_read(&path) {
        Ok(store) => Some(store),
        Err(err) => {
            log::warn!("打开 SQLite（{what}）失败：{err}");
            None
        }
    }
}

/// 曲目结构化列。JSON 仍保留为完整事实源，这些列供过滤与轻量读取。
struct TrackColumns {
    title: String,
    artist: Option<String>,
    album: Option<String>,
    duration_ms: Option<i64>,
    stamp_mtime: Option<i64>,
    stamp_size: Option<i64>,
    bpm_tag: Option<f64>,
    source_kind: String,
    source_url: Option<String>,
    is_live: i64,
    album_artist: Option<String>,
    disc_no: Option<i64>,
    year: Option<i64>,
}

fn track_columns(track: &Track) -> TrackColumns {
    TrackColumns {
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: track.album.clone(),
        duration_ms: track
            .duration
            .and_then(|duration| i64::try_from(duration.as_millis()).ok()),
        stamp_mtime: track
            .stamp
            .modified
            .and_then(|value| i64::try_from(value).ok()),
        stamp_size: track.stamp.size.and_then(|value| i64::try_from(value).ok()),
        bpm_tag: track.bpm_tag.map(f64::from),
        source_kind: if track.is_remote() { "remote" } else { "local" }.to_owned(),
        source_url: track.stream_url().map(str::to_owned),
        is_live: i64::from(track.is_live()),
        album_artist: track.album_artist.clone(),
        disc_no: track.disc_no.map(i64::from),
        year: track.year.map(i64::from),
    }
}

/// 旧的单表分析缓存拆成 summary + detail。只在测试库上跑一次，之后删除旧表。
/// 整段包在事务里，中途失败时旧表与半截写入一起回滚，下次启动还能重来。
fn migrate_legacy_analysis(conn: &Connection) -> Result<(), StoreError> {
    let exists: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'analysis'",
        [],
        |row| row.get(0),
    )?;
    if exists == 0 {
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| -> Result<(), StoreError> {
        let mut rows: Vec<(i64, String)> = Vec::new();
        {
            let mut stmt = conn.prepare("SELECT track_id, payload FROM analysis")?;
            let iter = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in iter {
                rows.push(row?);
            }
        }
        for (raw_id, payload) in rows {
            let Ok(analysis) = serde_json::from_str::<TrackAnalysis>(&payload) else {
                continue;
            };
            write_analysis(conn, id_from_sql(raw_id), &analysis)?;
        }
        conn.execute("DROP TABLE analysis", [])?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            Ok(())
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

/// 只写入变化、新增的曲目行与删除行。调用方已开启事务。
mod write;
pub(crate) use write::*;

#[cfg(test)]
mod tests;
