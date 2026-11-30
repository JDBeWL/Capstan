//! 首页由最近播放快捷网格、横向滚动区块与浏览入口组成。横向区块含你的歌单、为你推荐与热门专辑。
//! 「最近播放」取自 [`crate::recents::Recents`]（跨重启），与队列面板的「已播放」不是同一份数据。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use capstan_core::{AlbumGroup, TrackId};
use chrono::Timelike as _;

use crate::common::anim::{self, CoverSwap};
use crate::common::thousands;
use crate::components::detail::{HeroInfo, hero_for};
use crate::cover::{CoverCache, CoverCacheEvent};
// `Scope` 必须显式导入。`platform::*` 里带着 `gpui::Scope<'_>`，靠 glob 引进来会撞名。
use crate::entities::{LibraryEntity, PlaybackEntity, PlaybackEvent, Scope};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};
use crate::theme;

mod cards;
mod entries;
mod sections;

pub use cards::{RecentCard, popular_cards, recent_cards, recommend_cards};

use entries::entry_card;
use sections::{horizontal_section, list_section, recent_card, section_title, showcase_frame};

const RECENT_MAX: usize = 8;
const SECTION_MAX: usize = 12;

/// 23 点后归入「夜深了」而不是「晚上好」；边界写错不会报错，只会在特定时段显示错误的问候语。
fn greeting(hour: u32) -> &'static str {
    match hour {
        5..=11 => "早上好",
        12..=17 => "下午好",
        18..=22 => "晚上好",
        _ => "夜深了",
    }
}

/// 读一次系统时钟；换算「距上次渲染多久」会在休眠唤醒后错得离谱。
fn local_hour() -> u32 {
    chrono::Local::now().hour()
}

fn greeting_hint(empty: bool, has_recents: bool) -> &'static str {
    if empty {
        "把音频文件拖进窗口，或者点击上方「导入文件夹」"
    } else if has_recents {
        "接着上次的继续，或者从下面挑一个"
    } else {
        "曲库已经就绪，从下面挑一个开始听"
    }
}

/// 私人漫游尚未开始时展示的预览曲。
/// 优先选择已收藏、可播放且非当日首曲的曲目。
fn fm_preview(library: &LibraryEntity, daily: &[TrackId]) -> Option<TrackId> {
    let daily_first = daily.first().copied();
    let tracks = library.tracks();
    tracks
        .iter()
        .find(|track| {
            track.is_playable() && Some(track.id) != daily_first && library.is_liked(track.id)
        })
        .or_else(|| {
            tracks
                .iter()
                .find(|track| track.is_playable() && Some(track.id) != daily_first)
        })
        .or_else(|| tracks.iter().find(|track| track.is_playable()))
        .map(|track| track.id)
}

pub struct HomeView {
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    playback: Entity<PlaybackEntity>,
    covers: Entity<CoverCache>,
    /// 每个横向区块一条滚动状态。句柄必须活过这一帧，每帧新建的话偏移永远归零。
    /// `RefCell` 而不是 `&mut self`，区块构造函数还要同时借 `self.library` 等字段。
    rows: RefCell<HashMap<&'static str, ScrollHandle>>,
    /// 首页重型派生的缓存；只在曲库数据代次变化时重建。
    data: Option<HomeData>,
    /// 播放实体当前是否在出声、播的是哪一首。只跟着 Track/State 事件更新，不听 10Hz 进度。
    playing: bool,
    current: Option<TrackId>,
    /// 漫游卡的切歌过渡状态。
    swap: CoverSwap,
    /// 上一次渲染时漫游卡上的封面，切歌时留作交叉淡化的底层。
    shown_cover: Option<std::sync::Arc<RenderImage>>,
    _subs: Vec<Subscription>,
}

/// 首页一帧需要的全部派生数据。封面完成只让视图重绘，不该重新分组和排序。
struct HomeData {
    revision: u64,
    recents: Vec<RecentCard>,
    counts: (usize, usize, usize),
    recommended: Vec<RecentCard>,
    popular: Vec<RecentCard>,
    lists: Vec<(Scope, HeroInfo)>,
    /// 今日推荐的 25 首，按推荐序。
    daily: Vec<TrackId>,
    /// 私人漫游尚未开始时展示的预览曲。
    fm_preview: Option<TrackId>,
    /// 当前页面显示会用到封面的曲目与图片文件 id；封面事件据此过滤。
    cover_ids: HashSet<TrackId>,
}

impl HomeView {
    pub fn new(
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        playback: Entity<PlaybackEntity>,
        covers: Entity<CoverCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe_library = cx.observe(&library, |_, _, cx| cx.notify());
        let observe_shell = cx.observe(&shell, |_, _, cx| cx.notify());
        // 不整体 observe 播放实体，每 100ms 的进度通知会带着首页整页重绘。
        // 只订阅曲目与播放状态，漫游卡片的封面/歌名才能实时跟上。
        let on_playback = cx.subscribe(&playback, |this, _, event: &PlaybackEvent, cx| {
            if !matches!(
                event,
                PlaybackEvent::TrackChanged | PlaybackEvent::StateChanged | PlaybackEvent::Restored
            ) {
                return;
            }
            match event {
                PlaybackEvent::TrackChanged => {
                    let dir = this.library.read(cx).switch_dir();
                    this.swap.on_track(dir, this.shown_cover.clone());
                }
                PlaybackEvent::Restored => this.swap.clear(),
                _ => {}
            }
            let (playing, current) = {
                let playback = this.playback.read(cx);
                (
                    playback.is_playing(),
                    playback.current().map(|track| track.id),
                )
            };
            if this.playing != playing || this.current != current {
                this.playing = playing;
                this.current = current;
                cx.notify();
            }
        });
        // 不整体 observe 封面缓存，每张图解码完成都重绘整页会导致分组与排序无效重算。
        let on_cover = cx.subscribe(&covers, |this, _, event: &CoverCacheEvent, cx| {
            let relevant = match event {
                CoverCacheEvent::Ready(key) => {
                    let id = key.track_id();
                    this.current == Some(id)
                        || this
                            .data
                            .as_ref()
                            .is_some_and(|data| data.cover_ids.contains(&id))
                }
                // 淘汰很少发生；错过它会让被清掉的封面一直停在占位图。
                CoverCacheEvent::Evicted => true,
            };
            if relevant {
                cx.notify();
            }
        });

        let (playing, current) = {
            let playback = playback.read(cx);
            (
                playback.is_playing(),
                playback.current().map(|track| track.id),
            )
        };

        Self {
            shell,
            library,
            playback,
            covers,
            rows: RefCell::default(),
            data: None,
            playing,
            current,
            swap: CoverSwap::new(),
            shown_cover: None,
            _subs: vec![observe_library, observe_shell, on_playback, on_cover],
        }
    }

    fn sync_data(&mut self, cx: &mut App) {
        let revision = self.library.read(cx).data_revision();
        if self
            .data
            .as_ref()
            .is_some_and(|data| data.revision == revision)
        {
            return;
        }

        let recents = self.recents(cx);
        let counts = self.counts(cx);
        let groups = self.album_groups(cx);
        let recommended = recommend_cards(&groups, SECTION_MAX);
        let popular = popular_cards(&groups, SECTION_MAX);
        let lists = self.list_cards(cx);
        let (daily, fm_preview) = App::update_entity(cx, &self.library, |library, _| {
            let daily = library.daily_mix_ids();
            let preview = fm_preview(library, &daily);
            (daily, preview)
        });

        let mut cover_ids = HashSet::new();
        for card in recents.iter().chain(&recommended).chain(&popular) {
            cover_ids.insert(card.id);
        }
        for (_, info) in &lists {
            if let Some(id) = info.cover_id {
                cover_ids.insert(id);
            }
            if let Some(file) = &info.cover_file {
                cover_ids.insert(TrackId::from_path(file));
            }
        }
        if let Some(id) = daily.first() {
            cover_ids.insert(*id);
        }
        if let Some(id) = fm_preview {
            cover_ids.insert(id);
        }

        self.data = Some(HomeData {
            revision,
            recents,
            counts,
            recommended,
            popular,
            lists,
            daily,
            fm_preview,
            cover_ids,
        });
    }

    fn recents(&self, cx: &mut App) -> Vec<RecentCard> {
        let tracks = App::update_entity(cx, &self.library, |library, _| {
            library.recent_tracks(RECENT_MAX * 4)
        });
        recent_cards(&tracks, RECENT_MAX)
    }

    fn counts(&self, cx: &mut App) -> (usize, usize, usize) {
        App::update_entity(cx, &self.library, |library, _| {
            // 先触发分组，`album_count` / `artist_count` 读的是缓存。
            library.albums();
            library.artists();
            (library.len(), library.album_count(), library.artist_count())
        })
    }

    fn album_groups(&self, cx: &mut App) -> std::rc::Rc<Vec<AlbumGroup>> {
        App::update_entity(cx, &self.library, |library, _| library.albums())
    }

    /// 「你的歌单」那一排，卡片数据复用详情页的 [`hero_for`]，两处口径必须是同一个函数。
    /// 查不到的（歌单刚被删）整张卡不画。
    fn list_cards(&self, cx: &mut App) -> Vec<(Scope, HeroInfo)> {
        let scopes = App::update_entity(cx, &self.library, |library, _| library.list_scopes());
        scopes
            .into_iter()
            .filter_map(|scope| {
                let info =
                    App::update_entity(cx, &self.library, |library, _| hero_for(library, &scope))?;
                Some((scope, info))
            })
            .collect()
    }
}

impl Render for HomeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 横向区块的箭头点击后要立即重绘，所以取本视图的句柄，而不是 &mut self。
        let view = cx.entity();
        let loading = self.library.read(cx).loading();
        self.sync_data(cx);
        let Some(data) = self.data.as_ref() else {
            // `sync_data` 刚刚填充过；此处只可能是内部状态被破坏，宁可空白一帧也不 panic。
            return div().into_any_element();
        };
        let recents = data.recents.clone();
        let (tracks, albums, artists) = data.counts;
        let recommended = data.recommended.clone();
        let popular = data.popular.clone();
        let lists = data.lists.clone();
        let daily = data.daily.clone();
        let fm_preview = data.fm_preview;

        let h_pad = if self.shell.read(cx).breakpoint() == crate::shell::Breakpoint::Narrow {
            20.0
        } else {
            40.0
        };
        let mut page = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(theme::CONTENT_MAX_W))
            .mx_auto()
            .px(px(h_pad))
            .pb(px(theme::GAP_XL * 1.5));

        let center_width = self.shell.read(cx).center_width();
        let endfield = theme::is_endfield();

        if endfield {
            let stamp = chrono::Local::now().format("%Y.%m.%d").to_string();
            let left_card = div()
                .flex_1()
                .min_w_0()
                .relative()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(theme::GAP_MD))
                .child(crate::common::section::eyebrow("CAPSTAN / ARCHIVE"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .child(anim::drive(
                            "home-wordmark-solid",
                            0,
                            div()
                                .font(theme::label_font())
                                .text_size(px(theme::FONT_WORDMARK))
                                .font_weight(FontWeight::EXTRA_BOLD)
                                .text_color(theme::text())
                                .child("CAPSTAN"),
                        ))
                        .child(anim::drive(
                            "home-wordmark-outline",
                            anim::WORDMARK_STAGGER_MS,
                            div()
                                .font(theme::label_font())
                                .text_size(px(theme::FONT_TITLE + 6.))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .text_color(theme::border())
                                .child(".COLLECTION"),
                        )),
                )
                .child(anim::scramble_content(
                    SharedString::from(format!("home-fields-{tracks}-{albums}-{artists}")),
                    anim::DATA_DELAY_MS + 40,
                    anim::MOTION_SCRAMBLE_MS,
                    div(),
                    move |progress| {
                        let stamp = stamp.clone();
                        crate::common::section::fields([
                            anim::scramble(&format!("{} 首", thousands(tracks)), progress),
                            anim::scramble(&format!("{} 张专辑", thousands(albums)), progress),
                            anim::scramble(&format!("{} 位艺术家", thousands(artists)), progress),
                            stamp,
                        ])
                        .into_any_element()
                    },
                ))
                .child(anim::enter(
                    "home-greeting",
                    420,
                    anim::MOTION_COME_MS,
                    10.0,
                    div()
                        .pt(px(theme::GAP_SM))
                        .text_size(px(theme::FONT_TITLE))
                        .font_weight(theme::WEIGHT_TITLE)
                        .text_color(theme::text())
                        .child(greeting(local_hour())),
                ))
                .child(anim::enter(
                    "home-hint",
                    460,
                    anim::MOTION_COME_MS,
                    10.0,
                    div()
                        .min_w_0()
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text_muted())
                        .child(if loading {
                            "正在读取曲库…".to_owned()
                        } else {
                            greeting_hint(tracks == 0, !recents.is_empty()).to_owned()
                        }),
                ))
                .when(loading, |col| {
                    col.child(crate::common::anim::unknown_progress_with_motion(
                        cx.reduce_motion(),
                    ))
                });

            let mut hero = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(theme::GAP_XL * 2.0))
                .pt(px(theme::GAP_XL))
                .pb(px(theme::GAP_XL))
                .child(left_card);

            if center_width >= 800.0 {
                hero = hero.child(anim::enter(
                    "home-showcase",
                    anim::DATA_DELAY_MS + 40,
                    anim::MOTION_SCRAMBLE_MS,
                    10.0,
                    div().child(showcase_frame(
                        recents.first(),
                        &self.library,
                        &self.covers,
                        cx,
                    )),
                ));
            }
            page = page.child(hero);
        } else {
            page = page.child(self.for_you_hero(
                tracks,
                loading,
                &daily,
                fm_preview,
                center_width,
                cx,
            ));
        }

        // 区块编号按出现顺序从 01 起。最近播放为空时，下一个区块就是 01。
        let mut section_no = 0usize;

        if !recents.is_empty() {
            section_no += 1;
            page = page.child(anim::enter(
                "home-recent-title",
                anim::DATA_DELAY_MS,
                anim::MOTION_COME_MS,
                10.0,
                section_title(section_no, "RECENT", "最近播放"),
            ));
            // gpui 0.3.8 没有 flex_wrap，手工分行。列数与卡宽直接取曲库网格的，
            // 两处封面同宽，最近播放不会比曲库少一列。
            let grid_cols = self.shell.read(cx).grid_columns().max(1);
            let cover_size = self.shell.read(cx).grid_card_width().max(1.0);
            let mut grid = div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(theme::GAP_MD))
                .pt(px(theme::GAP_MD))
                .pb(px(theme::GAP_XL));
            for (row, chunk) in recents.chunks(grid_cols).enumerate() {
                grid = grid.child(div().flex_none().flex().gap(px(theme::GAP_MD)).children(
                    chunk.iter().enumerate().map(|(col, card)| {
                        recent_card(
                            row * grid_cols + col,
                            card.clone(),
                            cover_size,
                            &self.library,
                            &self.covers,
                            cx,
                        )
                    }),
                ));
            }
            page = page.child(anim::enter(
                "home-recent-grid",
                anim::DATA_DELAY_MS,
                anim::MOTION_COME_MS,
                10.0,
                grid,
            ));
        }

        if !lists.is_empty() {
            section_no += 1;
            page = page.child(anim::enter(
                "home-lists",
                anim::DATA_DELAY_MS + anim::STAGGER_BLOCK_MS,
                anim::MOTION_COME_MS,
                10.0,
                div().flex_none().flex().flex_col().child(list_section(
                    section_no,
                    "PLAYLISTS",
                    "home-my-lists",
                    "你的歌单",
                    lists,
                    self,
                    view.clone(),
                    window,
                    cx,
                )),
            ));
        }

        if !recommended.is_empty() {
            section_no += 1;
            page = page.child(anim::enter(
                "home-recommend",
                anim::DATA_DELAY_MS + anim::STAGGER_BLOCK_MS * 2,
                anim::MOTION_COME_MS,
                10.0,
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .child(horizontal_section(
                        section_no,
                        "FOR YOU",
                        "home-recommend",
                        "为你推荐",
                        recommended,
                        self,
                        view.clone(),
                        window,
                        cx,
                    )),
            ));
        }

        if !popular.is_empty() {
            section_no += 1;
            page = page.child(anim::enter(
                "home-popular",
                anim::DATA_DELAY_MS + anim::STAGGER_BLOCK_MS * 3,
                anim::MOTION_COME_MS,
                10.0,
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .child(horizontal_section(
                        section_no,
                        "TRENDING",
                        "home-popular",
                        "热门专辑",
                        popular,
                        self,
                        view.clone(),
                        window,
                        cx,
                    )),
            ));
        }

        section_no += 1;
        page = page.child(anim::enter(
            "home-browse-title",
            anim::DATA_DELAY_MS + anim::STAGGER_BLOCK_MS * 4,
            anim::MOTION_COME_MS,
            10.0,
            section_title(section_no, "BROWSE", "浏览"),
        ));
        page = page.child(anim::enter(
            "home-browse-row",
            anim::DATA_DELAY_MS + anim::STAGGER_BLOCK_MS * 4,
            anim::MOTION_COME_MS,
            10.0,
            div()
                .flex_none()
                .flex()
                .gap(px(theme::GAP_MD))
                .pt(px(theme::GAP_MD))
                .children([
                    entry_card(
                        "home-entry-tracks",
                        Glyph::List,
                        "曲目",
                        format!("{} 首", thousands(tracks)),
                        NavSection::Tracks,
                        &self.shell,
                        &self.library,
                    ),
                    entry_card(
                        "home-entry-albums",
                        Glyph::Album,
                        "专辑",
                        format!("{} 张", thousands(albums)),
                        NavSection::Albums,
                        &self.shell,
                        &self.library,
                    ),
                    entry_card(
                        "home-entry-artists",
                        Glyph::Artist,
                        "艺术家",
                        format!("{} 位", thousands(artists)),
                        NavSection::Artists,
                        &self.shell,
                        &self.library,
                    ),
                ]),
        ));

        let _ = window;
        div()
            .id("home-page")
            .size_full()
            .overflow_y_scroll()
            .child(page)
            .into_any_element()
    }
}

impl HomeView {
    fn for_you_hero(
        &mut self,
        tracks: usize,
        loading: bool,
        daily: &[TrackId],
        fm_preview: Option<TrackId>,
        center_width: f32,
        cx: &mut App,
    ) -> AnyElement {
        // 宽窗口并排、窄窗口上下叠。叠放时子项不能再带 `flex_1`：列方向下
        // `flex-basis: 0` 会把整张卡压成 0 高，只剩绝对定位内容的每日推荐会直接消失。
        let wide = center_width >= 760.0;
        let daily_track = daily.first().and_then(|id| {
            App::update_entity(cx, &self.library, |library, _| {
                library.playlist().by_id(*id).cloned()
            })
        });

        let daily_card = if let Some(first) = &daily_track {
            let id = first.id;
            let first_title = first.title.clone();
            let count = daily.len();
            let open_lib = self.library.clone();
            let open_shell = self.shell.clone();
            let play_lib = self.library.clone();
            let badge = crate::entities::today_badge(chrono::Local::now());
            let bg_cover =
                match crate::common::cover::cover_image(&self.covers, &self.library, id, 360.0, cx)
                {
                    Some(image) => img(ImageSource::Render(image))
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                    None => div()
                        .absolute()
                        .inset_0()
                        .bg(theme::active_row_bg())
                        .into_any_element(),
                };

            div()
                .id("home-for-you-daily")
                .relative()
                .when(wide, Styled::flex_1)
                .when(!wide, Styled::w_full)
                .min_w_0()
                .h(px(196.))
                .rounded(px(theme::radius_lg()))
                .overflow_hidden()
                .shadow(theme::card_shadow())
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    crate::shell::enter_scope_from_here(
                        Scope::DailyMix,
                        &open_shell,
                        &open_lib,
                        cx,
                    );
                })
                .child(bg_cover)
                .child(div().absolute().inset_0().bg(linear_gradient(
                    180.0,
                    linear_color_stop(rgba(0x0000_0010), 0.0),
                    linear_color_stop(rgba(0x0000_00a8), 1.0),
                )))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .p(px(22.))
                        .flex()
                        .items_end()
                        .justify_between()
                        .gap(px(theme::GAP_MD))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .items_start()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex_none()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(rgba(0x0000_0040))
                                        .text_size(px(theme::FONT_MICRO))
                                        .font_weight(theme::WEIGHT_TITLE)
                                        .text_color(rgb(0x00ff_ffff))
                                        .child(badge),
                                )
                                .child(
                                    div()
                                        .text_size(px(24.))
                                        .font_weight(FontWeight::EXTRA_BOLD)
                                        .text_color(rgb(0x00ff_ffff))
                                        .child("每日推荐"),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(theme::FONT_BODY))
                                        .text_color(rgba(0xffff_ffcc))
                                        .child(format!("{count} 首精选 · 含《{first_title}》")),
                                ),
                        )
                        .child(
                            super::play_badge_visual(44.)
                                .id("home-daily-play")
                                .flex_none()
                                .cursor_pointer()
                                .hover(|s| s.bg(theme::accent_hover()))
                                .tooltip(crate::common::tooltip::builder("播放今日推荐"))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    play_lib.update(cx, |library, cx| {
                                        library.play_daily_mix(cx);
                                    });
                                }),
                        ),
                )
                .into_any_element()
        } else {
            let import_lib = self.library.clone();
            let (title, hint) = if loading {
                ("正在读取曲库…", "读完就会生成今天的推荐。".to_owned())
            } else if tracks == 0 {
                ("导入本地音乐", greeting_hint(true, false).to_owned())
            } else {
                (
                    "没有可播放的曲目",
                    "当前曲库里的格式引擎都解不了，换一批文件再试。".to_owned(),
                )
            };
            div()
                .id("home-for-you-empty")
                .when(wide, Styled::flex_1)
                .when(!wide, Styled::w_full)
                .min_w_0()
                .h(px(196.))
                .p(px(24.))
                .rounded(px(theme::radius_lg()))
                .bg(theme::active_row_bg())
                .shadow(theme::card_shadow())
                .cursor_pointer()
                .flex()
                .flex_col()
                .justify_between()
                .on_click(move |_, _, cx| {
                    import_lib.update(cx, LibraryEntity::open_dialog);
                })
                .child(
                    div()
                        .text_size(px(24.))
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .text_color(theme::active_row_fg())
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text_muted())
                        .child(hint),
                )
                .into_any_element()
        };

        let fm_card = {
            let (fm_active, display, liked) = {
                let library = self.library.read(cx);
                let fm_active = library.is_personal_fm_active();
                // 漫游中就实时显示在播的那首；否则展示一首预览曲。
                let display = if fm_active {
                    self.current.or(fm_preview)
                } else {
                    fm_preview
                };
                let liked = display.is_some_and(|id| library.is_liked(id));
                (fm_active, display, liked)
            };
            let fm_track = display.and_then(|id| {
                App::update_entity(cx, &self.library, |library, _| {
                    library.playlist().by_id(id).cloned()
                })
            });
            // 仅当漫游正在播放卡片曲目时，按钮才表示暂停；其余情况下用于启动漫游。
            let playing_this =
                fm_active && self.playing && display.is_some() && self.current == display;

            let reduce = cx.reduce_motion();
            let (cover_image, cover_pending) = match &fm_track {
                Some(track) => match crate::common::cover::cover_state(
                    &self.covers,
                    &self.library,
                    track.id,
                    148.0,
                    cx,
                ) {
                    crate::common::cover::Cover::Ready(image) => (Some(image), false),
                    crate::common::cover::Cover::Pending => (None, true),
                    crate::common::cover::Cover::Missing => (None, false),
                },
                None => (None, false),
            };
            let placeholder = if cover_pending {
                crate::common::cover::skeleton(148.0, theme::radius_md()).into_any_element()
            } else if let Some(track) = &fm_track {
                crate::common::cover::monogram(
                    crate::common::cover::initial_of(
                        track.album.as_deref().unwrap_or(&track.title),
                    ),
                    148.0,
                    theme::radius_md(),
                )
            } else {
                crate::common::cover::monogram(Some('♪'), 148.0, theme::radius_md())
            };
            self.shown_cover.clone_from(&cover_image);
            let cover = crate::common::anim::cover_crossfade(
                "home-fm-art",
                &mut self.swap,
                cover_image,
                placeholder,
                cover_pending,
                theme::radius_md(),
                reduce,
            );

            let fm_title = fm_track
                .as_ref()
                .map_or_else(|| "私人漫游".to_owned(), |track| track.title.clone());
            let fm_sub = fm_track.as_ref().map_or_else(
                || "按节拍与调性自动编排".to_owned(),
                |track| {
                    let artist = track.artist.as_deref().unwrap_or("").trim();
                    let album = track.album.as_deref().unwrap_or("").trim();
                    match (artist.is_empty(), album.is_empty()) {
                        (false, false) => format!("{artist} · {album}"),
                        (false, true) => artist.to_owned(),
                        (true, false) => album.to_owned(),
                        (true, true) => "未知艺术家".to_owned(),
                    }
                },
            );

            let mut cover_box = div()
                .id("home-fm-cover")
                .flex_none()
                .size(px(148.))
                .rounded(px(theme::radius_md()))
                .overflow_hidden()
                .shadow(theme::card_shadow())
                .child(cover);
            if let Some(album) = fm_track
                .as_ref()
                .and_then(|track| track.album.clone())
                .filter(|album| !album.trim().is_empty())
            {
                let nav_lib = self.library.clone();
                let nav_shell = self.shell.clone();
                cover_box = cover_box.cursor_pointer().on_click(move |_, _, cx| {
                    crate::shell::enter_scope_from_here(
                        Scope::Album(album.clone()),
                        &nav_shell,
                        &nav_lib,
                        cx,
                    );
                });
            }

            let toggle_playback = self.playback.clone();
            let start_lib = self.library.clone();
            let next_lib = self.library.clone();
            let heart_lib = self.library.clone();
            let reroll_lib = self.library.clone();

            let play_button = div()
                .id("home-fm-play")
                .flex_none()
                .size(px(38.))
                .rounded_full()
                .bg(theme::active_row_bg())
                .text_color(theme::active_row_fg())
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(theme::accent()).text_color(theme::text_on_accent()))
                .tooltip(crate::common::tooltip::builder(if playing_this {
                    "暂停漫游"
                } else {
                    "开始私人漫游"
                }))
                .on_click(move |_, _, cx| {
                    if playing_this {
                        toggle_playback.update(cx, PlaybackEntity::toggle_play);
                    } else {
                        start_lib.update(cx, |library, cx| {
                            library.start_personal_fm(display, cx);
                        });
                    }
                })
                .child(icon_inherit(
                    if playing_this {
                        Glyph::Pause
                    } else {
                        Glyph::Play
                    },
                    20.,
                ));

            let next_button = fm_control(
                "home-fm-next",
                Glyph::SkipForward,
                "漫游下一首",
                None,
                move |_, _, cx| {
                    next_lib.update(cx, |library, cx| {
                        library.next_personal_fm(cx);
                    });
                },
            );
            let heart_button = fm_control(
                "home-fm-like",
                if liked {
                    Glyph::HeartFilled
                } else {
                    Glyph::Heart
                },
                "收藏当前漫游曲",
                liked.then(theme::like_accent),
                move |_, _, cx| {
                    if let Some(id) = display {
                        heart_lib.update(cx, |library, cx| {
                            library.toggle_like(id, cx);
                        });
                    }
                },
            );
            let reroll_button = fm_control(
                "home-fm-shuffle",
                Glyph::Shuffle,
                "换一首随机起手",
                None,
                move |_, _, cx| {
                    reroll_lib.update(cx, |library, cx| {
                        library.reroll_personal_fm(cx);
                    });
                },
            );

            div()
                .id("home-for-you-fm")
                .when(wide, Styled::flex_1)
                .when(!wide, Styled::w_full)
                .min_w_0()
                .h(px(196.))
                .p(px(22.))
                .rounded(px(theme::radius_lg()))
                .bg(theme::elevated())
                .shadow(theme::card_shadow())
                .flex()
                .items_center()
                .gap(px(20.))
                .child(cover_box)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .justify_between()
                        .child(crate::common::anim::track_swap(
                            "home-fm-info",
                            self.swap.track_seq(),
                            self.swap.dir(),
                            crate::common::anim::SwapMotion {
                                duration_ms: 200,
                                delay_ms: 0,
                                offset: 8.0,
                            },
                            reduce,
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .text_size(px(theme::FONT_CAPTION))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(theme::active_row_fg())
                                                .child("私人漫游"),
                                        )
                                        .when(fm_active, |row| {
                                            row.child(
                                                div()
                                                    .flex_none()
                                                    .size(px(5.))
                                                    .rounded_full()
                                                    .bg(theme::accent()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(theme::FONT_MICRO))
                                                    .text_color(theme::text_muted())
                                                    .child("漫游中 · 智能混排"),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(20.))
                                        .font_weight(FontWeight::EXTRA_BOLD)
                                        .text_color(theme::text())
                                        .child(fm_title),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(theme::FONT_BODY))
                                        .text_color(theme::text_muted())
                                        .child(fm_sub),
                                ),
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .child(play_button)
                                .child(next_button)
                                .child(heart_button)
                                .child(reroll_button),
                        ),
                )
                .into_any_element()
        };

        let row = if wide {
            div()
                .flex()
                .items_stretch()
                .gap(px(theme::GAP_XL))
                .child(daily_card)
                .child(fm_card)
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(theme::GAP_LG))
                .child(daily_card)
                .child(fm_card)
        };

        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD))
            .pt(px(theme::GAP_XL))
            .pb(px(theme::GAP_XL))
            .child(
                div()
                    .text_size(px(theme::FONT_TITLE + 2.0))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_color(theme::text())
                    .child("For You"),
            )
            .child(row)
            .into_any_element()
    }
}

/// 漫游卡片上的小圆钮，与主播放键同一尺寸，只有填充更轻。
fn fm_control(
    id: &'static str,
    glyph: Glyph,
    tip: &'static str,
    tint: Option<Rgba>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let ink = tint.unwrap_or_else(theme::text_muted);
    let hover_ink = tint.unwrap_or_else(theme::text);
    div()
        .id(id)
        .flex_none()
        .size(px(38.))
        .rounded_full()
        .bg(theme::panel())
        .text_color(ink)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(theme::hover()).text_color(hover_ink))
        .tooltip(crate::common::tooltip::builder(tip))
        .on_click(on_click)
        .child(icon_inherit(glyph, 16.))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // 不写 `use super::*`，`crate::platform::*` 会把 gpui 的 `test` 过程宏
    // 带进来遮蔽内置 `#[test]`，报递归上限。
    use super::{greeting, greeting_hint};

    #[test]
    fn greeting_covers_every_hour_and_switches_at_the_right_one() {
        for hour in 0..24 {
            assert!(
                !greeting(hour).is_empty(),
                "{hour} 点没有问候语，标题会塌成空白的一行"
            );
        }

        assert_eq!(greeting(0), "夜深了");
        assert_eq!(greeting(4), "夜深了");
        assert_eq!(greeting(5), "早上好");
        assert_eq!(greeting(11), "早上好");
        assert_eq!(greeting(12), "下午好");
        assert_eq!(greeting(17), "下午好");
        assert_eq!(greeting(18), "晚上好");
        assert_eq!(greeting(22), "晚上好");
        assert_eq!(greeting(23), "夜深了");
    }

    #[test]
    fn greeting_hint_only_suggests_what_is_actually_possible() {
        assert!(
            greeting_hint(true, false).contains("导入"),
            "空曲库应当引导去导入"
        );
        assert!(greeting_hint(false, false).contains("挑一个开始听"));
        assert!(greeting_hint(false, true).contains("接着上次"));
    }
}
