use super::*;

/// 「随机 + 列表循环」被折成 `Shuffle`，循环那条轴必须另外传进来，否则走完一轮就停。
#[test]
fn shuffled_order_wraps_when_the_loop_axis_is_on() {
    let mut p = playlist(4);
    p.set_order_mode(OrderMode::Shuffle, 0xC0_FFEE);
    p.set_wrap_at_end(true);
    p.play_order_index(3);

    assert_eq!(p.next(), Advance::To(0), "随机序走完一轮应当绕回开头");
    assert_eq!(p.prev(), Advance::To(3), "绕回后按上一曲该回到末尾");

    p.set_wrap_at_end(false);
    p.play_order_index(3);
    assert_eq!(p.next(), Advance::Stop, "关掉循环轴就还是走完即停");
}

#[test]
fn shuffle_exhausts_queue_before_repeating() {
    let mut p = playlist(20);
    p.set_order_mode(OrderMode::Shuffle, 0xDEAD_BEEF);

    let mut seen = std::collections::HashSet::new();
    seen.insert(p.current_id().unwrap());

    while let Advance::To(_) = p.next() {
        let id = p.current_id().unwrap();
        assert!(seen.insert(id), "随机序在走完一轮之前不应重复出现同一首");
    }

    assert_eq!(seen.len(), 20, "随机播放必须走遍全部曲目才允许重复");
    assert_eq!(p.cursor(), 19, "走完之后停在队列末尾，下一次才是 Stop");
}

#[test]
fn enabling_shuffle_keeps_current_at_head_so_nothing_is_skipped() {
    let mut p = playlist(20);
    p.play_order_index(5);
    let playing = p.current_id().unwrap();

    p.set_order_mode(OrderMode::Shuffle, 0x1234_5678);

    assert_eq!(
        p.current_id(),
        Some(playing),
        "切到随机模式不应打断正在播放的曲目"
    );
    assert_eq!(p.cursor(), 0, "当前曲目应当被旋转到随机序首位");

    let mut seen = std::collections::HashSet::from([playing]);
    while let Advance::To(_) = p.next() {
        seen.insert(p.current_id().unwrap());
    }
    assert_eq!(seen.len(), 20, "随机序不应漏掉任何一首");
}

#[test]
fn leaving_shuffle_restores_natural_order_around_current() {
    let mut p = playlist(10);
    p.set_order_mode(OrderMode::Shuffle, 99);
    let playing = p.current_id().unwrap();

    p.set_order_mode(OrderMode::Sequential, 100);

    assert_eq!(p.current_id(), Some(playing));
    let natural: Vec<TrackId> = p.tracks().iter().map(|t| t.id).collect();
    assert_eq!(p.order(), natural.as_slice(), "顺序模式应当还原为自然序");
}

#[test]
fn shuffle_is_deterministic_for_a_seed() {
    let mut a = playlist(30);
    let mut b = playlist(30);
    a.set_order_mode(OrderMode::Shuffle, 42);
    b.set_order_mode(OrderMode::Shuffle, 42);
    assert_eq!(a.order(), b.order(), "同 seed 必须得到同一洗牌结果");
}

#[test]
fn toggling_shuffle_keeps_current_track_playing() {
    let mut p = playlist(10);
    p.play_order_index(4);
    let playing = p.current_id().unwrap();

    p.set_order_mode(OrderMode::Shuffle, 7);

    assert_eq!(
        p.current_id(),
        Some(playing),
        "切到随机模式不应打断正在播放的曲目"
    );
}

#[test]
fn push_dedupes_by_path() {
    let mut p = Playlist::new();
    assert_eq!(p.push(vec![track(1), track(2)]), 2);
    assert_eq!(p.push(vec![track(1), track(3)]), 1, "重复路径应被跳过");
    assert_eq!(p.len(), 3);
}

/// 重读标签会原地替换条目，但手改过的那几项不能被抹掉。
/// 否则每跑一次重扫，用户改的名字就被磁盘上的旧标签覆盖一次。
#[test]
fn 手改过的字段逃得过重读标签() {
    use crate::track::{FieldSource, FieldSources};

    let mut manual = track(1);
    manual.title = "我改过的标题".to_owned();
    manual.artist = Some("我改过的歌手".to_owned());
    manual.sources = FieldSources {
        title: FieldSource::Manual,
        artist: FieldSource::Manual,
        album: FieldSource::Tag,
    };

    let mut p = Playlist::new();
    p.push([manual]);

    // 磁盘上读回来的这一版。三个字段都来自标签，且都和手改的不一样。
    let mut fresh = track(1);
    fresh.title = "文件里的标题".to_owned();
    fresh.artist = Some("文件里的歌手".to_owned());
    fresh.album = Some("文件里的专辑".to_owned());
    fresh.sources = FieldSources {
        title: FieldSource::Tag,
        artist: FieldSource::Tag,
        album: FieldSource::Tag,
    };

    assert_eq!(p.push([fresh]), 0, "同 id 不是新增");

    let kept = p.by_id(track(1).id).expect("还在库里");
    assert_eq!(kept.title, "我改过的标题", "手改的标题被覆盖了");
    assert_eq!(kept.artist.as_deref(), Some("我改过的歌手"));
    assert_eq!(kept.sources.title, FieldSource::Manual);
    // 没手改过的那一项照常跟着文件走。
    assert_eq!(kept.album.as_deref(), Some("文件里的专辑"));
    assert_eq!(kept.sources.album, FieldSource::Tag);
}

#[test]
fn removing_track_before_cursor_keeps_same_song() {
    let mut p = playlist(5);
    p.play_order_index(3);
    let playing = p.current_id().unwrap();

    let victim = p.track_at_order(1).unwrap().id;
    assert!(p.remove(victim));

    assert_eq!(p.current_id(), Some(playing), "删除前置曲目不应改变当前曲");
    assert_eq!(p.len(), 4);
    assert_eq!(p.cursor(), 2);
}

#[test]
fn removing_current_track_falls_through_to_next() {
    let mut p = playlist(5);
    p.play_order_index(2);
    let victim = p.current_id().unwrap();
    let expected = p.track_at_order(3).unwrap().id;

    assert!(p.remove(victim));
    assert_eq!(p.current_id(), Some(expected), "删掉当前曲应当顺延到下一首");
}

#[test]
fn removing_last_track_clamps_cursor() {
    let mut p = playlist(3);
    p.play_order_index(2);
    let victim = p.current_id().unwrap();
    assert!(p.remove(victim));
    assert_eq!(p.cursor(), 1, "删掉末尾曲目后光标需要回收");
}

#[test]
fn empty_playlist_decisions_are_stop() {
    let mut p = Playlist::new();
    assert_eq!(p.next(), Advance::Stop);
    assert_eq!(p.prev(), Advance::Stop);
    assert_eq!(p.on_track_ended(), Advance::Stop);
    assert!(p.current().is_none());
}

#[test]
fn undo_of_removal_restores_order_and_cursor() {
    let mut p = playlist(5);
    p.play_order_index(3);
    let playing = p.current_id().unwrap();

    let victim = p.track_at_order(1).unwrap().clone();
    assert!(p.remove(victim.id));

    assert!(p.insert_at(victim.clone(), 1));

    let ids: Vec<TrackId> = p.tracks().iter().map(|t| t.id).collect();
    let expected: Vec<TrackId> = (0..5).map(track).map(|t| t.id).collect();
    assert_eq!(ids, expected, "撤销后曲库顺序应当与删除前完全一致");
    assert_eq!(p.current_id(), Some(playing), "撤销不该把正在播放的歌换掉");
}

#[test]
fn inserting_before_the_cursor_pushes_it_back() {
    let mut p = playlist(3);
    p.play_order_index(2);
    let playing = p.current_id().unwrap();

    assert!(p.insert_at(track(99), 0));

    assert_eq!(p.current_id(), Some(playing), "光标必须仍然指向原来那首");
    assert_eq!(p.cursor(), 3, "光标在播放序里的位置应当被顶后一格");
}

#[test]
fn inserting_a_duplicate_is_rejected() {
    let mut p = playlist(3);
    let existing = p.track_at_order(1).unwrap().clone();
    assert!(!p.insert_at(existing, 0), "同一首曲目不该被重复插入");
    assert_eq!(p.len(), 3);
}

#[test]
fn insert_clamps_out_of_range_index() {
    let mut p = playlist(2);
    assert!(p.insert_at(track(42), 999));
    assert_eq!(p.len(), 3);
    assert_eq!(
        p.tracks().last().unwrap().id,
        track(42).id,
        "越界下标应当夹到末尾"
    );
}

#[test]
fn emptying_then_restoring_a_playlist_keeps_every_track() {
    let mut p = playlist(4);
    let snapshot: Vec<Track> = p.tracks().to_vec();
    p.clear();
    assert!(p.is_empty());

    assert_eq!(p.restore_all(snapshot), 4, "整批回插不该丢掉任何一首");
    assert_eq!(p.len(), 4);
    let expected: Vec<TrackId> = (0..4).map(track).map(|t| t.id).collect();
    assert_eq!(
        p.tracks().iter().map(|t| t.id).collect::<Vec<_>>(),
        expected
    );
    assert_eq!(
        p.order(),
        expected.as_slice(),
        "播放序也要跟着还原，否则撤销后「下一曲」是空的"
    );
    assert_eq!(
        p.in_import_order().map(|t| t.id).collect::<Vec<_>>(),
        expected,
        "导入序同理"
    );
    assert_eq!(
        p.by_id(track(2).id).map(|t| t.title.clone()),
        Some(track(2).title),
        "索引必须当场可用，不能等到下次重建"
    );
}

/// 清空后用户又导入过同一批文件，撤销时不能把这些 id 插成双份。
#[test]
fn restoring_skips_ids_that_are_already_back() {
    let mut p = playlist(3);
    let snapshot: Vec<Track> = p.tracks().to_vec();
    p.clear();
    p.push(vec![snapshot[1].clone()]);

    assert_eq!(p.restore_all(snapshot), 2, "已经回来的那首不该再插一遍");
    assert_eq!(p.len(), 3);
    let ids: Vec<TrackId> = p.tracks().iter().map(|t| t.id).collect();
    let distinct: HashSet<TrackId> = ids.iter().copied().collect();
    assert_eq!(distinct.len(), 3, "不该出现重复 id");
    assert_eq!(p.order().len(), 3);
}

/// 队列光标在 push 完就非空，它只回答「从哪开始播」，不代表正在播放，不能当界面状态用。
#[test]
fn queue_cursor_points_at_the_first_track_before_anything_plays() {
    let p = playlist(3);
    assert_eq!(
        p.current_id(),
        Some(track(0).id),
        "队列光标在导入完成时就非空。这正是它不能当「正在播放」用的原因"
    );
}

/// 队列面板按代次缓存行模型。只有结构与游标变化才前进，刷新标签不应触发无谓重建。
#[test]
fn revision_advances_on_queue_mutations_not_on_label_refresh() {
    let mut p = playlist(3);
    let after_push = p.revision();
    let order_after_push = p.queue_state().order_revision();
    assert_eq!(p.push([track(0)]), 0, "同 id 是替换，不是新增");
    assert_eq!(p.revision(), after_push, "只刷新标签不该让行模型失效");

    assert!(p.jump_to(track(2).id));
    let after_jump = p.revision();
    assert_ne!(after_jump, after_push, "换当前曲要重建行模型");
    assert_eq!(
        p.queue_state().order_revision(),
        order_after_push,
        "游标移动仍沿用原有播放顺序"
    );

    assert_eq!(p.next(), Advance::Stop);
    assert_eq!(p.revision(), after_jump, "游标已经在末尾，再前进是空操作");

    p.remove(track(1).id);
    assert_ne!(p.revision(), after_jump, "删歌改变了队列成分");
    assert_ne!(p.queue_state().order_revision(), order_after_push);
}

/// 队列定下来之后推进只在队列里走，走到头就停，不滑进整库的下一首。
#[test]
fn a_pinned_queue_walks_only_its_own_tracks() {
    let mut p = playlist(6);
    let picked: Vec<TrackId> = [3usize, 1, 4].iter().map(|n| track(*n).id).collect();
    p.set_queue(Some(picked), 7);

    assert_eq!(p.order().len(), 3, "整库 6 首，队列只有点进来的 3 首");
    assert_eq!(
        p.track_at_order(0).unwrap().id,
        track(3).id,
        "队列顺序 = 传进来的顺序，不是曲库顺序"
    );

    p.jump_to(track(3).id);
    assert!(matches!(p.next(), Advance::To(1)));
    assert_eq!(p.current_id(), Some(track(1).id));
    assert!(matches!(p.next(), Advance::To(2)));
    assert_eq!(p.current_id(), Some(track(4).id));
    assert_eq!(
        p.next(),
        Advance::Stop,
        "队列到头就该停，不该滑进整库的下一首"
    );
}

/// `None` 把队列还原为整库。在曲库视图中点选曲目走的就是这条，此时无作用域、无搜索词。
#[test]
fn clearing_the_queue_brings_the_whole_library_back() {
    let mut p = playlist(5);
    p.set_queue(Some(vec![track(2).id]), 7);
    assert_eq!(p.order().len(), 1);

    p.set_queue(None, 7);
    assert_eq!(p.queue(), None);
    assert_eq!(
        p.order().to_vec(),
        p.tracks().iter().map(|t| t.id).collect::<Vec<_>>()
    );
}

/// 界面直接以可见行填充，不应对「这批 id 必然有效」负责。不存在的丢弃，重复的仅保留第一次。
#[test]
fn a_queue_silently_drops_unknown_and_duplicate_ids() {
    let mut p = playlist(3);
    p.set_queue(
        Some(vec![track(1).id, track(99).id, track(1).id, track(0).id]),
        7,
    );
    assert_eq!(p.order().to_vec(), vec![track(1).id, track(0).id]);
}

/// 曲目被移出曲库时队列里那一份也要跟着消失，否则 `order` 会指向一首已经不在库的曲目。
#[test]
fn removing_a_track_drops_it_from_the_queue() {
    let mut p = playlist(3);
    p.set_queue(Some(vec![track(0).id, track(1).id, track(2).id]), 7);
    p.remove(track(1).id);

    assert_eq!(p.order().to_vec(), vec![track(0).id, track(2).id]);
    assert_eq!(p.queue().unwrap().len(), 2);
}

/// 随机只在队列内部打乱，不会把整库拉进来。
#[test]
fn shuffle_stays_inside_the_queue() {
    let mut p = playlist(20);
    let mut picked: Vec<TrackId> = (0..5).map(|n| track(n).id).collect();
    p.set_queue(Some(picked.clone()), 0x2545_f491_4f6c_dd1d);
    p.set_order_mode(OrderMode::Shuffle, 0x2545_f491_4f6c_dd1d);

    assert_eq!(p.order().len(), 5, "整库有 20 首，队列只该是那 5 首");
    let mut got = p.order().to_vec();
    got.sort_unstable();
    picked.sort_unstable();
    assert_eq!(got, picked, "洗牌只换顺序，不换集合");
}

/// 队列已定时导入新曲目不该挤进正在听的队列；还原成整库后才进来。
#[test]
fn importing_does_not_extend_a_pinned_queue() {
    let mut p = playlist(3);
    p.set_queue(Some(vec![track(0).id, track(1).id]), 7);

    assert_eq!(p.push([track(9)]), 1);
    assert_eq!(p.order().len(), 2, "新导入的曲目不该进已定的队列");
    assert_eq!(p.len(), 4);

    p.set_queue(None, 7);
    assert_eq!(p.order().len(), 4);
}

/// 队列已定时改排序键只动 `tracks`，不重排正在播放的曲目。
#[test]
fn sorting_does_not_reorder_a_pinned_queue() {
    let mut p = playlist(4);
    let picked = vec![track(2).id, track(0).id];
    p.set_queue(Some(picked.clone()), 7);

    p.sort_by(SortKey::Title);

    assert_eq!(
        p.order().to_vec(),
        picked,
        "队列是「按下播放那一刻看到的那批」，改排序不该动它"
    );
}

#[test]
fn sorting_by_bpm_prefers_analyzed_over_tag_and_puts_unknown_last() {
    let mut t0 = track(0);
    t0.bpm_tag = Some(130.0);
    let mut t1 = track(1);
    t1.bpm_tag = None;
    let mut t2 = track(2);
    t2.bpm_tag = Some(100.0);
    let mut t3 = track(3);
    t3.bpm_tag = Some(140.0);

    let mut p = Playlist::new();
    p.push([t0.clone(), t1.clone(), t2.clone(), t3.clone()]);
    // 离线分析结果覆盖标签 BPM（t3 实际为 90 BPM）。
    assert!(p.set_analyzed_bpm(t3.id, 90.0));
    p.sort_by(SortKey::Bpm);

    let ordered: Vec<TrackId> = p.tracks().iter().map(|t| t.id).collect();
    assert_eq!(
        ordered,
        vec![t3.id, t2.id, t0.id, t1.id],
        "按 BPM 排序应优先取分析值、次取标签，并将未知 BPM 置于末尾"
    );
}

/// 同 BPM 平局按标题大小写不敏感比较；未知 BPM 一律排最后，彼此之间也按折叠标题决序。
#[test]
fn sorting_by_bpm_breaks_ties_case_insensitively_and_keeps_unknown_last() {
    let with_bpm = |n: usize, title: &str, bpm: Option<f32>| {
        let mut t = titled(n, title);
        t.bpm_tag = bpm;
        t
    };

    // 索引依次为 0=zeta(120)、1=Alpha(120)、2=beta(120)、3=Charlie(未知)、4=delta(未知)、5=Echo(90)。
    let tracks = vec![
        with_bpm(0, "zeta", Some(120.0)),
        with_bpm(1, "Alpha", Some(120.0)),
        with_bpm(2, "beta", Some(120.0)),
        with_bpm(3, "Charlie", None),
        with_bpm(4, "delta", None),
        with_bpm(5, "Echo", Some(90.0)),
    ];
    let ids: Vec<TrackId> = tracks.iter().map(|t| t.id).collect();

    let mut playlist = Playlist::new();
    playlist.push(tracks);
    playlist.sort_by(SortKey::Bpm);

    let ordered: Vec<TrackId> = playlist.tracks().iter().map(|t| t.id).collect();
    assert_eq!(
        ordered,
        vec![ids[5], ids[1], ids[2], ids[0], ids[3], ids[4]],
        "90 最前；120 三首按折叠标题 alpha/beta/zeta；未知按 charlie/delta 排在最后"
    );
}

/// 文件被换掉之后，上一份音频的分析 BPM 必须能整条丢掉，
/// 否则 BPM 排序会按一首已经不存在的节奏排位置。
#[test]
fn forget_analyzed_bpms_drops_only_the_named_tracks() {
    let mut p = playlist(3);
    let ids: Vec<TrackId> = p.tracks().iter().map(|t| t.id).collect();
    p.set_analyzed_bpms([(ids[0], 128.0), (ids[1], 90.0)]);

    assert!(p.forget_analyzed_bpms(&[ids[0]]));
    assert!(
        !p.analyzed_bpm_map().contains_key(&ids[0]),
        "被点名的那首要走"
    );
    assert_eq!(p.analyzed_bpm_map().get(&ids[1]).copied(), Some(90.0));
    assert!(
        !p.forget_analyzed_bpms(&[ids[2]]),
        "本来就没有的不算变化，调用方据此决定要不要重绘"
    );
}

#[test]
fn smart_mix_applies_arranged_order_without_freezing_queue() {
    let mut p = playlist(4);
    p.play_order_index(1);
    let current = p.current_id().unwrap();
    p.set_order_mode(OrderMode::SmartMix, 1);

    let arranged = vec![current, track(3).id, track(0).id, track(2).id];
    p.apply_arranged_order(arranged.clone());
    assert_eq!(p.order(), arranged.as_slice());
    assert_eq!(p.current_id(), Some(current));
    assert!(p.queue().is_none(), "智能混排不应冻结显式队列");

    // 切回顺序播放应恢复原始顺序。
    p.set_order_mode(OrderMode::Sequential, 1);
    let expected: Vec<TrackId> = (0..4).map(|n| track(n).id).collect();
    assert_eq!(p.order(), expected.as_slice());
    assert_eq!(p.current_id(), Some(current));
}

/// 存在显式队列（例如从一张专辑开播）时，开启混排再关闭应恢复该队列，而非整库顺序。
/// UI 侧「关掉混排恢复原顺序」依赖此行为。
#[test]
fn leaving_smart_mix_restores_the_explicit_queue() {
    let mut p = playlist(6);
    let library: Vec<TrackId> = (0..6).map(|n| track(n).id).collect();
    let album = library[1..5].to_vec();

    p.set_order_mode(OrderMode::SmartMix, 1);
    p.set_queue(Some(album.clone()), 1);
    assert_eq!(p.order(), album.as_slice());

    let mut arranged = album.clone();
    arranged.reverse();
    p.apply_arranged_order(arranged.clone());
    assert_eq!(p.order(), arranged.as_slice(), "混排要生效");
    assert_eq!(p.queue(), Some(album.as_slice()), "队列本身不能被混排改掉");

    p.set_order_mode(OrderMode::Sequential, 1);
    assert_eq!(p.order(), album.as_slice(), "关掉混排要摊回原队列");
}

#[test]
fn manual_step_preview_matches_queue_actions_without_moving_cursor() {
    let mut p = playlist(3);
    let _ = p.play_order_index(0);
    let revision = p.revision();
    assert_eq!(p.peek_prev(), Advance::Restart);
    assert_eq!(p.peek_next(), Advance::To(1));
    assert_eq!(p.cursor(), 0);
    assert_eq!(p.revision(), revision);
    let _ = p.play_order_index(2);
    assert_eq!(p.peek_next(), Advance::Stop);
    p.set_wrap_at_end(true);
    assert_eq!(p.peek_next(), Advance::To(0));
    assert_eq!(p.cursor(), 2);
    assert_eq!(p.next(), Advance::To(0));
    assert_eq!(p.peek_prev(), Advance::To(2));
    assert_eq!(p.prev(), Advance::To(2));
}
