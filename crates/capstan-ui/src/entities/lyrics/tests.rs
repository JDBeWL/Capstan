use super::LyricsEntity;
use super::{
    AutoConfig, AutoConfigTransition, LocalOutcome, LyricOrigin, LyricsState, ManualWriteOutcome,
    TemporaryCache, accepts_current, auto_config_transition, auto_search_error, budget_result,
    classify_local, load_local, load_local_with, manual_write_under_lock, plugin_lyric_to_document,
    replacement_path, should_invalidate_auto_for_apply, starts_auto_work, track_query,
    validated_search_query,
};
use crate::entities::PlaybackEvent;
use crate::platform::{AppContext as _, TestAppContext, test as ui_test};
use capstan_core::{Track, TrackId, lyrics::load_for_audio_with_path};
use capstan_lyrics::{
    LyricDocument, LyricProvider, LyricsError, ReplaceMode, SearchQuery, SearchResults,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn document(text: &str) -> Arc<LyricDocument> {
    Arc::new(LyricDocument {
        lyrics: capstan_core::lyrics::Lyrics {
            lines: vec![capstan_core::lyrics::LyricLine {
                start: Duration::ZERO,
                end: Duration::from_secs(1),
                text: text.into(),
                translation: None,
                romaji: None,
                words: Vec::new(),
            }],
            ..Default::default()
        },
        source_format: capstan_lyrics::SourceFormat::Lrc,
        has_word_timing: false,
        has_translation: false,
        has_romaji: false,
        lrc_preview: format!("[00:00.00]{text}"),
        ass_preview: String::new(),
    })
}

fn candidate(provider: LyricProvider, id: &str) -> capstan_lyrics::LyricCandidate {
    capstan_lyrics::LyricCandidate {
        provider,
        provider_song_id: id.into(),
        title: "Song".into(),
        artists: vec!["Artist".into()],
        album: None,
        duration: Some(Duration::from_secs(60)),
        score: 100,
    }
}

/// 侧文件里只有原文与译文时不生成罗马音，纯假名的行也不补。
/// 补出零星几行会让界面亮起「罗马音」开关，而正文大部分为空。
#[test]
fn local_lyrics_without_roma_lines_stay_without_romaji() {
    let track = Track::fallback(Path::new("/music/a.flac"));
    let lyrics = capstan_core::lyrics::parse_ass(
        "[Script Info]\nScriptType: v4.00+\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: orig,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n\
         Style: ts,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
         Dialogue: 0,00:00:01.00,00:00:03.00,orig,,0,0,0,,いかれてる\n\
         Dialogue: 0,00:00:01.00,00:00:03.00,ts,,0,0,0,,疯了\n\
         Dialogue: 0,00:00:04.00,00:00:06.00,orig,,0,0,0,,東京へ\n",
    );
    let document = super::local_document(&track, &lyrics, Path::new("/music/a.ass"));

    assert!(
        document
            .lyrics
            .lines
            .iter()
            .all(|line| line.romaji.is_none()),
        "本地歌词不该被补出罗马音，纯假名行也一样"
    );
    assert!(!document.has_romaji, "没有罗马音就不该让界面亮起开关");
}

/// 侧文件带 `roma` 行时照常附加到原文行上。
#[test]
fn local_lyrics_with_roma_lines_keep_them() {
    let track = Track::fallback(Path::new("/music/a.flac"));
    let lyrics = capstan_core::lyrics::parse_ass(
        "[Script Info]\nScriptType: v4.00+\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: orig,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n\
         Style: roma,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
         Dialogue: 0,00:00:01.00,00:00:03.00,orig,,0,0,0,,こんにちは\n\
         Dialogue: 0,00:00:01.00,00:00:03.00,roma,,0,0,0,,konnichiwa\n",
    );
    let document = super::local_document(&track, &lyrics, Path::new("/music/a.ass"));

    assert!(document.has_romaji);
    assert_eq!(
        document.lyrics.lines[0].romaji.as_deref(),
        Some("konnichiwa")
    );
}

#[test]
fn romaji_and_size_do_not_change_auto_config() {
    let mut settings = crate::settings::Settings::default();
    let before = AutoConfig::from_settings(&settings);
    settings.lyrics_show_romaji = true;
    settings.lyric_size = crate::settings::LyricSize::Huge;
    assert_eq!(AutoConfig::from_settings(&settings), before);
    settings.lyrics_providers.reverse();
    assert_ne!(AutoConfig::from_settings(&settings), before);
}

#[ui_test]
fn state_changes_notify_entity_observers(cx: &mut TestAppContext) {
    let notifications = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let lyrics = cx.update(|cx| {
        let settings = cx.new(|cx| {
            crate::components::SettingsEntity::new(crate::settings::Settings::default(), cx)
        });
        let playback = cx.new(|_| crate::entities::PlaybackEntity::for_test());
        cx.new(|cx| LyricsEntity::new(playback, settings, cx))
    });
    let counter = std::rc::Rc::clone(&notifications);
    let _observer = cx.update(|cx| {
        cx.observe(&lyrics, move |_, _| {
            counter.set(counter.get() + 1);
        })
    });
    cx.update(|cx| {
        lyrics.update(cx, |entity, cx| {
            entity.begin_track(
                Track {
                    id: TrackId(1),
                    path: PathBuf::from("missing.flac"),
                    title: "Missing".into(),
                    ..Track::fallback(Path::new("missing.flac"))
                },
                cx,
            );
        });
    });
    assert!(notifications.get() > 0, "状态变化必须 notify 观察者");
}

#[test]
fn temporary_cache_is_lru_and_capped_at_64() {
    let mut cache = TemporaryCache::default();
    for index in 0..64u64 {
        cache.insert(
            TrackId(index),
            LyricOrigin::Temporary {
                provider: LyricProvider::QqMusic,
            },
            document("line"),
        );
    }
    cache.get(TrackId(0));
    cache.insert(
        TrackId(64),
        LyricOrigin::Temporary {
            provider: LyricProvider::Netease,
        },
        document("new"),
    );
    assert_eq!(cache.len(), 64);
    assert!(!cache.contains(TrackId(1)));
    assert!(cache.contains(TrackId(0)));
    assert!(cache.contains(TrackId(64)));
}

#[test]
fn temporary_cache_replaces_without_growing_and_tracks_provider() {
    let mut cache = TemporaryCache::default();
    cache.insert(
        TrackId(7),
        LyricOrigin::Temporary {
            provider: LyricProvider::QqMusic,
        },
        document("old"),
    );
    cache.insert(
        TrackId(7),
        LyricOrigin::Temporary {
            provider: LyricProvider::Kugou,
        },
        document("new"),
    );
    assert_eq!(cache.len(), 1);
    let entry = cache.get(TrackId(7)).unwrap();
    assert_eq!(
        entry.origin,
        LyricOrigin::Temporary {
            provider: LyricProvider::Kugou
        }
    );
    assert_eq!(entry.document.lyrics.lines[0].text, "new");
}

#[test]
fn only_track_change_and_restore_start_lyrics_work() {
    assert!(starts_auto_work(&PlaybackEvent::TrackChanged));
    assert!(starts_auto_work(&PlaybackEvent::Restored));
    assert!(!starts_auto_work(&PlaybackEvent::Finished));
    assert!(!starts_auto_work(&PlaybackEvent::StateChanged));
}

#[test]
fn generation_track_and_cancellation_all_guard_current_results() {
    assert!(accepts_current(TrackId(1), 2, Some(TrackId(1)), 2, false));
    assert!(!accepts_current(TrackId(1), 2, Some(TrackId(2)), 2, false));
    assert!(!accepts_current(TrackId(1), 2, Some(TrackId(1)), 3, false));
    assert!(!accepts_current(TrackId(1), 2, Some(TrackId(1)), 2, true));
    assert!(!accepts_current(TrackId(1), 2, None, 2, false));
}

#[test]
fn budget_maps_late_success_and_error_to_timeout() {
    let started = Instant::now().checked_sub(Duration::from_secs(21)).unwrap();
    assert!(matches!(
        budget_result(started, Duration::from_secs(20), Ok(document("late"))),
        Err(LyricsError::Timeout)
    ));
    let late_error = Instant::now().checked_sub(Duration::from_secs(31)).unwrap();
    assert!(matches!(
        budget_result::<Arc<LyricDocument>>(
            late_error,
            Duration::from_secs(30),
            Err(LyricsError::Offline)
        ),
        Err(LyricsError::Timeout)
    ));
}

#[test]
fn budget_preserves_result_at_deadline() {
    let started = Instant::now();
    let result = budget_result(started, Duration::from_secs(20), Ok(document("on time")));
    assert!(result.is_ok());
    assert!(matches!(
        budget_result::<Arc<LyricDocument>>(
            started,
            Duration::from_secs(20),
            Err(LyricsError::Offline)
        ),
        Err(LyricsError::Offline)
    ));
}

#[test]
fn empty_auto_search_reports_first_error_in_provider_order() {
    let providers = [LyricProvider::Netease, LyricProvider::QqMusic];
    let results = SearchResults {
        candidates: Vec::new(),
        errors: vec![
            (LyricProvider::QqMusic, LyricsError::RateLimited),
            (LyricProvider::Netease, LyricsError::Offline),
        ],
    };
    assert!(matches!(
        auto_search_error(&results, &providers),
        LyricsError::Offline
    ));
    assert!(matches!(
        auto_search_error(&SearchResults::default(), &providers),
        LyricsError::NotFound
    ));
}

#[test]
fn existing_but_invalid_local_sidecar_blocks_auto() {
    assert!(matches!(
        classify_local(false, false),
        LocalOutcome::Missing
    ));
    assert!(matches!(classify_local(true, false), LocalOutcome::Corrupt));
    assert!(matches!(classify_local(true, true), LocalOutcome::Ready));
}

#[test]
fn manual_query_uses_track_metadata() {
    let track = Track {
        id: TrackId(1),
        path: PathBuf::from("song.flac"),
        title: "Title".into(),
        artist: Some("A / B".into()),
        album: Some("Album".into()),
        duration: Some(Duration::from_secs(123)),
        ..Track::fallback(PathBuf::from("unused.flac").as_path())
    };
    let query = track_query(&track);
    assert_eq!(query.title, "Title");
    assert_eq!(query.artists, ["A", "B"]);
    assert_eq!(query.album.as_deref(), Some("Album"));
    assert_eq!(query.duration, Some(Duration::from_secs(123)));
}

#[test]
fn manual_apply_confirmation_depends_on_existing_sidecar_and_track() {
    let track = Track::fallback(Path::new("does-not-exist.flac"));
    assert_eq!(replacement_path(&track, Some(ReplaceMode::Backup)), None);
    assert_eq!(replacement_path(&track, Some(ReplaceMode::Overwrite)), None);
    assert_eq!(replacement_path(&track, None), None);
    let candidate = candidate(LyricProvider::QqMusic, "1");
    assert_eq!(candidate.provider, LyricProvider::QqMusic);
}

#[test]
fn manual_search_preserves_full_query_metadata() {
    let query = SearchQuery {
        title: "  Title  ".into(),
        artists: vec![" Artist A ".into(), "Artist B".into()],
        album: Some(" Album ".into()),
        duration: Some(Duration::from_secs(123)),
    };
    assert_eq!(
        validated_search_query(query.clone()).unwrap(),
        SearchQuery {
            title: "Title".into(),
            artists: vec![" Artist A ".into(), "Artist B".into()],
            album: Some(" Album ".into()),
            duration: Some(Duration::from_secs(123)),
        }
    );
}

#[test]
fn manual_search_rejects_only_an_empty_trimmed_title() {
    assert!(matches!(
        validated_search_query(SearchQuery {
            title: " \t\n ".into(),
            artists: vec!["Artist".into()],
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(60)),
        }),
        Err(LyricsError::NotFound)
    ));
}

#[test]
fn enabled_auto_config_changes_publish_a_terminal_state() {
    let current = AutoConfig {
        enabled: true,
        providers: vec![LyricProvider::QqMusic, LyricProvider::Netease],
        save_to_disk: true,
    };
    for next in [
        AutoConfig {
            providers: vec![LyricProvider::Netease, LyricProvider::QqMusic],
            ..current.clone()
        },
        AutoConfig {
            providers: vec![LyricProvider::QqMusic, LyricProvider::Kugou],
            ..current.clone()
        },
        AutoConfig {
            save_to_disk: false,
            ..current.clone()
        },
        AutoConfig {
            enabled: false,
            ..current.clone()
        },
    ] {
        assert_eq!(
            auto_config_transition(&current, &next, true, &LyricsState::Loading),
            AutoConfigTransition::LoadingCancelled
        );
    }
    let disabled = AutoConfig {
        enabled: false,
        ..current.clone()
    };
    assert_eq!(
        auto_config_transition(&current, &current, true, &LyricsState::Loading),
        AutoConfigTransition::Unchanged
    );
    assert_eq!(
        auto_config_transition(&current, &disabled, true, &LyricsState::Missing),
        AutoConfigTransition::Changed
    );
}

#[test]
fn old_track_apply_does_not_invalidate_current_auto_work() {
    assert!(!should_invalidate_auto_for_apply(None, TrackId(1)));
    assert!(!should_invalidate_auto_for_apply(
        Some(TrackId(2)),
        TrackId(1)
    ));
    assert!(should_invalidate_auto_for_apply(
        Some(TrackId(1)),
        TrackId(1)
    ));
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "capstan-ui-lyrics-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn track_at(path: PathBuf) -> Track {
    Track {
        id: TrackId(1),
        title: "Title".into(),
        artist: Some("Artist".into()),
        album: Some("Album".into()),
        duration: Some(Duration::from_secs(60)),
        path,
        ..Track::fallback(Path::new("unused.flac"))
    }
}

#[test]
fn local_load_reads_the_sidecar_once() {
    let dir = TempDir::new("load-once");
    let track = track_at(dir.0.join("song.flac"));
    std::fs::write(&track.path, b"audio").unwrap();
    std::fs::write(dir.0.join("song.lrc"), "[00:00.00]line").unwrap();
    let calls = AtomicUsize::new(0);
    let loaded = load_local_with(&track, |track| {
        calls.fetch_add(1, Ordering::Relaxed);
        load_for_audio_with_path(&track.path)
    })
    .unwrap()
    .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(loaded.0.lyrics.lines[0].text, "line");
}

#[test]
fn uppercase_ass_sidecar_is_loaded_as_ass() {
    let dir = TempDir::new("uppercase-ass");
    let track = track_at(dir.0.join("song.flac"));
    std::fs::write(&track.path, b"audio").unwrap();
    std::fs::write(
        dir.0.join("song.ASS"),
        "[Script Info]\nScriptType: v4.00+\n[Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
         Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,line\n",
    )
    .unwrap();
    let (document, path) = load_local(&track).unwrap().unwrap();
    assert!(
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("song.ass"))
    );
    assert_eq!(document.source_format, capstan_lyrics::SourceFormat::Ass);
    assert_eq!(document.lyrics.lines[0].text, "line");
}

#[test]
fn corrupt_and_missing_local_sidecars_remain_distinct() {
    let dir = TempDir::new("local-state");
    let track = track_at(dir.0.join("song.flac"));
    std::fs::write(&track.path, b"audio").unwrap();
    assert_eq!(load_local(&track).unwrap(), None);
    std::fs::write(dir.0.join("song.lrc"), "not timed lyrics").unwrap();
    assert!(matches!(
        load_local(&track),
        Err(LyricsError::InvalidPayload(_))
    ));
}

/// 「直接替换」按用户在确认框里的选择走：旧侧文件当场删掉，不留备份。
#[test]
fn manual_write_can_replace_without_backup() {
    let dir = TempDir::new("manual-overwrite");
    let track = track_at(dir.0.join("song.flac"));
    std::fs::write(&track.path, b"audio").unwrap();
    std::fs::write(dir.0.join("song.lrc"), "[00:01.00]旧歌词").unwrap();
    let lock = Mutex::new(());

    let outcome = manual_write_under_lock(
        &track,
        &document("manual"),
        Some(ReplaceMode::Overwrite),
        &lock,
    )
    .unwrap();
    assert!(matches!(outcome, ManualWriteOutcome::Written(_)));
    assert!(
        !dir.0.join("song.lrc.capstan-backup").exists(),
        "选了直接替换就不该留下备份"
    );
    let saved = std::fs::read_to_string(dir.0.join("song.lrc")).unwrap();
    assert!(saved.contains("manual"), "旧内容应当被顶掉：{saved}");
}

#[test]
fn sidecar_created_while_manual_write_waits_requires_confirmation() {
    let dir = TempDir::new("manual-race");
    let track = track_at(dir.0.join("song.flac"));
    std::fs::write(&track.path, b"audio").unwrap();
    let automatic = document("automatic");
    let manual = document("manual");
    let lock = Mutex::new(());
    let held = lock.lock().unwrap();
    let outcome = std::thread::scope(|scope| {
        let worker_track = &track;
        let worker_document = &manual;
        let worker_lock = &lock;
        let worker = scope.spawn(move || {
            manual_write_under_lock(worker_track, worker_document, None, worker_lock)
        });
        // 工作线程尚未取得互斥锁，先模拟自动写入完成。
        let automatic_path = capstan_lyrics::write_sidecar(&track.path, &automatic).unwrap();
        drop(held);
        let outcome = worker.join().unwrap().unwrap();
        (outcome, automatic_path)
    });
    let (outcome, automatic_path) = outcome;
    assert_eq!(outcome, ManualWriteOutcome::ConfirmReplace(automatic_path));
    let saved = std::fs::read_to_string(dir.0.join("song.lrc")).unwrap();
    assert!(saved.contains("automatic"));
    assert!(!saved.contains("manual"));
}

#[test]
fn plugin_lyrics_preserve_translation_and_romaji() {
    let raw = capstan_plugin_host::PluginLyricDocument {
        lines: vec![capstan_plugin_host::PluginLyricLine {
            start_ms: 1000,
            end_ms: 4000,
            words: vec![capstan_plugin_host::PluginLyricWord {
                start_ms: 1000,
                end_ms: 4000,
                text: "もう隣にはいなかった".to_owned(),
            }],
            translation: Some("你已经不在我身旁".to_owned()),
            romaji: Some("mou tonari ni wa inakatta".to_owned()),
        }],
        offset_ms: 0,
        synced: true,
    };
    let candidate = capstan_lyrics::DynamicLyricCandidate {
        provider: capstan_lyrics::LyricProviderId::new("plugin:community.netease"),
        provider_song_id: "song:1".to_owned(),
        title: "私じゃなかったんだね。".to_owned(),
        artists: vec!["りりあ。".to_owned()],
        album: None,
        duration: None,
        score: 90,
    };
    let doc = plugin_lyric_to_document(&raw, "插件·网易云音乐", &candidate).unwrap();
    assert!(doc.has_translation);
    assert!(doc.has_romaji);
    assert_eq!(
        doc.lyrics.lines[0].translation.as_deref(),
        Some("你已经不在我身旁")
    );
    assert_eq!(
        doc.lyrics.lines[0].romaji.as_deref(),
        Some("mou tonari ni wa inakatta")
    );
}

#[test]
fn plugin_lyrics_reject_credit_only_and_instrumental_documents() {
    let raw = capstan_plugin_host::PluginLyricDocument {
        lines: vec![
            capstan_plugin_host::PluginLyricLine {
                start_ms: 0,
                end_ms: 1000,
                words: vec![capstan_plugin_host::PluginLyricWord {
                    start_ms: 0,
                    end_ms: 1000,
                    text: "作词 : 某人".to_owned(),
                }],
                translation: None,
                romaji: None,
            },
            capstan_plugin_host::PluginLyricLine {
                start_ms: 1000,
                end_ms: 2000,
                words: vec![capstan_plugin_host::PluginLyricWord {
                    start_ms: 1000,
                    end_ms: 2000,
                    text: "作曲 : 平行四界Quadimension".to_owned(),
                }],
                translation: None,
                romaji: None,
            },
        ],
        offset_ms: 0,
        synced: true,
    };
    let candidate = capstan_lyrics::DynamicLyricCandidate {
        provider: capstan_lyrics::LyricProviderId::new("plugin:community.netease"),
        provider_song_id: "song:2".to_owned(),
        title: "荼蘼".to_owned(),
        artists: vec!["平行四界Quadimension".to_owned()],
        album: Some("荼蘼".to_owned()),
        duration: Some(Duration::from_secs(170)),
        score: 100,
    };
    let err = plugin_lyric_to_document(&raw, "网易云音乐", &candidate).unwrap_err();
    assert_eq!(err, LyricsError::NoLyrics);
}
