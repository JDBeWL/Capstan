use super::*;

#[test]
fn sorting_by_title_reorders_both_display_and_playback() {
    let mut p = Playlist::new();
    p.push([titled(0, "charlie"), titled(1, "alpha"), titled(2, "bravo")]);

    p.sort_by(SortKey::Title);

    assert_eq!(titles(&p), ["alpha", "bravo", "charlie"]);
    assert_eq!(p.track_at_order(0).unwrap().title, "alpha");
    assert_eq!(p.track_at_order(2).unwrap().title, "charlie");
}

/// 重导只刷新标签时，即 `added == 0`，也要重排，否则改过名的曲目仍停在旧位置。
#[test]
fn reimport_that_only_refreshes_tags_still_resorts() {
    let mut p = Playlist::new();
    p.push([titled(0, "aaa"), titled(1, "bbb")]);
    p.sort_by(SortKey::Title);

    assert_eq!(p.push([titled(0, "zzz")]), 0, "同 id 是替换，不算新增");
    assert_eq!(titles(&p), ["bbb", "zzz"], "刷新过标签后仍要符合排序键");
}

#[test]
fn sorting_is_case_insensitive_and_stable() {
    let mut p = Playlist::new();
    p.push([
        titled(0, "Beta"),
        titled(1, "alpha"),
        titled(2, "ALPHA"),
        titled(3, "beta"),
    ]);

    p.sort_by(SortKey::Title);

    assert_eq!(titles(&p), ["alpha", "ALPHA", "Beta", "beta"]);
}

#[test]
fn sorting_does_not_interrupt_the_playing_track() {
    let mut p = Playlist::new();
    p.push([
        titled(0, "delta"),
        titled(1, "charlie"),
        titled(2, "bravo"),
        titled(3, "alpha"),
    ]);
    p.play_order_index(2);
    let playing = p.current_id().unwrap();
    let playing_title = p.current().unwrap().title.clone();

    p.sort_by(SortKey::Title);

    assert_eq!(p.current_id(), Some(playing), "排序不该把正在播的歌换掉");
    assert_eq!(p.current().unwrap().title, playing_title);
}

#[test]
fn sorting_restores_import_order() {
    let mut p = Playlist::new();
    p.push([titled(0, "charlie"), titled(1, "alpha"), titled(2, "bravo")]);
    let original = titles(&p);

    p.sort_by(SortKey::Title);
    assert_ne!(titles(&p), original, "先确认排序确实生效了");

    p.sort_by(SortKey::ImportOrder);
    assert_eq!(titles(&p), original, "应当能回到导入顺序");
}

#[test]
fn sorting_does_not_reshuffle_a_shuffled_queue() {
    let mut p = playlist(6);
    p.set_order_mode(OrderMode::Shuffle, 0xC0FF_EE00);
    let shuffled: Vec<TrackId> = p.order().to_vec();

    p.sort_by(SortKey::Title);

    // 比的是相对次序而非绝对位置。曲库次序变了，新出现的 id 会追加到末尾。
    let after: Vec<TrackId> = p.order().to_vec();
    let relative = |ids: &[TrackId]| {
        let mut v: Vec<TrackId> = ids.to_vec();
        v.retain(|id| shuffled.contains(id));
        v
    };
    assert_eq!(
        relative(&after),
        relative(&shuffled),
        "排序不该改变已洗好的相对次序"
    );
}

#[test]
fn sorting_by_duration_puts_unknown_lengths_first() {
    let mut p = Playlist::new();
    let mut short = track(0);
    short.duration = Some(std::time::Duration::from_secs(60));
    let mut long = track(1);
    long.duration = Some(std::time::Duration::from_secs(600));
    let unknown = track(2);

    p.push([short, long, unknown]);
    p.sort_by(SortKey::Duration);

    assert_eq!(p.tracks()[0].duration, None);
    assert_eq!(
        p.tracks()[1].duration,
        Some(std::time::Duration::from_secs(60))
    );
    assert_eq!(
        p.tracks()[2].duration,
        Some(std::time::Duration::from_secs(600))
    );
}

#[test]
fn importing_while_sorted_places_new_tracks_in_order() {
    let mut p = Playlist::new();
    p.push([titled(0, "bravo"), titled(1, "delta")]);
    p.sort_by(SortKey::Title);

    p.push([titled(2, "alpha"), titled(3, "charlie")]);

    assert_eq!(
        titles(&p),
        ["alpha", "bravo", "charlie", "delta"],
        "排序状态下导入的新曲目也要落到正确位置"
    );
}

#[test]
fn bulk_push_defers_the_sort_to_the_caller() {
    let mut p = Playlist::new();
    p.push([titled(0, "bravo"), titled(1, "delta")]);
    p.sort_by(SortKey::Title);

    p.push_bulk([titled(2, "alpha")]);
    assert_eq!(
        titles(&p),
        ["bravo", "delta", "alpha"],
        "批量导入不应在每批都整库重排"
    );

    p.apply_current_sort();
    assert_eq!(titles(&p), ["alpha", "bravo", "delta"]);
}

#[test]
fn removing_many_rebuilds_the_index_once_and_keeps_the_cursor() {
    let mut p = playlist(5);
    p.play_order_index(3);
    let current = p.current_id();
    let ids: Vec<TrackId> = p.tracks().iter().map(|track| track.id).collect();

    let removed = p.remove_many(&[ids[0], ids[2], TrackId(999)]);

    assert_eq!(removed, vec![ids[0], ids[2]], "不存在的 id 不该报成删掉了");
    assert_eq!(p.len(), 3);
    assert_eq!(p.current_id(), current, "光标仍应指向同一首");
    for id in [ids[0], ids[2]] {
        assert!(p.by_id(id).is_none());
        assert_eq!(p.index_of(id), None);
    }
}

#[test]
fn sorting_an_empty_or_single_track_playlist_is_harmless() {
    let mut empty = Playlist::new();
    empty.sort_by(SortKey::Title);
    assert!(empty.is_empty());

    let mut single = playlist(1);
    single.sort_by(SortKey::Album);
    assert_eq!(single.len(), 1);
    assert_eq!(single.current_id(), Some(track(0).id));
}

#[test]
fn sort_key_labels_are_all_distinct() {
    let labels: Vec<&str> = SortKey::ALL.iter().map(|k| k.label()).collect();
    let mut unique = labels.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(labels.len(), unique.len(), "排序键的标签必须互不相同");
}

#[test]
fn sequential_stops_at_tail() {
    let mut p = playlist(3);
    assert_eq!(p.next(), Advance::To(1));
    assert_eq!(p.next(), Advance::To(2));
    assert_eq!(p.next(), Advance::Stop, "顺序模式走到头应当停下");
    assert_eq!(p.cursor(), 2, "停下时光标不应越界");
}

/// 播不了的曲目照常留在曲库里，但队列不在它上面停留。
#[test]
fn queue_skips_tracks_the_engine_cannot_decode() {
    let mut p = Playlist::new();
    p.push([track(0), unplayable(1), track(2)]);

    assert_eq!(p.len(), 3, "播不了的也要入库，只是不能播");
    assert_eq!(p.next(), Advance::To(2), "播不了的那首应当被跳过");
    assert_eq!(p.current().unwrap().id, track(2).id);

    p.play_order_index(2);
    assert_eq!(p.prev(), Advance::To(0), "往回走同样要跳过它");
    assert_eq!(p.current().unwrap().id, track(0).id);
}

#[test]
fn consecutive_unplayable_tracks_are_all_skipped() {
    let mut p = Playlist::new();
    p.push([
        track(0),
        unplayable(1),
        unplayable(2),
        unplayable(3),
        track(4),
    ]);

    assert_eq!(
        p.next(),
        Advance::To(4),
        "连着三首都播不了应当一路跳到能播的"
    );
    assert_eq!(p.current().unwrap().id, track(4).id);
}

/// 整队都无法播放时不能原地循环，也不能按可播放处理；一律按到达末尾处理。
#[test]
fn an_entirely_unplayable_queue_stops_instead_of_spinning() {
    let mut p = Playlist::new();
    p.push([unplayable(0), unplayable(1), unplayable(2)]);

    assert_eq!(p.next(), Advance::Stop, "顺序模式");
    assert_eq!(p.prev(), Advance::Restart, "往回走按既有约定重播当前");

    // 循环档位也无法改变结果，绕一圈仍然全部不可播放。
    p.set_repeat_mode(RepeatMode::All);
    assert_eq!(p.next(), Advance::Stop, "列表循环下同样应当停下");
    p.set_repeat_mode(RepeatMode::One);
    assert_eq!(p.next(), Advance::Stop, "单曲循环下手动切歌同样应当停下");
}

/// 循环模式下绕一圈能回到当前这首时，就该继续播它。它是队列里唯一能播的。
#[test]
fn wrapping_back_to_the_only_playable_track_keeps_playing() {
    let mut p = Playlist::new();
    p.push([track(0), unplayable(1), unplayable(2)]);
    p.set_repeat_mode(RepeatMode::All);

    assert_eq!(p.next(), Advance::To(0), "绕一圈只有当前这首能播，就还播它");
    assert_eq!(p.current().unwrap().id, track(0).id);
}

/// 自然播完那一拍走的是同一条路，否则 ape 播完后会停在它上面。
#[test]
fn finishing_a_track_also_skips_unplayable_ones() {
    let mut p = Playlist::new();
    p.push([track(0), unplayable(1), track(2)]);

    assert_eq!(p.on_track_ended(), Advance::To(2));
    assert_eq!(p.current().unwrap().id, track(2).id);

    // 单曲循环只在「播完的是能播的那首」时才原地重播。
    p.set_repeat_mode(RepeatMode::One);
    assert_eq!(p.on_track_ended(), Advance::Restart);
}

/// 队列已定时跳过同样只在队列内部生效，不会滑到队列外的能播曲目上去。
#[test]
fn skipping_never_escapes_a_pinned_queue() {
    let mut p = Playlist::new();
    // `set_queue` 会丢掉库里没有的 id，队列成员必须首先存在于曲库中。
    p.push([track(0), unplayable(1), track(2)]);
    p.set_queue(Some(vec![track(0).id, unplayable(1).id]), 7);
    assert_eq!(p.order().len(), 2, "先确认队列真的有两首");

    assert_eq!(
        p.next(),
        Advance::Stop,
        "队列里只剩一首播不了的，就该停，不能滑进整库那首能播的"
    );
}

/// 光标落在播不了的曲目上时，如刚导入且 `pos` 仍为 0，下一曲仍需一路找到能播放的那首。
#[test]
fn a_cursor_sitting_on_an_unplayable_track_can_still_move_on() {
    let mut p = Playlist::new();
    p.push([unplayable(0), unplayable(1), track(2)]);

    assert_eq!(
        p.current().unwrap().id,
        unplayable(0).id,
        "起始光标就在它上面"
    );
    assert_eq!(
        p.next(),
        Advance::To(2),
        "从它出发也要越过播不了的找到能播的"
    );
    assert_eq!(p.current().unwrap().id, track(2).id);
}

#[test]
fn 正交模式轴允许随机播放叠加列表循环() {
    let mut p = playlist(4);
    p.set_order_mode(OrderMode::Shuffle, 7);
    p.set_repeat_mode(RepeatMode::All);
    assert_eq!(p.order_mode(), OrderMode::Shuffle);
    assert_eq!(p.repeat_mode(), RepeatMode::All);

    for _ in 0..p.order().len() {
        assert!(matches!(p.next(), Advance::To(_) | Advance::Restart));
    }
    assert!(
        matches!(p.next(), Advance::To(_)),
        "随机 + 列表循环必须能绕回"
    );
    assert_eq!(p.order().len(), 4, "切模式不能丢曲目");
}

#[test]
fn 单曲循环与智能混排可以同时成立() {
    let mut p = playlist(3);
    p.set_order_mode(OrderMode::SmartMix, 1);
    p.set_repeat_mode(RepeatMode::One);
    assert_eq!(p.order_mode(), OrderMode::SmartMix);
    assert_eq!(p.repeat_mode(), RepeatMode::One);
    assert_eq!(p.on_track_ended(), Advance::Restart);
}

#[test]
fn repeat_all_wraps_to_head() {
    let mut p = playlist(3);
    p.set_repeat_mode(RepeatMode::All);
    for _ in 0..2 {
        p.next();
    }
    assert_eq!(p.next(), Advance::To(0), "列表循环应当绕回开头");
}

/// 界面预载依赖「自然播完的去向」。预看不得移动光标，且必须与真正推进给出同一答案，
/// 否则预载的下一首与结束时提交的光标会错位。
#[test]
fn peek_on_end_matches_the_real_advance_without_moving_the_cursor() {
    for (order, repeat) in [
        (OrderMode::Sequential, RepeatMode::Off),
        (OrderMode::Sequential, RepeatMode::All),
        (OrderMode::Sequential, RepeatMode::One),
    ] {
        for len in 1..=3 {
            for start in 0..len {
                let mut p = playlist(len);
                p.set_order_mode(order, 7);
                p.set_repeat_mode(repeat);
                p.play_order_index(start);
                let before = p.cursor();
                let peeked = p.peek_on_end();
                assert_eq!(p.cursor(), before, "预看不得移动光标");
                let advanced = p.on_track_ended();
                assert_eq!(
                    peeked, advanced,
                    "order={order:?} repeat={repeat:?} len={len} start={start}"
                );
            }
        }
    }
}

#[test]
fn peek_on_end_skips_unplayable_tracks() {
    let mut p = Playlist::new();
    p.push([track(0), unplayable(1), track(2)]);
    assert_eq!(p.peek_on_end(), Advance::To(2), "预看要跳过播不了的曲目");
}

#[test]
fn peek_on_end_follows_the_wrap_axis() {
    let mut p = playlist(2);
    p.play_order_index(1);
    assert_eq!(p.peek_on_end(), Advance::Stop);
    p.set_wrap_at_end(true);
    assert_eq!(p.peek_on_end(), Advance::To(0), "回绕轴打开时要看到第一首");
}

#[test]
fn peek_on_end_matches_shuffle_advance() {
    let mut p = playlist(5);
    p.set_order_mode(OrderMode::Shuffle, 0x5EED);
    for _ in 0..5 {
        let peeked = p.peek_on_end();
        let advanced = p.on_track_ended();
        assert_eq!(peeked, advanced, "随机序的预看与实际推进不一致");
    }
}

#[test]
fn repeat_one_restarts_on_end_but_next_still_advances() {
    let mut p = playlist(3);
    p.set_repeat_mode(RepeatMode::One);

    assert_eq!(p.on_track_ended(), Advance::Restart);
    assert_eq!(p.cursor(), 0, "自然结束应当原地重播");

    assert_eq!(p.next(), Advance::To(1), "手动切歌应当照常前进");
}

#[test]
fn prev_at_head_restarts_then_wraps_in_repeat_all() {
    let mut p = playlist(3);
    assert_eq!(p.prev(), Advance::Restart, "首位再上一曲 → 重播当前");

    p.set_repeat_mode(RepeatMode::All);
    assert_eq!(p.prev(), Advance::To(2), "列表循环下应当绕到末尾");
}
