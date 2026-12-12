//! 行内各格，含勾选框、标题与副标题、专辑，以及行尾收藏。

use capstan_core::{Track, TrackId, UNKNOWN_ALBUM};

use crate::cover::CoverCache;
use crate::entities::{LibraryEntity, ScopeKind};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::theme;

use super::row::RowState;
use super::{CHECK_BOX, CHECK_DOT, CHECK_W, LIKE_W, RowEnv, TrackList, TrackListEvent};
use crate::components::track_drag::{DragGhost, DragTrack};

pub(super) fn check_cell(
    index: usize,
    track: TrackId,
    picked: bool,
    list: WeakEntity<TrackList>,
) -> AnyElement {
    div()
        .id(("row-check", index))
        .flex_none()
        .w(px(CHECK_W))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .tooltip(crate::common::tooltip::builder(if picked {
            "取消选中"
        } else {
            "选中（Shift 连选）"
        }))
        .on_click(move |event, _window, cx| {
            let shift = event.modifiers().shift;
            list.update(cx, |list, cx| list.pick_row(index, track, shift, cx))
                .ok();
        })
        .child(
            div()
                .size(px(CHECK_BOX))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(theme::radius_sm()))
                .border_1()
                .border_color(if picked {
                    theme::control()
                } else {
                    theme::text_faint()
                })
                .bg(if picked {
                    theme::control()
                } else {
                    theme::transparent()
                })
                // 选中态用圆点而不是勾号，勾在这套细字重的界面里像数学符号，
                // 圆点与界面别处的标记语言一致。方框本身仍然是「可勾选」的形状。
                .when(picked, |frame| {
                    frame.child(
                        div()
                            .size(px(CHECK_DOT))
                            .rounded(px(theme::radius_pill()))
                            .bg(theme::text_on_control()),
                    )
                }),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn title_cell(
    index: usize,
    track: &Track,
    state: RowState,
    env: RowEnv,
    library: &Entity<LibraryEntity>,
    list: &WeakEntity<TrackList>,
    covers: &Entity<CoverCache>,
    track_id: TrackId,
    cx: &mut App,
) -> impl IntoElement {
    let two_lines = env.two_lines();
    let artist = track.artist.clone().unwrap_or_default();
    let cover = (!env.hide_thumb).then(|| {
        crate::common::cover::thumb(
            covers,
            library,
            track_id,
            env.thumb_size(),
            theme::radius_sm(),
            Glyph::Music,
            crate::common::cover::initial_of(&track.title),
            cx,
        )
    });

    let row_library = library.clone();
    let row_list = list.clone();
    let selectable = env.selectable;

    let mut cell = div()
        .id(("track-pick", index))
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .pr(px(theme::GAP_MD))
        .justify_center()
        .cursor_pointer()
        // 拖到队列行或侧栏歌单。轻点仍是播放或勾选，gpui 只在真的拖出距离后才起拖。
        .on_drag(
            DragTrack {
                id: track_id,
                title: SharedString::from(track.title.clone()),
            },
            |drag: &DragTrack, _, _, cx| cx.new(|_| DragGhost::new(drag.title.clone())),
        )
        .on_click(move |event, _, cx| {
            if selectable {
                let shift = event.modifiers().shift;
                row_list
                    .update(cx, |list, cx| list.pick_row(index, track_id, shift, cx))
                    .ok();
            } else {
                row_library.update(cx, |library, cx| {
                    library.activate_in_view(track_id, cx);
                });
            }
        });

    let mut title_line = div()
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .min_w_0()
        .child(
            div()
                .id(("track-title", index))
                .min_w_0()
                .flex_shrink(1.0)
                .truncate()
                .text_size(px(theme::FONT_TRACK))
                .font_weight(state.title_weight())
                .text_color(state.title_color())
                // 只给标题文字挂提示，挂在整个标题格上会盖住下面的艺术家与专辑链接。
                .tooltip(crate::common::tooltip::builder(track.title.clone()))
                .child(track.title.clone()),
        );

    if two_lines {
        // 副标题必须自行确定宽度。`w_full` 在 gpui 下解不出一个确定宽度，`truncate` 就只剩裁切、
        // 没有省略号；专辑列之所以能收尾，是因为它的单元格写死了宽度。
        let subtitle_w = (env.title_width - env.title_inset() - theme::GAP_MD).max(0.0);
        cell = cell.child(title_line).child(subtitle_line(
            index,
            track.artist.clone(),
            library,
            list,
            subtitle_w,
        ));
    } else {
        // 紧凑密度只有一行。标题与艺术家挤在同一段宽度里，两边都必须能收缩，
        // 否则长艺术家名会画到专辑列上。艺术家 shrink 更大，先让位。
        if !artist.is_empty() && env.kind != ScopeKind::Artist {
            let nav_list = list.clone();
            let nav_library = library.clone();
            title_line = title_line.child(
                div()
                    .min_w_0()
                    .flex_shrink(2.0)
                    .overflow_hidden()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(crate::components::artist_links::artist_links(
                        format!("track-artist-{index}"),
                        Some(&artist),
                        " / ",
                        move |name, _, _, cx| {
                            nav_list
                                .update(cx, |_, cx| cx.emit(TrackListEvent::RecordFromTrack))
                                .ok();
                            nav_library.update(cx, |library, cx| {
                                library.enter_artist(name, cx);
                            });
                        },
                    )),
            );
        }
        cell = cell.child(title_line);
    }

    // 点击区只覆盖文字块，封面不可点。标题列是固定宽，拖表头分隔线才会变。
    div()
        .flex()
        .items_center()
        .gap(px(theme::GAP_MD))
        .flex_none()
        .w(px(env.title_width))
        .when(env.hide_thumb, |el| el.pl(px(env.title_inset())))
        .children(cover)
        .child(cell)
}

/// 副标题，即艺术家。每一位都是独立入口，长名单在行内截断。
fn subtitle_line(
    index: usize,
    artist: Option<String>,
    library: &Entity<LibraryEntity>,
    list: &WeakEntity<TrackList>,
    width: f32,
) -> AnyElement {
    let name = artist.unwrap_or_default();
    let nav_list = list.clone();
    let nav_library = library.clone();
    div()
        .id(SharedString::from(format!("subtitle-name-{index}")))
        .w(px(width))
        .min_w_0()
        .text_size(px(theme::FONT_CAPTION))
        .text_color(theme::text_muted())
        .when(!name.is_empty(), |row| {
            row.tooltip(crate::common::tooltip::builder(name.clone()))
        })
        .child(crate::components::artist_links::artist_links(
            format!("subtitle-artist-{index}"),
            Some(&name),
            " / ",
            move |name, _, _, cx| {
                nav_list
                    .update(cx, |_, cx| cx.emit(TrackListEvent::RecordFromTrack))
                    .ok();
                nav_library.update(cx, |library, cx| library.enter_artist(name, cx));
            },
        ))
        .into_any_element()
}

/// 专辑列的一格，可点进这张专辑的详情页。
pub(super) fn album_cell(
    index: usize,
    album: Option<&str>,
    album_artist: Option<&str>,
    width: f32,
    library: Entity<LibraryEntity>,
    list: WeakEntity<TrackList>,
) -> AnyElement {
    // 空与「未知专辑」都不可点，点进去是空作用域。
    let known = capstan_core::album_key_str(album) != UNKNOWN_ALBUM;
    let text = album.unwrap_or("—").to_owned();

    let mut cell = div()
        .flex_none()
        .w(px(width))
        // 给左缘的分隔线让出与标题侧相同的间距。
        .pl(px(theme::GAP_MD))
        .pr(px(theme::GAP_MD))
        .text_size(px(theme::FONT_CAPTION))
        .text_color(theme::text_muted());

    if known {
        let target =
            capstan_core::album_scope_key(capstan_core::album_key_str(album), album_artist);
        cell = cell.child(
            div()
                .id(("album-link", index))
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .hover(|style| style.text_color(theme::text()).underline())
                .tooltip(crate::common::tooltip::builder(text.clone()))
                .on_click(move |_, _, cx| {
                    list.update(cx, |_, cx| cx.emit(TrackListEvent::RecordFromTrack))
                        .ok();
                    library.update(cx, |library, cx| library.enter_album(target.clone(), cx));
                })
                .child(text),
        );
    } else {
        cell = cell.truncate().child(text);
    }
    cell.into_any_element()
}

/// 收藏键。已收藏或正在播放时常显，其余悬停才浮现。
/// 删除等操作置于右键菜单，行内仅保留收藏按钮以降低误触风险。
pub(super) fn like_cell(
    index: usize,
    state: RowState,
    group: SharedString,
    track_id: TrackId,
    liked: bool,
    library: &Entity<LibraryEntity>,
) -> impl IntoElement {
    let visible = liked || state.is_playing();

    div()
        .flex_none()
        .w(px(LIKE_W))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id(("track-like", index))
                .flex_none()
                .size(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(theme::radius_sm()))
                .text_color(if liked {
                    theme::like_accent()
                } else {
                    theme::text_faint()
                })
                .cursor_pointer()
                .opacity(if visible { 1.0 } else { 0.0 })
                .when(!visible, |button| {
                    button.group_hover(group, |style| style.opacity(1.0))
                })
                .hover(|style| style.bg(theme::elevated()).text_color(theme::text()))
                .tooltip(crate::common::tooltip::builder(if liked {
                    "取消收藏"
                } else {
                    "收藏"
                }))
                .on_click({
                    let library = library.clone();
                    move |_, _, cx| {
                        library.update(cx, |library, cx| {
                            library.toggle_like(track_id, cx);
                        });
                    }
                })
                .child(icon_inherit(
                    if liked {
                        Glyph::HeartFilled
                    } else {
                        Glyph::Heart
                    },
                    15.,
                )),
        )
}
