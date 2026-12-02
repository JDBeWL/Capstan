//! 音乐库聚合页。集中呈现「我喜欢的音乐」、喜欢曲目快捷网格、自建歌单与分类切换浏览。

use std::collections::HashSet;
use std::rc::Rc;

use capstan_core::{AlbumGroup, ArtistGroup, Track, TrackId};

use crate::common::{thousands, tooltip};
use crate::components::detail::{HeroInfo, hero_for};
use crate::cover::{CoverCache, CoverCacheEvent};
use crate::entities::{FAVORITES_NAME, LibraryEntity, Scope};
use crate::icon::{Glyph, icon, icon_inherit};
use crate::platform::*;
use crate::shell::{Breakpoint, NavSection, ShellEntity};
use crate::theme;

mod render;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HubTab {
    Playlists,
    Albums,
    Artists,
    Tracks,
}

impl HubTab {
    const ALL: [Self; 4] = [Self::Playlists, Self::Albums, Self::Artists, Self::Tracks];

    fn label(self) -> &'static str {
        match self {
            Self::Playlists => "全部歌单",
            Self::Albums => "专辑",
            Self::Artists => "艺术家",
            Self::Tracks => "全部曲目",
        }
    }
}

pub struct LibraryHub {
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    covers: Entity<CoverCache>,
    tab: HubTab,
    scroll: ScrollHandle,
    /// 聚合页的重型派生。之前每次渲染都扫描收藏并克隆全部分组，
    /// 侧栏封面每落一张就重算一次。这里按内容代次缓存。
    data: Option<Rc<HubData>>,
    _subs: Vec<Subscription>,
}

struct HubData {
    revision: u64,
    total_tracks: usize,
    liked_count: usize,
    quick: Vec<Track>,
    lists: Vec<(Scope, HeroInfo)>,
    albums: Rc<Vec<AlbumGroup>>,
    artists: Rc<Vec<ArtistGroup>>,
}

impl LibraryHub {
    pub fn new(
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        covers: Entity<CoverCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe_library = cx.observe(&library, |_, _, cx| cx.notify());
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        let user_sub = library
            .read(cx)
            .user_data()
            .map(|signal| cx.subscribe(&signal, |_, _, _, cx| cx.notify()));
        let observe_shell = cx.observe(&shell, |_, _, cx| cx.notify());
        let on_cover = cx.subscribe(&covers, |_, _, event: &CoverCacheEvent, cx| {
            if matches!(event, CoverCacheEvent::Ready(_) | CoverCacheEvent::Evicted) {
                cx.notify();
            }
        });

        Self {
            shell,
            library,
            covers,
            tab: HubTab::Playlists,
            scroll: ScrollHandle::new(),
            data: None,
            _subs: {
                let mut subs = vec![observe_library, observe_shell, on_cover];
                subs.extend(user_sub);
                subs.extend(change_subs);
                subs
            },
        }
    }

    fn set_tab(&mut self, tab: HubTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            cx.notify();
        }
    }

    fn sync_data(&mut self, cx: &mut App) {
        let revision = self.library.read(cx).content_revision();
        if self
            .data
            .as_ref()
            .is_some_and(|data| data.revision == revision)
        {
            return;
        }

        let (total_tracks, liked_count, quick, lists, albums, artists) =
            App::update_entity(cx, &self.library, |library, app| {
                let total_tracks = library.len();
                let liked_ids = library.liked_tracks(app);
                let liked_count = liked_ids.len();

                let mut seen = HashSet::new();
                let mut quick: Vec<Track> = Vec::with_capacity(12);
                for id in liked_ids {
                    if quick.len() >= 12 {
                        break;
                    }
                    if seen.insert(id)
                        && let Some(track) = library.playlist().by_id(id)
                    {
                        quick.push(track.clone());
                    }
                }
                if quick.is_empty() {
                    for track in library.tracks().iter().take(12) {
                        quick.push(track.clone());
                    }
                }

                let lists: Vec<(Scope, HeroInfo)> = library
                    .list_scopes()
                    .into_iter()
                    .filter(|scope| !matches!(scope, Scope::Favorites))
                    .filter_map(|scope| hero_for(library, &scope, app).map(|info| (scope, info)))
                    .collect();

                // `albums()` / `artists()` 本身已是 Rc 缓存，直接持有，不再复制整组。
                let albums = library.albums();
                let artists = library.artists();

                (total_tracks, liked_count, quick, lists, albums, artists)
            });

        self.data = Some(Rc::new(HubData {
            revision,
            total_tracks,
            liked_count,
            quick,
            lists,
            albums,
            artists,
        }));
    }
}
