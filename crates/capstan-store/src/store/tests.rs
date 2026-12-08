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
fn schema_v2_migrates_a_v1_tracks_table() {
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
    assert_eq!(version, 2);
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
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("capstan-store-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
