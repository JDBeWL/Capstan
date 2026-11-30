use crate::provider::{LyricCandidate, LyricProvider, SearchQuery};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

/// Score metadata on a fixed 100-point scale.
pub fn score(query: &SearchQuery, candidate: &LyricCandidate) -> u8 {
    let title = if non_empty_normalized(&query.title) == non_empty_normalized(&candidate.title)
        && !non_empty_normalized(&query.title).is_empty()
    {
        50
    } else {
        0
    };
    let local_artists = artist_keys(&query.artists);
    let candidate_artists = artist_keys(&candidate.artists);
    let artists = if local_artists.is_empty()
        || candidate_artists.is_empty()
        || local_artists == candidate_artists
    {
        25
    } else {
        let overlap = local_artists.intersection(&candidate_artists).count();
        (overlap.saturating_mul(24) / local_artists.len()).min(24) as u8
    };
    let album = match (
        non_empty_normalized_opt(query.album.as_deref()),
        non_empty_normalized_opt(candidate.album.as_deref()),
    ) {
        (Some(local), Some(remote)) if local == remote => 15,
        _ => 0,
    };
    let duration = match (query.duration, candidate.duration) {
        (Some(local), Some(remote)) => {
            let difference = local.abs_diff(remote);
            if difference <= Duration::from_secs(1) {
                10
            } else if difference <= Duration::from_secs(2) {
                8
            } else if difference <= Duration::from_secs(3) {
                5
            } else {
                0
            }
        }
        _ => 0,
    };
    title + artists + album + duration
}

/// Apply the strict automatic-match policy from design section 9.3.
pub fn auto_eligible(query: &SearchQuery, candidate: &LyricCandidate) -> bool {
    if score(query, candidate) < 85
        || non_empty_normalized(&query.title).is_empty()
        || non_empty_normalized(&query.title) != non_empty_normalized(&candidate.title)
    {
        return false;
    }
    let (Some(local_duration), Some(remote_duration)) = (query.duration, candidate.duration) else {
        return false;
    };
    let difference = local_duration.abs_diff(remote_duration);
    if difference > Duration::from_secs(3) {
        return false;
    }

    let local_artists = artist_keys(&query.artists);
    let remote_artists = artist_keys(&candidate.artists);
    if local_artists.is_empty() {
        albums_exact(query, candidate) && difference <= Duration::from_secs(2)
    } else {
        if local_artists != remote_artists {
            return false;
        }
        if candidate.provider == LyricProvider::Kugou && candidate.album.is_none() {
            return difference <= Duration::from_secs(1);
        }
        albums_exact(query, candidate) || difference <= Duration::from_secs(1)
    }
}

pub fn romaji_source_eligible(query: &SearchQuery, candidate: &LyricCandidate) -> bool {
    if !same_recording_title(&query.title, &candidate.title) {
        return false;
    }
    let (Some(local_duration), Some(remote_duration)) = (query.duration, candidate.duration) else {
        return false;
    };
    if local_duration.abs_diff(remote_duration) > Duration::from_secs(1) {
        return false;
    }
    if let (Some(local), Some(remote)) = (
        non_empty_normalized_opt(query.album.as_deref()),
        non_empty_normalized_opt(candidate.album.as_deref()),
    ) && local != remote
    {
        return false;
    }
    let local_artists = artist_keys(&query.artists);
    let remote_artists = artist_keys(&candidate.artists);
    if local_artists.is_empty() {
        albums_exact(query, candidate)
    } else {
        !remote_artists.is_empty() && !local_artists.is_disjoint(&remote_artists)
    }
}

/// Return stable, score-ordered automatic choices after recording deduplication and ambiguity
/// protection. The caller may fetch at most the first three entries.
pub fn auto_candidates<'a>(
    query: &SearchQuery,
    candidates: &'a [LyricCandidate],
) -> Vec<&'a LyricCandidate> {
    let mut unique: Vec<(&LyricCandidate, u8, usize)> = Vec::new();
    let mut recordings: HashMap<RecordingKey, Vec<usize>> = HashMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let candidate_score = score(query, candidate);
        let key = recording_key(candidate);
        let existing = recordings.get(&key).and_then(|indices| {
            indices.iter().copied().find(|&existing| {
                same_recording_duration(unique[existing].0.duration, candidate.duration)
            })
        });
        if let Some(existing) = existing {
            let (_, old_score, _) = unique[existing];
            if candidate_score < old_score {
                unique[existing] = (candidate, candidate_score, index);
            }
        } else {
            let position = unique.len();
            recordings.entry(key).or_default().push(position);
            unique.push((candidate, candidate_score, index));
        }
    }
    unique.sort_by(|(_, a_score, a_index), (_, b_score, b_index)| {
        b_score.cmp(a_score).then(a_index.cmp(b_index))
    });
    if unique.len() > 1 && unique[0].1.saturating_sub(unique[1].1) < 5 {
        return Vec::new();
    }
    unique
        .into_iter()
        .filter(|(candidate, _, _)| auto_eligible(query, candidate))
        .map(|(candidate, _, _)| candidate)
        .collect()
}

fn same_recording_title(left: &str, right: &str) -> bool {
    let left = non_empty_normalized(left);
    let right = non_empty_normalized(right);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    let left_base = strip_featured_artists(&left);
    let right_base = strip_featured_artists(&right);
    left == right || left_base == right || right_base == left
}

fn strip_featured_artists(title: &str) -> String {
    let Some(index) = title.find(" feat") else {
        return title.to_owned();
    };
    let suffix = &title[index..];
    let remove = [" (", " - ", " ["]
        .into_iter()
        .filter_map(|delimiter| suffix.find(delimiter))
        .min()
        .unwrap_or(suffix.len());
    format!("{}{}", &title[..index], &suffix[remove..])
        .trim()
        .to_owned()
}

fn albums_exact(query: &SearchQuery, candidate: &LyricCandidate) -> bool {
    match (
        non_empty_normalized_opt(query.album.as_deref()),
        non_empty_normalized_opt(candidate.album.as_deref()),
    ) {
        (Some(local), Some(remote)) => local == remote,
        _ => false,
    }
}

fn artist_keys(artists: &[String]) -> HashSet<String> {
    artists
        .iter()
        .flat_map(|artist| capstan_core::artist_keys_str(Some(artist)))
        .map(normalize)
        .filter(|artist| !artist.is_empty() && artist != capstan_core::UNKNOWN_ARTIST)
        .collect()
}

fn normalize(text: &str) -> String {
    text.nfkc().flat_map(char::to_lowercase).collect()
}

fn non_empty_normalized(text: &str) -> String {
    normalize(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn non_empty_normalized_opt(text: Option<&str>) -> Option<String> {
    text.map(non_empty_normalized)
        .filter(|value| !value.is_empty())
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct RecordingKey {
    title: String,
    artists: Vec<String>,
    album: Option<String>,
}

fn recording_key(candidate: &LyricCandidate) -> RecordingKey {
    let mut artists: Vec<String> = artist_keys(&candidate.artists).into_iter().collect();
    artists.sort();
    RecordingKey {
        title: non_empty_normalized(&candidate.title),
        artists,
        album: non_empty_normalized_opt(candidate.album.as_deref()),
    }
}

fn same_recording_duration(left: Option<Duration>, right: Option<Duration>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.abs_diff(right) <= Duration::from_secs(1),
        (None, None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact_query() -> SearchQuery {
        SearchQuery {
            title: "ＡＢＣ　Song".into(),
            artists: vec!["Artist One/Artist Two".into()],
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(180)),
        }
    }

    fn exact_candidate() -> LyricCandidate {
        LyricCandidate {
            provider: LyricProvider::QqMusic,
            provider_song_id: "1".into(),
            title: "abc song".into(),
            artists: vec!["artist two".into(), "ARTIST ONE".into()],
            album: Some("album".into()),
            duration: Some(Duration::from_secs(180)),
            score: 0,
        }
    }

    #[test]
    fn automatic_threshold_and_ambiguity_are_exact() {
        let query = exact_query();
        let mut candidate = exact_candidate();
        candidate.score = super::score(&query, &candidate);
        assert_eq!(candidate.score, 100);
        assert!(super::auto_eligible(&query, &candidate));
        candidate.duration = Some(Duration::from_secs(184));
        assert!(!super::auto_eligible(&query, &candidate));
    }

    #[test]
    fn duration_score_buckets_are_exact() {
        let query = exact_query();
        for (seconds, points) in [(1, 10), (2, 8), (3, 5), (4, 0)] {
            let mut candidate = exact_candidate();
            candidate.duration = Some(Duration::from_secs(180 + seconds));
            assert_eq!(super::score(&query, &candidate), 100 - (10 - points));
        }
        let mut candidate = exact_candidate();
        candidate.duration = None;
        assert_eq!(super::score(&query, &candidate), 90);
    }

    #[test]
    fn missing_fields_follow_neutral_artist_and_strict_album_rules() {
        let mut query = exact_query();
        query.artists.clear();
        query.album = None;
        query.duration = None;
        let candidate = exact_candidate();
        assert_eq!(super::score(&query, &candidate), 75);
        assert!(!super::auto_eligible(&query, &candidate));
    }

    #[test]
    fn separator_only_artist_fields_are_treated_as_missing() {
        let mut query = exact_query();
        query.artists = vec![" / , ".into()];
        let candidate = exact_candidate();
        assert_eq!(super::score(&query, &candidate), 100);
    }

    #[test]
    fn local_artist_requires_exact_artist_and_album_or_one_second() {
        let query = exact_query();
        let mut candidate = exact_candidate();
        candidate.album = Some("other".into());
        candidate.duration = Some(Duration::from_secs(181));
        assert_eq!(super::score(&query, &candidate), 85);
        assert!(super::auto_eligible(&query, &candidate));
        candidate.duration = Some(Duration::from_secs(182));
        assert!(!super::auto_eligible(&query, &candidate));
    }

    #[test]
    fn local_without_artist_requires_exact_album_and_two_seconds() {
        let mut query = exact_query();
        query.artists.clear();
        let mut candidate = exact_candidate();
        candidate.duration = Some(Duration::from_secs(182));
        assert!(super::auto_eligible(&query, &candidate));
        candidate.duration = Some(Duration::from_secs(183));
        assert!(!super::auto_eligible(&query, &candidate));
        candidate.duration = Some(Duration::from_secs(180));
        candidate.album = Some("other".into());
        assert!(!super::auto_eligible(&query, &candidate));
    }

    #[test]
    fn kugou_without_album_has_the_strict_one_second_exception() {
        let query = exact_query();
        let mut candidate = exact_candidate();
        candidate.provider = LyricProvider::Kugou;
        candidate.album = None;
        candidate.duration = Some(Duration::from_secs(181));
        assert_eq!(super::score(&query, &candidate), 85);
        assert!(super::auto_eligible(&query, &candidate));
        candidate.duration = Some(Duration::from_millis(181_001));
        assert!(!super::auto_eligible(&query, &candidate));

        let mut query = query;
        query.artists.clear();
        assert!(!super::auto_eligible(&query, &candidate));
    }

    #[test]
    fn score_84_fails_and_85_passes() {
        let mut query = SearchQuery {
            title: "Song".into(),
            artists: (0..12).map(|index| format!("artist{index}")).collect(),
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(180)),
        };
        let mut candidate = LyricCandidate {
            provider: LyricProvider::Netease,
            provider_song_id: "84".into(),
            title: "song".into(),
            artists: (0..7).map(|index| format!("artist{index}")).collect(),
            album: Some("album".into()),
            duration: Some(Duration::from_secs(183)),
            score: 0,
        };
        assert_eq!(super::score(&query, &candidate), 84);
        assert!(!super::auto_eligible(&query, &candidate));

        query.artists = vec!["artist0".into()];
        candidate.artists = vec!["artist0".into()];
        candidate.album = Some("other".into());
        candidate.duration = Some(Duration::from_secs(180));
        assert_eq!(super::score(&query, &candidate), 85);
        assert!(super::auto_eligible(&query, &candidate));
    }

    #[test]
    fn ambiguity_dedup_and_five_point_boundary_are_exact() {
        let query = exact_query();
        let mut best = exact_candidate();
        best.album = Some("other".into());
        let mut close = exact_candidate();
        close.provider = LyricProvider::Netease;
        close.provider_song_id = "close".into();
        close.artists = (0..7).map(|index| format!("artist{index}")).collect();
        close.duration = Some(Duration::from_secs(183));
        let mut local = query.clone();
        local.artists = (0..12).map(|index| format!("artist{index}")).collect();
        best.artists = local.artists.clone();
        // Best 85, close 84: less than five points means no automatic choice.
        assert_eq!(super::score(&local, &best), 85);
        assert_eq!(super::score(&local, &close), 84);
        assert!(super::auto_candidates(&local, &[best.clone(), close.clone()]).is_empty());

        let mut different = best.clone();
        different.provider = LyricProvider::Netease;
        different.provider_song_id = "different".into();
        different.duration = Some(Duration::from_secs(183));
        // A distinct recording exactly five points lower does not suppress the best candidate.
        assert_eq!(super::score(&local, &best), 85);
        assert_eq!(super::score(&local, &different), 80);
        assert_eq!(
            super::auto_candidates(&local, &[best.clone(), different]).len(),
            1
        );

        let mut dedup_query = query;
        dedup_query.album = None;
        let mut duplicate = exact_candidate();
        duplicate.provider = LyricProvider::Netease;
        duplicate.provider_song_id = "duplicate".into();
        duplicate.album = None;
        let mut qq = exact_candidate();
        qq.album = None;
        let candidates = [qq, duplicate];
        let deduped = super::auto_candidates(&dedup_query, &candidates);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].provider, LyricProvider::QqMusic);
    }

    #[test]
    fn recording_dedup_accepts_subsecond_duration_jitter() {
        let mut query = exact_query();
        query.album = None;
        query.duration = Some(Duration::from_millis(180_900));
        let mut qq = exact_candidate();
        qq.album = None;
        qq.duration = Some(Duration::from_millis(180_900));
        let mut netease = exact_candidate();
        netease.provider = LyricProvider::Netease;
        netease.provider_song_id = "jitter".into();
        netease.album = None;
        netease.duration = Some(Duration::from_millis(181_100));

        let candidates = [qq, netease];
        let selected = super::auto_candidates(&query, &candidates);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].provider, LyricProvider::QqMusic);
    }

    #[test]
    fn automatic_choices_preserve_user_source_order_for_the_same_recording() {
        let mut query = exact_query();
        query.album = None;
        let mut netease = exact_candidate();
        netease.provider = LyricProvider::Netease;
        netease.album = None;
        let mut qq = exact_candidate();
        qq.album = None;
        let candidates = [netease, qq];
        let selected = super::auto_candidates(&query, &candidates);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].provider, LyricProvider::Netease);
    }

    #[test]
    fn romaji_supplement_requires_same_title_duration_and_artist_overlap() {
        let query = exact_query();
        let mut candidate = exact_candidate();
        candidate.provider = LyricProvider::Netease;
        candidate.artists = vec!["artist two".into()];
        assert!(super::romaji_source_eligible(&query, &candidate));

        candidate.artists = vec!["someone else".into()];
        assert!(!super::romaji_source_eligible(&query, &candidate));

        let mut candidate = exact_candidate();
        candidate.provider = LyricProvider::Netease;
        candidate.artists = vec!["artist two".into()];
        candidate.duration = Some(Duration::from_secs(182));
        assert!(!super::romaji_source_eligible(&query, &candidate));

        let mut query = query;
        query.artists.clear();
        let candidate = exact_candidate();
        assert!(super::romaji_source_eligible(&query, &candidate));

        let mut query = exact_query();
        query.title = "Flowering Night feat. ayame (Kirin Remix)".into();
        query.artists = vec!["ayame".into()];
        let mut candidate = exact_candidate();
        candidate.title = "Flowering Night (Kirin Remix)".into();
        candidate.artists = vec!["ayame".into()];
        assert!(super::romaji_source_eligible(&query, &candidate));

        query.title = "Song feat. ayame".into();
        candidate.title = "Song feat. someone else".into();
        assert!(!super::romaji_source_eligible(&query, &candidate));

        query.title = "Song feat. Artist - Live".into();
        candidate.title = "Song".into();
        assert!(!super::romaji_source_eligible(&query, &candidate));
        candidate.title = "Song - Live".into();
        assert!(super::romaji_source_eligible(&query, &candidate));
    }

    #[test]
    fn artist_set_comparison_ignores_order_and_duplicates() {
        let mut query = exact_query();
        query.artists = vec![
            "Artist One".into(),
            "Artist Two".into(),
            "Artist One".into(),
        ];
        let candidate = exact_candidate();
        assert_eq!(super::score(&query, &candidate), 100);
        assert_eq!(super::artist_keys(&query.artists).len(), 2);
    }
}
