//! 远程曲目表格的共享行渲染。
//!
//! 插件详情页与远程搜索结果此前各有一份近乎逐字复制的行实现；这里把视觉结构、
//! 序号/封面/标题/专辑/喜欢/时长与右键菜单收口，调用方只保留自己的播放与喜欢动作。

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use capstan_core::{TrackId, format_duration};
use capstan_plugin_api::MediaItem;
use capstan_plugin_host::PluginHostManager;

use crate::common::toast::ToastEntity;
use crate::components::plugin_page::{
    item_album_id, item_artist_id_for, open_plugin_album, open_plugin_artist, remote_cover_thumb,
    track_from_plugin_item,
};
use crate::cover::CoverCache;
use crate::entities::LibraryEntity;
use crate::icon::{Glyph, icon, icon_inherit};
use crate::platform::*;
use crate::shell::ShellEntity;
use crate::theme;

const INDEX_COL_W: f32 = 44.0;
const ALBUM_COL_W: f32 = 220.0;
const LIKE_COL_W: f32 = 52.0;

pub(crate) type PlayAction = Rc<dyn Fn(&mut App)>;
pub(crate) type LikeAction = Rc<dyn Fn(bool, &mut App)>;

/// 一行远程曲目所需的宿主句柄与动作。
pub(crate) struct RemoteTrackRow<'a> {
    pub index: usize,
    pub item: &'a MediaItem,
    pub plugin_id: &'a str,
    pub plugin_name: &'a str,
    pub current_playing: Option<TrackId>,
    pub row_height: f32,
    pub two_lines: bool,
    pub thumb_size: f32,
    pub show_album_col: bool,
    /// 艺术家详情页的曲目行不重复显示艺术家，避免与头图标题重复。
    pub show_artist: bool,
    /// 行内元素 id 前缀；调用方需保证同一页面内唯一。
    pub id_prefix: &'a str,
    pub group_prefix: &'a str,
    pub shell: &'a Entity<ShellEntity>,
    pub library: &'a Entity<LibraryEntity>,
    pub covers: &'a Entity<CoverCache>,
    pub toast: &'a Entity<ToastEntity>,
    pub host: Option<&'a Arc<PluginHostManager>>,
    pub on_play: PlayAction,
    /// 参数是切换后的喜欢状态。
    pub on_like: LikeAction,
}

pub(crate) fn render(row: RemoteTrackRow<'_>, cx: &mut App) -> AnyElement {
    let RemoteTrackRow {
        index,
        item,
        plugin_id,
        plugin_name,
        current_playing,
        row_height,
        two_lines,
        thumb_size,
        show_album_col,
        show_artist,
        id_prefix,
        group_prefix,
        shell,
        library,
        covers,
        toast,
        host,
        on_play,
        on_like,
    } = row;

    let plain = theme::is_plain();
    let industrial = theme::is_industrial();
    let track_id = track_from_plugin_item(plugin_id, item).id;
    let is_playing = current_playing == Some(track_id);
    let is_liked = library.read(cx).is_liked(cx, track_id);

    let item_id = item.id.as_str().to_owned();
    let title = item.title.clone();
    let artist = item.artist.clone().unwrap_or_default();
    let album = item.album.clone().unwrap_or_default();
    let album_id = item_album_id(item);
    let item_cover = item.cover_url.clone();
    let duration = item
        .duration_ms
        .map_or_else(String::new, |ms| format_duration(Duration::from_millis(ms)));

    let group: SharedString = format!("{group_prefix}-{index}").into();
    let row_bg = if is_playing && !industrial {
        theme::active_row_bg()
    } else {
        theme::transparent()
    };
    let title_color = if is_playing && !industrial {
        theme::active_row_fg()
    } else {
        theme::text()
    };
    let title_weight = if is_playing {
        theme::WEIGHT_SUBTITLE
    } else {
        theme::WEIGHT_TRACK
    };

    let thumb = remote_cover_thumb(
        covers,
        Some(plugin_id),
        item_cover.as_deref(),
        thumb_size,
        theme::radius_sm(),
        Glyph::Music,
        cx,
    );

    let index_cell: AnyElement = if is_playing {
        let badge = if plain {
            div()
                .font(theme::field_font())
                .text_size(px(theme::FONT_BODY))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::active_row_fg())
                .child(format!("{}", index + 1))
                .into_any_element()
        } else if theme::is_textured() {
            div()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .w(px(28.))
                .h(px(20.))
                .child(crate::common::shittim::skewed_plate(
                    crate::common::shittim::SkewPlateSpec {
                        top: theme::accent(),
                        bottom: theme::accent_hover(),
                        bevel: theme::border_strong(),
                        outline: None,
                        bevel_px: 0.0,
                        specular: false,
                    },
                ))
                .child(
                    div()
                        .relative()
                        .font(theme::field_font())
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_on_accent())
                        .child(format!("{}", index + 1)),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .justify_center()
                .w(px(24.))
                .h(px(18.))
                .bg(theme::accent())
                .relative()
                .child(crate::common::ornament::cut_br(theme::CUT_SM, theme::bg()))
                .child(
                    div()
                        .font(theme::field_font())
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_on_accent())
                        .child(format!("{}", index + 1)),
                )
                .into_any_element()
        };
        div()
            .flex_none()
            .w(px(INDEX_COL_W))
            .flex()
            .justify_end()
            .pr(px(theme::ROW_INDEX_GAP))
            .child(badge)
            .into_any_element()
    } else {
        div()
            .flex_none()
            .relative()
            .w(px(INDEX_COL_W))
            .flex()
            .items_center()
            .justify_end()
            .pr(px(theme::ROW_INDEX_GAP))
            .child(
                div()
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_BODY))
                    .text_color(theme::text_faint())
                    .group_hover(group.clone(), |style| style.opacity(0.0))
                    .child(format!("{}", index + 1)),
            )
            .child(
                div()
                    .absolute()
                    .right(px(theme::ROW_INDEX_GAP))
                    .top(relative(0.5))
                    .mt(px(-6.))
                    .size(px(12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(0.0)
                    .group_hover(group.clone(), |style| style.opacity(1.0))
                    .child(icon(Glyph::Play, 10., theme::text())),
            )
            .into_any_element()
    };

    let artist_el = (show_artist && !artist.is_empty()).then(|| {
        let art_shell = shell.clone();
        let art_toast = toast.clone();
        let art_host = host.cloned();
        let art_plugin_id = plugin_id.to_owned();
        let art_plugin_name = plugin_name.to_owned();
        let art_item = item.clone();
        crate::components::artist_links::artist_links(
            format!("{id_prefix}-artist-{index}"),
            Some(&artist),
            " / ",
            move |name, _, _, cx| {
                let known_id = item_artist_id_for(&art_item, &name);
                open_plugin_artist(
                    art_plugin_id.clone(),
                    art_plugin_name.clone(),
                    &name,
                    known_id,
                    Some(art_item.id.as_str().to_owned()),
                    art_host.clone(),
                    art_shell.clone(),
                    Some(art_toast.clone()),
                    cx,
                );
            },
        )
        .text_size(px(theme::FONT_CAPTION))
        .text_color(theme::text_muted())
        .into_any_element()
    });

    let title_block = if two_lines {
        div()
            .flex_1()
            .min_w_0()
            .pr(px(theme::GAP_MD))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_XS))
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::FONT_TRACK))
                            .font_weight(title_weight)
                            .text_color(title_color)
                            .child(title),
                    )
                    .when(item.is_live, |line| {
                        line.child(
                            div()
                                .flex_none()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(theme::radius_sm()))
                                .bg(theme::accent())
                                .text_color(theme::text_on_accent())
                                .text_size(px(theme::FONT_MICRO))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .child("LIVE"),
                        )
                    }),
            )
            .when_some(artist_el, ParentElement::child)
    } else {
        div()
            .flex_1()
            .min_w_0()
            .pr(px(theme::GAP_MD))
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.0)
                    .truncate()
                    .text_size(px(theme::FONT_TRACK))
                    .font_weight(title_weight)
                    .text_color(title_color)
                    .child(title),
            )
            .when_some(artist_el, |line, artist_node| {
                line.child(div().min_w_0().flex_shrink(2.0).child(artist_node))
            })
    };

    let album_cell = show_album_col.then(|| {
        let mut cell = div()
            .flex_none()
            .w(px(ALBUM_COL_W))
            .pl(px(theme::GAP_MD))
            .pr(px(theme::GAP_MD))
            .text_size(px(theme::FONT_CAPTION))
            .text_color(theme::text_muted());
        if album.is_empty() {
            cell = cell.child(div().min_w_0().truncate().child("—"));
        } else {
            let alb_shell = shell.clone();
            let alb_toast = toast.clone();
            let alb_host = host.cloned();
            let alb_plugin_id = plugin_id.to_owned();
            let alb_plugin_name = plugin_name.to_owned();
            let alb_title = album.clone();
            let alb_artist = (!artist.is_empty()).then(|| artist.clone());
            let alb_cover = item_cover.clone();
            let alb_known_id = album_id.clone();
            let alb_track_id = item_id.clone();
            cell = cell.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "{id_prefix}-album-{index}"
                    ))))
                    .min_w_0()
                    .truncate()
                    .cursor_pointer()
                    .hover(|style| style.text_color(theme::text()).underline())
                    .tooltip(crate::common::tooltip::builder(format!(
                        "打开专辑《{album}》"
                    )))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        open_plugin_album(
                            alb_plugin_id.clone(),
                            alb_plugin_name.clone(),
                            &alb_title,
                            alb_artist.clone(),
                            alb_cover.clone(),
                            alb_known_id.clone(),
                            Some(alb_track_id.clone()),
                            alb_host.clone(),
                            alb_shell.clone(),
                            Some(alb_toast.clone()),
                            cx,
                        );
                    })
                    .child(album.clone()),
            );
        }
        cell
    });

    let like_action = Rc::clone(&on_like);
    let like_cell = div()
        .flex_none()
        .w(px(LIKE_COL_W))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "{id_prefix}-like-{index}"
                ))))
                .size(px(28.))
                .rounded(px(theme::radius_sm()))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(if is_liked {
                    theme::like_accent()
                } else {
                    theme::text_faint()
                })
                .hover(|style| {
                    style.bg(theme::elevated()).text_color(if is_liked {
                        theme::like_accent()
                    } else {
                        theme::text()
                    })
                })
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    like_action(!is_liked, cx);
                })
                .child(icon_inherit(
                    if is_liked {
                        Glyph::HeartFilled
                    } else {
                        Glyph::Heart
                    },
                    14.,
                )),
        );

    let play_action = Rc::clone(&on_play);
    let menu_play = Rc::clone(&on_play);
    let menu_like = Rc::clone(&on_like);
    let menu_shell = shell.clone();
    let menu_toast = toast.clone();
    let menu_host = host.cloned();
    let menu_plugin_id = plugin_id.to_owned();
    let menu_plugin_name = plugin_name.to_owned();
    let menu_album = (!album.is_empty()).then_some((album, album_id, item_cover));
    let first_artist = crate::components::artist_links::clickable_artists(Some(&artist))
        .into_iter()
        .next()
        .map(str::to_owned);
    let menu_artist = first_artist.map(|name| {
        let known_id = item_artist_id_for(item, &name);
        (name, known_id)
    });
    let menu_track_id = item_id;

    div()
        .id(ElementId::Name(SharedString::from(format!(
            "{id_prefix}-{index}"
        ))))
        .group(group)
        .relative()
        .h(px(row_height))
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .pl(px(theme::ROW_PAD_LEFT))
        .pr(px(theme::GAP_MD))
        .when(plain, |el| el.rounded(px(theme::radius_md())))
        .when(!plain, |el| {
            el.border_b_1().border_color(theme::border_soft())
        })
        .bg(row_bg)
        .cursor_pointer()
        .hover(move |style| {
            if is_playing && !industrial {
                style.bg(theme::active_row_bg())
            } else {
                style.bg(theme::hover())
            }
        })
        .on_click(move |_, _, cx| play_action(cx))
        .child(index_cell)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .child(thumb)
                .child(title_block),
        )
        .children(album_cell)
        .child(like_cell)
        .child(
            div()
                .flex_none()
                .w(px(theme::COLUMN_TIME_W))
                .font(theme::field_font())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(duration),
        )
        .context_menu(move |menu, _, _| {
            let play = Rc::clone(&menu_play);
            let like = Rc::clone(&menu_like);
            let mut menu = menu
                .item(PopupMenuItem::new("播放").on_click(move |_, _, cx| play(cx)))
                .item(
                    PopupMenuItem::new(if is_liked { "取消喜欢" } else { "喜欢" })
                        .on_click(move |_, _, cx| like(!is_liked, cx)),
                );

            if menu_album.is_some() || menu_artist.is_some() {
                menu = menu.separator();
            }
            if let Some((alb_title, al_id, alb_cover)) = menu_album.clone() {
                let alb_shell = menu_shell.clone();
                let alb_toast = menu_toast.clone();
                let alb_host = menu_host.clone();
                let pid = menu_plugin_id.clone();
                let pname = menu_plugin_name.clone();
                let subtitle = menu_artist.as_ref().map(|(name, _)| name.clone());
                let tid = menu_track_id.clone();
                menu = menu.item(
                    crate::common::menu::long_item(format!("查看专辑《{alb_title}》")).on_click(
                        move |_, _, cx| {
                            open_plugin_album(
                                pid.clone(),
                                pname.clone(),
                                &alb_title,
                                subtitle.clone(),
                                alb_cover.clone(),
                                al_id.clone(),
                                Some(tid.clone()),
                                alb_host.clone(),
                                alb_shell.clone(),
                                Some(alb_toast.clone()),
                                cx,
                            );
                        },
                    ),
                );
            }
            if let Some((art_title, aid)) = menu_artist.clone() {
                let art_shell = menu_shell.clone();
                let art_toast = menu_toast.clone();
                let art_host = menu_host.clone();
                let pid = menu_plugin_id.clone();
                let pname = menu_plugin_name.clone();
                let tid = menu_track_id.clone();
                menu = menu.item(
                    crate::common::menu::long_item(format!("查看艺术家 {art_title}")).on_click(
                        move |_, _, cx| {
                            open_plugin_artist(
                                pid.clone(),
                                pname.clone(),
                                &art_title,
                                aid.clone(),
                                Some(tid.clone()),
                                art_host.clone(),
                                art_shell.clone(),
                                Some(art_toast.clone()),
                                cx,
                            );
                        },
                    ),
                );
            }
            menu
        })
        .into_any_element()
}
