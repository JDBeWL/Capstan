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
            _subs: vec![observe_library, observe_shell, on_cover],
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
            App::update_entity(cx, &self.library, |library, _| {
                let total_tracks = library.len();
                let liked_ids = library.liked_tracks();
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
                    .filter_map(|scope| hero_for(library, &scope).map(|info| (scope, info)))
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

impl Render for LibraryHub {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let breakpoint = self.shell.read(cx).breakpoint();
        let grid_cols = self.shell.read(cx).grid_columns().clamp(2, 5);
        let h_pad = if breakpoint == Breakpoint::Narrow {
            20.0
        } else {
            40.0
        };

        self.sync_data(cx);
        let Some(data) = self.data.as_ref() else {
            return div().into_any_element();
        };
        let (total_tracks, liked_count) = (data.total_tracks, data.liked_count);
        let quick_tracks = &data.quick;
        let lists = &data.lists;
        let albums = data.albums.as_slice();
        let artists = data.artists.as_slice();

        let liked_card = self.liked_feature_card(liked_count, quick_tracks);
        let quick_grid = self.quick_tracks_grid(breakpoint, quick_tracks, cx);

        let top_hero = if breakpoint == Breakpoint::Narrow {
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(theme::GAP_LG))
                .child(liked_card)
                .child(quick_grid)
                .into_any_element()
        } else {
            div()
                .flex_none()
                .flex()
                .items_stretch()
                .gap(px(theme::GAP_XL))
                .child(div().w(relative(0.38)).min_w(px(260.)).child(liked_card))
                .child(div().flex_1().min_w_0().child(quick_grid))
                .into_any_element()
        };

        let body = match self.tab {
            HubTab::Playlists => self.playlists_grid(grid_cols, lists, cx),
            HubTab::Albums => self.albums_grid(grid_cols, albums, cx),
            HubTab::Artists => self.artists_grid(grid_cols, artists, cx),
            HubTab::Tracks => self.tracks_summary(total_tracks),
        };

        let inner = div()
            .w_full()
            .max_w(px(theme::CONTENT_MAX_W))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XL))
            .px(px(h_pad))
            .pt(px(theme::GAP_XL))
            .pb(px(theme::GAP_XL * 1.5))
            .child(self.header_row())
            .child(top_hero)
            .child(self.tab_bar(cx))
            .child(body);

        let scroll_view = div()
            .id("library-hub-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(inner);

        div()
            .relative()
            .size_full()
            .child(scroll_view)
            .child(crate::common::scroll::scrollbar(
                &self.scroll,
                "library-hub-scrollbar",
            ))
            .into_any_element()
    }
}

impl LibraryHub {
    fn header_row(&self) -> AnyElement {
        let create_lib = self.library.clone();
        let create_shell = self.shell.clone();
        let import_lib = self.library.clone();

        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_MD))
            .child(
                div()
                    .text_size(px(30.))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_color(theme::text())
                    .child("音乐库"),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .child(
                        div()
                            .id("hub-new-playlist")
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .px(px(14.))
                            .py(px(7.))
                            .rounded(px(theme::radius_sm()))
                            .bg(theme::elevated())
                            .text_size(px(theme::FONT_BODY))
                            .font_weight(theme::WEIGHT_BUTTON)
                            .text_color(theme::text())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::hover()))
                            .on_click(move |_, _, cx| {
                                let created = create_lib.update(cx, |library, cx| {
                                    let name =
                                        format!("新歌单 {}", library.collections().len() + 1);
                                    library.create_collection(&name, cx).map(Scope::Collection)
                                });
                                if let Some(scope) = created {
                                    crate::shell::enter_scope_from_here(
                                        scope,
                                        &create_shell,
                                        &create_lib,
                                        cx,
                                    );
                                }
                            })
                            .child(icon_inherit(Glyph::Plus, 15.))
                            .child("新建歌单"),
                    )
                    .child(
                        div()
                            .id("hub-import")
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .px(px(14.))
                            .py(px(7.))
                            .rounded(px(theme::radius_sm()))
                            .bg(theme::elevated())
                            .text_size(px(theme::FONT_BODY))
                            .font_weight(theme::WEIGHT_BUTTON)
                            .text_color(theme::text())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::hover()))
                            .on_click(move |_, _, cx| {
                                import_lib.update(cx, LibraryEntity::open_dialog);
                            })
                            .child(icon_inherit(Glyph::Folder, 15.))
                            .child("导入文件夹"),
                    ),
            )
            .into_any_element()
    }

    fn liked_feature_card(&self, liked_count: usize, quick: &[Track]) -> AnyElement {
        let shell = self.shell.clone();
        let library = self.library.clone();
        let play_shell = self.shell.clone();
        let play_library = self.library.clone();

        let preview_lines: Vec<String> = quick
            .iter()
            .take(3)
            .map(|t| {
                if let Some(artist) = &t.artist {
                    format!("{} · {artist}", t.title)
                } else {
                    t.title.clone()
                }
            })
            .collect();

        let card_bg = if theme::is_endfield() {
            theme::elevated()
        } else {
            theme::active_row_bg()
        };
        let title_color = if theme::is_endfield() {
            theme::text()
        } else {
            theme::active_row_fg()
        };

        div()
            .id("hub-liked-card")
            .h(px(232.))
            .p(px(22.))
            .rounded(px(theme::radius_lg()))
            .bg(card_bg)
            .shadow(theme::card_shadow())
            .cursor_pointer()
            .flex()
            .flex_col()
            .justify_between()
            .on_click(move |_, _, cx| {
                crate::shell::enter_scope_from_here(Scope::Favorites, &shell, &library, cx);
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .children(if preview_lines.is_empty() {
                        vec![
                            div()
                                .text_size(px(theme::FONT_BODY))
                                .text_color(theme::text_muted())
                                .child("点击歌曲旁的红心，把常听旋律收进这里")
                                .into_any_element(),
                        ]
                    } else {
                        preview_lines
                            .into_iter()
                            .map(|line| {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_muted())
                                    .child(line)
                                    .into_any_element()
                            })
                            .collect()
                    }),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_end()
                    .justify_between()
                    .gap(px(theme::GAP_MD))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(22.))
                                    .font_weight(FontWeight::EXTRA_BOLD)
                                    .text_color(title_color)
                                    .child(FAVORITES_NAME),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::FONT_BODY))
                                    .text_color(title_color.opacity(0.82))
                                    .child(format!("{} 首歌曲", thousands(liked_count))),
                            ),
                    )
                    .child(
                        div()
                            .id("hub-liked-play")
                            .flex_none()
                            .size(px(44.))
                            .rounded(px(theme::radius_pill()))
                            .bg(theme::accent())
                            .shadow(theme::card_shadow())
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::accent_hover()))
                            .tooltip(tooltip::builder("播放我喜欢的音乐"))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                play_library.update(cx, |library, cx| {
                                    library.enter_favorites(cx);
                                    library.play_first_playable(cx);
                                });
                                play_shell.update(cx, |shell, cx| {
                                    shell.set_nav(NavSection::Tracks, cx);
                                });
                            })
                            .child(icon(Glyph::Play, 18., theme::text_on_accent())),
                    ),
            )
            .into_any_element()
    }

    fn quick_tracks_grid(
        &self,
        breakpoint: Breakpoint,
        tracks: &[Track],
        cx: &mut App,
    ) -> AnyElement {
        if tracks.is_empty() {
            let import_lib = self.library.clone();
            return div()
                .h(px(232.))
                .rounded(px(theme::radius_lg()))
                .bg(theme::elevated())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::GAP_SM))
                .child(
                    div()
                        .text_size(px(theme::FONT_SUBTITLE))
                        .font_weight(theme::WEIGHT_TITLE)
                        .text_color(theme::text())
                        .child("还没有收藏或曲库记录"),
                )
                .child(
                    div()
                        .id("hub-empty-import")
                        .px(px(16.))
                        .py(px(8.))
                        .rounded(px(theme::radius_sm()))
                        .bg(theme::active_row_bg())
                        .text_size(px(theme::FONT_BODY))
                        .font_weight(theme::WEIGHT_BUTTON)
                        .text_color(theme::active_row_fg())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::accent()).text_color(theme::text_on_accent()))
                        .on_click(move |_, _, cx| {
                            import_lib.update(cx, LibraryEntity::open_dialog);
                        })
                        .child("选择音乐文件夹"),
                )
                .into_any_element();
        }

        let cols = match breakpoint {
            Breakpoint::Wide => 3,
            Breakpoint::Medium => 2,
            Breakpoint::Narrow => 1,
        };
        let rows_count = 4usize;
        let max_items = cols * rows_count;
        let items: Vec<&Track> = tracks.iter().take(max_items).collect();

        let mut grid = div().flex().flex_col().gap(px(6.)).w_full();
        for (r_idx, chunk) in items.chunks(cols).enumerate() {
            let mut row = div().flex().items_center().gap(px(8.)).w_full();
            for (c_idx, track) in chunk.iter().enumerate() {
                row = row.child(self.quick_track_cell(r_idx * cols + c_idx, track, cx));
            }
            for _ in chunk.len()..cols {
                row = row.child(div().flex_1().min_w_0().h(px(52.)));
            }
            grid = grid.child(row);
        }

        div()
            .flex()
            .flex_col()
            .justify_between()
            .h(px(232.))
            .child(grid)
            .into_any_element()
    }

    fn quick_track_cell(&self, idx: usize, track: &Track, cx: &mut App) -> AnyElement {
        let id = track.id;
        let library = self.library.clone();
        let cover = crate::common::cover::thumb(
            &self.covers,
            &self.library,
            id,
            38.0,
            theme::radius_sm(),
            Glyph::Music,
            crate::common::cover::initial_of(&track.title),
            cx,
        );
        let subtitle = track.artist.clone().unwrap_or_default();

        div()
            .id(("hub-quick-track", idx))
            .flex_1()
            .min_w_0()
            .h(px(52.))
            .px(px(8.))
            .rounded(px(theme::radius_sm()))
            .flex()
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .hover(|s| s.bg(theme::hover()))
            .on_click(move |_, _, cx| {
                library.update(cx, |library, cx| {
                    library.activate(id, cx);
                });
            })
            .child(cover)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::FONT_BODY))
                            .font_weight(theme::WEIGHT_BUTTON)
                            .text_color(theme::text())
                            .child(track.title.clone()),
                    )
                    .when(!subtitle.is_empty(), |col| {
                        col.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child(subtitle),
                        )
                    }),
            )
            .into_any_element()
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut bar = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM));

        for (index, tab) in HubTab::ALL.iter().copied().enumerate() {
            let active = self.tab == tab;
            bar = bar.child(
                div()
                    .id(("hub-tab", index))
                    .px(px(14.))
                    .py(px(7.))
                    .rounded(px(theme::radius_sm()))
                    .cursor_pointer()
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(FontWeight::BOLD)
                    .bg(if active {
                        if theme::is_endfield() {
                            theme::accent()
                        } else {
                            theme::active_row_bg()
                        }
                    } else {
                        theme::transparent()
                    })
                    .text_color(if active {
                        if theme::is_endfield() {
                            theme::text_on_accent()
                        } else {
                            theme::active_row_fg()
                        }
                    } else {
                        theme::text_muted()
                    })
                    .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
                    .child(tab.label()),
            );
        }

        bar.into_any_element()
    }

    fn playlists_grid(&self, cols: usize, lists: &[(Scope, HeroInfo)], cx: &mut App) -> AnyElement {
        let mut cards: Vec<AnyElement> = lists
            .iter()
            .enumerate()
            .map(|(idx, (scope, info))| self.playlist_card(idx, scope.clone(), info, cx))
            .collect();

        let create_lib = self.library.clone();
        let create_shell = self.shell.clone();
        cards.push(
            div()
                .id("hub-create-card")
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(8.))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let created = create_lib.update(cx, |library, cx| {
                        let name = format!("新歌单 {}", library.collections().len() + 1);
                        library.create_collection(&name, cx).map(Scope::Collection)
                    });
                    if let Some(scope) = created {
                        crate::shell::enter_scope_from_here(scope, &create_shell, &create_lib, cx);
                    }
                })
                .child(
                    div()
                        .w_full()
                        .h(px(176.))
                        .rounded(px(theme::radius_lg()))
                        .bg(theme::elevated())
                        .border_1()
                        .border_color(theme::border())
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .text_color(theme::text_muted())
                        .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
                        .child(icon_inherit(Glyph::Plus, 28.))
                        .child(
                            div()
                                .text_size(px(theme::FONT_BODY))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .child("新建歌单"),
                        ),
                )
                .into_any_element(),
        );

        chunk_grid("hub-playlist-row", cols, cards)
    }

    fn playlist_card(&self, idx: usize, scope: Scope, info: &HeroInfo, cx: &mut App) -> AnyElement {
        let cover_size = 176.0;
        let cover = crate::common::cover::list_cover(
            &self.covers,
            &self.library,
            cover_size,
            theme::radius_lg(),
            info.cover_file.as_deref(),
            info.cover_id,
            &info.title,
            cx,
        );
        let shell = self.shell.clone();
        let library = self.library.clone();
        let card = div()
            .id(("hub-playlist-card", idx))
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                crate::shell::enter_scope_from_here(scope.clone(), &shell, &library, cx);
            })
            .child(
                div().w_full().flex().justify_center().child(
                    div()
                        .size(px(cover_size))
                        .rounded(px(theme::radius_lg()))
                        .overflow_hidden()
                        .shadow(theme::card_shadow())
                        .child(cover),
                ),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(theme::WEIGHT_SUBTITLE)
                    .text_color(theme::text())
                    .truncate()
                    .child(info.title.clone()),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .truncate()
                    .child(info.meta.clone()),
            );

        if let Some(id) = info.collection_id {
            card.context_menu(crate::components::sidebar::collection_menu(
                self.library.clone(),
                id,
                info.title.clone(),
            ))
            .into_any_element()
        } else {
            card.into_any_element()
        }
    }

    fn albums_grid(&self, cols: usize, albums: &[AlbumGroup], cx: &mut App) -> AnyElement {
        if albums.is_empty() {
            return empty_tab("还没有专辑");
        }
        let cards: Vec<AnyElement> = albums
            .iter()
            .take(60)
            .enumerate()
            .map(|(idx, group)| {
                let title = group.title.clone();
                let id = group.representative;
                let artist = group.display_artist();
                let cover = square_cover(&self.covers, &self.library, id, 176.0, &title, cx);
                let shell = self.shell.clone();
                let library = self.library.clone();
                let group_name = SharedString::from(format!("hub-album-g-{idx}"));

                div()
                    .id(("hub-album", idx))
                    .group(group_name.clone())
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        crate::shell::enter_scope_from_here(
                            Scope::Album(title.clone()),
                            &shell,
                            &library,
                            cx,
                        );
                    })
                    .child(
                        div()
                            .relative()
                            .size(px(176.))
                            .rounded(px(theme::radius_lg()))
                            .overflow_hidden()
                            .shadow(theme::card_shadow())
                            .child(cover)
                            .child(crate::components::card_play_button(
                                ("hub-album-play", idx),
                                group_name,
                                id,
                                &self.library,
                                &group.title,
                                NavSection::Albums,
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::FONT_BODY))
                            .font_weight(theme::WEIGHT_SUBTITLE)
                            .text_color(theme::text())
                            .child(group.title.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .child(artist),
                    )
                    .into_any_element()
            })
            .collect();

        chunk_grid("hub-album-row", cols, cards)
    }

    fn artists_grid(&self, cols: usize, artists: &[ArtistGroup], cx: &mut App) -> AnyElement {
        if artists.is_empty() {
            return empty_tab("还没有艺术家");
        }
        let round = !theme::is_endfield();
        let cards: Vec<AnyElement> = artists
            .iter()
            .take(60)
            .enumerate()
            .map(|(idx, group)| {
                let name = group.name.clone();
                let id = group.representative;
                let cover = square_cover(&self.covers, &self.library, id, 176.0, &name, cx);
                let shell = self.shell.clone();
                let library = self.library.clone();
                let group_name = SharedString::from(format!("hub-artist-g-{idx}"));

                div()
                    .id(("hub-artist", idx))
                    .group(group_name.clone())
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .when(round, Styled::items_center)
                    .gap(px(8.))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        crate::shell::enter_scope_from_here(
                            Scope::Artist(name.clone()),
                            &shell,
                            &library,
                            cx,
                        );
                    })
                    .child(
                        div()
                            .relative()
                            .size(px(176.))
                            .when(round, Styled::rounded_full)
                            .when(!round, |el| el.rounded(px(theme::radius_lg())))
                            .overflow_hidden()
                            .shadow(theme::card_shadow())
                            .child(cover)
                            .child(crate::components::card_play_button(
                                ("hub-artist-play", idx),
                                group_name,
                                id,
                                &self.library,
                                &group.name,
                                NavSection::Artists,
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .when(round, Styled::text_center)
                            .truncate()
                            .text_size(px(theme::FONT_BODY))
                            .font_weight(theme::WEIGHT_SUBTITLE)
                            .text_color(theme::text())
                            .child(group.name.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .when(round, Styled::text_center)
                            .truncate()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .child(format!("{} 首", thousands(group.track_count()))),
                    )
                    .into_any_element()
            })
            .collect();

        chunk_grid("hub-artist-row", cols, cards)
    }

    fn tracks_summary(&self, total: usize) -> AnyElement {
        let shell = self.shell.clone();
        let library = self.library.clone();
        div()
            .p(px(24.))
            .rounded(px(theme::radius_lg()))
            .bg(theme::elevated())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_MD))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(theme::FONT_TITLE))
                            .font_weight(theme::WEIGHT_TITLE)
                            .text_color(theme::text())
                            .child(format!("曲库共 {} 首曲目", thousands(total))),
                    )
                    .child(
                        div()
                            .text_size(px(theme::FONT_BODY))
                            .text_color(theme::text_muted())
                            .child("在曲目列表进行排序、多选与管理"),
                    ),
            )
            .child(
                div()
                    .id("hub-open-tracks")
                    .px(px(18.))
                    .py(px(10.))
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::active_row_bg())
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::active_row_fg())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::accent()).text_color(theme::text_on_accent()))
                    .on_click(move |_, _, cx| {
                        crate::shell::go_to(NavSection::Tracks, &shell, &library, cx);
                    })
                    .child("打开全部曲目"),
            )
            .into_any_element()
    }
}

fn square_cover(
    covers: &Entity<CoverCache>,
    library: &Entity<LibraryEntity>,
    id: TrackId,
    size: f32,
    label: &str,
    cx: &mut App,
) -> AnyElement {
    let radius = theme::radius_lg();
    match crate::common::cover::cover_state(covers, library, id, size, cx) {
        crate::common::cover::Cover::Ready(image) => div()
            .size(px(size))
            .bg(theme::elevated())
            .child(
                img(ImageSource::Render(image))
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element(),
        crate::common::cover::Cover::Missing => div()
            .size(px(size))
            .child(crate::common::cover::monogram(
                crate::common::cover::initial_of(label),
                size,
                radius,
            ))
            .into_any_element(),
        crate::common::cover::Cover::Pending => div()
            .size(px(size))
            .child(crate::common::cover::skeleton(size, radius))
            .into_any_element(),
    }
}

fn chunk_grid(row_prefix: &'static str, cols: usize, cards: Vec<AnyElement>) -> AnyElement {
    let mut container = div().flex().flex_col().gap(px(theme::GAP_XL)).w_full();
    let mut iter = cards.into_iter().peekable();
    let mut row_idx = 0usize;
    while iter.peek().is_some() {
        let mut row = div()
            .id((row_prefix, row_idx))
            .w_full()
            .flex()
            .items_start()
            .gap(px(theme::GAP_LG));
        let mut filled = 0usize;
        for card in iter.by_ref().take(cols) {
            row = row.child(card);
            filled += 1;
        }
        for _ in filled..cols {
            row = row.child(div().flex_1().min_w_0());
        }
        container = container.child(row);
        row_idx += 1;
    }
    container.into_any_element()
}

fn empty_tab(msg: &'static str) -> AnyElement {
    div()
        .py(px(36.))
        .text_size(px(theme::FONT_BODY))
        .text_color(theme::text_muted())
        .child(msg)
        .into_any_element()
}
