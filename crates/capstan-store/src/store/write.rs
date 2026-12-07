//! 曲库 SQLite 写路径：曲目增量、关联表与封面索引。

use super::*;

pub(crate) fn write_track_delta(
    conn: &Connection,
    upserts: &[(Track, i64)],
    deletes: &[TrackId],
) -> Result<usize, StoreError> {
    let mut bytes = 0usize;
    // 先删后写：`tracks.path` 有 UNIQUE 约束，同一路径换了 TrackId（远程曲目身份升级、
    // 文件改名后重新导入）时，先 upsert 会撞上旧行的 path，导致整批写入失败。
    if !deletes.is_empty() {
        let mut delete = conn.prepare("DELETE FROM tracks WHERE id = ?1")?;
        for id in deletes {
            delete.execute([id_to_sql(*id)])?;
        }
    }
    if !upserts.is_empty() {
        let mut insert = conn.prepare(
            "INSERT INTO tracks
                 (id, path, import_seq, payload, title, artist, album, duration_ms, stamp_mtime, stamp_size, bpm_tag, source_kind, source_url, is_live)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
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
                 bpm_tag = excluded.bpm_tag,
                 source_kind = excluded.source_kind,
                 source_url = excluded.source_url,
                 is_live = excluded.is_live",
        )?;
        for (track, seq) in upserts {
            let payload = serde_json::to_string(track)?;
            let cols = track_columns(track);
            insert.execute(params![
                id_to_sql(track.id),
                track.storage_key().as_ref(),
                seq,
                payload,
                cols.title,
                cols.artist,
                cols.album,
                cols.duration_ms,
                cols.stamp_mtime,
                cols.stamp_size,
                cols.bpm_tag,
                cols.source_kind,
                cols.source_url,
                cols.is_live
            ])?;
            bytes += payload.len();
        }
    }
    Ok(bytes)
}

/// 尚未发版：旧测试库缺少结构化列时就地补齐，并从 JSON 回填。
///
/// 只有真正新增了列才回填。之前每次 `Store::open` 都无条件全表反序列化并逐行
/// `UPDATE`，一次封面缓存落盘就会重写整张曲库表。
pub(crate) fn ensure_track_columns(conn: &Connection) -> Result<(), StoreError> {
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
            ("source_kind", "source_kind TEXT NOT NULL DEFAULT 'local'"),
            ("source_url", "source_url TEXT"),
            ("is_live", "is_live INTEGER NOT NULL DEFAULT 0"),
        ];
        let mut added_any = false;
        for (name, ddl) in columns {
            if !names.contains(name) {
                conn.execute(&format!("ALTER TABLE tracks ADD COLUMN {ddl}"), [])?;
                added_any = true;
            }
        }

        // 新库建表时已带全部列，或旧库已补过列：不需要读取/回写任何曲目。
        if !added_any {
            conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS tracks_artist_idx ON tracks(artist);
                 CREATE INDEX IF NOT EXISTS tracks_album_idx ON tracks(album);",
            )?;
            return Ok(());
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
                     stamp_mtime = ?5, stamp_size = ?6, bpm_tag = ?7,
                     source_kind = ?8, source_url = ?9, is_live = ?10
                 WHERE id = ?11",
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
                    cols.source_kind,
                    cols.source_url,
                    cols.is_live,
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

    // 先删除不再存在的行，再 upsert；否则同一路径换了 TrackId 时会撞上 `path` 唯一约束。
    {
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
    }

    let mut bytes = 0usize;
    {
        let mut insert = conn.prepare(
            "INSERT INTO tracks
                 (id, path, import_seq, payload, title, artist, album, duration_ms, stamp_mtime, stamp_size, bpm_tag, source_kind, source_url, is_live)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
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
                 bpm_tag = excluded.bpm_tag,
                 source_kind = excluded.source_kind,
                 source_url = excluded.source_url,
                 is_live = excluded.is_live",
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
                track.storage_key().as_ref(),
                seq,
                payload,
                cols.title,
                cols.artist,
                cols.album,
                cols.duration_ms,
                cols.stamp_mtime,
                cols.stamp_size,
                cols.bpm_tag,
                cols.source_kind,
                cols.source_url,
                cols.is_live
            ])?;
            bytes += payload.len();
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
#[allow(dead_code)]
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
#[allow(dead_code)]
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

/// 封面索引的一行：曲目、修改时间、文件大小与内容哈希。
pub(crate) type CoverIndexRow = (TrackId, Option<u64>, Option<u64>, u64);

pub(crate) fn cover_index_load_all_in(conn: &Connection) -> Result<Vec<CoverIndexRow>, StoreError> {
    let mut statement = conn.prepare("SELECT track_id, modified, size, hash FROM cover_index")?;
    let rows = statement.query_map([], |row| {
        let track_id: i64 = row.get(0)?;
        let modified: Option<i64> = row.get(1)?;
        let size: Option<i64> = row.get(2)?;
        let hash: i64 = row.get(3)?;
        Ok((
            id_from_sql(track_id),
            modified.map(|value| u64::from_ne_bytes(value.to_ne_bytes())),
            size.map(|value| u64::from_ne_bytes(value.to_ne_bytes())),
            u64::from_ne_bytes(hash.to_ne_bytes()),
        ))
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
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

pub(crate) fn clear_cover_index_in(conn: &Connection) -> Result<usize, StoreError> {
    Ok(conn.execute("DELETE FROM cover_index", [])?)
}

pub(crate) fn id_to_sql(id: TrackId) -> i64 {
    i64::from_ne_bytes(id.0.to_ne_bytes())
}

pub(crate) fn id_from_sql(raw: i64) -> TrackId {
    TrackId(u64::from_ne_bytes(raw.to_ne_bytes()))
}
