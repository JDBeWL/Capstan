use super::{Store, id_from_sql, id_to_sql, write_track_delta};
use capstan_analysis::TrackAnalysis;
use capstan_core::{AudioInfo, CollectionId, Collections, FieldSources, FileStamp, Track, TrackId};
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
    let bytes = write_track_delta(store.connection(), &[(changed.clone(), 5_000)], &[]).unwrap();
    assert!(bytes < 2048, "万首曲库单曲改动应当小于 2 KB，实测 {bytes}");

    let loaded = store.load_tracks().unwrap();
    assert_eq!(loaded[5_000].title, "改过的标题");
    assert_eq!(loaded.len(), 10_000, "增量写入不能弄丢其他行");

    // 结构化列必须随增量写入同步更新，供后续过滤与轻量读取。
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
fn remote_tracks_round_trip_source_fields() {
    let dir = temp_dir("remote-source");
    let path = dir.join("test.db");
    let mut store = Store::open(&path).unwrap();
    let live = capstan_core::Track::remote("https://example.test/live/stream.m3u8", "Live", true)
        .with_cover_url("https://example.test/cover/live.jpg");
    let vod = capstan_core::Track::remote("https://example.test/vod/song.flac", "Song", false);
    let tracks = [live.clone(), vod.clone()];
    store.replace_tracks(&tracks, &[live.id, vod.id]).unwrap();
    let loaded = store.load_tracks().unwrap();
    assert_eq!(loaded.len(), 2);
    assert!(loaded[0].is_remote());
    assert!(loaded[0].is_live());
    assert_eq!(
        loaded[0].stream_url(),
        Some("https://example.test/live/stream.m3u8")
    );
    assert_eq!(
        loaded[0].cover_url(),
        Some("https://example.test/cover/live.jpg")
    );
    assert!(loaded[1].is_remote());
    assert!(!loaded[1].is_live());
    assert_eq!(
        loaded[1].stream_url(),
        Some("https://example.test/vod/song.flac")
    );
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn migrates_an_unversioned_tracks_table() {
    let dir = temp_dir("schema-v1");
    let path = dir.join("test.db");
    let payload = serde_json::to_string(&track("/m/old.flac")).unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE tracks (
                 id INTEGER PRIMARY KEY NOT NULL,
                 path TEXT NOT NULL UNIQUE,
                 import_seq INTEGER NOT NULL,
                 payload TEXT NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tracks (id, path, import_seq, payload) VALUES (1, '/m/old.flac', 0, ?1)",
            [&payload],
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let loaded = store.load_tracks().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].source, capstan_core::TrackSource::Local);
    let version: i64 = store
        .connection()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, super::SCHEMA_VERSION);
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn version_three_repairs_metadata_and_full_writes_keep_it() {
    let dir = temp_dir("schema-v3-metadata");
    let path = dir.join("test.db");
    let mut item = track("/m/metadata.flac");
    item.album_artist = Some("社团".to_owned());
    item.disc_no = Some(2);
    item.year = Some(2024);
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(super::SCHEMA).unwrap();
        db.pragma_update(None, "user_version", 3).unwrap();
        db.execute(
            "INSERT INTO tracks (id, path, import_seq, payload) VALUES (?1, ?2, 0, ?3)",
            rusqlite::params![
                id_to_sql(item.id),
                "/m/metadata.flac",
                serde_json::to_string(&item).unwrap()
            ],
        )
        .unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    let read = |store: &Store| {
        store
            .connection()
            .query_row(
                "SELECT album_artist, disc_no, year FROM tracks WHERE id = ?1",
                [id_to_sql(item.id)],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .unwrap()
    };
    assert_eq!(read(&store), ("社团".to_owned(), 2, 2024));
    item.year = Some(2025);
    store
        .replace_tracks(std::slice::from_ref(&item), &[item.id])
        .unwrap();
    assert_eq!(read(&store), ("社团".to_owned(), 2, 2025));
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn analysis_pruning_removes_both_tables_and_reports_deleted_rows() {
    let dir = temp_dir("analysis-prune");
    let mut store = Store::open(&dir.join("test.db")).unwrap();
    let keep = TrackId(u64::MAX);
    let stale = TrackId(42);
    let stamp = FileStamp {
        modified: Some(45),
        size: None,
    };
    for id in [keep, stale] {
        store.replace_analysis(id, &analysis(stamp)).unwrap();
    }

    assert_eq!(
        super::prune_analysis(store.connection(), &std::collections::HashSet::from([keep]))
            .unwrap(),
        2
    );
    assert!(store.load_analysis(stale, stamp).is_none());
    let batch = store
        .load_analysis_batch(&[(keep, stamp), (stale, stamp)])
        .unwrap();
    assert_eq!(batch.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [keep]);
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn version_four_preserves_legacy_collections_and_keeps_unknown_timestamps() {
    let dir = temp_dir("schema-v4-user-data");
    let path = dir.join("test.db");
    let mut collections = Collections::default();
    collections.create("旧歌单").unwrap();
    let liked = TrackId(42);
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(super::SCHEMA).unwrap();
        db.pragma_update(None, "user_version", 4).unwrap();
        db.execute(
            "INSERT INTO collections VALUES (1, ?1)",
            [serde_json::to_string(&collections).unwrap()],
        )
        .unwrap();
        db.execute("INSERT INTO likes VALUES (?1)", [id_to_sql(liked)])
            .unwrap();
        db.execute("INSERT INTO recents VALUES (?1, 0)", [id_to_sql(liked)])
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let boot = store.load_bootstrap().unwrap();
    assert_eq!(boot.collections, collections);
    assert_eq!(boot.likes, [liked]);
    assert_eq!(boot.recents, [liked]);

    let conn = store.connection();
    super::write_timed_likes(conn, &[(liked, None), (TrackId(43), Some(100))], 100).unwrap();
    assert_eq!(store.load_likes().unwrap(), [TrackId(43), liked]);
    let liked_at: Option<i64> = conn
        .query_row(
            "SELECT liked_at FROM likes WHERE track_id = ?1",
            [id_to_sql(liked)],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(liked_at, None);
    super::write_timed_recents(conn, &[(liked, Some(200))]).unwrap();
    super::write_timed_recents(conn, &[(liked, Some(300))]).unwrap();
    let played_at: i64 = conn
        .query_row(
            "SELECT played_at FROM recents WHERE track_id = ?1",
            [id_to_sql(liked)],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(played_at, 300);
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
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

/// 内存侧偶尔会带上重复条目；唯一约束不能让整批保存失败。
#[test]
fn duplicate_likes_follows_and_recents_are_ignored() {
    let dir = temp_dir("duplicate-sets");
    let path = dir.join("test.db");
    let mut store = Store::open(&path).unwrap();
    store
        .replace_likes(&[TrackId(1), TrackId(1), TrackId(2)])
        .unwrap();
    store
        .replace_follows(&["A".to_owned(), "A".to_owned()])
        .unwrap();
    store.replace_recents(&[TrackId(3), TrackId(3)]).unwrap();

    assert_eq!(store.load_likes().unwrap(), vec![TrackId(1), TrackId(2)]);
    assert_eq!(store.load_follows().unwrap(), vec!["A".to_owned()]);
    assert_eq!(store.load_recents().unwrap(), vec![TrackId(3)]);
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 同一次保存里两首曲目互换 `path` 时，`path` 的唯一约束不能把整批写丢。
#[test]
fn swapping_two_track_paths_in_one_batch_succeeds() {
    let dir = temp_dir("path-swap");
    let path = dir.join("test.db");
    let mut store = Store::open(&path).unwrap();
    let a = track("/m/a.flac");
    let b = track("/m/b.flac");
    store
        .replace_tracks(&[a.clone(), b.clone()], &[a.id, b.id])
        .unwrap();

    let mut moved_a = track("/m/b.flac");
    moved_a.id = a.id;
    let mut moved_b = track("/m/a.flac");
    moved_b.id = b.id;
    store.connection().execute_batch("BEGIN IMMEDIATE").unwrap();
    write_track_delta(
        store.connection(),
        &[(moved_a.clone(), 0), (moved_b.clone(), 1)],
        &[],
    )
    .unwrap();
    store.connection().execute_batch("COMMIT").unwrap();

    let loaded = store.load_tracks().unwrap();
    assert_eq!(loaded.len(), 2, "互换 path 不能丢掉任何一首");
    let a_row = loaded.iter().find(|item| item.id == a.id).expect("a 还在");
    let b_row = loaded.iter().find(|item| item.id == b.id).expect("b 还在");
    assert_eq!(a_row.path, PathBuf::from("/m/b.flac"));
    assert_eq!(b_row.path, PathBuf::from("/m/a.flac"));
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 启动维护要清掉没有曲目认领的封面索引、分析 summary 与无主 detail 行。
#[test]
fn orphan_cover_index_and_analysis_rows_are_pruned() {
    let dir = temp_dir("orphans");
    let path = dir.join("test.db");
    let mut store = Store::open(&path).unwrap();
    let kept = track("/m/kept.flac");
    store
        .replace_tracks(std::slice::from_ref(&kept), &[kept.id])
        .unwrap();
    let stamp = FileStamp {
        modified: Some(1),
        size: Some(2),
    };
    store.replace_analysis(kept.id, &analysis(stamp)).unwrap();
    store
        .replace_analysis(TrackId(9_999), &analysis(stamp))
        .unwrap();
    let conn = store.connection();
    conn.execute(
        "INSERT INTO cover_index (track_id, modified, size, hash) VALUES (?1, NULL, NULL, 1)",
        [id_to_sql(kept.id)],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cover_index (track_id, modified, size, hash) VALUES (?1, NULL, NULL, 2)",
        [id_to_sql(TrackId(9_999))],
    )
    .unwrap();
    // 没有 summary 的 detail 行读不到，也属于孤儿。
    conn.execute(
        "INSERT INTO analysis_detail (track_id, payload) VALUES (?1, '{}')",
        [id_to_sql(TrackId(9_998))],
    )
    .unwrap();

    store.prune_orphans().unwrap();

    let count = |table: &str| -> i64 {
        store
            .connection()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    };
    assert_eq!(count("cover_index"), 1, "有曲目的封面索引要保留");
    assert_eq!(count("analysis_summary"), 1, "有曲目的分析要保留");
    assert_eq!(count("analysis_detail"), 1, "无主 detail 行要清掉");
    assert!(store.load_analysis(kept.id, stamp).is_some());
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
fn corrupt_collections_payload_does_not_wipe_bootstrap() {
    let dir = temp_dir("corrupt-collections");
    let path = dir.join("test.db");
    let mut store = Store::open(&path).unwrap();
    let tracks = vec![track("/m/a.flac"), track("/m/b.mp3")];
    let ids: Vec<_> = tracks.iter().map(|item| item.id).collect();
    store.replace_tracks(&tracks, &ids).unwrap();
    store.replace_likes(&[tracks[0].id]).unwrap();
    store.replace_follows(&["陈屿".to_owned()]).unwrap();
    store.replace_recents(&[tracks[1].id]).unwrap();
    store
        .connection()
        .execute(
            "INSERT OR REPLACE INTO collections (id, payload) VALUES (1, '{not-valid-json')",
            [],
        )
        .unwrap();

    let boot = store
        .load_bootstrap()
        .expect("单行歌单 JSON 损坏不能拖垮整库启动快照");
    assert_eq!(boot.tracks.len(), 2);
    assert_eq!(boot.likes, vec![tracks[0].id]);
    assert_eq!(boot.follows, vec!["陈屿".to_owned()]);
    assert_eq!(boot.recents, vec![tracks[1].id]);
    assert_eq!(boot.collections, Collections::default());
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
        source: capstan_core::TrackSource::Local,
        temporary: false,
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
        album_artist: None,
        disc_no: None,
        year: None,
        external_cover: None,
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("capstan-store-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
