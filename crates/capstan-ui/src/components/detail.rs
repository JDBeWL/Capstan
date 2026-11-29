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

fn cover_size() -> f32 {
    if theme::is_yesplay() { 210.0 } else { 180.0 }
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

    /// 副标题里可以点进艺术家页的名字。
    /// 专辑页副标题取标签中的艺术家字段，多人时形如「甲 / 乙」。
    /// 字段以 `/` 或 `,` 分隔时每位各是一个艺术家页，整串无法匹配，
    /// 因此按 [`capstan_core::artist_keys_str`] 拆开。
    /// 艺术家页副标题为「N 张专辑」，歌单页为一句说明，都不指向任何人。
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
pub fn hero_for(library: &mut LibraryEntity, scope: &Scope) -> Option<HeroInfo> {
    match scope {
        Scope::All => None,
        Scope::Album(title) => library
            .albums()
            .iter()
            .find(|group| &group.title == title)
            .map(HeroInfo::from_album),
        Scope::Artist(name) => library
            .artists()
            .iter()
            .find(|group| &group.name == name)
            .map(HeroInfo::from_artist),
        Scope::Favorites => Some(list_hero(
            library,
            None,
            FAVORITES_NAME.to_owned(),
            library.liked_tracks(),
            "收藏的曲目",
        )),
        Scope::Collection(id) => {
            let (title, members) = library.collection_members(*id)?;
            Some(list_hero(library, Some(*id), title, members, ""))
        }
        Scope::DailyMix => Some(daily_hero(library)),
    }
}

/// 每日推荐头图：标题、日期与今日曲目数。封面取今天第一首有内嵌封面的曲目。
fn daily_hero(library: &LibraryEntity) -> HeroInfo {
    let ids = library.daily_mix_ids();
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
        if cover.is_none() && track.has_cover {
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
            crate::entities::today_label(chrono::Local::now())
        ),
        meta,
        cover_id: cover,
        cover_file: None,
        collection_id: None,
    }
}

/// 拼一个歌单类头图。计数只算当前曲库里解析得出的成员。幽灵行进计数的话「12 首」点进去只有 9 行。
/// 封面取第一个有内嵌封面的成员，一个都没有时用派生色块。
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
        if cover.is_none() && track.has_cover {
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

/// 渲染详情页头图，`kind` 只影响封面形状（专辑方形与艺术家圆形）。
pub fn hero(
    info: &HeroInfo,
    library: Entity<LibraryEntity>,
    covers: &Entity<CoverCache>,
    shell: Entity<ShellEntity>,
    multi_select: Option<MultiSelectAction>,
    cx: &mut App,
) -> AnyElement {
    let cover = cover_slot(covers, &library, info, cx);
    // 副标题里的名字要能点进艺术家页，而 `action_row` 会把这两个句柄收走。
    let subtitle = subtitle_row(info, &library, &shell);
    let actions = action_row(info, library, shell, multi_select, cx);

    let kind_en = match info.kind {
        HeroKind::Album => "Album",
        HeroKind::Artist => "Artist",
        HeroKind::Collection => "Playlist",
        HeroKind::DailyMix => "Daily Mix",
    };
    let meta = info.meta.replace(" · ", " │ ");
    let yesplay = theme::is_yesplay();

    div()
        .flex_none()
        .flex()
        .flex_col()
        .px(px(theme::GAP_XL))
        // 顶行顶到与按钮同一高度；让位的量与按钮位置同源于 `root::header_back_inset`。
        .pt(px(crate::root::BACK_INSET_TOP))
        .pb(px(theme::GAP_LG))
        .when(!yesplay, |el| el.border_b_1().border_color(theme::border()))
        .child(
            div()
                .h(px(crate::root::back_btn()))
                .flex()
                .items_center()
                .pl(px(
                    crate::root::header_back_inset() - theme::GAP_XL + theme::GAP_SM
                ))
                .child(if yesplay {
                    div()
                        .text_size(px(theme::FONT_CAPTION))
                        .font_weight(theme::WEIGHT_BUTTON)
                        .text_color(theme::text_muted())
                        .child(info.tag)
                } else {
                    crate::common::section::eyebrow(format!("{kind_en} / {}", info.tag))
                }),
        )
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
                        .when(!yesplay, |col| {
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

    let names = info.artist_names();
    if names.is_empty() {
        return base.child(info.subtitle.clone()).into_any_element();
    }

    let mut row = base.flex().items_center().min_w_0();
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            row = row.child(div().flex_none().child(" / "));
        }
        row = row.child(artist_link(index, name, library, shell));
    }
    row.into_any_element()
}

/// 头图里的一个艺术家名。跳转要先记一行历史，顶栏 ← 才能退回这张专辑。
fn artist_link(
    index: usize,
    name: &str,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
) -> AnyElement {
    let target = name.to_owned();
    let library = library.clone();
    let shell = shell.clone();
    crate::common::link::text_link(
        SharedString::from(format!("hero-artist-{index}")),
        name.to_owned(),
        format!("打开 {name} 的艺术家页"),
        move |_, _, cx| {
            crate::shell::enter_scope_from_here(
                crate::entities::Scope::Artist(target.clone()),
                &shell,
                &library,
                cx,
            );
        },
    )
}

/// 头图外框。`YesPlay` 为大圆角（艺人正圆）配柔阴影，`Endfield` 为切角配斜线阴影，`Shittim` 为双层相框。
fn framed_cover(cover: AnyElement, kind: HeroKind) -> AnyElement {
    let cover_px = cover_size();
    let yesplay = theme::is_yesplay();
    let shittim = theme::is_shittim();
    let radius = theme::radius_lg();
    if yesplay {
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
        let following = library.read(cx).is_following(&target);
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

/// 更多。只放头图这一排装不下的动作，不重复「播放、随机、关注」。
/// 「分享」本仓库没有对应能力，做成禁用态占位。
fn more_button(
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    collection: Option<CollectionId>,
    multi_select: Option<MultiSelectAction>,
) -> AnyElement {
    let yesplay = theme::is_yesplay();
    let trigger = div()
        .id("hero-more")
        .relative()
        .flex_none()
        .size(px(if yesplay { 36. } else { 34. }))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .when(yesplay, |el| el.bg(theme::elevated()))
        .when(!yesplay, |el| {
            el.border_1().border_color(theme::border_strong())
        })
        .text_color(theme::text())
        .cursor_pointer()
        .hover(|style| {
            style.bg(if yesplay {
                theme::hover()
            } else {
                theme::elevated()
            })
        })
        .tooltip(crate::common::tooltip::builder("更多操作"))
        .child(crate::common::ornament::cut_br(theme::CUT_SM, theme::bg()))
        .child(icon_inherit(Glyph::More, 16.));

    crate::common::menu::dropdown(trigger, Anchor::TopLeft, move |menu, _window, _cx| {
        let open_queue = shell.clone();
        let open_now = shell.clone();
        let smart_mix_lib = library.clone();
        let mut menu = menu
            .item(
                PopupMenuItem::new("智能混排播放").on_click(move |_, _, cx| {
                    smart_mix_lib.update(cx, |library, cx| {
                        library.set_smart_mix(true, cx);
                        library.play_first_playable(cx);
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

/// 把光标落到可见区第一行再播它，之后按队列顺序往下走。
/// 播放队列恒等于曲库顺序，见 `LibraryEntity::set_query`，搜索只改可见性，不改队列。
fn play_button(info: &HeroInfo, library: Entity<LibraryEntity>) -> AnyElement {
    let label = match info.kind {
        HeroKind::Album => format!("从《{}》的第一首开始播放", info.title),
        HeroKind::Artist => format!("从 {} 的第一首开始播放", info.title),
        HeroKind::Collection => format!("播放歌单「{}」", info.title),
        HeroKind::DailyMix => "播放今日推荐".to_owned(),
    };

    if theme::is_yesplay() {
        return div()
            .id("hero-play")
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
            .cursor_pointer()
            .hover(|style| {
                style
                    .bg(theme::accent())
                    .text_color(theme::text_on_accent())
            })
            .tooltip(crate::common::tooltip::builder(label))
            .child(icon_inherit(Glyph::Play, 15.))
            .child(
                div()
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(FontWeight::BOLD)
                    .child("播放"),
            )
            .on_click(move |_, _, cx| {
                library.update(cx, |library, cx| {
                    library.play_first_playable(cx);
                });
            })
            .into_any_element();
    }

    if theme::is_shittim() {
        return div()
            .id("hero-play")
            .flex_none()
            .w(px(64.))
            .h(px(44.))
            .flex()
            .items_center()
            .justify_center()
            .relative()
            .cursor_pointer()
            .hover(|style| style.opacity(0.92))
            .active(|style| style.top(px(1.)).opacity(0.94))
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
            .on_click(move |_, _, cx| {
                library.update(cx, |library, cx| {
                    library.play_first_playable(cx);
                });
            })
            .into_any_element();
    }

    div()
        .id("hero-play")
        .flex_none()
        .size(px(PLAY_BTN))
        .flex()
        .items_center()
        .justify_center()
        .relative()
        .bg(theme::accent())
        .cursor_pointer()
        .hover(|style| style.bg(theme::accent_hover()))
        .child(crate::common::ornament::cut_br(theme::CUT, theme::bg()))
        .tooltip(crate::common::tooltip::builder(label))
        .child(icon(Glyph::Play, 20., theme::text_on_accent()))
        .on_click(move |_, _, cx| {
            library.update(cx, |library, cx| {
                // 作用域与搜索自动生效，专辑详情里可见区第一行就是这张专辑的第一首。
                // 第一首若是引擎解不了的格式，会顺延到下一首能播的。
                library.play_first_playable(cx);
            });
        })
        .into_any_element()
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
        HeroKind::Artist => cover_px / 2.0,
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

/// 专辑与艺术家头图「确实没有封面」那一格。
/// 专辑走共用的首字块（[`crate::common::cover::monogram`]），艺术家是人，用人形图标。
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
mod tests {
    // 不要写 `use super::*`。会把 `crate::platform::*` 里的 gpui `test` 宏带进来，
    // 遮蔽内置 `#[test]`。
    use super::HeroInfo;
    use capstan_core::{Track, TrackId};
    use std::time::Duration;

    /// 造一首曲目；`AlbumGroup` / `ArtistGroup` 的聚合字段私有，只能由真实分组函数得出。
    fn track(id: u64, title: &str, album: &str, artist: &str, secs: Option<u64>) -> Track {
        Track {
            id: TrackId(id),
            path: std::path::PathBuf::from(format!("/music/{id}.mp3")),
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
}
