// 不要写 `use super::*`。会把 `crate::platform::*` 里的 gpui `test` 宏带进来，
// 遮蔽内置 `#[test]`。
use super::HeroInfo;
use capstan_core::{Track, TrackId};
use std::time::Duration;

#[test]
fn album_insets_give_way_to_the_title_in_narrow_windows() {
    assert_eq!(super::album_inset(400.0), crate::theme::GAP_XL);
    assert_eq!(super::album_inset(164.0), 12.0);
    assert_eq!(super::album_inset(140.0), 0.0);
    assert_eq!(super::album_inset(-10.0), 0.0);
}

/// 造一首曲目；`AlbumGroup` / `ArtistGroup` 的聚合字段私有，只能由真实分组函数得出。
fn track(id: u64, title: &str, album: &str, artist: &str, secs: Option<u64>) -> Track {
    Track {
        id: TrackId(id),
        path: std::path::PathBuf::from(format!("/music/{id}.mp3")),
        source: capstan_core::TrackSource::Local,
        temporary: false,
        title: title.to_string(),
        artist: Some(artist.to_string()),
        album: Some(album.to_string()),
        track_no: None,
        duration: secs.map(Duration::from_secs),
        has_cover: false,
        audio: capstan_core::AudioInfo::default(),
        sources: capstan_core::FieldSources::default(),
        stamp: capstan_core::FileStamp::default(),
        bpm_tag: None,
        album_artist: None,
        disc_no: None,
        year: None,
        external_cover: None,
    }
}

/// 专辑页的「关注」要恰好一位艺术家，多人字段拆开后的那一位才是艺术家页的名字。
#[test]
fn album_follow_target_only_exists_for_a_single_artist() {
    let single = capstan_core::group_by_album(&[track(1, "a", "独集", "林一", None)]);
    assert_eq!(
        HeroInfo::from_album(&single[0]).follow_target(),
        Some("林一"),
        "单人专辑仍然要能关注"
    );

    let multi = capstan_core::group_by_album(&[track(2, "b", "合辑", "甲 / 乙", None)]);
    assert_eq!(
        HeroInfo::from_album(&multi[0]).follow_target(),
        None,
        "整串「甲 / 乙」不是任何一位艺术家的名字，关注了也匹配不上"
    );
}

#[test]
fn album_hero_titles_the_album_and_subtitles_the_artist() {
    let tracks = vec![
        track(1, "a", "城市漫游", "林一", None),
        track(2, "b", "城市漫游", "林一", None),
        track(3, "c", "城市漫游", "林一", None),
    ];
    let groups = capstan_core::group_by_album(&tracks);
    let info = HeroInfo::from_album(&groups[0]);

    assert_eq!(info.title, "城市漫游");
    assert_eq!(info.tag, "专辑");
    assert_eq!(info.subtitle, "林一");
    assert_eq!(info.meta, "3 首");
}

#[test]
fn album_hero_reports_duration_when_every_track_is_known() {
    let tracks = vec![
        track(1, "a", "A", "X", Some(60)),
        track(2, "b", "A", "X", Some(65)),
    ];
    let groups = capstan_core::group_by_album(&tracks);
    let info = HeroInfo::from_album(&groups[0]);

    // `format_duration` 的口径是 `M:SS`，分钟不补零。
    assert_eq!(info.meta, "2 首 │ 2:05");
}

#[test]
fn album_hero_omits_duration_when_any_track_is_unknown() {
    let tracks = vec![
        track(1, "a", "A", "X", Some(60)),
        track(2, "b", "A", "X", None),
    ];
    let groups = capstan_core::group_by_album(&tracks);
    let info = HeroInfo::from_album(&groups[0]);

    assert_eq!(info.meta, "2 首");
}

#[test]
fn album_hero_with_multiple_artists_says_various() {
    let tracks = vec![
        track(1, "a", "合辑", "A", None),
        track(2, "b", "合辑", "B", None),
    ];
    let groups = capstan_core::group_by_album(&tracks);
    let info = HeroInfo::from_album(&groups[0]);

    assert_eq!(info.subtitle, capstan_core::VARIOUS_ARTISTS);
}

#[test]
fn artist_hero_subtitles_the_album_count() {
    let tracks = vec![
        track(1, "a", "Lo-Fi Beats", "Chill Studio", None),
        track(2, "b", "Night Drive", "Chill Studio", None),
    ];
    let groups = capstan_core::group_by_artist(&tracks);
    let info = HeroInfo::from_artist(&groups[0]);

    assert_eq!(info.title, "Chill Studio");
    assert_eq!(info.tag, "艺术家");
    assert_eq!(info.subtitle, "2 张专辑");
    assert_eq!(info.meta, "2 首");
}

#[test]
fn title_is_never_blank() {
    // 分组保证标题非空，无标签的曲目归「未知专辑」。
    let tracks = vec![track(1, "a", "", "", None)];
    let groups = capstan_core::group_by_album(&tracks);
    let info = HeroInfo::from_album(&groups[0]);

    assert!(!info.title.trim().is_empty());
}

#[test]
fn artist_hero_follows_the_artist_itself() {
    let tracks = vec![track(1, "a", "Lo-Fi Beats", "Chill Studio", None)];
    let info = HeroInfo::from_artist(&capstan_core::group_by_artist(&tracks)[0]);
    assert_eq!(info.follow_target(), Some("Chill Studio"));
}

#[test]
fn album_hero_follows_its_single_artist() {
    let tracks = vec![track(1, "a", "城市漫游", "林一", None)];
    let info = HeroInfo::from_album(&capstan_core::group_by_album(&tracks)[0]);
    assert_eq!(info.follow_target(), Some("林一"));
}

#[test]
fn album_with_several_artists_has_no_follow_target() {
    let tracks = vec![
        track(1, "a", "合辑", "A", None),
        track(2, "b", "合辑", "B", None),
    ];
    let info = HeroInfo::from_album(&capstan_core::group_by_album(&tracks)[0]);
    assert_eq!(info.follow_target(), None);
}

#[test]
fn album_without_artist_has_no_follow_target() {
    let tracks = vec![track(1, "a", "城市漫游", "", None)];
    let info = HeroInfo::from_album(&capstan_core::group_by_album(&tracks)[0]);
    assert_eq!(info.follow_target(), None, "空艺术家不该给出关注对象");
}

/// 多人字段要拆成各自可点的人名。整串不是任何一位艺术家的名字，点进去只会是空页。
#[test]
fn album_hero_lists_each_artist_separately() {
    let tracks = vec![track(1, "a", "合辑", "picco / どーばみん / KMNZ", None)];
    let info = HeroInfo::from_album(&capstan_core::group_by_album(&tracks)[0]);

    assert_eq!(info.subtitle, "picco / どーばみん / KMNZ");
    assert_eq!(info.artist_names(), vec!["picco", "どーばみん", "KMNZ"]);
}

/// 群星是合辑的占位名，不是谁的名字，点进去只会是一个空页。
#[test]
fn various_artists_hero_has_no_artist_links() {
    let tracks = vec![
        track(1, "a", "合辑", "A", None),
        track(2, "b", "合辑", "B", None),
    ];
    let info = HeroInfo::from_album(&capstan_core::group_by_album(&tracks)[0]);

    assert_eq!(info.subtitle, capstan_core::VARIOUS_ARTISTS);
    assert!(info.artist_names().is_empty());
}

/// 艺术家页的副标题是「N 张专辑」，不是人名，不该变成链接。
#[test]
fn artist_hero_has_no_artist_links() {
    let tracks = vec![track(1, "a", "Lo-Fi Beats", "Chill Studio", None)];
    let info = HeroInfo::from_artist(&capstan_core::group_by_artist(&tracks)[0]);

    assert!(info.artist_names().is_empty());
}
