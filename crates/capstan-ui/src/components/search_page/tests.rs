// 不写 `use super::*`，`platform::*` 里的 gpui `test` 过程宏会遮蔽内置 `#[test]`。
use std::collections::BTreeMap;

use capstan_plugin_api::{MediaItem, MediaItemId, MediaKind};

use super::{
    SearchScopeTab, browse_columns, group_columns, partition_plugin_items, results_side_by_side,
};
use crate::entities::searching;

fn fake_media(id: &str, kind: MediaKind, title: &str) -> MediaItem {
    MediaItem {
        id: MediaItemId::parse(id).expect("valid id"),
        kind,
        title: title.to_owned(),
        subtitle: None,
        artist: None,
        album: None,
        duration_ms: None,
        cover_url: None,
        track_no: None,
        disc_no: None,
        year: None,
        format_hint: None,
        bitrate_kbps: None,
        is_live: false,
        extra: BTreeMap::new(),
    }
}

#[test]
fn a_typed_query_puts_the_page_in_result_mode() {
    assert!(searching("城市"));
}

#[test]
fn an_untouched_box_is_not_searching() {
    assert!(!searching(""));
    assert!(!searching("   "));
}

#[test]
fn only_an_explicit_all_sources_scope_searches_every_plugin() {
    let plugin = Some(("music.example", "示例音源"));

    assert_eq!(
        SearchScopeTab::ActiveSource.remote_target(None),
        (false, None)
    );
    assert_eq!(
        SearchScopeTab::ActiveSource.remote_target(plugin),
        (false, plugin)
    );
    assert_eq!(SearchScopeTab::Local.remote_target(plugin), (false, None));
    assert_eq!(SearchScopeTab::AllSources.remote_target(None), (true, None));
    assert_eq!(
        SearchScopeTab::AllSources.remote_target(plugin),
        (true, None)
    );
}

#[test]
fn browse_list_drops_to_one_column_when_narrow() {
    assert_eq!(browse_columns(0.0), 1, "窄屏一栏，专辑名才有整行宽度");
    assert_eq!(browse_columns(440.0), 1, "560px 窗口下的搜索页主区");
    assert_eq!(browse_columns(560.0), 2);
    assert_eq!(browse_columns(4000.0), 2, "再宽也不再增加栏数");
}

#[test]
fn result_groups_go_single_column_when_three_would_be_cramped() {
    assert_eq!(
        group_columns(440.0, 3),
        1,
        "窄屏三栏每栏只剩约 130px，读不了"
    );
    assert_eq!(group_columns(520.0, 3), 3);
    assert_eq!(group_columns(520.0, 2), 2, "只命中两组就排两组，不硬凑三栏");
}

#[test]
fn side_by_side_only_when_every_remaining_group_fits() {
    assert!(!results_side_by_side(440.0, 3));
    assert!(!results_side_by_side(440.0, 1), "320 + 间距 + 150 仍放不下");
    assert!(results_side_by_side(500.0, 1));
    assert!(results_side_by_side(850.0, 3));
    assert!(
        !results_side_by_side(850.0, 0),
        "没有分组可并排时不能让最佳结果被挤成半宽"
    );
}

#[test]
fn plugin_search_partitions_artists_albums_playlists_and_picks_exact_artist_best_match() {
    let items = vec![
        fake_media("art:1", MediaKind::Artist, "八木海莉"),
        fake_media("alb:1", MediaKind::Album, "all = one"),
        fake_media("pl:1", MediaKind::Playlist, "八木海莉精选"),
        fake_media("song:1", MediaKind::Track, "PERFECT END"),
    ];
    let partitioned = partition_plugin_items(&items, "八木海莉");
    assert_eq!(partitioned.artists.len(), 1);
    assert_eq!(partitioned.albums.len(), 1);
    assert_eq!(partitioned.playlists.len(), 1);
    assert_eq!(partitioned.tracks.len(), 1);
    assert_eq!(
        partitioned.best_match.as_ref().map(|m| m.kind),
        Some(MediaKind::Artist)
    );

    let song_query = partition_plugin_items(&items, "perfect end");
    assert_eq!(
        song_query.best_match.as_ref().map(|m| m.id.as_str()),
        Some("song:1")
    );
}
