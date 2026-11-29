//! 侧栏列表行首那一格，边长统一由 [`LIB_COVER`] 给出。

use crate::cover::CoverCache;
use crate::entities::LibraryEntity;
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::theme;

use super::entries::{SideEntry, SideScope};

/// 行内封面缩略图边长（行高 52 减上下各 8）。与 `entries.rs` 的 `LIB_ROW_H` 互相约束。
const LIB_COVER: f32 = 36.0;

/// 行首那一格。歌单走 [`crate::common::cover::list_cover`]，
/// 专辑与艺术家走 [`crate::common::cover::thumb`]，收藏与「新建」画图标。
pub(super) fn row_thumb(
    entry: &SideEntry,
    covers: &Entity<CoverCache>,
    library: &Entity<LibraryEntity>,
    cx: &mut App,
) -> AnyElement {
    if matches!(entry.scope, SideScope::Collection(_)) {
        return crate::common::cover::list_cover(
            covers,
            library,
            LIB_COVER,
            theme::radius_sm(),
            entry.cover_file.as_deref(),
            entry.cover_id,
            &entry.title,
            cx,
        );
    }

    match entry.id {
        Some(id) => {
            let artist_row = entry.scope == SideScope::Artist;
            let (radius, glyph) = if artist_row {
                (theme::radius_pill(), Glyph::Artist)
            } else {
                (theme::radius_sm(), Glyph::Album)
            };
            // 艺术家是人，用图标；专辑用标题首字，和网格里那张占位是同一个字。
            let initial = (!artist_row).then(|| entry.title.chars().next()).flatten();
            crate::common::cover::thumb(covers, library, id, LIB_COVER, radius, glyph, initial, cx)
        }
        None => glyph_thumb(entry.scope),
    }
}

/// 没有代表曲目时（收藏、空歌单、新建行）的行首方块，一块圆角底 + 一个图标。
fn glyph_thumb(scope: SideScope) -> AnyElement {
    let glyph = match scope {
        SideScope::Favorites => Glyph::HeartFilled,
        SideScope::NewCollection => Glyph::Plus,
        _ => Glyph::Music,
    };
    div()
        .flex_none()
        .size(px(LIB_COVER))
        .rounded(px(theme::radius_sm()))
        .bg(theme::elevated())
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme::text_faint())
        .child(icon_inherit(glyph, 16.))
        .into_any_element()
}
