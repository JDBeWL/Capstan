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
/// 句柄必须只作用于自身的根目录，测试可以完全不接触真实用户数据。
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

#[test]
fn clear_cover_index_removes_only_cover_index_rows() {
    let dir = temp_dir("clear-cover-index");
    let handle = super::PersistenceHandle::open(dir.clone()).unwrap();
    handle.init();
    let id = capstan_core::TrackId(42);
    handle.save_likes(vec![id]);
    handle.flush();
    handle.cover_index_record(id, Some(100), Some(200), 0xdead_beef);
    handle.flush();
    assert_eq!(
        handle.cover_index_lookup(id, Some(100), Some(200)),
        Some(0xdead_beef)
    );

    handle.clear_cover_index();
    handle.flush();

    assert_eq!(handle.cover_index_lookup(id, Some(100), Some(200)), None);
    assert_eq!(
        handle.load_bootstrap().likes,
        vec![id],
        "清空封面索引不能影响收藏等用户数据"
    );
    drop(handle);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 刷盘超时必须比一次等锁更长，否则退出时明明还能落盘却先放弃。
#[test]
fn flush_timeout_outlasts_a_single_lock_wait() {
    assert!(
        super::FLUSH_TIMEOUT > crate::store::BUSY_TIMEOUT,
        "FLUSH_TIMEOUT 必须大于 BUSY_TIMEOUT"
    );
}

/// 写线程没起来时的同步回退也必须整批成事务，中途失败不能留下清空后的半截数据。
#[test]
fn sync_fallback_rolls_back_a_partial_write() {
    use super::{DbKey, Stats, Writer};
    use crate::store::StoreError;
    use std::sync::{Arc, Mutex};

    let dir = temp_dir("sync-rollback");
    let handle = super::PersistenceHandle::open(dir.clone()).expect("建库");
    handle.init();
    handle.save_likes(vec![capstan_core::TrackId(1), capstan_core::TrackId(2)]);
    handle.flush();

    let writer = Writer {
        tx: None,
        root: Some(dir.clone()),
        stats: Arc::new(Stats::default()),
        library_cache: Arc::new(Mutex::new(None)),
        worker: None,
        sync_db: Mutex::new(None),
        json_tx: None,
        json_worker: None,
    };
    writer.enqueue_db(
        DbKey::Likes,
        Box::new(|conn| {
            conn.execute("DELETE FROM likes", [])
                .map_err(StoreError::from)?;
            Err(StoreError::from(rusqlite::Error::QueryReturnedNoRows))
        }),
    );

    assert_eq!(
        handle.load_bootstrap().likes,
        vec![capstan_core::TrackId(1), capstan_core::TrackId(2)],
        "同步回退路径失败时必须整批回滚"
    );
    drop(writer);
    drop(handle);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 句柄释放时后台线程要把队列排空，不能把最后一批写入随通道一起丢掉。
#[test]
fn dropping_the_writer_flushes_pending_writes() {
    use super::{Writer, render_compact};

    let dir = temp_dir("drop-flush");
    let writer = Writer::start(Some(dir.clone()));
    writer.enqueue_save("state.json", vec![7u32], render_compact);
    drop(writer);

    assert_eq!(
        std::fs::read_to_string(dir.join("state.json")).unwrap(),
        "[7]",
        "Writer 退出前必须排空队列"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 启动维护要清掉没有曲目认领的封面索引与分析行。
#[test]
fn init_prunes_orphaned_cache_rows() {
    let dir = temp_dir("prune-orphans");
    let handle = super::PersistenceHandle::open(dir.clone()).unwrap();
    handle.init();
    {
        let conn = rusqlite::Connection::open(handle.db_path()).unwrap();
        conn.execute(
            "INSERT INTO tracks (id, path, import_seq, payload) VALUES (1, '/m/kept.flac', 0, '{}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cover_index (track_id, modified, size, hash) VALUES (1, NULL, NULL, 7)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cover_index (track_id, modified, size, hash) VALUES (999, NULL, NULL, 8)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO analysis_summary (track_id, version, bpm) VALUES (999, 1, 120.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO analysis_detail (track_id, payload) VALUES (999, '{}')",
            [],
        )
        .unwrap();
    }

    let relaunched = super::PersistenceHandle::open(dir.clone()).unwrap();
    relaunched.init();

    let conn = rusqlite::Connection::open(relaunched.db_path()).unwrap();
    let count = |table: &str| -> i64 {
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
    };
    assert_eq!(count("cover_index"), 1, "仍有曲目的封面索引要保留");
    assert_eq!(count("analysis_summary"), 0);
    assert_eq!(count("analysis_detail"), 0);
    drop(conn);
    drop(relaunched);
    drop(handle);
    let _ = std::fs::remove_dir_all(&dir);
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("mp-next-persist-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn json_flush_completes_while_a_database_job_is_blocked() {
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = temp_dir("separate-json-writer");
    let writer = super::Writer::start(Some(dir.clone()));
    let (started, wait) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    writer.enqueue_db(
        super::DbKey::Likes,
        Box::new(move |_| {
            started.send(()).unwrap();
            let _ = blocked.recv_timeout(Duration::from_secs(5));
            Ok(0)
        }),
    );
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    writer.enqueue_save("settings.json", 42, super::render_compact);
    let done =
        super::send_flush(writer.json_tx.as_ref().unwrap(), super::JsonCommand::Flush).unwrap();
    let result = done.recv_timeout(Duration::from_secs(2));
    let _ = release.send(());
    result.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("settings.json")).unwrap(),
        "42"
    );
    drop(writer);
    std::fs::remove_dir_all(&dir).unwrap();
}
