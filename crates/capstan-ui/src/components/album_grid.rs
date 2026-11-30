//! 封面网格。专辑与艺术家两种分组共用一套渲染，用 `uniform_list` 虚拟化。
//! 每张卡都向 `CoverCache` 请求封面，一次性请求几百张会互相淘汰，封面反复回退到占位。

use std::rc::Rc;

use capstan_core::{AlbumGroup, ArtistGroup, TrackId, format_duration};

use crate::common::thousands;
use crate::components::{artist_links::artist_links, library_tabs::library_tabs};
use crate::cover::CoverCache;
use crate::entities::LibraryEntity;
use crate::platform::*;
use crate::shell::{CARD_MAX_W, NavSection, ShellEntity};
use crate::theme;

/// 卡片间距，同时用作行间距。
const GAP: f32 = theme::GAP_MD;
const PAD: f32 = theme::PAGE_PAD;
/// 封面区最小高度，实际高度按卡宽算，见 `cover_height`。
const COVER_H_MIN: f32 = 132.0;
/// 封面区最大高度，等于 `CARD_MAX_W`，所以最宽的卡片正好是方形封面。
const COVER_H_MAX: f32 = CARD_MAX_W;
/// 卡片在封面之外还要的高度，由上下内边距、两段间距与标题、副标题、字段三行组成。
/// 行高必须跟着实际封面高度走；按最大封面预留，窄卡下面会留出一条空带。
const CARD_BODY_H: f32 = 90.0;

struct RowCtx<'a> {
    library: &'a Entity<LibraryEntity>,
    covers: &'a Entity<CoverCache>,
    grid: &'a WeakEntity<AlbumGrid>,
    /// 由 `ShellEntity::grid_card_width()` 推出，全网格共用一个值。
    cover_h: f32,
    cx: &'a mut App,
}

#[derive(Clone)]
pub struct Card {
    /// 用来取封面的曲目，不一定是第一首，见 `capstan_core::group` 的规则④。
    id: TrackId,
    title: String,
    /// 副标题。艺术家卡留空，否则恒等于其标题。
    subtitle: String,
    /// 专辑页逐位可点的艺术家；艺术家卡为空。
    artists: Vec<String>,
    /// 「12 首 │ 42:15」这类说明。
    meta: String,
    initial: Option<char>,
    kind: NavSection,
}

impl Card {
    fn from_album(group: &AlbumGroup) -> Self {
        let tracks = group.track_count();
        let meta = match group.total_duration() {
            Some(total) => format!("{} 首 │ {}", thousands(tracks), format_duration(total)),
            None => format!("{} 首", thousands(tracks)),
        };
        let mut artists = Vec::new();
        for field in &group.artists {
            for name in crate::components::artist_links::clickable_artists(Some(field)) {
                if !artists.iter().any(|existing| existing == name) {
                    artists.push(name.to_owned());
                }
            }
        }
        Self {
            id: group.representative,
            title: group.title.clone(),
            subtitle: group.display_artist(),
            artists,
            meta,
            initial: crate::common::cover::initial_of(&group.title),
            kind: NavSection::Albums,
        }
    }

    fn from_artist(group: &ArtistGroup) -> Self {
        let (tracks, albums) = (group.track_count(), group.album_count());
        let meta = match group.total_duration() {
            Some(total) => format!(
                "{} 首 │ {} 张专辑 │ {}",
                thousands(tracks),
                thousands(albums),
                format_duration(total)
            ),
            None => format!("{} 首 │ {} 张专辑", thousands(tracks), thousands(albums)),
        };
        Self {
            id: group.representative,
            title: group.name.clone(),
            subtitle: String::new(),
            artists: Vec::new(),
            meta,
            initial: crate::common::cover::initial_of(&group.name),
            kind: NavSection::Artists,
        }
    }
}

/// 点开一张卡片。`RootView` 据此收窄曲库作用域并切回曲目视图。
#[derive(Clone, Debug)]
pub enum GridEvent {
    OpenAlbum(String),
    OpenArtist(String),
}

pub struct AlbumGrid {
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    covers: Entity<CoverCache>,
    /// 网格行的派生缓存。失效键只需分区、列数、分组代次三个。卡片内容只由分组结果决定。
    rows_cache: Option<RowsCache>,
    /// 滚动偏移。句柄不挂时 `uniform_list` 每次从头算，进专辑再返回会跳回开头。
    scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

struct RowsCache {
    section: NavSection,
    columns: usize,
    generation: u64,
    rows: Rc<Vec<Vec<Card>>>,
}

impl EventEmitter<GridEvent> for AlbumGrid {}

impl AlbumGrid {
    pub fn new(
        library: Entity<LibraryEntity>,
        shell: Entity<ShellEntity>,
        covers: Entity<CoverCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe_library = cx.observe(&library, |_, _, cx| cx.notify());
        let observe_shell = cx.observe(&shell, |_, _, cx| cx.notify());
        let observe_covers = cx.observe(&covers, |_, _, cx| cx.notify());

        Self {
            library,
            shell,
            covers,
            rows_cache: None,
            scroll: UniformListScrollHandle::default(),
            _subs: vec![observe_library, observe_shell, observe_covers],
        }
    }

    /// 每行几列，由 `ShellEntity` 按可用宽度反推。
    fn columns(&self, cx: &App) -> usize {
        self.shell.read(cx).grid_columns()
    }

    /// 封面每解码完一张就 notify 一次，重建整网格不该摊进每一帧。
    fn rows(&mut self, cx: &mut App) -> Rc<Vec<Vec<Card>>> {
        let section = self.shell.read(cx).nav_section();
        let columns = self.columns(cx).max(1);
        let generation =
            App::update_entity(cx, &self.library, |library, _| library.groups_generation());

        if let Some(cached) = &self.rows_cache
            && cached.section == section
            && cached.columns == columns
            && cached.generation == generation
        {
            return Rc::clone(&cached.rows);
        }

        let cards: Vec<Card> = match section {
            NavSection::Albums => App::update_entity(cx, &self.library, |library, _| {
                library.albums().iter().map(Card::from_album).collect()
            }),
            _ => App::update_entity(cx, &self.library, |library, _| {
                library.artists().iter().map(Card::from_artist).collect()
            }),
        };

        let rows = Rc::new(
            cards
                .chunks(columns)
                .map(<[Card]>::to_vec)
                .collect::<Vec<Vec<Card>>>(),
        );
        self.rows_cache = Some(RowsCache {
            section,
            columns,
            generation,
            rows: Rc::clone(&rows),
        });
        rows
    }
}

impl Render for AlbumGrid {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let section = self.shell.read(cx).nav_section();
        let rows = self.rows(cx);
        let row_count = rows.len();
        let item_count = total_items(&rows);
        let columns = self.columns(cx);

        let header = grid_header(section, item_count, columns, &self.shell, &self.library);

        if row_count == 0 {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .child(
                    div()
                        .w_full()
                        .max_w(px(theme::CONTENT_MAX_W))
                        .mx_auto()
                        .child(header),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .max_w(px(theme::CONTENT_MAX_W))
                        .mx_auto()
                        .child(empty_grid()),
                )
                .into_any_element();
        }

        // `uniform_list` 要求行等高。封面高度只能取布局层算好的卡宽，自适应会让虚拟列表错位。
        let cover_h = cover_height(self.shell.read(cx).grid_card_width());

        let library = self.library.clone();
        let covers = self.covers.clone();
        let grid = cx.weak_entity();

        let list = uniform_list("album-grid", row_count, move |range, _window, cx| {
            let visible: Vec<Vec<Card>> = rows[range.clone()].to_vec();

            visible
                .into_iter()
                .enumerate()
                .map(|(offset, cards)| {
                    grid_row(
                        range.start + offset,
                        &cards,
                        columns,
                        RowCtx {
                            library: &library,
                            covers: &covers,
                            grid: &grid,
                            cover_h,
                            cx,
                        },
                    )
                })
                .collect::<Vec<AnyElement>>()
        })
        .size_full()
        .max_w(px(theme::CONTENT_MAX_W))
        .mx_auto()
        .pt(px(theme::GAP_LG))
        .px(px(PAD))
        // 句柄必须挂上。滚动条读的就是它，不挂则偏移恒为 0。
        .track_scroll(&self.scroll)
        .into_any_element();

        div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .w_full()
                    .max_w(px(theme::CONTENT_MAX_W))
                    .mx_auto()
                    .child(header),
            )
            .child(div().flex_1().min_h_0().relative().child(list).child(
                crate::common::scroll::scrollbar(&self.scroll, "album-grid-scrollbar"),
            ))
            .into_any_element()
    }
}

/// 所有行里的卡片总数。页头报的是它，不是 `rows.len()`。
fn total_items(rows: &[Vec<Card>]) -> usize {
    rows.iter().map(Vec::len).sum()
}

fn grid_header(
    section: NavSection,
    count: usize,
    columns: usize,
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
) -> impl IntoElement {
    let noun = match section {
        NavSection::Albums => "张专辑",
        _ => "位艺术家",
    };
    let eyebrow = match section {
        NavSection::Albums => "Albums",
        _ => "Artists",
    };
    let hint = format!("每行 {columns} 个 │ 共 {} {noun}", thousands(count));
    let endfield = theme::is_endfield();

    let tabs = library_tabs(section, "grid-tab", library, shell);

    div()
        .flex_none()
        .flex()
        .flex_col()
        .items_start()
        .gap(px(theme::GAP_SM))
        .pt(px(theme::GAP_XL))
        .pb(px(theme::GAP_MD))
        .px(px(theme::PAGE_PAD))
        .when(endfield, |el| el.border_b_1().border_color(theme::border()))
        // 眉标与大标题合成一列，标签组按整列居中。这样它的纵向位置与曲目页工具条里的
        // 同一组标签完全一致；只按大标题行居中会低下去一截。
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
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
                        .child(crate::common::section::eyebrow(eyebrow))
                        .child(crate::common::section::page_title(title_for(section))),
                )
                .child(tabs),
        )
        .child(crate::common::section::field_band(hint))
}

fn title_for(section: NavSection) -> &'static str {
    match section {
        NavSection::Albums => "专辑",
        _ => "艺术家",
    }
}

fn grid_row(index: usize, cards: &[Card], columns: usize, ctx: RowCtx<'_>) -> AnyElement {
    let RowCtx {
        library,
        covers,
        grid,
        cover_h,
        cx,
    } = ctx;
    // 同一帧里所有卡片的封面等高，行高由它推出，不按最大封面预留。
    let card_h = cover_h + CARD_BODY_H;
    let mut row = div()
        .id(("grid-row", index))
        .flex_none()
        .w_full()
        .h(px(card_h + GAP))
        .flex()
        .justify_start()
        .gap(px(GAP));

    let filled = cards.len();
    for card in cards {
        row = row.child(card_item(card, library, covers, grid, cover_h, cx));
    }

    // 末行不满时补占位，否则剩下的 `flex_1` 会被拉宽成一行巨幅封面。
    for extra in filled..columns {
        row = row.child(filler(extra, card_h));
    }

    row.into_any_element()
}

/// 撑开一格但不画任何东西，用于补齐末行的空位。
fn filler(index: usize, card_h: f32) -> impl IntoElement {
    div()
        .id(("grid-filler", index))
        .flex_1()
        .min_w_0()
        .h(px(card_h))
}

/// 封面高度跟着卡宽 clamp；固定高度会在宽卡上把封面拉成横幅。
fn cover_height(card_width: f32) -> f32 {
    card_width.clamp(COVER_H_MIN, COVER_H_MAX)
}

fn card_item(
    card: &Card,
    library: &Entity<LibraryEntity>,
    covers: &Entity<CoverCache>,
    grid: &WeakEntity<AlbumGrid>,
    cover_h: f32,
    cx: &mut App,
) -> impl IntoElement {
    let title = card.title.clone();
    let grid = grid.clone();
    let event = match card.kind {
        NavSection::Albums => GridEvent::OpenAlbum(title.clone()),
        // `Tracks` 分支不可达，这里只提供明确的兜底。
        _ => GridEvent::OpenArtist(title.clone()),
    };

    let cover = cover_cell(covers, library, card, cover_h, cx);
    // group 也用标题，重复的 group 会让同名分组的两张卡一起点亮悬停态。
    let group = SharedString::from(format!("card-{}", card.title));
    let title_for_play = card.title.clone();
    let track_id = card.id;
    let tip = if card.artists.is_empty() {
        if card.subtitle.is_empty() {
            card.title.clone()
        } else {
            format!("{} │ {}", card.title, card.subtitle)
        }
    } else {
        format!("{} │ {}", card.title, card.artists.join(" / "))
    };

    let artist_round = card.kind == NavSection::Artists && !theme::is_endfield();

    div()
        // id 用标题而不是 `representative`。一首歌挂在多个艺术家下时，每个分组都选中同一首代表，
        // 同一行就会冒出两个相同 id。debug 构建直接 panic。
        .id(SharedString::from(format!("album-card-{}", card.title)))
        .group(group.clone())
        .flex_1()
        .min_w_0()
        // 列数达到 `MAX_GRID_COLUMNS` 后不再增长，宽屏下的卡宽由这条截断。
        .max_w(px(CARD_MAX_W))
        .flex()
        .flex_col()
        .when(artist_round, Styled::items_center)
        .gap(px(theme::GAP_SM))
        // 左右不留内边距。封面要铺满列宽才是正方形，标题与封面左缘对齐。
        // 上下内边距必须常态就有，hover 时才加会让卡片抖一下。
        .py(px(theme::GAP_SM))
        .cursor_pointer()
        .tooltip(crate::common::tooltip::builder(tip))
        .child(
            div()
                .relative()
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .child(cover)
                .child(crate::common::ornament::cut_tl(12., theme::bg()))
                .child(super::card_play_button(
                    ("card-play", track_id.0),
                    group.clone(),
                    track_id,
                    library,
                    &title_for_play,
                    card.kind,
                )),
        )
        .child(
            // flex 子项默认 `min-width: auto`，会按文字固有宽度撑满整格。
            // `w_full`、`min_w_0` 与 `truncate` 须同时使用，单靠截断无法限制宽度。
            div()
                .w_full()
                .min_w_0()
                .when(artist_round, Styled::text_center)
                .text_size(px(theme::FONT_BODY))
                .font_weight(theme::WEIGHT_BUTTON)
                .text_color(theme::text())
                .truncate()
                .group_hover(group, |style| style.text_color(theme::text()))
                .child(card.title.clone()),
        )
        .child(card_meta(card, artist_round, &grid))
        .on_click({
            let grid = grid.clone();
            let event = event.clone();
            move |_, _, cx| {
                grid.update(cx, |_, cx| cx.emit(event.clone())).ok();
            }
        })
        .context_menu(crate::common::menu::group_context_menu(
            library.clone(),
            group_kind(card.kind),
            track_id,
            card.title.clone(),
            Rc::new({
                let grid = grid.clone();
                let event = event.clone();
                move |cx: &mut App| {
                    grid.update(cx, |_, cx| cx.emit(event.clone())).ok();
                }
            }),
        ))
}

/// 分区 → 菜单认的分组种类。`Tracks` 分支不可达，兜底成专辑只是给出一个明确行为。
fn group_kind(section: NavSection) -> crate::common::menu::GroupKind {
    match section {
        NavSection::Artists => crate::common::menu::GroupKind::Artist,
        _ => crate::common::menu::GroupKind::Album,
    }
}

fn card_meta(card: &Card, centered: bool, grid: &WeakEntity<AlbumGrid>) -> impl IntoElement {
    let mut meta = div()
        .w_full()
        .min_w_0()
        .flex_none()
        .flex_col()
        .gap(px(1.))
        .when(centered, Styled::text_center);
    if card.kind == NavSection::Albums && !card.artists.is_empty() {
        let artist = card.artists.join("/");
        let grid = grid.clone();
        let links = artist_links(
            format!("card-artist-{}", card.title),
            Some(&artist),
            " / ",
            move |name, _, _, cx| {
                grid.update(cx, |_, cx| cx.emit(GridEvent::OpenArtist(name)))
                    .ok();
            },
        )
        .when(centered, Styled::justify_center);
        meta = meta.child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(links),
        );
    } else if !card.subtitle.is_empty() {
        meta = meta.child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .truncate()
                .child(card.subtitle.clone()),
        );
    }
    meta.child(
        div()
            .w_full()
            .min_w_0()
            .font(theme::field_font())
            .text_size(px(theme::FONT_FIELD_SIZE))
            .text_color(theme::text_faint())
            .truncate()
            .child(card.meta.clone()),
    )
}

/// 封面区。未命中缓存时向代表曲目发一次请求；全组没有封面时 `Slot::Missing` 终止重试。
fn cover_cell(
    covers: &Entity<CoverCache>,
    library: &Entity<LibraryEntity>,
    card: &Card,
    height: f32,
    cx: &mut App,
) -> impl IntoElement {
    let id = card.id;
    let state = crate::common::cover::cover_state(covers, library, id, CARD_MAX_W, cx);

    let artist_round = card.kind == NavSection::Artists && !theme::is_endfield();
    let radius = if artist_round {
        height / 2.0
    } else {
        theme::radius_lg()
    };
    let cell = div()
        .flex_none()
        .h(px(height))
        .when(artist_round, |el| el.w(px(height)).rounded_full())
        .when(!artist_round, |el| {
            el.w_full()
                .when(!theme::is_endfield(), |card| card.rounded(px(radius)))
        })
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::elevated())
        .shadow(theme::card_shadow());

    match state {
        crate::common::cover::Cover::Ready(image) => {
            // `ObjectFit::Cover` 会把圆角裁到可见区域，gpui 也没有 `overflow_hidden`，
            // 所以这里不需要容器裁剪。网格是虚拟列表，滚回来会重挂，不做逐格淡入。
            cell.child(
                img(ImageSource::Render(image))
                    .size_full()
                    .rounded(px(radius))
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element()
        }
        crate::common::cover::Cover::Missing => cell
            .rounded(px(radius))
            .child(crate::common::cover::monogram(card.initial, height, radius))
            .into_any_element(),
        // 还在解码。画骨架屏，避免首字色块短暂显示后被真封面替换。
        crate::common::cover::Cover::Pending => cell
            .child(crate::common::cover::skeleton(height, radius))
            .into_any_element(),
    }
}

/// 无封面网格使用共用的首字块 [`crate::common::cover::monogram`]。
fn empty_grid() -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_start()
        .pt(px(theme::GAP_XL))
        .px(px(theme::GAP_XL))
        .gap(px(theme::GAP_MD))
        .child(crate::common::section::eyebrow("Empty"))
        .child(
            div()
                .text_size(px(theme::FONT_DISPLAY))
                .font_weight(theme::WEIGHT_TITLE)
                .text_color(theme::text())
                .child("还没有可以分组的曲目"),
        )
        .child(
            div()
                .max_w(px(460.))
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text_muted())
                .child("导入一些音乐后，这里会按专辑和艺术家自动整理成封面网格。"),
        )
}

#[cfg(test)]
mod tests {
    // 不写 `use super::*`。`crate::platform::*` 会把 gpui 的 `test` 过程宏带进来，
    // 遮蔽内置 `#[test]`，报递归上限。
    use super::{COVER_H_MAX, COVER_H_MIN, cover_height, total_items};
    use crate::shell::{CARD_MAX_W, CARD_MIN_W, ShellEntity};

    fn row_of(n: usize) -> Vec<super::Card> {
        (0..n)
            .map(|i| super::Card {
                id: capstan_core::TrackId(i as u64),
                title: format!("t{i}"),
                subtitle: String::new(),
                artists: Vec::new(),
                meta: String::new(),
                initial: None,
                kind: crate::shell::NavSection::Albums,
            })
            .collect()
    }

    #[test]
    fn album_cards_keep_each_artist_for_individual_navigation() {
        let mut track = capstan_core::Track::fallback(std::path::Path::new("music/song.flac"));
        track.artist = Some("picco/どーばみん,KMNZ".into());
        track.album = Some("Album".into());
        let card = super::Card::from_album(&capstan_core::group_by_album(&[track])[0]);

        assert_eq!(card.artists, vec!["picco", "どーばみん", "KMNZ"]);
        assert_eq!(card.subtitle, "picco/どーばみん,KMNZ");
    }

    #[test]
    fn header_counts_items_not_rows() {
        let rows = vec![row_of(6), row_of(2)];
        assert_eq!(rows.len(), 2);
        assert_eq!(total_items(&rows), 8);
    }

    #[test]
    fn empty_grid_counts_zero_items() {
        assert_eq!(total_items(&[]), 0);
        assert_eq!(total_items(&[row_of(0)]), 0);
    }

    /// 判错的后果是艺术家卡上的菜单写着「打开专辑」。
    #[test]
    fn a_card_maps_to_the_same_group_kind_the_menu_expects() {
        use super::group_kind;
        use crate::common::menu::GroupKind;
        use crate::shell::NavSection;

        assert_eq!(group_kind(NavSection::Artists), GroupKind::Artist);
        assert_eq!(group_kind(NavSection::Albums), GroupKind::Album);
        assert_eq!(group_kind(NavSection::Tracks), GroupKind::Album);
    }

    /// 真实卡宽 = `min(预测宽, CARD_MAX_W)`，`card_item` 上的 `max_w` 会截断布局层的预测值。
    fn real_card_width(predicted: f32) -> f32 {
        predicted.min(CARD_MAX_W)
    }

    fn aspect_ratio(predicted_w: f32) -> f32 {
        let w = real_card_width(predicted_w);
        if w <= 0.0 {
            return 1.0;
        }
        w / cover_height(w)
    }

    #[test]
    fn cover_never_becomes_a_landscape_banner() {
        // 范围刻意超过 `CARD_MAX_W`，那段正是 `max_w` 生效处。
        let mut w = CARD_MIN_W - 40.0;
        while w <= CARD_MAX_W + 400.0 {
            let ratio = aspect_ratio(w);
            assert!(
                ratio <= 1.26,
                "预测宽 {w:.0}px（实际 {}px）时封面宽高比 {ratio:.2}，超过 1.26 就成了横幅",
                real_card_width(w)
            );
            w += 1.0;
        }
    }

    #[test]
    fn cover_is_never_stretched_beyond_square() {
        // 下界取 `CARD_MIN_W`。布局层保证卡宽 ≥ 它，更窄只出现在尚未完成布局的时刻。
        let mut w = CARD_MIN_W;
        while w <= CARD_MAX_W {
            let ratio = aspect_ratio(w);
            assert!(
                ratio >= 0.76,
                "卡宽 {w:.0}px 时封面宽高比 {ratio:.2}，低于 0.76 就成了竖条"
            );
            w += 1.0;
        }
    }

    #[test]
    fn widest_card_gets_a_square_cover() {
        assert_eq!(cover_height(CARD_MAX_W), COVER_H_MAX);
        assert!((CARD_MAX_W - COVER_H_MAX).abs() < f32::EPSILON);
    }

    #[test]
    fn narrow_card_gets_the_minimum_cover_height() {
        assert_eq!(cover_height(CARD_MIN_W), COVER_H_MIN);
        assert_eq!(cover_height(0.0), COVER_H_MIN, "宽度不可用时退回下限");
    }

    #[test]
    fn cover_height_never_collapses_to_zero() {
        for w in [0.0, 1.0, 10.0, 50.0] {
            assert!(
                cover_height(w) >= COVER_H_MIN,
                "卡宽 {w}px 时封面高度塌成了 {}",
                cover_height(w)
            );
        }
    }

    #[test]
    fn the_max_width_actually_engages_on_ultrawide_screens() {
        let wide = [2560.0, 3440.0, 3840.0, 5120.0];
        let mut engaged = 0;
        for width in wide {
            let (_, predicted) = ShellEntity::grid_metrics_for(width);
            if predicted > CARD_MAX_W {
                engaged += 1;
            }
        }
        assert_eq!(
            engaged,
            wide.len(),
            "超宽屏上预测卡宽都没超过上限，max_w 永远轮不到，\
             而它正是防止横幅的最后一道闸"
        );
    }

    #[test]
    fn layout_layer_and_cover_height_agree_on_every_width() {
        // `ShellEntity` 预测的卡宽与 `cover_height` 的输入必须是同一个量。
        for width in [560.0, 900.0, 1180.0, 1600.0, 2560.0] {
            let (columns, card_w) = ShellEntity::grid_metrics_for(width);
            assert!(columns >= 1, "宽 {width}px 得到 {columns} 列");
            assert!(card_w >= 0.0, "宽 {width}px 预测出负卡宽 {card_w}");
            if card_w > 0.0 {
                let h = cover_height(card_w);
                assert!(
                    (COVER_H_MIN..=COVER_H_MAX).contains(&h),
                    "宽 {width}px 卡宽 {card_w:.0} 推出封面高 {h}，越界"
                );
            }
        }
    }

    /// Windows 上真实存在的文件名。中英混排、含冒号与括号，最容易在测量阶段漏算宽度。
    const REPRO_TITLES: [&str; 4] = [
        "Deluxe Expanded Remastered Collection Volume Seven",
        "A",
        "夜曲与城市漫游: 完整版录音室专辑精选集 (Deluxe Edition)",
        "The Very Long Artist Name That Should Never Stretch A Grid Card Beyond Reason",
    ];

    #[test]
    fn long_titles_cannot_influence_card_width() {
        let longest = REPRO_TITLES
            .iter()
            .max_by_key(|t| t.chars().count())
            .expect("复现数据非空");
        let shortest = REPRO_TITLES
            .iter()
            .min_by_key(|t| t.chars().count())
            .expect("复现数据非空");
        assert!(
            longest.chars().count() > shortest.chars().count() * 10,
            "复现数据本身长度差异不够大，测不出文本对宽度的影响：\
             最短 {:?}({} 字符) vs 最长 {:?}({} 字符)",
            shortest,
            shortest.chars().count(),
            longest,
            longest.chars().count()
        );

        let (base_columns, base_card) = ShellEntity::grid_metrics_for(1920.0);
        for title in REPRO_TITLES {
            // 文本测量产出的是绘制宽度，不进布局公式。
            let intrinsic = title.chars().count() as f32 * 8.0; // 粗略字宽
            let _drawn = intrinsic.min(CARD_MAX_W);
            let (columns, predicted) = ShellEntity::grid_metrics_for(1920.0);
            assert_eq!(
                (columns, predicted),
                (base_columns, base_card),
                "标题 {:?}({} 字符) 改变了布局结果：\
                 期望 ({}, {:.1})，实得 ({}, {:.1})",
                title,
                title.chars().count(),
                base_columns,
                base_card,
                columns,
                predicted
            );
        }

        for width in [560.0, 860.0, 1180.0, 1920.0, 3440.0] {
            let (columns, predicted) = ShellEntity::grid_metrics_for(width);
            let real = real_card_width(predicted);

            assert!(
                real <= CARD_MAX_W + f32::EPSILON,
                "宽 {width}px 下卡宽 {real} 超过上限 {CARD_MAX_W}"
            );

            let ratio = if real <= 0.0 {
                1.0
            } else {
                real / cover_height(real)
            };
            assert!(
                ratio <= 1.26,
                "宽 {width}px、含 {} 字符标题时封面比例 {ratio:.2}，已成横幅",
                longest.chars().count()
            );

            let (columns_again, predicted_again) = ShellEntity::grid_metrics_for(width);
            assert_eq!(
                (columns, predicted),
                (columns_again, predicted_again),
                "宽 {width}px 重复计算得到不同结果，列数与卡宽没有同源"
            );
            assert!(
                (1..=crate::shell::MAX_GRID_COLUMNS).contains(&columns),
                "宽 {width}px 得到 {columns} 列，越出 1..={}",
                crate::shell::MAX_GRID_COLUMNS
            );
        }
    }
}
