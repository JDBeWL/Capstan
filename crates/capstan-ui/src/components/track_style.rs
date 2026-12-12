//! 曲库、搜索结果与播放队列共用的行首标记和悬停层。
use crate::platform::*;
use crate::theme;

/// number 是从 1 开始的显示序号，队列分段标题不参与计数。
pub(super) fn playing_index(number: usize, width: f32) -> AnyElement {
    let badge_w = if theme::is_textured() || number >= 100 {
        28.0
    } else {
        24.0
    };
    // 右边距给斜边和三位序号让位。长序号用带提示的波形，避免挤出色块。
    let gap = if theme::is_plain() || number >= 1000 {
        theme::ROW_INDEX_GAP
    } else {
        theme::ROW_INDEX_GAP.min((width - badge_w).max(0.0))
    };
    let badge = if theme::is_builtin_default() || number >= 1000 {
        crate::icon::current_track_marker(number)
    } else if theme::is_plain() {
        div()
            .font(theme::field_font())
            .text_size(px(theme::FONT_BODY))
            .font_weight(FontWeight::BOLD)
            .text_color(theme::active_row_fg())
            .child(number.to_string())
            .into_any_element()
    } else if theme::is_textured() {
        div()
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .w(px(badge_w))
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
                    .child(number.to_string()),
            )
            .into_any_element()
    } else {
        div()
            .flex()
            .items_center()
            .justify_center()
            .w(px(badge_w))
            .h(px(18.))
            .bg(theme::accent())
            .relative()
            .child(crate::common::ornament::cut_br(
                theme::CUT_SM,
                theme::playing_row_bg(),
            ))
            .child(
                div()
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_on_accent())
                    .child(number.to_string()),
            )
            .into_any_element()
    };
    div()
        .flex_none()
        .w(px(width))
        .flex()
        .items_center()
        .justify_end()
        .pr(px(gap))
        .child(badge)
        .into_any_element()
}

/// 悬停只移动底色，维持序号、歌名和时长的对齐。
pub(super) fn hover_layer(row: Stateful<Div>, hover: f32) -> Stateful<Div> {
    row.child(crate::common::hover::fill(
        hover,
        theme::hover(),
        theme::track_row_radius(),
    ))
    .when(theme::is_industrial(), |row| {
        row.child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .w(px(4.))
                .h(relative(hover))
                .bg(theme::trace()),
        )
    })
}
