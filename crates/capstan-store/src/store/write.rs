//! 曲库 SQLite 写路径，涉及曲目增量、关联表与封面索引。

use super::*;

pub(crate) fn write_track_delta(
    conn: &Connection,
    upserts: &[(Track, i64)],
    deletes: &[TrackId],
) -> Result<usize, StoreError> {
    let mut delete = conn.prepare("DELETE FROM tracks WHERE id = ?1")?;
    for id in deletes {
        delete.execute([id_to_sql(*id)])?;
    }
    let rows = upserts
        .iter()
        .map(|(track, seq)| Ok((track, *seq, serde_json::to_string(track)?)))
        .collect::<Result<Vec<_>, StoreError>>()?;
    upsert_tracks(conn, &rows)
}

fn upsert_tracks(conn: &Connection, rows: &[(&Track, i64, String)]) -> Result<usize, StoreError> {
    if rows.is_empty() {
        return Ok(0);
    }
    // 临时 BLOB 与正常 TEXT 路径不会冲突，使用 id 保证批内唯一。
    // 先腾出变化的路径，支持同一批里的路径交换或循环改名。
    let mut stage = conn.prepare("UPDATE tracks SET path = ?1 WHERE id = ?2 AND path != ?3")?;
    for (track, _, _) in rows {
        let id = id_to_sql(track.id);
        stage.execute(params![
            id.to_le_bytes().as_slice(),
            id,
            track.storage_key().as_ref()
        ])?;
    }

    let mut insert = conn.prepare(
        "INSERT INTO tracks
             (id, path, import_seq, payload, title, artist, album, duration_ms, stamp_mtime,
              stamp_size, bpm_tag, source_kind, source_url, is_live, album_artist, disc_no, year)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
         ON CONFLICT(id) DO UPDATE SET
             path = excluded.path, import_seq = excluded.import_seq, payload = excluded.payload,
             title = excluded.title, artist = excluded.artist, album = excluded.album,
             duration_ms = excluded.duration_ms, stamp_mtime = excluded.stamp_mtime,
             stamp_size = excluded.stamp_size, bpm_tag = excluded.bpm_tag,
             source_kind = excluded.source_kind, source_url = excluded.source_url,
             is_live = excluded.is_live, album_artist = excluded.album_artist,
             disc_no = excluded.disc_no, year = excluded.year",
    )?;
    let mut bytes = 0;
    for (track, seq, payload) in rows {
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
            cols.is_live,
            cols.album_artist,
            cols.disc_no,
            cols.year
        ])?;
        bytes += payload.len();
    }
    Ok(bytes)
}

/// 补齐既有测试库缺失的结构化列，并从 JSON 回填。
///
/// 只在旧版数据库迁移时检查列。
pub(super) fn ensure_track_columns(conn: &Connection) -> Result<(), StoreError> {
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
        ("album_artist", "album_artist TEXT"),
        ("disc_no", "disc_no INTEGER"),
        ("year", "year INTEGER"),
    ];
    for (name, ddl) in columns {
        if !names.contains(name) {
            conn.execute(&format!("ALTER TABLE tracks ADD COLUMN {ddl}"), [])?;
        }
    }
    Ok(())
}

pub(super) fn rebuild_track_columns(conn: &Connection) -> Result<(), StoreError> {
    let row = |row: &rusqlite::Row<'_>| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?));
    let mut first = conn.prepare("SELECT id, payload FROM tracks ORDER BY id LIMIT 512")?;
    let mut next =
        conn.prepare("SELECT id, payload FROM tracks WHERE id > ?1 ORDER BY id LIMIT 512")?;
    let mut rows = first.query_map([], row)?.collect::<Result<Vec<_>, _>>()?;
    let mut update = conn.prepare(
        "UPDATE tracks SET title = ?1, artist = ?2, album = ?3, duration_ms = ?4,
                     stamp_mtime = ?5, stamp_size = ?6, bpm_tag = ?7,
                     source_kind = ?8, source_url = ?9, is_live = ?10,
                     album_artist = ?11, disc_no = ?12, year = ?13
                 WHERE id = ?14 AND
                     (title, artist, album, duration_ms, stamp_mtime, stamp_size, bpm_tag,
                      source_kind, source_url, is_live, album_artist, disc_no, year)
                     IS NOT (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
    )?;
    while let Some(&(last, _)) = rows.last() {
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
                cols.album_artist,
                cols.disc_no,
                cols.year,
                raw_id
            ])?;
        }
        rows = next
            .query_map([last], row)?
            .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(())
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

    // 先删除不再存在的行，再 upsert；否则同一路径换了 TrackId 时会违反 `path` 唯一约束。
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

    let mut rows = Vec::new();
    for (seq, id) in import_seq.iter().enumerate() {
        let (Some(&track), Ok(seq)) = (by_id.get(id), i64::try_from(seq)) else {
            continue;
        };
        let payload = serde_json::to_string(track)?;
        if existing
            .get(id)
            .is_some_and(|(old_seq, old)| *old_seq == seq && old == &payload)
        {
            continue;
        }
        rows.push((track, seq, payload));
    }
    upsert_tracks(conn, &rows)
}

pub(crate) fn write_likes(conn: &Connection, ids: &[TrackId]) -> Result<usize, StoreError> {
    let now = crate::persist::event_time_ms();
    let entries = ids.iter().map(|&id| (id, None)).collect::<Vec<_>>();
    write_timed_likes(conn, &entries, now)
}

pub(crate) fn write_timed_likes(
    conn: &Connection,
    entries: &[(TrackId, Option<i64>)],
    now: i64,
) -> Result<usize, StoreError> {
    let entries: Vec<_> = entries
        .iter()
        .map(|&(id, time)| (id_to_sql(id), time))
        .collect();
    let payload = serde_json::to_string(&entries)?;
    conn.execute(
        "DELETE FROM likes WHERE track_id NOT IN (
             SELECT json_extract(value, '$[0]') FROM json_each(?1)
         )",
        [&payload],
    )?;
    let mut upsert = conn.prepare(
        "INSERT INTO likes(track_id, liked_at) VALUES (?1, COALESCE(?2, ?3))
         ON CONFLICT(track_id) DO UPDATE SET liked_at = ?2
         WHERE ?2 IS NOT NULL AND liked_at IS NOT ?2",
    )?;
    for (id, time) in &entries {
        upsert.execute(params![id, time, now])?;
    }
    Ok(entries.len())
}

pub(crate) fn write_follows(conn: &Connection, names: &[String]) -> Result<usize, StoreError> {
    let payload = serde_json::to_string(names)?;
    conn.execute(
        "DELETE FROM follows WHERE name NOT IN (SELECT value FROM json_each(?1))",
        [&payload],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO follows (name) SELECT value FROM json_each(?1)",
        [&payload],
    )?;
    Ok(names.len())
}

pub(crate) fn write_recents(conn: &Connection, ids: &[TrackId]) -> Result<usize, StoreError> {
    let entries = ids.iter().map(|&id| (id, None)).collect::<Vec<_>>();
    write_timed_recents(conn, &entries)
}

pub(crate) fn write_timed_recents(
    conn: &Connection,
    entries: &[(TrackId, Option<i64>)],
) -> Result<usize, StoreError> {
    let count = sql_item_count(entries.len())?;
    let ids: Vec<_> = entries.iter().map(|&(id, _)| id_to_sql(id)).collect();
    let ids = serde_json::to_string(&ids)?;
    conn.execute(
        "DELETE FROM recents WHERE track_id NOT IN (SELECT value FROM json_each(?1))",
        [&ids],
    )?;
    let mut upsert = conn.prepare(
        "INSERT INTO recents (track_id, position, played_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(track_id) DO UPDATE SET
             position = excluded.position, played_at = COALESCE(excluded.played_at, played_at)
         WHERE position IS NOT excluded.position
             OR (excluded.played_at IS NOT NULL AND played_at IS NOT excluded.played_at)",
    )?;
    let mut seen = HashSet::new();
    for (position, &(id, time)) in (0..count).zip(entries) {
        if seen.insert(id) {
            upsert.execute(params![id_to_sql(id), position, time])?;
        }
    }
    Ok(entries.len())
}

pub(crate) fn write_collections(
    conn: &Connection,
    collections: &Collections,
) -> Result<usize, StoreError> {
    let (next, items) = collections.persistence_parts();
    let count = sql_item_count(items.len())?;
    let metadata = serde_json::json!({"next": next}).to_string();
    let mut bytes = conn.execute(
        "INSERT INTO collections (id, payload) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET payload = excluded.payload
         WHERE payload IS NOT excluded.payload",
        [&metadata],
    )? * metadata.len();
    conn.execute("DELETE FROM collection_items WHERE position >= ?1", [count])?;
    let mut upsert = conn.prepare(
        "INSERT INTO collection_items (position, payload) VALUES (?1, ?2)
         ON CONFLICT(position) DO UPDATE SET payload = excluded.payload
         WHERE payload IS NOT excluded.payload",
    )?;
    for (position, item) in (0..count).zip(items) {
        let payload = serde_json::to_string(item)?;
        bytes += upsert.execute(params![position, &payload])? * payload.len();
    }
    Ok(bytes)
}

fn sql_item_count(count: usize) -> Result<i64, rusqlite::Error> {
    i64::try_from(count).map_err(|err| rusqlite::Error::ToSqlConversionFailure(err.into()))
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
    let ids: Vec<i64> = known.iter().copied().map(id_to_sql).collect();
    let ids = serde_json::to_string(&ids)?;
    let mut removed = 0;
    for table in ["analysis_detail", "analysis_summary"] {
        removed += conn.execute(
            &format!("DELETE FROM {table} WHERE track_id NOT IN (SELECT value FROM json_each(?1))"),
            [&ids],
        )?;
    }
    Ok(removed)
}

/// 删除没有对应曲目的封面索引与分析行。读取路径永远先查 `tracks`/`analysis_summary`，
/// 这些行只会一直占空间。曲库为空时不按 id 清理，避免把整张表当成孤儿。
pub(crate) fn prune_orphan_rows(conn: &Connection) -> Result<usize, StoreError> {
    // `analysis_detail` 没有 summary 就无法被 JOIN 读到，无论曲库是否为空都可删。
    let mut removed = conn.execute(
        "DELETE FROM analysis_detail
         WHERE track_id NOT IN (SELECT track_id FROM analysis_summary)",
        [],
    )?;
    let known: i64 = conn.query_row("SELECT count(*) FROM tracks", [], |row| row.get(0))?;
    if known == 0 {
        return Ok(removed);
    }
    for sql in [
        "DELETE FROM cover_index WHERE track_id NOT IN (SELECT id FROM tracks)",
        "DELETE FROM analysis_summary WHERE track_id NOT IN (SELECT id FROM tracks)",
        "DELETE FROM analysis_detail WHERE track_id NOT IN (SELECT id FROM tracks)",
    ] {
        removed += conn.execute(sql, [])?;
    }
    Ok(removed)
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

/// 封面索引的一行由曲目、修改时间、文件大小与内容哈希组成。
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
    id.0.cast_signed()
}

pub(crate) fn id_from_sql(raw: i64) -> TrackId {
    TrackId(raw.cast_unsigned())
}
