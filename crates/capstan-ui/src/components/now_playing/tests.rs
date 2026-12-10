// 不写 `use super::*`，`crate::platform::*` 里的 gpui `test` 过程宏会遮蔽内置 `#[test]`。
use super::shown_artists;
use capstan_core::UNKNOWN_ARTIST;

/// 一栏里列的是人，不是标签原文，`23.exe/初音ミク` 必须拆成两位。
#[test]
fn a_collaboration_credit_lists_each_artist() {
    assert_eq!(
        shown_artists(Some("23.exe/初音ミク")),
        ["23.exe", "初音ミク"]
    );
    assert_eq!(
        shown_artists(Some("初星学園, SHiNTA")),
        ["初星学園", "SHiNTA"],
        "逗号也是分隔符"
    );
    assert_eq!(
        shown_artists(Some("カンザキイオリ/25時、ナイトコードで。")),
        ["カンザキイオリ", "25時、ナイトコードで。"],
        "顿号属于组合名本身，不能切开"
    );
}

/// 拆出来的名字必须与艺术家分组同名，否则统计与关注按钮查不到对应条目。
#[test]
fn split_names_match_the_artist_groups() {
    let track = capstan_core::Track {
        artist: Some("23.exe/初音ミク".to_owned()),
        ..capstan_core::Track::fallback(std::path::Path::new("/music/a.flac"))
    };
    assert_eq!(
        shown_artists(track.artist.as_deref()),
        capstan_core::artist_keys(&track)
    );
}

/// 没有艺术家就一行都不列，整张卡不画。
#[test]
fn no_artist_lists_nothing() {
    assert!(shown_artists(None).is_empty());
    assert!(shown_artists(Some("   ")).is_empty());
    assert!(shown_artists(Some("/")).is_empty());
    assert!(
        !shown_artists(None).contains(&UNKNOWN_ARTIST),
        "「未知艺术家」不该占一行"
    );
}
