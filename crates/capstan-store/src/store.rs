//! SQLite 持久化。曲库、分析缓存、收藏、关注、最近播放与自建歌单都放在一个库里。
//!
//! 写入由 [`crate::persist`] 的单写线程统一执行，读侧另开只读连接，渲染路径不碰 SQL。
//! 曲库按 id 做增量 upsert，只有内容或导入序号真的变了才写；分析结果按曲目单行覆盖。
//! 设置、续播、队列等小文件仍走 JSON，不值得为它们引入表结构。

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
/// 尚未发布，当前结构即首版。以后真正发版时再从这里开始递增。
const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS tracks (
    id          INTEGER PRIMARY KEY NOT NULL,
    path        TEXT NOT NULL UNIQUE,
    import_seq  INTEGER NOT NULL,
    payload     TEXT NOT NULL,
    title       TEXT NOT NULL DEFAULT '',
    artist      TEXT,
    album       TEXT,
    duration_ms INTEGER,
    stamp_mtime INTEGER,
    stamp_size  INTEGER,
    bpm_tag     REAL
);
CREATE INDEX IF NOT EXISTS tracks_import_seq_idx ON tracks(import_seq);
CREATE INDEX IF NOT EXISTS tracks_artist_idx ON tracks(artist);
CREATE INDEX IF NOT EXISTS tracks_album_idx ON tracks(album);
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
CREATE INDEX IF NOT EXISTS recents_position_idx ON recents(position);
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
        conn.busy_timeout(Duration::from_secs(5))?;
        // WAL 让后台写与只读连接并行；NORMAL 在掉电时最多丢最后一个事务，
        // 对「重新导入即可恢复」的曲库缓存足够，比 FULL 少一次 fsync。
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;

        // 尚未发版：结构以当前代码为准。旧测试库缺少新列时就地补齐，不背迁移链。
        ensure_track_columns(&conn)?;
        migrate_legacy_analysis(&conn)?;
        let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if found != 0 && found != SCHEMA_VERSION {
            log::warn!("测试库结构版本 {found} 与当前 {SCHEMA_VERSION} 不同，按当前结构继续");
        }
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(Self { conn })
    }

    /// 只读查询连接。用读写句柄打开后再设 `query_only`：WAL 库的读者需要能创建/映射
    /// `-shm`，严格只读句柄在最后一个写连接退出后可能读不到任何东西。
    pub fn open_read(path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.busy_timeout(Duration::from_secs(5))?;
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
    Ok(serde_json::from_str(&payload)?)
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
    }
}

/// 旧的单表分析缓存拆成 summary + detail。只在测试库上跑一次，之后删除旧表。
fn migrate_legacy_analysis(conn: &Connection) -> Result<(), StoreError> {
    let exists: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'analysis'",
        [],
        |row| row.get(0),
    )?;
    if exists == 0 {
        return Ok(());
    }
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
}

/// 只写入变化、新增的曲目行与删除行。调用方已开启事务。
pub(crate) fn write_track_delta(
    conn: &Connection,
    upserts: &[(Track, i64)],
    deletes: &[TrackId],
) -> Result<usize, StoreError> {
    let mut bytes = 0usize;
    if !upserts.is_empty() {
        let mut insert = conn.prepare(
            "INSERT INTO tracks
                 (id, path, import_seq, payload, title, artist, album, duration_ms, stamp_mtime, stamp_size, bpm_tag)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET
                 path = excluded.path,
                 import_seq = excluded.import_seq,
                 payload = excluded.payload,
                 title = excluded.title,
                 artist = excluded.artist,
                 album = excluded.album,
                 duration_ms = excluded.duration_ms,
                 stamp_mtime = excluded.stamp_mtime,
                 stamp_size = excluded.stamp_size,
                 bpm_tag = excluded.bpm_tag",
        )?;
        for (track, seq) in upserts {
            let payload = serde_json::to_string(track)?;
            let cols = track_columns(track);
            insert.execute(params![
                id_to_sql(track.id),
                track.path.to_string_lossy(),
                seq,
                payload,
                cols.title,
                cols.artist,
                cols.album,
                cols.duration_ms,
                cols.stamp_mtime,
                cols.stamp_size,
                cols.bpm_tag
            ])?;
            bytes += payload.len();
        }
    }
    if !deletes.is_empty() {
        let mut delete = conn.prepare("DELETE FROM tracks WHERE id = ?1")?;
        for id in deletes {
            delete.execute([id_to_sql(*id)])?;
        }
    }
    Ok(bytes)
}

/// 尚未发版：旧测试库缺少结构化列时就地补齐，并从 JSON 回填。
fn ensure_track_columns(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| {
        let mut names = HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(tracks)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            for row in rows {
                names.insert(row?);
            }
        }
        let columns = [
            ("title", "title TEXT NOT NULL DEFAULT ''"),
            ("artist", "artist TEXT"),
            ("album", "album TEXT"),
            ("duration_ms", "duration_ms INTEGER"),
            ("stamp_mtime", "stamp_mtime INTEGER"),
            ("stamp_size", "stamp_size INTEGER"),
            ("bpm_tag", "bpm_tag REAL"),
        ];
        for (name, ddl) in columns {
            if !names.contains(name) {
                conn.execute(&format!("ALTER TABLE tracks ADD COLUMN {ddl}"), [])?;
            }
        }

        let mut rows: Vec<(i64, String)> = Vec::new();
        {
            let mut stmt = conn.prepare("SELECT id, payload FROM tracks")?;
            let iter = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in iter {
                rows.push(row?);
            }
        }
        {
            let mut update = conn.prepare(
                "UPDATE tracks SET title = ?1, artist = ?2, album = ?3, duration_ms = ?4,
                     stamp_mtime = ?5, stamp_size = ?6, bpm_tag = ?7
                 WHERE id = ?8",
            )?;
            for (raw_id, payload) in rows {
                let Ok(track) = serde_json::from_str::<Track>(&payload) else {
                    continue;
                };
                let cols = track_columns(&track);
                update.execute(params![
                    cols.title,
                    cols.artist,
                    cols.album,
                    cols.duration_ms,
                    cols.stamp_mtime,
                    cols.stamp_size,
                    cols.bpm_tag,
                    raw_id
                ])?;
            }
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS tracks_artist_idx ON tracks(artist);
             CREATE INDEX IF NOT EXISTS tracks_album_idx ON tracks(album);",
        )?;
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

pub(crate) fn write_tracks(
    conn: &Connection,
    tracks: &[Track],
    import_seq: &[TrackId],
) -> Result<usize, StoreError> {
    let by_id: HashMap<TrackId, &Track> = tracks.iter().map(|track| (track.id, track)).collect();
    let mut existing: HashMap<TrackId, (i64, String)> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, import_seq, payload FROM tracks")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                id_from_sql(row.get::<_, i64>(0)?),
                (row.get::<_, i64>(1)?, row.get::<_, String>(2)?),
            ))
        })?;
        for row in rows {
            let (id, value) = row?;
            existing.insert(id, value);
        }
    }

    let mut bytes = 0usize;
    {
        let mut insert = conn.prepare(
            "INSERT INTO tracks
                 (id, path, import_seq, payload, title, artist, album, duration_ms, stamp_mtime, stamp_size, bpm_tag)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET
                 path = excluded.path,
                 import_seq = excluded.import_seq,
                 payload = excluded.payload,
                 title = excluded.title,
                 artist = excluded.artist,
                 album = excluded.album,
                 duration_ms = excluded.duration_ms,
                 stamp_mtime = excluded.stamp_mtime,
                 stamp_size = excluded.stamp_size,
                 bpm_tag = excluded.bpm_tag",
        )?;
        for (seq, id) in import_seq.iter().enumerate() {
            let Some(track) = by_id.get(id).copied() else {
                continue;
            };
            let Ok(seq) = i64::try_from(seq) else {
                continue;
            };
            let payload = serde_json::to_string(track)?;
            if existing
                .get(id)
                .is_some_and(|(old_seq, old)| *old_seq == seq && old == &payload)
            {
                continue;
            }
            let cols = track_columns(track);
            insert.execute(params![
                id_to_sql(*id),
                track.path.to_string_lossy(),
                seq,
                payload,
                cols.title,
                cols.artist,
                cols.album,
                cols.duration_ms,
                cols.stamp_mtime,
                cols.stamp_size,
                cols.bpm_tag
            ])?;
            bytes += payload.len();
        }
    }

    let keep: HashSet<TrackId> = import_seq
        .iter()
        .copied()
        .filter(|id| by_id.contains_key(id))
        .collect();
    let mut delete = conn.prepare("DELETE FROM tracks WHERE id = ?1")?;
    for id in existing.keys() {
        if !keep.contains(id) {
            delete.execute([id_to_sql(*id)])?;
        }
    }
    Ok(bytes)
}

pub(crate) fn write_likes(conn: &Connection, ids: &[TrackId]) -> Result<usize, StoreError> {
    conn.execute("DELETE FROM likes", [])?;
    let mut insert = conn.prepare("INSERT INTO likes (track_id) VALUES (?1)")?;
    for id in ids {
        insert.execute([id_to_sql(*id)])?;
    }
    Ok(ids.len())
}

pub(crate) fn write_follows(conn: &Connection, names: &[String]) -> Result<usize, StoreError> {
    conn.execute("DELETE FROM follows", [])?;
    let mut insert = conn.prepare("INSERT INTO follows (name) VALUES (?1)")?;
    for name in names {
        insert.execute([name])?;
    }
    Ok(names.len())
}

pub(crate) fn write_recents(conn: &Connection, ids: &[TrackId]) -> Result<usize, StoreError> {
    conn.execute("DELETE FROM recents", [])?;
    let mut insert = conn.prepare("INSERT INTO recents (track_id, position) VALUES (?1, ?2)")?;
    for (position, id) in ids.iter().enumerate() {
        let Ok(position) = i64::try_from(position) else {
            continue;
        };
        insert.execute(params![id_to_sql(*id), position])?;
    }
    Ok(ids.len())
}

pub(crate) fn write_collections(
    conn: &Connection,
    collections: &Collections,
) -> Result<usize, StoreError> {
    let payload = serde_json::to_string(collections)?;
    conn.execute(
        "INSERT INTO collections (id, payload) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET payload = excluded.payload",
        [&payload],
    )?;
    Ok(payload.len())
}

pub(crate) fn write_analysis(
    conn: &Connection,
    id: TrackId,
    analysis: &TrackAnalysis,
) -> Result<usize, StoreError> {
    let payload = serde_json::to_string(analysis)?;
    let (tonic, mode) = analysis.key.map_or((None, None), |key| {
        (
            Some(i64::from(key.tonic)),
            Some(match key.mode {
                capstan_analysis::MusicalMode::Major => 0i64,
                capstan_analysis::MusicalMode::Minor => 1i64,
            }),
        )
    });
    let modified = analysis
        .stamp
        .modified
        .and_then(|value| i64::try_from(value).ok());
    let size = analysis
        .stamp
        .size
        .and_then(|value| i64::try_from(value).ok());
    conn.execute(
        "INSERT INTO analysis_summary
             (track_id, version, bpm, key_tonic, key_mode, loudness_lufs, stamp_mtime, stamp_size)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(track_id) DO UPDATE SET
             version = excluded.version,
             bpm = excluded.bpm,
             key_tonic = excluded.key_tonic,
             key_mode = excluded.key_mode,
             loudness_lufs = excluded.loudness_lufs,
             stamp_mtime = excluded.stamp_mtime,
             stamp_size = excluded.stamp_size",
        params![
            id_to_sql(id),
            analysis.version,
            f64::from(analysis.bpm),
            tonic,
            mode,
            analysis.loudness_lufs,
            modified,
            size
        ],
    )?;
    conn.execute(
        "INSERT INTO analysis_detail (track_id, payload) VALUES (?1, ?2)
         ON CONFLICT(track_id) DO UPDATE SET payload = excluded.payload",
        params![id_to_sql(id), payload],
    )?;
    Ok(payload.len())
}

pub(crate) fn prune_analysis<S: std::hash::BuildHasher>(
    conn: &Connection,
    known: &HashSet<TrackId, S>,
) -> Result<usize, StoreError> {
    let mut stmt = conn.prepare("SELECT track_id FROM analysis_summary")?;
    let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
    let stale: Vec<i64> = rows
        .filter_map(Result::ok)
        .filter(|raw| !known.contains(&id_from_sql(*raw)))
        .collect();
    drop(stmt);
    for raw in stale {
        conn.execute("DELETE FROM analysis_summary WHERE track_id = ?1", [raw])?;
        conn.execute("DELETE FROM analysis_detail WHERE track_id = ?1", [raw])?;
    }
    Ok(0)
}

/// 封面缩略图索引：按曲目指纹查内容哈希。冷启动命中时免开音频容器。
pub fn cover_index_lookup(
    track_id: TrackId,
    modified: Option<u64>,
    size: Option<u64>,
) -> Option<u64> {
    let path = db_path()?;
    if !path.is_file() {
        return None;
    }
    let store = Store::open_read(&path).ok()?;
    cover_index_lookup_in(store.connection(), track_id, modified, size).ok()?
}

/// 记录一次封面内容哈希。调用方已拿到封面字节，写失败只影响下次冷启动。
pub fn cover_index_record(track_id: TrackId, modified: Option<u64>, size: Option<u64>, hash: u64) {
    let Some(path) = db_path() else {
        return;
    };
    match Store::open(&path) {
        Ok(store) => {
            if let Err(err) =
                cover_index_record_in(store.connection(), track_id, modified, size, hash)
            {
                log::warn!("写入封面索引失败：{err}");
            }
        }
        Err(err) => log::warn!("打开数据库写入封面索引失败：{err}"),
    }
}

pub(crate) fn cover_index_lookup_in(
    conn: &Connection,
    track_id: TrackId,
    modified: Option<u64>,
    size: Option<u64>,
) -> Result<Option<u64>, StoreError> {
    let modified = modified.and_then(|value| i64::try_from(value).ok());
    let size = size.and_then(|value| i64::try_from(value).ok());
    let raw: Option<i64> = conn
        .query_row(
            "SELECT hash FROM cover_index
             WHERE track_id = ?1 AND modified IS ?2 AND size IS ?3",
            params![id_to_sql(track_id), modified, size],
            |row| row.get(0),
        )
        .optional()?;
    Ok(raw.map(|value| u64::from_ne_bytes(value.to_ne_bytes())))
}

pub(crate) fn cover_index_record_in(
    conn: &Connection,
    track_id: TrackId,
    modified: Option<u64>,
    size: Option<u64>,
    hash: u64,
) -> Result<(), StoreError> {
    let modified = modified.and_then(|value| i64::try_from(value).ok());
    let size = size.and_then(|value| i64::try_from(value).ok());
    conn.execute(
        "INSERT INTO cover_index (track_id, modified, size, hash) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(track_id) DO UPDATE SET
             modified = excluded.modified,
             size = excluded.size,
             hash = excluded.hash",
        params![
            id_to_sql(track_id),
            modified,
            size,
            i64::from_ne_bytes(hash.to_ne_bytes())
        ],
    )?;
    Ok(())
}

fn id_to_sql(id: TrackId) -> i64 {
    i64::from_ne_bytes(id.0.to_ne_bytes())
}

fn id_from_sql(raw: i64) -> TrackId {
    TrackId(u64::from_ne_bytes(raw.to_ne_bytes()))
}

#[cfg(test)]
mod tests {
    use super::{Store, id_from_sql, id_to_sql, write_track_delta};
    use capstan_analysis::TrackAnalysis;
    use capstan_core::{
        AudioInfo, CollectionId, Collections, FieldSources, FileStamp, Track, TrackId,
    };
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    #[test]
    fn bootstrap_returns_all_tables_from_one_snapshot() {
        let dir = temp_dir("bootstrap");
        let path = dir.join("test.db");
        let mut store = Store::open(&path).unwrap();
        let tracks = vec![track("/m/a.flac"), track("/m/b.mp3")];
        let ids = tracks.iter().map(|item| item.id).collect::<Vec<_>>();
        store.replace_tracks(&tracks, &ids).unwrap();
        store.replace_likes(&[tracks[0].id]).unwrap();
        store.replace_follows(&["陈屿".to_owned()]).unwrap();
        store.replace_recents(&[tracks[1].id]).unwrap();
        let mut collections = Collections::default();
        collections.create("歌单").unwrap();
        store.replace_collections(&collections).unwrap();

        let boot = store.load_bootstrap().unwrap();
        assert_eq!(boot.tracks.len(), 2);
        assert_eq!(boot.likes, vec![tracks[0].id]);
        assert_eq!(boot.follows, vec!["陈屿".to_owned()]);
        assert_eq!(boot.recents, vec![tracks[1].id]);
        assert_eq!(boot.collections, collections);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_single_track_change_writes_only_that_row() {
        let dir = temp_dir("delta");
        let path = dir.join("test.db");
        let mut store = Store::open(&path).unwrap();
        let tracks: Vec<_> = (0..10_000)
            .map(|index| track(&format!("/m/{index}.flac")))
            .collect();
        let ids: Vec<_> = tracks.iter().map(|item| item.id).collect();
        store.replace_tracks(&tracks, &ids).unwrap();

        let mut changed = tracks[5_000].clone();
        changed.title = "改过的标题".to_owned();
        let bytes =
            write_track_delta(store.connection(), &[(changed.clone(), 5_000)], &[]).unwrap();
        assert!(bytes < 2048, "万首曲库单曲改动应当小于 2 KB，实测 {bytes}");

        let loaded = store.load_tracks().unwrap();
        assert_eq!(loaded[5_000].title, "改过的标题");
        assert_eq!(loaded.len(), 10_000, "增量写入不能弄丢其他行");

        // 结构化列必须随增量写入同步更新，供后续过滤/轻量读取。
        let (title, artist, duration): (String, Option<String>, Option<i64>) = store
            .connection()
            .query_row(
                "SELECT title, artist, duration_ms FROM tracks WHERE id = ?1",
                [id_to_sql(changed.id)],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(title, "改过的标题");
        assert_eq!(artist.as_deref(), Some("歌手"));
        assert_eq!(duration, Some(200_000));

        write_track_delta(store.connection(), &[], &[tracks[7].id]).unwrap();
        assert_eq!(store.load_tracks().unwrap().len(), 9_999);

        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn track_ids_round_trip_through_sql_integers() {
        for raw in [0, 1, u64::MAX, u64::MAX / 2 + 1] {
            let id = TrackId(raw);
            assert_eq!(id_from_sql(id_to_sql(id)), id);
        }
    }

    #[test]
    fn tracks_keep_import_order_and_skip_unchanged_rows() {
        let dir = temp_dir("tracks");
        let path = dir.join("test.db");
        let mut store = Store::open(&path).unwrap();
        let tracks = vec![track("/m/a.flac"), track("/m/b.mp3")];
        let order = vec![tracks[1].id, tracks[0].id];

        store.replace_tracks(&tracks, &order).unwrap();
        let loaded = store.load_tracks().unwrap();
        assert_eq!(loaded, vec![tracks[1].clone(), tracks[0].clone()]);

        let bytes = store.replace_tracks(&tracks, &order).unwrap();
        assert_eq!(bytes, 0, "内容没变时不该重写曲目行");
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn removing_a_track_deletes_only_its_row() {
        let dir = temp_dir("remove-track");
        let path = dir.join("test.db");
        let mut store = Store::open(&path).unwrap();
        let tracks = vec![track("/m/a.flac"), track("/m/b.mp3")];
        store
            .replace_tracks(
                &tracks,
                &tracks.iter().map(|item| item.id).collect::<Vec<_>>(),
            )
            .unwrap();

        store.replace_tracks(&tracks[..1], &[tracks[0].id]).unwrap();
        let loaded = store.load_tracks().unwrap();
        assert_eq!(loaded, vec![tracks[0].clone()]);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn likes_follows_and_recents_round_trip() {
        let dir = temp_dir("sets");
        let path = dir.join("test.db");
        let mut store = Store::open(&path).unwrap();
        store.replace_likes(&[TrackId(2), TrackId(9)]).unwrap();
        store
            .replace_follows(&["陈屿".to_owned(), "低苦艾".to_owned()])
            .unwrap();
        store.replace_recents(&[TrackId(9), TrackId(2)]).unwrap();

        assert_eq!(store.load_likes().unwrap(), vec![TrackId(2), TrackId(9)]);
        assert_eq!(
            store.load_follows().unwrap(),
            vec!["低苦艾".to_owned(), "陈屿".to_owned()]
        );
        assert_eq!(store.load_recents().unwrap(), vec![TrackId(9), TrackId(2)]);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn collections_keep_the_id_counter() {
        let dir = temp_dir("collections");
        let path = dir.join("test.db");
        let mut store = Store::open(&path).unwrap();
        let mut collections = Collections::default();
        let first = collections.create("深夜写歌").expect("非空名字").id;
        collections
            .get_mut(first)
            .expect("刚建出来")
            .add(TrackId(7));

        store.replace_collections(&collections).unwrap();
        let mut loaded = store.load_collections().unwrap();
        loaded.normalize_next();
        assert_eq!(loaded, collections);
        assert_eq!(loaded.create("二").expect("非空名字").id, CollectionId(1));
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn analysis_requires_the_same_version_and_stamp() {
        let dir = temp_dir("analysis");
        let path = dir.join("test.db");
        let mut store = Store::open(&path).unwrap();
        let stamp = FileStamp {
            modified: Some(42),
            size: Some(7),
        };
        let analysis = analysis(stamp);
        store.replace_analysis(TrackId(5), &analysis).unwrap();

        assert!(store.load_analysis(TrackId(5), stamp).is_some());
        assert!(
            store
                .load_analysis(
                    TrackId(5),
                    FileStamp {
                        modified: Some(43),
                        size: Some(7),
                    }
                )
                .is_none(),
            "文件换过以后旧分析结果必须失效"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn analysis(stamp: FileStamp) -> TrackAnalysis {
        TrackAnalysis {
            version: capstan_analysis::ANALYSIS_VERSION,
            stamp,
            duration: 180.0,
            bpm: 120.0,
            bpm_confidence: 0.9,
            tempo_stability: 0.9,
            beats: Vec::new(),
            downbeat_phase: 0,
            phrase_bars: 8,
            phrase_offset_bars: 0,
            bar_energy: Vec::new(),
            bar_vocal: Vec::new(),
            beat_rms: Vec::new(),
            waveform_rgb: Vec::new(),
            loudness_lufs: -9.0,
            lead_silence: 0.0,
            tail_silence: 0.0,
            intro_end: 10.0,
            outro_start: 170.0,
            vocal_start: 20.0,
            vocal_end: 160.0,
            key: None,
        }
    }

    fn track(path: &str) -> Track {
        Track {
            id: TrackId::from_path(Path::new(path)),
            path: PathBuf::from(path),
            title: "曲名".to_owned(),
            artist: Some("歌手".to_owned()),
            album: None,
            track_no: None,
            duration: Some(Duration::from_secs(200)),
            has_cover: false,
            audio: AudioInfo::default(),
            sources: FieldSources::default(),
            stamp: FileStamp::default(),
            bpm_tag: None,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("capstan-store-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
