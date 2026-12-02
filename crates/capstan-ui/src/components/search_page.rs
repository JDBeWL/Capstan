//! 搜索页。未输入时画探索网格（从专辑分组派生），输入中画「最佳结果」+「艺人、专辑、歌单」区块。
//! 输入框只有顶栏那一份；歌曲结果由 [`crate::components::TrackList`]（曲库可见投影）承载，这里不另建列表。

use std::collections::HashSet;
use std::rc::Rc;

use capstan_core::{AlbumGroup, ArtistGroup, Track, TrackId};

use crate::components::SearchBox;
use crate::components::detail::{HeroInfo, hero_for};
use crate::cover::{CoverCache, CoverCacheEvent};
use crate::entities::{LibraryEntity, Scope, filter};
use crate::icon::Glyph;
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};
use crate::theme;

mod render;

/// 探索列表最多几项；两栏的行数由它切。
const BROWSE_MAX: usize = 12;
/// 探索列表排成两栏所需的最小宽度。再窄，专辑名只剩半行。
const BROWSE_TWO_COL_MIN_W: f32 = 560.0;
const BLOCK_MAX: usize = 4;
const TOP_W: f32 = 320.0;
const TOP_COVER: f32 = 120.0;
const ROW_THUMB: f32 = 36.0;
/// 一个分组栏的最小可读宽度。再窄，栏头「艺术家」本身就要折行。
const RESULT_COL_MIN_W: f32 = 150.0;
/// 三个分组栏并排所需最小宽度，三栏各 `RESULT_COL_MIN_W` + 栏间两条间距。
/// 达不到就退成单列。
const GROUPS_ROW_MIN_W: f32 = RESULT_COL_MIN_W * 3.0 + theme::GAP_XL * 2.0;

/// 探索列表排几栏。放得下两栏就两栏，否则一栏。
fn browse_columns(usable: f32) -> usize {
    if usable >= BROWSE_TWO_COL_MIN_W { 2 } else { 1 }
}

/// 分组栏一行放几栏。宽到能放下三栏才并排，否则单列。
fn group_columns(usable: f32, groups: usize) -> usize {
    if groups > 0 && usable >= GROUPS_ROW_MIN_W {
        groups
    } else {
        1
    }
}

/// 最佳结果与分组栏能否并排。按实际命中的分组数计算，空分组不占宽度，宽度不足时不合并且排。
fn results_side_by_side(usable: f32, groups: usize) -> bool {
    groups > 0
        && usable
            >= TOP_W
                + theme::GAP_XL
                + groups as f32 * RESULT_COL_MIN_W
                + (groups - 1) as f32 * theme::GAP_XL
}

pub struct SearchPage {
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    covers: Entity<CoverCache>,
    /// 顶栏放不下输入框时，这一页自己画一份；与顶栏共用同一个实例，查询状态只有一份。
    search: Entity<SearchBox>,
    /// 搜索结果的缓存；查询词、可见投影或曲库数据没变就不重新匹配全部分组。
    results: Option<SearchCache>,
    _subs: Vec<Subscription>,
}

#[derive(Clone, PartialEq, Eq)]
struct SearchKey {
    query: String,
    visible_generation: u64,
    content_revision: u64,
}

struct SearchCache {
    key: SearchKey,
    results: SearchResults,
    /// 当前结果里会用到封面的 id；封面完成事件据此过滤。
    cover_ids: HashSet<TrackId>,
}

/// 一帧搜索结果需要的全部数据，分组只保留要画的前几项。
struct SearchResults {
    total: usize,
    artist_total: usize,
    album_total: usize,
    list_total: usize,
    artists: Vec<ArtistGroup>,
    albums: Vec<AlbumGroup>,
    lists: Vec<(Scope, HeroInfo)>,
    top: Option<Track>,
}

impl SearchPage {
    pub fn new(
        library: Entity<LibraryEntity>,
        shell: Entity<ShellEntity>,
        covers: Entity<CoverCache>,
        search: Entity<SearchBox>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&library, |_, _, cx| cx.notify());
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        // 只对当前结果中等待的封面重绘；整页 observe 会在每次解码时重算分组与 Hero。
        let on_cover = cx.subscribe(&covers, |this, _, event: &CoverCacheEvent, cx| {
            let relevant = match event {
                CoverCacheEvent::Ready(key) => this
                    .results
                    .as_ref()
                    .is_some_and(|cache| cache.cover_ids.contains(&key.track_id())),
                CoverCacheEvent::Evicted => true,
            };
            if relevant {
                cx.notify();
            }
        });

        Self {
            library,
            shell,
            covers,
            search,
            results: None,
            _subs: {
                let mut subs = vec![observe, on_cover];
                subs.extend(change_subs);
                subs
            },
        }
    }

    fn sync_results(&mut self, query: &str, cx: &mut App) {
        let key = {
            let library = self.library.read(cx);
            SearchKey {
                query: query.to_owned(),
                visible_generation: library.visible_generation(),
                content_revision: library.content_revision(),
            }
        };
        if self.results.as_ref().is_some_and(|cache| cache.key == key) {
            return;
        }

        let terms = filter::parse_query(query);
        let (total, artist_total, album_total, list_total, artists, albums, lists, top) =
            App::update_entity(cx, &self.library, |library, app| {
                let total = library.visible_len();
                let all_artists = library.artists();
                let all_albums = library.albums();

                // 分组按名称匹配，与曲目匹配同口径（`filter::matches_name`）。
                // 分区块只画前 `BLOCK_MAX` 个，页头要的是命中总数，所以记命中下标而不是拷贝分组。
                let artist_hits: Vec<usize> = all_artists
                    .iter()
                    .enumerate()
                    .filter(|(_, group)| filter::matches_name(&group.name, &terms))
                    .map(|(index, _)| index)
                    .collect();
                let album_hits: Vec<usize> = all_albums
                    .iter()
                    .enumerate()
                    .filter(|(_, group)| filter::matches_name(&group.title, &terms))
                    .map(|(index, _)| index)
                    .collect();
                let artist_matches: Vec<ArtistGroup> = artist_hits
                    .iter()
                    .take(BLOCK_MAX)
                    .map(|&index| all_artists[index].clone())
                    .collect();
                let album_matches: Vec<AlbumGroup> = album_hits
                    .iter()
                    .take(BLOCK_MAX)
                    .map(|&index| all_albums[index].clone())
                    .collect();
                // 收藏是虚拟歌单，不在 `Collections` 里，匹配时必须先通过 `label_for` 取名字。
                let mut list_total = 0usize;
                let list_matches: Vec<(Scope, HeroInfo)> = library
                    .list_scopes()
                    .into_iter()
                    .filter_map(|scope| {
                        let name = library.label_for(&scope)?;
                        if !filter::matches_name(&name, &terms) {
                            return None;
                        }
                        let info = hero_for(library, &scope, app)?;
                        list_total += 1;
                        (list_total <= BLOCK_MAX).then_some((scope, info))
                    })
                    .collect();

                let top = if total > 0 {
                    library.visible_tracks(0..1).into_iter().next()
                } else {
                    None
                };

                (
                    total,
                    artist_hits.len(),
                    album_hits.len(),
                    list_total,
                    artist_matches,
                    album_matches,
                    list_matches,
                    top,
                )
            });

        let mut cover_ids = HashSet::new();
        for group in &artists {
            cover_ids.insert(group.representative);
        }
        for group in &albums {
            cover_ids.insert(group.representative);
        }
        for (_, info) in &lists {
            if let Some(id) = info.cover_id {
                cover_ids.insert(id);
            }
            if let Some(file) = &info.cover_file {
                cover_ids.insert(TrackId::from_path(file));
            }
        }
        if let Some(track) = &top {
            cover_ids.insert(track.id);
        }

        self.results = Some(SearchCache {
            key,
            results: SearchResults {
                total,
                artist_total,
                album_total,
                list_total,
                artists,
                albums,
                lists,
                top,
            },
            cover_ids,
        });
    }

    fn summary(&self, cx: &App) -> String {
        let library = self.library.read(cx);
        let query = library.query();
        let query = query.trim();
        if query.is_empty() {
            format!(
                "在 {} 首曲目里查找标题、艺术家或专辑",
                crate::common::thousands(library.len())
            )
        } else {
            format!("「{query}」的结果")
        }
    }
}

#[cfg(test)]
mod tests;
