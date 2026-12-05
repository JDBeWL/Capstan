//! 三种空状态，即曲库本来就是空的、作用域里没有曲目与搜索没有匹配。

use crate::common::button::{ButtonKind, text_button_animated};
use crate::entities::LibraryEntity;
use crate::platform::*;
use crate::theme;

/// 三种空状态共用的外框。
fn empty_frame() -> Div {
    let shittim =
        crate::common::shittim_assets::available(crate::common::shittim_assets::AssetId::DialogBg);
    let dark = theme::mode().is_dark();
    div()
        .relative()
        .mt(px(theme::GAP_XL * 2.0))
        .mx(px(theme::GAP_XL))
        .max_w(px(560.))
        .flex()
        .flex_col()
        .items_start()
        .gap(px(theme::GAP_MD))
        .p(px(theme::GAP_XL))
        .when(!shittim, |el| {
            el.border_1()
                .border_color(theme::border())
                .child(crate::common::ornament::hatch_fill(
                    theme::text().opacity(0.05),
                ))
        })
        .when(shittim, |el| {
            el.child(crate::common::shittim_assets::slice9(
                crate::common::shittim_assets::AssetId::DialogBg,
                crate::common::shittim_assets::BakeMode::SurfaceAdaptive { dark },
                0.45,
            ))
        })
        .child(crate::common::section::eyebrow("Empty"))
}

fn empty_title(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .text_size(px(theme::FONT_DISPLAY))
        .font_weight(theme::WEIGHT_TITLE)
        .text_color(theme::text())
        .child(text.into())
}

fn empty_hint(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .max_w(px(460.))
        .text_size(px(theme::FONT_BODY))
        .text_color(theme::text_muted())
        .child(text.into())
}

/// 首屏加载中。窗口已经出来，曲库还在后台读盘与核对文件。
pub(super) fn loading_library(reduce: bool) -> impl IntoElement {
    empty_frame()
        .child(empty_title("正在读取曲库…"))
        .child(empty_hint("窗口先显示，曲目会在后台核对完成后出现。"))
        .child(crate::common::anim::unknown_progress_with_motion(reduce))
}

/// 空状态，曲库本来就是空的。
pub(super) fn empty_library(
    library: Entity<LibraryEntity>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    empty_frame()
        .child(empty_title("曲库还是空的"))
        .child(empty_hint(
            "把音频文件或文件夹拖进窗口，也可以点下面的按钮。\
             支持 MP3 / FLAC / M4A / WAV / OGG / Opus 等常见格式。",
        ))
        .child(div().mt(px(theme::GAP_SM)).child(text_button_animated(
            "empty-import",
            "导入音乐",
            ButtonKind::Primary,
            window,
            cx,
            move |_, _, cx| {
                library.update(cx, LibraryEntity::open_dialog);
            },
        )))
}

/// 收窄了作用域、但里面一首曲目都没有时的提示，出路是返回上一级。
pub(super) fn empty_scope(
    library: Entity<LibraryEntity>,
    scope: Option<String>,
    from_list: bool,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let name = scope.unwrap_or_else(|| "这里".to_owned());
    // 「可能已被移除」只对专辑与艺术家成立。歌单的成员不会随曲库消失，新歌单从来没装过东西。
    let (title, hint) = if from_list {
        (
            format!("「{name}」还没有曲目"),
            "在任意曲目上右键，选「加入歌单」就能填进来。",
        )
    } else {
        (
            format!("「{name}」里还没有曲目"),
            "它们可能已经被移除。返回上一级可以继续浏览整个曲库。",
        )
    };
    empty_frame()
        .child(empty_title(title))
        .child(empty_hint(hint))
        .child(div().mt(px(theme::GAP_SM)).child(text_button_animated(
            "exit-scope",
            "返回曲库",
            ButtonKind::Primary,
            window,
            cx,
            move |_, _, cx| {
                library.update(cx, LibraryEntity::exit_scope);
            },
        )))
}

pub(super) fn no_matches(
    library: Entity<LibraryEntity>,
    total: usize,
    query: &str,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    empty_frame()
        .child(empty_title(format!("没有匹配「{query}」的曲目")))
        .child(empty_hint(format!(
            "曲库里有 {total} 首，试试别的关键词，或者清空搜索看全部。"
        )))
        .child(div().mt(px(theme::GAP_SM)).child(text_button_animated(
            "clear-search",
            "清空搜索",
            ButtonKind::Primary,
            window,
            cx,
            move |_, _, cx| {
                library.update(cx, LibraryEntity::clear_query);
            },
        )))
}
