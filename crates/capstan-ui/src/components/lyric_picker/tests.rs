use std::sync::Arc;
use std::time::Duration;

use super::{
    CandidateKey, InputAction, NarrowPane, PendingRequest, apply_matches, candidate_metadata_lines,
    clear_filtered_preview, close_allowed, filter_candidates, input_action, manual_query,
    preview_completion_matches, preview_matches, visible_narrow_pane,
};
use crate::platform::InputEvent;
use capstan_core::{Track, TrackId, artist_keys_str};
use capstan_lyrics::{LyricCandidate, LyricDocument, LyricProvider, SearchQuery, SourceFormat};

fn track() -> Track {
    Track {
        id: TrackId(42),
        path: "D:/music/original.flac".into(),
        title: "Original".into(),
        artist: Some("甲 / 乙".into()),
        album: Some("Album".into()),
        duration: Some(Duration::from_secs(123)),
        ..Track::fallback(std::path::Path::new("D:/music/original.flac"))
    }
}

fn candidate(provider: LyricProvider, id: &str, album: Option<&str>) -> LyricCandidate {
    LyricCandidate {
        provider,
        provider_song_id: id.into(),
        title: "Song".into(),
        artists: vec!["Artist".into()],
        album: album.map(str::to_owned),
        duration: Some(Duration::from_secs(123)),
        score: 88,
    }
}

#[test]
fn typing_never_submits_but_enter_explicitly_does() {
    assert_eq!(input_action(&InputEvent::Change), InputAction::Edit);
    assert_eq!(
        input_action(&InputEvent::PressEnter {
            secondary: false,
            shift: false
        }),
        InputAction::Submit
    );
    assert_eq!(
        input_action(&InputEvent::PressEnter {
            secondary: true,
            shift: false
        }),
        InputAction::Edit
    );
}

#[test]
fn submitted_query_keeps_opening_track_album_duration_and_splits_artists() {
    let query = manual_query(&track(), "Edited", " 丙, 丁 / 戊 ");
    assert_eq!(
        query,
        SearchQuery {
            title: "Edited".into(),
            artists: vec!["丙".into(), "丁".into(), "戊".into()],
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(123)),
        }
    );
    assert_eq!(artist_keys_str(Some(" 丙, 丁 / 戊 ")), ["丙", "丁", "戊"]);
}

#[test]
fn provider_filter_is_immediate_and_remembers_unfiltered_results() {
    let qq = candidate(LyricProvider::QqMusic, "qq", None);
    let netease = candidate(LyricProvider::Netease, "net", Some("Album"));
    let all = vec![qq.clone(), netease.clone()];
    assert_eq!(
        filter_candidates(&all, &[LyricProvider::Netease]),
        vec![netease.clone()]
    );
    assert_eq!(filter_candidates(&all, &[]), Vec::<LyricCandidate>::new());
    assert_eq!(filter_candidates(&all, &[LyricProvider::QqMusic]), vec![qq]);
    assert_eq!(all.len(), 2, "filtering discarded the loaded result set");
}

#[test]
fn deselecting_filtered_provider_clears_pending_preview_and_ignores_late_completion() {
    let candidate = candidate(LyricProvider::QqMusic, "qq", None);
    let key = CandidateKey::of(&candidate);
    let document = Arc::new(LyricDocument {
        lyrics: capstan_core::Lyrics::default(),
        source_format: SourceFormat::Lrc,
        has_word_timing: false,
        has_translation: false,
        has_romaji: false,
        lrc_preview: String::new(),
        ass_preview: String::new(),
    });
    let mut selected = Some(key.clone());
    let mut preview_candidate = Some(candidate);
    let mut preview = Some(document);
    let mut preview_request = Some((9, key.clone()));
    let mut pending = Some(PendingRequest::Preview(9));

    assert!(clear_filtered_preview(
        &mut selected,
        &mut preview_candidate,
        &mut preview,
        &mut preview_request,
        &mut pending,
        true,
    ));
    assert_eq!(selected, None);
    assert_eq!(preview_candidate, None);
    assert_eq!(preview, None);
    assert_eq!(preview_request, None);
    assert_eq!(pending, None, "Picker must return to idle");
    assert!(!preview_completion_matches(
        true,
        pending,
        preview_request,
        9,
        &key,
    ));
}

#[test]
fn narrow_layout_switches_at_840_and_album_none_has_no_metadata_row() {
    assert_eq!(
        visible_narrow_pane(839.9, NarrowPane::Candidates),
        Some(NarrowPane::Candidates)
    );
    assert_eq!(
        visible_narrow_pane(839.9, NarrowPane::Preview),
        Some(NarrowPane::Preview)
    );
    assert_eq!(visible_narrow_pane(840.0, NarrowPane::Preview), None);
    assert_eq!(
        candidate_metadata_lines(&candidate(LyricProvider::QqMusic, "1", None)),
        Vec::<String>::new()
    );
    assert_eq!(
        candidate_metadata_lines(&candidate(LyricProvider::QqMusic, "1", Some("Album"))),
        vec!["专辑 · Album".to_owned()]
    );
}

#[test]
fn stale_generations_other_tracks_and_same_id_other_provider_are_rejected() {
    let key = CandidateKey {
        provider: LyricProvider::QqMusic,
        provider_song_id: "1".into(),
    };
    assert!(preview_matches(Some((9, key.clone())), 9, &key));
    assert!(!preview_matches(Some((8, key.clone())), 9, &key));
    let other = CandidateKey {
        provider: LyricProvider::Netease,
        provider_song_id: "1".into(),
    };
    assert!(!preview_matches(Some((9, key)), 9, &other));
    assert!(apply_matches(Some(TrackId(42)), TrackId(42)));
    assert!(!apply_matches(Some(TrackId(42)), TrackId(43)));
    assert!(!apply_matches(None, TrackId(42)));
    assert!(close_allowed(true, false));
    assert!(!close_allowed(true, true));
    assert!(close_allowed(false, true));
}
