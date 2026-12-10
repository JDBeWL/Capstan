//! 专辑、艺术家、歌单详情页的头图。

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use capstan_core::{AlbumGroup, ArtistGroup, CollectionId, TrackId, format_duration};

use crate::common::thousands;
use crate::cover::CoverCache;
use crate::entities::{FAVORITES_NAME, LibraryEntity, Scope};
use crate::icon::{Glyph, icon, icon_inherit};
use crate::platform::*;
use crate::shell::{PanelTab, ShellEntity};
use crate::theme;

pub(crate) fn cover_size() -> f32 {
    if theme::is_plain() { 210.0 } else { 180.0 }
}

const PLAY_BTN: f32 = 52.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HeroKind {
    Album,
    Artist,
    /// 自建歌单与「我喜欢的音乐」。歌单没有内嵌封面，封面一律派生。
    Collection,
    /// 「每日推荐」。成员每天由日期种子决定，同样没有内嵌封面。
    DailyMix,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeroInfo {
    pub kind: HeroKind,
    /// 大标题，专辑名与艺术家名。
    pub title: String,
    /// 分类标签，「专辑」/「艺术家」/「歌单」。
    pub tag: &'static str,
    /// 副标题。专辑给艺术家名，艺术家给「N 张专辑」。
    pub subtitle: String,
    /// 说明行，「12 首 │ 42:15」。时长未知时只有曲目数。
    pub meta: String,
    /// 取封面的代表曲目。空歌单没有曲目可代表，`None` 时画派生色块。
    pub cover_id: Option<TrackId>,
    /// 用户给歌单指定的封面（数据目录里的拷贝）。有它就优先于内嵌封面。
    pub cover_file: Option<PathBuf>,
    /// 只有歌单头图需要，「更换封面」得知道改哪一个。
    pub collection_id: Option<CollectionId>,
}

impl HeroInfo {
    pub fn from_album(group: &AlbumGroup) -> Self {
        let artist = group.display_artist();
        let tracks = group.track_count();
        let meta = match group.total_duration() {
            Some(total) => format!("{} 首 │ {}", thousands(tracks), format_duration(total)),
            None => format!("{} 首", thousands(tracks)),
        };
        Self {
            kind: HeroKind::Album,
            title: group.title.clone(),
            tag: "专辑",
            subtitle: artist,
            meta,
            cover_id: Some(group.representative),
            cover_file: None,
            collection_id: None,
        }
    }

    pub fn from_artist(group: &ArtistGroup) -> Self {
        let (tracks, albums) = (group.track_count(), group.album_count());
        let meta = match group.total_duration() {
            Some(total) => format!("{} 首 │ {}", thousands(tracks), format_duration(total)),
            None => format!("{} 首", thousands(tracks)),
        };
        Self {
            kind: HeroKind::Artist,
            title: group.name.clone(),
            tag: "艺术家",
            subtitle: format!("{} 张专辑", thousands(albums)),
            meta,
            cover_id: Some(group.representative),
            cover_file: None,
            collection_id: None,
        }
    }

    /// 「关注」的对象名。艺术家页取标题；专辑页取唯一艺术家名。
    /// 群星或无艺术家（`subtitle` 为空或 [`capstan_core::VARIOUS_ARTISTS`]）返回 `None`。
    pub fn follow_target(&self) -> Option<&str> {
        match self.kind {
            HeroKind::Artist => Some(self.title.as_str()),
            HeroKind::Collection | HeroKind::DailyMix => None,
            // 多人字段拆开后每一位才是艺术家页的名字，整串不是任何一个人的名字，匹配不上。
            HeroKind::Album => match self.artist_names().as_slice() {
                [only] => Some(*only),
                _ => None,
            },
        }
    }

    /// 返回副标题中可跳转至艺术家页的名字。
    /// 专辑的多人艺术家字段须按 [`capstan_core::artist_keys_str`] 拆分；
    /// 整串无法匹配艺术家页。艺术家与歌单副标题不指向具体艺术家。
    pub fn artist_names(&self) -> Vec<&str> {
        if self.kind != HeroKind::Album {
            return Vec::new();
        }
        let subtitle = self.subtitle.trim();
        // 「群星」是合辑的占位名，不是某位艺术家的名字，点进去只会是一个空页。
        if subtitle.is_empty() || subtitle == capstan_core::VARIOUS_ARTISTS {
            return Vec::new();
        }
        capstan_core::artist_keys_str(Some(subtitle))
            .into_iter()
            .filter(|name| {
                *name != capstan_core::UNKNOWN_ARTIST && *name != capstan_core::VARIOUS_ARTISTS
            })
            .collect()
    }
}

/// 按当前作用域取头图数据；找不到对应分组返回 `None`，调用方退回不画头图。
pub fn hero_for(library: &mut LibraryEntity, scope: &Scope, cx: &App) -> Option<HeroInfo> {
    match scope {
        Scope::All => None,
        Scope::Album(scope) => {
            let albums = library.albums();
            albums
                .iter()
                .find(|group| group.scope_key() == *scope)
                .or_else(|| {
                    capstan_core::split_album_scope(scope)
                        .1
                        .is_none()
                        .then(|| albums.iter().find(|group| group.title == *scope))
                        .flatten()
                })
                .map(HeroInfo::from_album)
        }
        Scope::Artist(name) => library
            .artists()
            .iter()
            .find(|group| &group.name == name)
            .map(HeroInfo::from_artist),
        Scope::Favorites => Some(list_hero(
            library,
            None,
            FAVORITES_NAME.to_owned(),
            library.liked_tracks(cx),
            "收藏的曲目",
        )),
        Scope::Collection(id) => {
            let (title, members) = library.collection_members(*id)?;
            Some(list_hero(library, Some(*id), title, members, ""))
        }
        Scope::DailyMix => Some(daily_hero(library, cx)),
    }
}

/// 生成每日推荐头图，包含标题、日期与曲目数。
/// 封面取当日第一首带内嵌封面的曲目。
fn daily_hero(library: &LibraryEntity, cx: &App) -> HeroInfo {
    let ids = library.daily_mix_ids(cx);
    let mut count = 0usize;
    let mut total = Duration::ZERO;
    let mut complete = true;
    let mut cover: Option<TrackId> = None;
    for id in &ids {
        let Some(track) = library.playlist().by_id(*id) else {
            continue;
        };
        count += 1;
        match track.duration {
            Some(duration) => total += duration,
            None => complete = false,
        }
        if cover.is_none() && track.has_any_cover() {
            cover = Some(*id);
        }
    }

    let meta = if count == 0 {
        "还没有曲目".to_owned()
    } else if complete {
        format!("{} 首 │ {}", thousands(count), format_duration(total))
    } else {
        format!("{} 首", thousands(count))
    };

    HeroInfo {
        kind: HeroKind::DailyMix,
        title: crate::entities::DAILY_NAME.to_owned(),
        tag: crate::entities::DAILY_NAME,
        subtitle: format!(
            "{} · 根据收藏与曲库生成",
            crate::entities::today_label(&jiff::ZonedDateTime::now())
        ),
        meta,
        cover_id: cover,
        cover_file: None,
        collection_id: None,
    }
}

/// 生成歌单类头图。计数仅包含当前曲库中可解析的成员，避免详情与列表行数不符。
/// 封面取首个带内嵌封面的成员，缺失时使用派生色块。
fn list_hero(
    library: &LibraryEntity,
    id: Option<CollectionId>,
    title: String,
    members: Vec<TrackId>,
    subtitle: &str,
) -> HeroInfo {
    let cover_file = id.and_then(|id| library.collection_cover(id));
    let mut count = 0usize;
    let mut total = Duration::ZERO;
    let mut complete = true;
    let mut cover: Option<TrackId> = None;
    for id in members {
        let Some(track) = library.playlist().by_id(id) else {
            continue;
        };
        count += 1;
        match track.duration {
            Some(duration) => total += duration,
            None => complete = false,
        }
        if cover.is_none() && track.has_any_cover() {
            cover = Some(id);
        }
    }

    let meta = if count == 0 {
        "还没有曲目".to_owned()
    } else if complete {
        format!("{} 首 │ {}", thousands(count), format_duration(total))
    } else {
        format!("{} 首", thousands(count))
    };

    HeroInfo {
        kind: HeroKind::Collection,
        title,
        tag: "歌单",
        subtitle: subtitle.to_owned(),
        meta,
        cover_id: cover,
        cover_file,
        collection_id: id,
    }
}

/// 详情页「更多操作」里的多选开关。列表实体拥有状态，头图只负责把菜单项画出来。
pub struct MultiSelectAction {
    pub selecting: bool,
    pub on_toggle: Rc<dyn Fn(&mut App) + 'static>,
}

/// 详情页眉标行，返回按钮紧贴内容左缘并与分类眉标同行对齐，供本地与流媒体详情页共用。
pub(crate) fn eyebrow_row(
    kind_en: &str,
    tag: &str,
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let plain = theme::is_plain();
    let can_back = shell.read(cx).can_go_back();
    let hint = can_back.then(|| crate::root::back_hint_for(shell.read(cx), library.read(cx)));
    div()
        .h(px(crate::root::back_btn()))
        .flex()
        .items_center()
        .gap(px(theme::GAP_MD))
        .when_some(hint, |row, hint| {
            row.child(crate::root::inline_back_button(
                hint, shell, library, window, cx,
            ))
        })
        .child(if plain {
            div()
                .text_size(px(theme::FONT_CAPTION))
                .font_weight(theme::WEIGHT_BUTTON)
                .text_color(theme::text_muted())
                .child(tag.to_owned())
        } else {
            crate::common::section::eyebrow(format!("{kind_en} / {tag}"))
        })
}

/// 渲染详情页头图，`kind` 只影响封面形状（专辑方形与艺术家圆形）。
pub fn hero(
    info: &HeroInfo,
    library: Entity<LibraryEntity>,
    covers: &Entity<CoverCache>,
    shell: Entity<ShellEntity>,
    multi_select: Option<MultiSelectAction>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let cover = cover_slot(covers, &library, info, cx);
    let top_row = eyebrow_row(
        match info.kind {
            HeroKind::Album => "Album",
            HeroKind::Artist => "Artist",
            HeroKind::Collection => "Playlist",
            HeroKind::DailyMix => "Daily Mix",
        },
        info.tag,
        shell.clone(),
        library.clone(),
        window,
        cx,
    );
    // 副标题里的名字要能点进艺术家页，而 `action_row` 会把这两个句柄收走。
    let subtitle = subtitle_row(info, &library, &shell);
    let actions = action_row(info, library, shell, multi_select, cx);

    let meta = info.meta.replace(" · ", " │ ");
    let plain = theme::is_plain();

    div()
        .flex_none()
        .flex()
        .flex_col()
        .px(px(theme::GAP_XL))
        .pt(px(crate::root::BACK_INSET_TOP))
        .pb(px(theme::GAP_LG))
        .when(!plain, |el| el.border_b_1().border_color(theme::border()))
        .child(top_row)
        .child(
            div()
                .flex()
                .items_end()
                .gap(px(theme::GAP_XL))
                .mt(px(theme::GAP_MD))
                .child(framed_cover(cover, info.kind))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(theme::GAP_SM))
                        // 父级 `items_end` 仅使文字块整体贴底，此处需 `justify_end` 将自身推至底部。
                        .justify_end()
                        .pb(px(6.0))
                        .child(crate::common::section::page_title(info.title.clone()))
                        .when(!plain, |col| {
                            col.child(
                                div()
                                    .w(px(160.))
                                    .child(crate::common::ornament::tri_strip()),
                            )
                        })
                        .when(!info.subtitle.trim().is_empty(), |col| col.child(subtitle))
                        .child(crate::common::section::field(meta))
                        .child(div().mt(px(theme::GAP_XS)).child(actions)),
                ),
        )
        .into_any_element()
}

/// 副标题。专辑页把艺术家拆成可点的人名，其余页仍是一句说明。
/// 名字多时逐个收缩，指到谁给谁的提示；不换行，副标题在头图里只有一行的高度。
fn subtitle_row(
    info: &HeroInfo,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
) -> AnyElement {
    let base = div()
        .text_size(px(theme::FONT_SUBTITLE))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(theme::text_muted());

    if info.artist_names().is_empty() {
        return base.child(info.subtitle.clone()).into_any_element();
    }

    let nav_library = library.clone();
    let nav_shell = shell.clone();
    base.child(crate::components::artist_links::artist_links(
        "hero-artist",
        Some(&info.subtitle),
        " / ",
        move |name, _, _, cx| {
            crate::shell::enter_scope_from_here(
                crate::entities::Scope::Artist(name),
                &nav_shell,
                &nav_library,
                cx,
            );
        },
    ))
    .into_any_element()
}

/// 头图外框。`默认` 为大圆角（艺术家正圆）配柔阴影，`Endfield` 为切角配斜线阴影，`Shittim` 为双层相框。
pub(crate) fn framed_cover(cover: AnyElement, kind: HeroKind) -> AnyElement {
    let cover_px = cover_size();
    let plain = theme::is_plain();
    let shittim = theme::is_textured();
    let radius = theme::radius_lg();
    if plain {
        let round = kind == HeroKind::Artist;
        return div()
            .flex_none()
            .size(px(cover_px))
            .when(round, Styled::rounded_full)
            .when(!round, |el| el.rounded(px(radius)))
            .overflow_hidden()
            .shadow(theme::card_shadow())
            .child(cover)
            .into_any_element();
    }
    if shittim {
        return div()
            .flex_none()
            .relative()
            .size(px(cover_px + 6.0))
            .p(px(3.))
            .rounded(px(radius))
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border_strong())
            .shadow(theme::card_shadow())
            .child(
                div()
                    .size_full()
                    .rounded(px((radius - 3.0).max(2.0)))
                    .overflow_hidden()
                    .child(cover),
            )
            .into_any_element();
    }

    div()
        .flex_none()
        .relative()
        .w(px(cover_px + 10.0))
        .h(px(cover_px + 10.0))
        .child(
            div()
                .absolute()
                .top(px(10.))
                .left(px(10.))
                .size(px(cover_px))
                .rounded(px(radius))
                .overflow_hidden()
                .bg(theme::elevated())
                .child(crate::common::ornament::hatch_fill(
                    theme::text().opacity(0.22),
                )),
        )
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size(px(cover_px))
                .rounded(px(radius))
                .child(cover)
                .child(crate::common::ornament::cut_tl(14., theme::bg()))
                .child(crate::common::ornament::cut_br(14., theme::bg())),
        )
        .into_any_element()
}

fn action_row(
    info: &HeroInfo,
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    multi_select: Option<MultiSelectAction>,
    cx: &mut App,
) -> AnyElement {
    // gpui 0.3.8 没有 `flex_wrap`，一行放不下只能让 chips 收缩，不能换行。
    // 收缩顺序由 `min_w_0` 决定。两颗 chip 的文字截断，「播放」与「更多」保住完整尺寸。
    let mut row = div()
        .flex()
        .items_center()
        .min_w_0()
        .gap(px(theme::GAP_MD))
        .child(play_button(info, library.clone()));

    if let Some(target) = info.follow_target().map(str::to_owned) {
        let following = library.read(cx).is_following(cx, &target);
        row = row.child(follow_button(target, following, library.clone()));
    }

    row.child(shuffle_button(info, library.clone()))
        .child(more_button(
            shell,
            library,
            info.collection_id,
            multi_select,
        ))
        .into_any_element()
}

/// 关注与已关注。名字是键，切换后由 `library` 的事件推 [`crate::root::RootView`] 重绘。
fn follow_button(name: String, following: bool, library: Entity<LibraryEntity>) -> AnyElement {
    let tip = if following {
        format!("取消关注 {name}")
    } else {
        format!("关注 {name}")
    };

    crate::common::button::bond_chip(
        "hero-follow",
        if following {
            Glyph::HeartFilled
        } else {
            Glyph::Heart
        },
        if following { "已关注" } else { "关注" },
        following,
    )
    .tooltip(crate::common::tooltip::builder(tip))
    .on_click(move |_, _, cx| {
        library.update(cx, |library, cx| {
            library.toggle_follow(name.clone(), cx);
        });
    })
    .into_any_element()
}

/// 随机播放。先打开随机轴，再从可见区第一行开始播。
fn shuffle_button(info: &HeroInfo, library: Entity<LibraryEntity>) -> AnyElement {
    let label = match info.kind {
        HeroKind::Album => format!("随机播放《{}》", info.title),
        HeroKind::Artist => format!("随机播放 {}", info.title),
        HeroKind::Collection => format!("随机播放歌单「{}」", info.title),
        HeroKind::DailyMix => "随机播放今日推荐".to_owned(),
    };

    crate::common::button::toggle_chip("hero-shuffle", Glyph::Shuffle, "随机播放", false)
        .tooltip(crate::common::tooltip::builder(label))
        .on_click(move |_, _, cx| {
            library.update(cx, |library, cx| {
                // 用 set_shuffle 而不是 toggle。已经是随机时，再点一次不该把它关掉。
                library.set_shuffle(true, cx);
                // 挑第一首能播的，而不是固定取第一行，专辑里第一首可能正是引擎解不了的格式。
                library.play_first_playable(cx);
            });
        })
        .into_any_element()
}

/// 详情页「更多操作」触发钮，保持与头图播放键同高，供本地与流媒体详情页共用。
pub(crate) fn hero_more_trigger(el_id: &'static str) -> Stateful<Div> {
    let plain = theme::is_plain();
    div()
        .id(el_id)
        .relative()
        .flex_none()
        // 与同一行里的「播放」和胶囊同高。两套风格各用 36/34 会让整行一高一矮。
        .size(px(crate::common::button::BTN_H))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .when(plain, |el| el.bg(theme::elevated()))
        .when(!plain, |el| {
            el.border_1().border_color(theme::border_strong())
        })
        .text_color(theme::text())
        .cursor_pointer()
        .hover(|style| {
            style.bg(if plain {
                theme::hover()
            } else {
                theme::elevated()
            })
        })
        .tooltip(crate::common::tooltip::builder("更多操作"))
        .child(crate::common::ornament::cut_br(theme::CUT_SM, theme::bg()))
        .child(icon_inherit(Glyph::More, 16.))
}

/// 更多。只放头图这一排装不下的动作，不重复「播放、随机、关注」。
/// 「分享」本仓库没有对应能力，做成禁用态占位。
fn more_button(
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    collection: Option<CollectionId>,
    multi_select: Option<MultiSelectAction>,
) -> AnyElement {
    let trigger = hero_more_trigger("hero-more");

    crate::common::menu::dropdown(trigger, Anchor::TopLeft, move |menu, _window, _cx| {
        let open_queue = shell.clone();
        let open_now = shell.clone();
        let smart_mix_lib = library.clone();
        let mut menu = menu
            .item(
                PopupMenuItem::new("智能混排播放").on_click(move |_, _, cx| {
                    smart_mix_lib.update(cx, |library, cx| {
                        if library.play_first_playable(cx).is_some() {
                            library.set_smart_mix(true, cx);
                        }
                    });
                }),
            )
            .separator()
            .item(
                PopupMenuItem::new("打开播放队列").on_click(move |_, _, cx| {
                    open_queue.update(cx, |shell, cx| shell.toggle_panel(PanelTab::Queue, cx));
                }),
            )
            .item(
                PopupMenuItem::new("打开正在播放").on_click(move |_, _, cx| {
                    open_now.update(cx, |shell, cx| shell.toggle_panel(PanelTab::NowPlaying, cx));
                }),
            );

        if let Some(action) = multi_select.as_ref() {
            let label = if action.selecting {
                "退出多选"
            } else {
                "多选"
            };
            let toggle = Rc::clone(&action.on_toggle);
            menu = menu
                .separator()
                .item(PopupMenuItem::new(label).on_click(move |_, _, cx| toggle(cx)));
        }

        menu.when_some(collection, |menu, id| {
            let reorder_lib = library.clone();
            let cover_lib = library.clone();
            menu.separator()
                .item(
                    PopupMenuItem::new("智能重排歌单").on_click(move |_, _, cx| {
                        reorder_lib.update(cx, |library, cx| {
                            library.request_smart_reorder_collection(id, cx);
                        });
                    }),
                )
                .item(PopupMenuItem::new("更换封面").on_click(move |_, _, cx| {
                    cover_lib.update(cx, |library, cx| library.pick_collection_cover(id, cx));
                }))
        })
        .item(PopupMenuItem::new("分享（暂未支持）").disabled(true))
    })
}

/// 详情页主播放按钮（三套视觉主题统一外形），供本地与流媒体详情页共用。
pub(crate) fn hero_play_button(
    el_id: &'static str,
    label: String,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    if theme::is_plain() {
        return div()
            .id(el_id)
            .flex_none()
            .h(px(36.))
            .px(px(16.))
            .rounded(px(theme::radius_sm()))
            .bg(theme::active_row_bg())
            .text_color(theme::active_row_fg())
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .when(!enabled, |el| el.opacity(0.45))
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(theme::accent())
                            .text_color(theme::text_on_accent())
                    })
                    .on_click(on_click)
            })
            .tooltip(crate::common::tooltip::builder(label))
            .child(icon_inherit(Glyph::Play, 15.))
            .child(
                div()
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(FontWeight::BOLD)
                    .child("播放"),
            )
            .into_any_element();
    }

    if crate::common::shittim_assets::available(
        crate::common::shittim_assets::AssetId::BtnPrimaryYellow,
    ) {
        return div()
            .id(el_id)
            .flex_none()
            .w(px(64.))
            .h(px(44.))
            .flex()
            .items_center()
            .justify_center()
            .relative()
            .when(!enabled, |el| el.opacity(0.45))
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(|style| style.opacity(0.92))
                    .active(|style| style.top(px(1.)).opacity(0.94))
                    .on_click(on_click)
            })
            .child(crate::common::shittim_assets::slice3(
                crate::common::shittim_assets::AssetId::BtnPrimaryYellow,
                crate::common::shittim_assets::BakeMode::AsIs,
            ))
            .tooltip(crate::common::tooltip::builder(label))
            .child(
                div()
                    .relative()
                    .child(icon(Glyph::Play, 20., theme::on_cyan_btn())),
            )
            .into_any_element();
    }

    div()
        .id(el_id)
        .flex_none()
        .size(px(PLAY_BTN))
        .flex()
        .items_center()
        .justify_center()
        .relative()
        .bg(theme::accent())
        .when(!enabled, |el| el.opacity(0.45))
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(|style| style.bg(theme::accent_hover()))
                .on_click(on_click)
        })
        .child(crate::common::ornament::cut_br(theme::CUT, theme::bg()))
        .tooltip(crate::common::tooltip::builder(label))
        .child(icon(Glyph::Play, 20., theme::text_on_accent()))
        .into_any_element()
}

/// 把光标落到可见区第一行再播它，之后按队列顺序往下走。
/// 播放队列恒等于曲库顺序，见 `LibraryEntity::set_query`，搜索只改可见性，不改队列。
fn play_button(info: &HeroInfo, library: Entity<LibraryEntity>) -> AnyElement {
    let label = match info.kind {
        HeroKind::Album => format!("从《{}》的第一首开始播放", info.title),
        HeroKind::Artist => format!("从 {} 的第一首开始播放", info.title),
        HeroKind::Collection => format!("播放歌单「{}」", info.title),
        HeroKind::DailyMix => "播放今日推荐".to_owned(),
    };

    hero_play_button("hero-play", label, true, move |_, _, cx| {
        library.update(cx, |library, cx| {
            library.play_first_playable(cx);
        });
    })
}

/// 封面槽。命中就显示图片，否则请求 + 占位。取图走 [`crate::common::cover::cover_state`]。
/// 不能绕开其中的 `is_missing` 分支，否则没有封面的专辑会每帧重发请求。
fn cover_slot(
    covers: &Entity<CoverCache>,
    library: &Entity<LibraryEntity>,
    info: &HeroInfo,
    cx: &mut App,
) -> AnyElement {
    let kind = info.kind;
    let label = info.title.clone();
    let cover_px = cover_size();
    let radius = match kind {
        HeroKind::Album | HeroKind::Collection | HeroKind::DailyMix => theme::radius_lg(),
        HeroKind::Artist => {
            if theme::is_industrial() {
                0.0
            } else {
                cover_px / 2.0
            }
        }
    };

    if kind == HeroKind::Collection {
        return crate::common::cover::list_cover(
            covers,
            library,
            cover_px,
            radius,
            info.cover_file.as_deref(),
            info.cover_id,
            &label,
            cx,
        );
    }

    let Some(id) = info.cover_id else {
        return placeholder_cell(kind, &label, radius);
    };
    match crate::common::cover::cover_state(covers, library, id, cover_px, cx) {
        crate::common::cover::Cover::Ready(image) => {
            crate::common::cover::image_cell(image, cover_px, radius)
        }
        crate::common::cover::Cover::Missing => placeholder_cell(kind, &label, radius),
        crate::common::cover::Cover::Pending => div()
            .flex_none()
            .size(px(cover_px))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(radius))
            .bg(theme::elevated())
            .child(crate::common::cover::skeleton(cover_px, radius))
            .into_any_element(),
    }
}

/// 绘制专辑与艺术家的无封面占位。
/// 专辑使用共用的首字块 [`crate::common::cover::monogram`]，艺术家使用人形图标。
fn placeholder_cell(kind: HeroKind, label: &str, radius: f32) -> AnyElement {
    let cover_px = cover_size();
    if kind == HeroKind::Artist {
        return div()
            .flex_none()
            .size(px(cover_px))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(radius))
            .bg(theme::elevated())
            .border_1()
            .border_color(theme::border())
            .text_color(theme::text_faint())
            .child(icon_inherit(Glyph::Artist, 64.))
            .into_any_element();
    }

    div()
        .flex_none()
        .size(px(cover_px))
        .child(crate::common::cover::monogram(
            crate::common::cover::initial_of(label),
            cover_px,
            radius,
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests;
