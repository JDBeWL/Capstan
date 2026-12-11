// 不用 glob 导入，`platform::*` 里的 gpui `test` 宏会遮蔽内置 `#[test]`，导致无限递归。
use super::view::queue_accepts_local_drop;
use super::{
    QueueAnalysisCount, QueueEntry, QueueRows, RowKind, build_entries, drop_index, queue_sources,
};
use capstan_core::TrackId;
use std::path::Path;

/// 远程插件队列只承载插件曲目，拖放混入本地曲目与 BPM 展示都要关掉。
#[test]
fn remote_plugin_queue_rejects_local_drag_and_bpm_display() {
    assert!(queue_accepts_local_drop(false), "本地队列照常接受拖放");
    assert!(
        !queue_accepts_local_drop(true),
        "远程插件队列不得接受本地曲目拖入"
    );
}

/// 落到下半截要插到这一行后面，上半截插到前面；行消失时按队首算。
#[test]
fn a_drop_above_goes_before_the_row_and_below_goes_after() {
    assert_eq!(drop_index(Some(3), false), 3);
    assert_eq!(drop_index(Some(3), true), 4);
    assert_eq!(drop_index(Some(0), true), 1);
    assert_eq!(drop_index(None, true), 0, "行不在了也不该把整条队列往后挪");
}

fn id(name: &str) -> TrackId {
    TrackId::from_path(Path::new(&format!("/music/{name}.mp3")))
}

fn ids(names: &[&str]) -> Vec<TrackId> {
    names.iter().map(|name| id(name)).collect()
}

#[test]
fn analysis_count_tracks_duplicates_and_removals() {
    let (a, b, unrelated) = (id("a"), id("b"), id("unrelated"));
    let mut count = QueueAnalysisCount::default();
    count.rebuild((1, false), &[a, b, b], |id| id == a);
    assert_eq!(count.ready, 1);

    count.update(b, true);
    count.update(b, true);
    count.update(unrelated, true);
    assert_eq!(count.ready, 3);

    count.update(b, false);
    assert_eq!(count.ready, 1);
    count.rebuild((2, false), &[b], |_| false);
    count.update(a, true);
    assert_eq!(count.ready, 0);
}

fn track_ids(rows: &QueueRows) -> Vec<TrackId> {
    rows.entries()
        .iter()
        .filter_map(|row| match row {
            QueueEntry::Track { id, .. } => Some(*id),
            QueueEntry::Divider(_) => None,
        })
        .collect()
}

fn kinds(rows: &QueueRows) -> Vec<RowKind> {
    rows.entries()
        .iter()
        .filter_map(|row| match row {
            QueueEntry::Track { kind, .. } => Some(*kind),
            QueueEntry::Divider(_) => None,
        })
        .collect()
}

fn numbers(rows: &QueueRows) -> Vec<usize> {
    rows.entries()
        .iter()
        .filter_map(|row| match row {
            QueueEntry::Track { number, .. } => Some(*number),
            QueueEntry::Divider(_) => None,
        })
        .collect()
}

fn divider_at(rows: &QueueRows) -> Option<usize> {
    rows.entries()
        .iter()
        .position(|row| matches!(row, QueueEntry::Divider(_)))
}

fn row_marked_current(rows: &QueueRows) -> Option<usize> {
    rows.entries().iter().position(|row| {
        matches!(
            row,
            QueueEntry::Track {
                kind: RowKind::Current,
                ..
            }
        )
    })
}

#[test]
fn first_upcoming_is_the_current_track() {
    // `upcoming()` 从 cursor 起取，第一首就是光标所在那首；错了整条分界线会偏一首。
    let rows = build_entries(ids(&["a", "b"]), ids(&["c", "d", "e"]), Some(id("c")));

    assert_eq!(track_ids(&rows), ids(&["a", "b", "c", "d", "e"]));
    assert_eq!(
        kinds(&rows),
        [
            RowKind::Played,
            RowKind::Played,
            RowKind::Current,
            RowKind::Upcoming,
            RowKind::Upcoming,
        ]
    );
}

#[test]
fn the_cursor_row_is_not_current_until_it_actually_plays() {
    let rows = build_entries(Vec::new(), ids(&["a", "b"]), None);

    assert_eq!(kinds(&rows), [RowKind::Upcoming, RowKind::Upcoming]);
    assert_eq!(track_ids(&rows), ids(&["a", "b"]));
}

#[test]
fn a_different_track_playing_leaves_the_cursor_row_upcoming() {
    let rows = build_entries(vec![id("a")], ids(&["b", "c"]), Some(id("a")));

    assert_eq!(
        kinds(&rows),
        [RowKind::Played, RowKind::Upcoming, RowKind::Upcoming]
    );
}

#[test]
fn no_divider_between_played_and_current() {
    let rows = build_entries(vec![id("a")], ids(&["b", "c"]), Some(id("b")));

    assert_eq!(divider_at(&rows), None);
    assert_eq!(rows.entries().len(), 3, "1 已播 + 2 曲目");
}

#[test]
fn no_divider_when_nothing_has_played_yet() {
    let rows = build_entries(Vec::new(), ids(&["a", "b"]), Some(id("a")));

    assert_eq!(divider_at(&rows), None);
    assert_eq!(track_ids(&rows), ids(&["a", "b"]));
}

#[test]
fn no_divider_when_there_is_nothing_ahead() {
    let rows = build_entries(ids(&["a", "b"]), Vec::new(), Some(id("b")));

    assert_eq!(divider_at(&rows), None);
    assert_eq!(track_ids(&rows), ids(&["a", "b"]));
}

#[test]
fn divider_only_marks_pending_when_stopped() {
    let playing = build_entries(vec![id("a")], vec![id("b")], Some(id("b")));
    let stopped = build_entries(vec![id("a")], vec![id("b")], None);

    let label = |rows: &QueueRows| match rows.entries().iter().find_map(|r| match r {
        QueueEntry::Divider(l) => Some(*l),
        // 显式列出变体而不是 `_`，给 `QueueEntry` 加新变体时这里才会编译失败。
        QueueEntry::Track { .. } => None,
    }) {
        Some(l) => l,
        None => panic!("这一段应当有分段标签"),
    };

    assert_eq!(divider_at(&playing), None, "有当前曲时不再插「接下来」");
    assert_eq!(label(&stopped), "待播放");
}

#[test]
fn empty_queue_stays_empty() {
    let rows = build_entries(Vec::new(), Vec::new(), None);
    assert!(rows.entries().is_empty());
    assert_eq!(rows.current_row, None);
    assert_eq!(rows.ahead, 0);
}

#[test]
fn ahead_counts_only_the_tracks_after_the_current_one() {
    let rows = build_entries(vec![id("a")], ids(&["b", "c", "d"]), Some(id("b")));
    assert_eq!(rows.ahead, 2, "当前曲不算「接下来」");
}

#[test]
fn track_numbers_stay_contiguous_across_the_divider() {
    let rows = build_entries(ids(&["a", "b", "c"]), ids(&["d", "e"]), None);

    assert_eq!(divider_at(&rows), Some(3), "先确认标签确实插在中间");
    assert_eq!(numbers(&rows), [1, 2, 3, 4, 5], "序号必须连续");
}

#[test]
fn track_numbers_start_at_one_without_a_divider() {
    let rows = build_entries(Vec::new(), ids(&["a", "b"]), Some(id("a")));
    assert_eq!(divider_at(&rows), None);
    assert_eq!(numbers(&rows), [1, 2]);
}

/// 点击曲库中靠后的曲目时，光标前的曲目也属于队列，面板必须把整条 order 都列出来。
#[test]
fn the_queue_panel_lists_the_entire_order() {
    let order: Vec<TrackId> = (0..10).map(|i| id(&format!("t{i}"))).collect();
    let (before, upcoming) = queue_sources(&order, 7);
    assert_eq!(before.len(), 7, "光标前的项不能截成几首上下文");
    assert_eq!(upcoming.len(), 3);

    let rows = build_entries(before, upcoming, Some(order[7]));
    assert_eq!(rows.entries().len(), 10, "整条队列都要在行模型里");
    assert_eq!(numbers(&rows), (1..=10).collect::<Vec<usize>>());
}

/// 滚动锚点是正在播的那一行本身；已播段无论多长，锚点都不能取一个固定常数。
#[test]
fn the_anchor_is_the_current_row_however_long_the_played_block_is() {
    for played in 0..=8 {
        let played_tracks: Vec<TrackId> = (0..played).map(|i| id(&format!("p{i}"))).collect();
        let head = id("cur");
        let upcoming = vec![head, id("n1"), id("n2")];

        let rows = build_entries(played_tracks, upcoming, Some(head));
        assert_eq!(
            rows.current_row,
            row_marked_current(&rows),
            "已播 {played} 首时，锚点必须正好落在标着「当前」的那一行"
        );
    }
}

/// 刚开播时已播区是空的，当前就是第 0 行，锚点不能取固定常数。
#[test]
fn a_queue_that_just_started_anchors_on_row_zero() {
    let head = id("cur");
    let rows = build_entries(Vec::new(), vec![head, id("n1")], Some(head));

    assert_eq!(divider_at(&rows), None, "没有已播就不该有分段标签");
    assert_eq!(rows.current_row, Some(0));
}

/// 没有分段标签时，已播几首，当前就在第几行。
#[test]
fn played_context_keeps_the_anchor_on_the_next_row() {
    let head = id("cur");
    let rows = build_entries(vec![id("p0")], vec![head, id("n1")], Some(head));

    assert_eq!(divider_at(&rows), None);
    assert_eq!(rows.current_row, Some(1), "已播 1 行，当前直接接在第 1 行");
}

/// 没在播时下面那段是「待播放」，第一行不算「当前」，没有锚点。
#[test]
fn there_is_no_anchor_when_nothing_is_playing() {
    let rows = build_entries(vec![id("p0")], ids(&["a", "b"]), None);

    assert_eq!(row_marked_current(&rows), None);
    assert_eq!(rows.current_row, None);
}

/// 正在播的那首不在待播区里时同样没有锚点，此时一行高亮都没有。
#[test]
fn there_is_no_anchor_when_the_playing_track_is_off_the_upcoming_block() {
    let rows = build_entries(vec![id("p0")], ids(&["a", "b"]), Some(id("p0")));

    assert_eq!(rows.current_row, None);
}

/// 第二行优先写艺术家，不写专辑。
#[test]
fn the_second_line_prefers_the_artist() {
    let mut track = capstan_core::Track::fallback(Path::new("/music/TestMusic/x.wav"));
    track.artist = Some("陈屿".into());
    assert_eq!(super::queue_meta(&track), "陈屿");
}

/// 一个标签都没有的曲目。`subtitle()` 会用目录名兜底，队列这一列不使用该兜底。
#[test]
fn a_track_without_tags_gets_no_second_line() {
    let track = capstan_core::Track::fallback(Path::new("/music/TestMusic/x.wav"));
    assert_eq!(track.subtitle(), "TestMusic", "确认兜底写的就是文件夹名");
    assert_eq!(super::queue_meta(&track), "");
}

/// 真的填了专辑、又没有艺术家时，专辑还是要显示，否则这一行什么都没写。
#[test]
fn a_real_album_still_shows_when_there_is_no_artist() {
    let mut track = capstan_core::Track::fallback(Path::new("/music/TestMusic/x.wav"));
    track.album = Some("夜の航路".into());
    assert_eq!(super::queue_meta(&track), "夜の航路");
}
