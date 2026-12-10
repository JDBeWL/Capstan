// 不写 `use super::*`，`crate::platform::*` 带的 gpui `test` 宏会遮蔽内置 `#[test]`，
// 这里把该宏改名为 `ui_test`，两种测试才能并存。
use std::path::{Path, PathBuf};

use capstan_core::{Track, TrackId};

use super::merge_tracks;
use crate::platform::{AppContext as _, TestAppContext, test as ui_test};

fn track(name: &str, title: &str) -> Track {
    let path = PathBuf::from(format!("/music/{name}.flac"));
    let mut track = Track::fallback(&path);
    track.title = title.to_owned();
    track
}

#[test]
fn loaded_tracks_stay_before_anything_imported_while_loading() {
    let merged = merge_tracks(
        vec![track("a", "旧 A"), track("b", "旧 B")],
        vec![track("c", "新 C")],
    );
    let titles: Vec<&str> = merged.tracks().iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["旧 A", "旧 B", "新 C"]);
}

#[test]
fn a_track_imported_while_loading_refreshes_the_loaded_label() {
    let merged = merge_tracks(vec![track("a", "旧标题")], vec![track("a", "重导后的标题")]);
    assert_eq!(merged.len(), 1, "同路径不该变成两首");
    assert_eq!(merged.tracks()[0].title, "重导后的标题");
    assert_eq!(
        merged.tracks()[0].id,
        TrackId::from_path(Path::new("/music/a.flac"))
    );
}

/// 行被剔掉时它的分析 BPM 也必须走，BPM 排序不能按一首不存在的曲目排，
/// 重新导入同名文件更不该继承上一份音频的节奏。
#[ui_test]
fn 剔掉消失的曲目会连带作废分析结果(cx: &mut TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::{LibraryEntity, LibraryEvent};

    let tracks = fm_library(3);
    let gone = tracks[0].id;
    let kept = tracks[1].id;
    let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));

    cx.update(|app| {
        library.update(app, |library, cx| {
            library.set_analyzed_bpm(gone, 128.0, cx);
            library.set_analyzed_bpm(kept, 92.0, cx);
        });
    });

    let events: Rc<RefCell<Vec<LibraryEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&events);
    let subscription = cx.update(|app| {
        app.subscribe(&library, move |_, event: &LibraryEvent, _| {
            sink.borrow_mut().push(event.clone());
        })
    });

    let removed =
        cx.update(|app| library.update(app, |library, cx| library.forget_tracks(&[gone], cx)));
    assert_eq!(removed, vec![gone]);

    cx.update(|app| {
        let library = library.read(app);
        assert!(library.playlist().by_id(gone).is_none(), "幽灵行要剔掉");
        assert!(
            !library.playlist().analyzed_bpm_map().contains_key(&gone),
            "它的 BPM 不能留在排序里"
        );
        assert_eq!(
            library.playlist().analyzed_bpm_map().get(&kept).copied(),
            Some(92.0),
            "别的曲目不受影响"
        );
    });

    let seen = events.borrow();
    assert!(
        seen.iter()
            .any(|event| matches!(event, LibraryEvent::AnalysisDropped(ids) if ids == &vec![gone])),
        "要让分析实体丢掉这首的内存结果"
    );
    drop(subscription);
}

fn fm_library(count: usize) -> Vec<Track> {
    (0..count)
        .map(|index| {
            let mut track = track(&format!("fm-{index}"), &format!("曲目 {index}"));
            track.artist = Some(format!("艺术家 {index}"));
            track.album = Some(format!("专辑 {}", index / 2));
            track
        })
        .collect()
}

/// 漫游必须将队列恢复为整库，同时开启智能混排并发出 `Play` 与 `SmartMixRequested`。
#[ui_test]
fn personal_fm_uses_the_whole_library_and_turns_on_smart_mix(cx: &mut TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::{LibraryEntity, LibraryEvent};

    let tracks = fm_library(5);
    let first = tracks[0].id;
    let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));

    // 先锁进只有一首的显式队列，模拟「从单张专辑开始播」。
    cx.update(|app| {
        library.update(app, |library, cx| {
            let seed = library.queue_state.seed.get();
            library.playlist.set_queue(Some(vec![first]), seed);
            library.activate(first, cx);
        });
    });
    let events: Rc<RefCell<Vec<LibraryEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = std::rc::Rc::clone(&events);
    let subscription = cx.update(|app| {
        app.subscribe(&library, move |_, event: &LibraryEvent, _| {
            sink.borrow_mut().push(event.clone());
        })
    });

    let played =
        cx.update(|app| library.update(app, |library, cx| library.start_personal_fm(None, cx)));
    assert!(played.is_some(), "有可播曲目时漫游应当起手成功");

    cx.update(|app| {
        let library = library.read(app);
        assert!(
            library.playlist().queue().is_none(),
            "漫游队列必须是整库，不能还锁在原来那张专辑上"
        );
        assert!(library.is_smart_mix(), "漫游应自动开启智能混排");
        assert!(library.is_personal_fm_active());
        assert!(library.now_playing().is_some());
    });

    let seen = events.borrow();
    assert!(
        seen.iter()
            .any(|event| matches!(event, LibraryEvent::Play(_))),
        "起手曲要发 Play 事件"
    );
    assert!(
        seen.iter()
            .any(|event| matches!(event, LibraryEvent::SmartMixRequested)),
        "队列要请求上层按智能混排重新编排"
    );
    drop(subscription);
}

#[ui_test]
fn personal_fm_honours_the_seed_hint(cx: &mut TestAppContext) {
    use super::LibraryEntity;

    let tracks = fm_library(6);
    let hint = tracks[3].id;
    let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));
    cx.update(|app| {
        library.update(app, |library, cx| {
            library.start_personal_fm(Some(hint), cx);
        });
    });
    cx.update(|app| {
        assert_eq!(library.read(app).now_playing(), Some(hint));
    });
}

#[ui_test]
fn next_personal_fm_advances_the_queue(cx: &mut TestAppContext) {
    use super::LibraryEntity;

    let tracks = fm_library(6);
    let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));
    let first =
        cx.update(|app| library.update(app, |library, cx| library.start_personal_fm(None, cx)));
    let first = first.expect("应当起手成功").id;
    let next = cx.update(|app| library.update(app, LibraryEntity::next_personal_fm));
    let next = next.expect("队列里还有下一首");
    assert_ne!(next.id, first, "下一首要换一首");
    cx.update(|app| {
        assert_eq!(library.read(app).now_playing(), Some(next.id));
        assert!(library.read(app).is_personal_fm_active());
    });
}

#[ui_test]
fn playing_from_a_list_leaves_personal_fm(cx: &mut TestAppContext) {
    use super::LibraryEntity;

    let tracks = fm_library(4);
    let ids: Vec<TrackId> = tracks.iter().map(|track| track.id).collect();
    let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));
    cx.update(|app| {
        library.update(app, |library, cx| {
            library.start_personal_fm(None, cx);
            library.activate_in_view(ids[1], cx);
        });
    });
    cx.update(|app| {
        let library = library.read(app);
        assert!(
            !library.is_personal_fm_active(),
            "从列表点播就不再是漫游语境，首页应回到预览曲"
        );
    });
}

#[ui_test]
fn play_daily_mix_queues_exactly_todays_list(cx: &mut TestAppContext) {
    use super::LibraryEntity;

    let tracks = fm_library(30);
    let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));
    let (daily_len, queued) = cx.update(|app| {
        library.update(app, |library, cx| {
            let daily = library.daily_mix_ids(cx);
            let played = library.play_daily_mix(cx);
            assert!(played.is_some());
            (
                daily.len(),
                library.playlist().queue().map(<[TrackId]>::len),
            )
        })
    });
    assert_eq!(queued, Some(daily_len));
    assert_eq!(daily_len, crate::entities::DAILY_LIMIT);
}

/// 播放会推进数据代次，但不该让当天的推荐重排。这里只改内存里的播放史，绕开落盘。
#[ui_test]
fn daily_mix_survives_new_listening_history_within_the_day(cx: &mut TestAppContext) {
    use super::LibraryEntity;

    let tracks = fm_library(40);
    let listened = tracks[0].id;
    let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));
    let before = cx.update(|app| library.read(app).daily_mix_ids(app));
    cx.update(|app| {
        library.update(app, |library, _| {
            library.user.recents.record(listened);
            library.touch_data();
        });
    });
    let after = cx.update(|app| library.read(app).daily_mix_ids(app));
    assert_eq!(before, after, "同一天内听了一首，不该把整份推荐打乱");
}

#[ui_test]
fn remote_likes_stay_isolated_from_local_likes_and_emit_plugin_sync(cx: &mut TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::{LibraryEntity, LibraryEvent, UserDataEntity};
    use crate::follows::Follows;
    use crate::likes::Likes;

    let local = track("local-1", "本地曲目");
    let local_id = local.id;
    let remote = Track::remote_plugin(
        "netease",
        "song:42",
        "https://example.com/42.mp3",
        "在线曲目",
        false,
    );
    let remote_id = remote.id;
    let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(vec![local])));
    cx.update(|app| {
        let persistence = library.read(app).persistence.clone();
        let user_data =
            app.new(|_| UserDataEntity::new(persistence, Likes::default(), Follows::default()));
        library.update(app, |lib, cx| {
            lib.user_data = Some(user_data);
            lib.replace_with_plugin_queue(vec![remote], remote_id, cx);
            lib.sync_remote_likes(vec![(remote_id, false)], cx);
        });
    });

    let events: Rc<RefCell<Vec<LibraryEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&events);
    let subscription = cx.update(|app| {
        app.subscribe(&library, move |_, event: &LibraryEvent, _| {
            sink.borrow_mut().push(event.clone());
        })
    });

    cx.update(|app| {
        assert!(!library.read(app).is_liked(app, remote_id));
        assert_eq!(library.read(app).liked_count(app), 0);

        let now_liked = library.update(app, |lib, cx| lib.toggle_like(remote_id, cx));
        assert!(now_liked);
        assert!(library.read(app).is_liked(app, remote_id));
        assert_eq!(
            library.read(app).liked_count(app),
            0,
            "远程红心不得写入本地喜欢数"
        );
        assert!(!library.read(app).is_liked(app, local_id));

        library.update(app, |lib, cx| lib.set_remote_like(remote_id, false, cx));
        assert!(!library.read(app).is_liked(app, remote_id));
    });

    let seen = events.borrow();
    assert!(
        seen.iter().any(|event| matches!(
            event,
            LibraryEvent::PluginLikeRequested {
                plugin_id,
                item_id,
                liked: true,
                ..
            } if plugin_id == "netease" && item_id == "song:42"
        )),
        "点击远程曲目红心必须触发 PluginLikeRequested"
    );
    drop(subscription);
}

#[ui_test]
fn smart_mix_toggle_is_ignored_while_remote_queue_is_active(cx: &mut TestAppContext) {
    use super::LibraryEntity;

    let local = track("local-2", "本地曲目");
    let remote = Track::remote_plugin(
        "netease",
        "song:99",
        "https://example.com/99.mp3",
        "在线曲目",
        false,
    );
    let remote_id = remote.id;
    let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(vec![local])));

    cx.update(|app| {
        library.update(app, |lib, cx| {
            assert!(!lib.is_remote_queue_active());
            lib.replace_with_plugin_queue(vec![remote], remote_id, cx);
            assert!(lib.is_remote_queue_active());
            assert!(!lib.is_smart_mix());
            lib.toggle_smart_mix(cx);
            assert!(!lib.is_smart_mix(), "插件播放队列中 Auto-Mix 开关必须无效");
            lib.set_smart_mix(true, cx);
            assert!(
                !lib.is_smart_mix(),
                "插件播放队列中直接开启智能混排必须无效"
            );
            lib.reroll_smart_mix(cx);
            assert!(!lib.is_smart_mix(), "插件播放队列中重排智能混排必须无效");
        });
    });
}

#[ui_test]
fn remote_tracks_never_pollute_local_recents(cx: &mut TestAppContext) {
    use super::LibraryEntity;

    let local = track("local-recent", "本地曲目");
    let local_id = local.id;
    let remote = Track::remote_plugin(
        "netease",
        "song:777",
        "https://example.com/777.flac",
        "插件曲目",
        false,
    );
    let remote_id = remote.id;
    let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(vec![local])));

    cx.update(|app| {
        library.update(app, |lib, cx| {
            lib.record_played(local_id, cx);
            lib.replace_with_plugin_queue(vec![remote], remote_id, cx);
            lib.record_played(remote_id, cx);

            assert_eq!(
                lib.recent_count(),
                1,
                "播放插件曲目不得写入本地最近播放记录"
            );
            let recents = lib.recent_tracks(8);
            assert_eq!(recents.len(), 1);
            assert_eq!(recents[0].id, local_id);

            // 即使历史存储里已残留远程 ID，首页读取也必须过滤掉临时插件曲目。
            lib.user.recents.record(remote_id);
            let filtered = lib.recent_tracks(8);
            assert_eq!(filtered.len(), 1);
            assert_eq!(filtered[0].id, local_id);
            assert_eq!(lib.local_recent_ids(8), vec![local_id]);
        });
    });
}
