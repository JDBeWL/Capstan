//! 每日推荐。以日期为种子从可播曲目里确定性地挑 [`DAILY_LIMIT`] 首：
//! 同一天多次生成结果一致，跨天自动换一批。
//!
//! 选曲分三池配比：收藏、与收藏同歌手/同专辑的拓展、久未播放的长尾；
//! 每位艺术家最多 [`ARTIST_CAP`] 首，避免一张大合集霸榜。

use std::collections::{HashMap, HashSet};

use capstan_core::{Track, TrackId, UNKNOWN_ALBUM, UNKNOWN_ARTIST, album_key, artist_keys};
use chrono::{Datelike, Local};

use super::LibraryEntity;

/// 每日推荐的曲目数上限。曲库不足时取全部可播曲目。
pub const DAILY_LIMIT: usize = 25;
/// 「每日推荐」作用域的显示名，侧栏、面包屑与返回提示共用。
pub const DAILY_NAME: &str = "每日推荐";

/// 同一位艺术家最多入选几首。
const ARTIST_CAP: usize = 3;
/// 收藏池与拓展池各占约 35%，剩下约 30% 给长尾。
const FAVORITE_PERCENT: usize = 35;
const AFFINITY_PERCENT: usize = 35;
/// 「久未播放」的窗口：最近这么多首播放史里的曲目不算长尾。
pub(crate) const RECENT_WINDOW: usize = 30;
/// 最近这么多首刚播过的歌降权，避免每天推刚听过的。
const RECENT_HEAVY: usize = 10;

/// 当日推荐缓存。曲目集合与收藏都没变时直接复用。
/// 刻意不看播放记录：刚播过一首就让整份歌单重排，会影响正在听的列表。
#[derive(Clone, Debug)]
pub struct DailyCache {
    pub date: u32,
    /// 曲目集合代次，导入、删除会推进它。
    pub tracks: u64,
    /// 收藏集合指纹。
    pub likes: u64,
    pub ids: Vec<TrackId>,
}

/// `YYYYMMDD`。用本地时区，跨零点就换一天。
pub fn date_key(now: chrono::DateTime<Local>) -> u32 {
    now.year() as u32 * 10_000 + now.month() * 100 + now.day()
}

/// 「11 月 29 日」。
pub fn today_label(now: chrono::DateTime<Local>) -> String {
    format!("{} 月 {} 日", now.month(), now.day())
}

/// 卡片角标「NOV 29」。
pub fn today_badge(now: chrono::DateTime<Local>) -> String {
    const MONTHS: [&str; 12] = [
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ];
    let month = MONTHS[(now.month() as usize).clamp(1, 12) - 1];
    format!("{month} {}", now.day())
}

/// SplitMix64。确定性、无外部状态，同一种子逐位一致。
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// `[0, 1)`。
    fn next_unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// 曲目的去重键。没有艺术家标签时退到专辑，再没有才按曲目唯一化，
/// 否则一堆无标签曲目会一起被 `ARTIST_CAP` 压成三首。
fn dedupe_key(track: &Track) -> String {
    if let Some(name) = artist_keys(track)
        .into_iter()
        .find(|key| *key != UNKNOWN_ARTIST)
    {
        return format!("artist:{name}");
    }
    let album = album_key(track);
    if album != UNKNOWN_ALBUM {
        return format!("album:{album}");
    }
    format!("track:{}", track.id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pool {
    Favorite = 0,
    Affinity = 1,
    LongTail = 2,
    Recent = 3,
}

struct Candidate {
    id: TrackId,
    pool: Pool,
    score: f32,
    key: String,
}

/// 从可播曲目里生成今日推荐。`recent` 是最近播放史（新→旧），`date` 为 `YYYYMMDD` 种子。
pub fn daily_ids(
    tracks: &[Track],
    liked: &HashSet<TrackId>,
    recent: &[TrackId],
    date: u32,
) -> Vec<TrackId> {
    let playable: Vec<&Track> = tracks.iter().filter(|track| track.is_playable()).collect();
    let limit = DAILY_LIMIT.min(playable.len());
    if limit == 0 {
        return Vec::new();
    }

    let favorite_quota = (limit * FAVORITE_PERCENT).div_ceil(100);
    let affinity_quota = (limit * AFFINITY_PERCENT).div_ceil(100);

    let heavy: HashSet<TrackId> = recent.iter().take(RECENT_HEAVY).copied().collect();
    let recently: HashSet<TrackId> = recent.iter().take(RECENT_WINDOW).copied().collect();

    // 拓展池的种子：收藏曲目的艺术家与专辑。
    let mut liked_artists: HashSet<&str> = HashSet::new();
    let mut liked_albums: HashSet<&str> = HashSet::new();
    for track in &playable {
        if !liked.contains(&track.id) {
            continue;
        }
        liked_artists.extend(
            artist_keys(track)
                .into_iter()
                .filter(|key| *key != UNKNOWN_ARTIST),
        );
        let album = album_key(track);
        if album != UNKNOWN_ALBUM {
            liked_albums.insert(album);
        }
    }

    let mut rng = Rng::new(u64::from(date) ^ 0xA5A5_5A5A_1234_5678);
    let mut candidates: Vec<Candidate> = playable
        .iter()
        .map(|track| {
            let is_liked = liked.contains(&track.id);
            let affinity = artist_keys(track)
                .iter()
                .any(|key| liked_artists.contains(key))
                || liked_albums.contains(album_key(track));
            let (pool, base) = if is_liked {
                (Pool::Favorite, 3.0)
            } else if affinity {
                (Pool::Affinity, 2.0)
            } else if recently.contains(&track.id) {
                (Pool::Recent, 0.2)
            } else {
                (Pool::LongTail, 1.0)
            };
            let mut score = base;
            if heavy.contains(&track.id) {
                score -= 1.5;
            } else if recently.contains(&track.id) {
                score -= 0.8;
            }
            // 确定性抖动：同一份曲库与日期下逐首稳定，同时让分档之间互相穿插。
            score += rng.next_unit() * 0.75;
            Candidate {
                id: track.id,
                pool,
                score,
                key: dedupe_key(track),
            }
        })
        .collect();
    candidates.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));

    let mut picks: Vec<TrackId> = Vec::with_capacity(limit);
    let mut seen: HashSet<TrackId> = HashSet::with_capacity(limit);
    let mut per_artist: HashMap<String, usize> = HashMap::new();
    let mut per_pool = [0usize; 4];
    let quotas = [favorite_quota, affinity_quota, limit, limit];

    // 第一轮：守住配比与艺术家上限。
    for candidate in &candidates {
        if picks.len() == limit {
            break;
        }
        let pool = candidate.pool as usize;
        if per_pool[pool] >= quotas[pool] {
            continue;
        }
        if per_artist.get(&candidate.key).copied().unwrap_or(0) >= ARTIST_CAP {
            continue;
        }
        if seen.insert(candidate.id) {
            picks.push(candidate.id);
            per_pool[pool] += 1;
            *per_artist.entry(candidate.key.clone()).or_insert(0) += 1;
        }
    }

    // 第二轮：某池凑不满（收藏太少、长尾不可用）时按分数补齐；先不放松艺术家上限。
    for candidate in &candidates {
        if picks.len() == limit {
            break;
        }
        if per_artist.get(&candidate.key).copied().unwrap_or(0) >= ARTIST_CAP {
            continue;
        }
        if seen.insert(candidate.id) {
            picks.push(candidate.id);
            *per_artist.entry(candidate.key.clone()).or_insert(0) += 1;
        }
    }

    // 第三轮：曲库太小、艺术家上限挡死了补充，才放开上限把名额填满。
    for candidate in &candidates {
        if picks.len() == limit {
            break;
        }
        if seen.insert(candidate.id) {
            picks.push(candidate.id);
        }
    }

    shuffle(&mut picks, &mut rng);
    picks
}

fn shuffle(ids: &mut [TrackId], rng: &mut Rng) {
    for i in (1..ids.len()).rev() {
        let j = (rng.next_u64() % (i as u64 + 1)) as usize;
        ids.swap(i, j);
    }
}

impl LibraryEntity {
    /// 今日推荐曲目 id。同一天内缓存复用；换日、曲目集合或收藏变化后重算。
    pub fn daily_mix_ids(&self) -> Vec<TrackId> {
        let date = date_key(Local::now());
        let tracks = self.groups_generation();
        let likes = self.liked_fingerprint();
        if let Some(cache) = self.daily_cache.borrow().as_ref()
            && cache.date == date
            && cache.tracks == tracks
            && cache.likes == likes
        {
            return cache.ids.clone();
        }

        let liked_ids: HashSet<TrackId> = self.liked_tracks().into_iter().collect();
        let recent = self.recents.newest(RECENT_WINDOW).to_vec();
        let ids = daily_ids(self.playlist.tracks(), &liked_ids, &recent, date);
        *self.daily_cache.borrow_mut() = Some(DailyCache {
            date,
            tracks,
            likes,
            ids: ids.clone(),
        });
        ids
    }

    /// 收藏集合的廉价指纹，与顺序无关。
    fn liked_fingerprint(&self) -> u64 {
        self.liked_tracks()
            .iter()
            .fold(0u64, |acc, id| acc ^ id.0.rotate_left(17))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::PathBuf;

    use capstan_core::{Track, TrackId};

    use super::{DAILY_LIMIT, daily_ids, date_key, dedupe_key, today_badge, today_label};

    fn track(name: &str, artist: Option<&str>, album: Option<&str>) -> Track {
        let path = PathBuf::from(format!("/music/{name}.flac"));
        let mut track = Track::fallback(&path);
        track.artist = artist.map(str::to_owned);
        track.album = album.map(str::to_owned);
        track
    }

    fn library(count: usize, artist: &str) -> Vec<Track> {
        (0..count)
            .map(|index| {
                track(
                    &format!("{artist}-{index}"),
                    Some(artist),
                    Some(&format!("专辑{artist}")),
                )
            })
            .collect()
    }

    fn many_artists(count: usize) -> Vec<Track> {
        (0..count)
            .map(|index| {
                track(
                    &format!("song-{index}"),
                    Some(&format!("artist-{index}")),
                    Some(&format!("album-{}", index / 4)),
                )
            })
            .collect()
    }

    #[test]
    fn date_key_is_yyyymmdd_in_local_time() {
        let date = chrono::NaiveDate::from_ymd_opt(2026, 11, 29)
            .and_then(|d| d.and_hms_opt(12, 0, 0))
            .and_then(|d| d.and_local_timezone(chrono::Local).single())
            .expect("测试日期应当有效");
        assert_eq!(date_key(date), 20_261_129);
        assert_eq!(today_label(date), "11 月 29 日");
        assert_eq!(today_badge(date), "NOV 29");
    }

    #[test]
    fn same_day_and_library_is_stable() {
        let tracks = many_artists(60);
        let liked = HashSet::new();
        let first = daily_ids(&tracks, &liked, &[], 20_261_129);
        let again = daily_ids(&tracks, &liked, &[], 20_261_129);
        assert_eq!(first, again, "同一天同一份曲库必须给出同一份歌单");
    }

    #[test]
    fn a_new_day_shuffles_the_pick() {
        let tracks = many_artists(60);
        let liked = HashSet::new();
        let today = daily_ids(&tracks, &liked, &[], 20_261_129);
        let tomorrow = daily_ids(&tracks, &liked, &[], 20_261_130);
        assert_ne!(today, tomorrow, "跨天应当换一批歌");
    }

    #[test]
    fn small_libraries_keep_every_playable_track() {
        let tracks = many_artists(7);
        let picked = daily_ids(&tracks, &HashSet::new(), &[], 20_261_129);
        assert_eq!(picked.len(), 7);
        let expected: HashSet<TrackId> = tracks.iter().map(|track| track.id).collect();
        assert_eq!(picked.into_iter().collect::<HashSet<_>>(), expected);
    }

    #[test]
    fn empty_library_picks_nothing() {
        assert!(daily_ids(&[], &HashSet::new(), &[], 20_261_129).is_empty());
    }

    #[test]
    fn unplayable_tracks_are_never_picked() {
        let mut tracks = many_artists(30);
        tracks[0].path = PathBuf::from("/music/broken.wma");
        let picked = daily_ids(&tracks, &HashSet::new(), &[], 20_261_129);
        assert_eq!(picked.len(), DAILY_LIMIT);
        assert!(
            !picked.contains(&tracks[0].id),
            "引擎播不了的曲目不该占名额"
        );
    }

    #[test]
    fn one_artist_cannot_take_over_the_list() {
        let mut tracks = library(40, "单一大合集");
        tracks.extend(many_artists(40));
        let picked = daily_ids(&tracks, &HashSet::new(), &[], 20_261_129);
        let same_artist: Vec<&Track> = tracks
            .iter()
            .filter(|track| track.artist.as_deref() == Some("单一大合集"))
            .filter(|track| picked.contains(&track.id))
            .collect();
        assert!(
            same_artist.len() <= super::ARTIST_CAP,
            "同一位艺术家入选了 {} 首，超过上限",
            same_artist.len()
        );
    }

    #[test]
    fn favorites_win_a_sizeable_share() {
        let tracks = many_artists(80);
        let liked: HashSet<TrackId> = tracks.iter().take(20).map(|track| track.id).collect();
        let picked = daily_ids(&tracks, &liked, &[], 20_261_129);
        let liked_picked = picked.iter().filter(|id| liked.contains(id)).count();
        assert!(
            liked_picked >= 5,
            "收藏曲目只入选了 {liked_picked} 首，推荐没有照顾到熟悉的好歌"
        );
        assert_eq!(picked.len(), DAILY_LIMIT);
    }

    #[test]
    fn recently_played_tracks_are_devalued_but_still_usable() {
        let tracks = many_artists(40);
        let recent: Vec<TrackId> = tracks.iter().take(10).map(|track| track.id).collect();
        let picked = daily_ids(&tracks, &HashSet::new(), &recent, 20_261_129);
        let recent_picked = picked.iter().filter(|id| recent.contains(id)).count();
        assert!(
            recent_picked < picked.len() / 2,
            "刚播过的歌占了一半以上，长尾没被照顾"
        );
    }

    #[test]
    fn tracks_without_tags_are_still_recommended() {
        let mut tracks = vec![
            track("anonymous-1", None, None),
            track("anonymous-2", None, None),
            track("anonymous-3", None, None),
            track("anonymous-4", None, None),
        ];
        tracks.extend(many_artists(30));
        let picked = daily_ids(&tracks, &HashSet::new(), &[], 20_261_129);
        let anonymous = tracks
            .iter()
            .filter(|track| track.artist.is_none())
            .filter(|track| picked.contains(&track.id))
            .count();
        assert!(
            anonymous >= 2,
            "无标签曲目只入选了 {anonymous} 首，去重键把无标签的当成同一位艺术家了"
        );
    }

    #[test]
    fn dedupe_key_falls_back_from_artist_to_album_to_track() {
        let with_artist = track("a", Some("artist"), Some("album"));
        let with_album = track("b", None, Some("album"));
        let bare = track("c", None, None);
        assert_eq!(dedupe_key(&with_artist), "artist:artist");
        assert_eq!(dedupe_key(&with_album), "album:album");
        assert_eq!(dedupe_key(&bare), format!("track:{}", bare.id));
    }
}
