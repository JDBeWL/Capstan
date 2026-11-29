//! 页头工具条，含大标题、扫描指示、排序、清空与多选开关。

use capstan_core::SortKey;

use crate::common::button::{ButtonKind, button_shell_animated};
use crate::common::thousands;
use crate::entities::{LibraryEntity, ScanProgress, ScopeKind};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};
use crate::theme;

use super::{TrackList, TrackListEvent};

/// 工具条渲染需要的全部数值，一次从曲库读出。
#[derive(Clone)]
#[allow(clippy::struct_excessive_bools)]
pub(super) struct ToolbarState {
    /// 可见行数（过滤生效时小于 `total`）
    pub(super) count: usize,
    /// 曲库总数。
    pub(super) total: usize,
    /// 用户真的输入了搜索词，而不是「有没有投影」，见 [`LibraryEntity::has_query`]。
    pub(super) filtering: bool,
    pub(super) sort_key: SortKey,
    pub(super) scanning: Option<ScanProgress>,
    /// 是否处于专辑与艺术家详情里，决定要不要给浮动返回按钮让出左内边距。
    pub(super) scoped: bool,
    /// 作用域种类，决定眉标写 `// ALBUM` 还是 `// ARTIST`。
    pub(super) kind: ScopeKind,
    /// 当前作用域是歌单与收藏（`ScopeKind::All` 分不出这两者）
    pub(super) from_list: bool,
    /// 详情页的标题（专辑名与艺术家名）。`None` 表示没有收窄作用域。
    pub(super) scope: Option<String>,
    /// 上方已有页头（详情页头图与搜索页大标题）时不再画大标题；列头照常画。
    pub(super) headed_elsewhere: bool,
    pub(super) in_search: bool,
    pub(super) selecting: bool,
    /// 「跟随播放」开关的当前状态。
    pub(super) follow: bool,
}

pub(super) fn can_reorder(in_collection: bool, has_query: bool, rows: usize) -> bool {
    in_collection && !has_query && rows > 1
}

/// 眉标，当前页是什么。搜索词优先。
fn header_eyebrow(filtering: bool, kind: ScopeKind, from_list: bool) -> &'static str {
    if filtering {
        return "Search";
    }
    match kind {
        ScopeKind::Album => "Album",
        ScopeKind::Artist => "Artist",
        ScopeKind::All if from_list => "Playlist",
        ScopeKind::All => "Library",
    }
}

/// 中文标题。搜索优先，其次作用域名，最后是「曲库」。
fn header_title(filtering: bool, scope: Option<&str>) -> String {
    if filtering {
        "搜索结果".to_owned()
    } else if let Some(name) = scope.filter(|name| !name.trim().is_empty()) {
        name.to_owned()
    } else {
        "曲库".to_owned()
    }
}

/// 标题下的一行真实字段，计数与命中比。
fn header_meta(filtering: bool, count: usize, total: usize) -> String {
    if filtering {
        format!("找到 {} / {} 首", thousands(count), thousands(total))
    } else {
        format!("{} 首", thousands(total))
    }
}

/// 「排序」与「清空」只在曲库列表页显示，详情页与搜索页都不画。
/// 判据是「停在搜索页」而不是「有搜索词」，曲库页用顶栏过滤时按钮留在原地。
fn shows_actions(scoped: bool, in_search: bool) -> bool {
    !scoped && !in_search
}

pub(super) fn toolbar(
    library: Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    list: WeakEntity<TrackList>,
    state: ToolbarState,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let ToolbarState {
        count,
        total,
        filtering,
        sort_key,
        scanning,
        scoped,
        kind,
        from_list,
        scope,
        headed_elsewhere,
        in_search,
        selecting,
        follow,
    } = state;

    // 进详情时让出左内边距，以免大标题被浮动返回按钮压住；与按钮位置同源于 `crate::root::header_back_inset`。
    let back_inset = if scoped {
        crate::root::header_back_inset()
    } else {
        theme::GAP_XL
    };

    // 详情里的上留白再叠一档返回按钮的高度，让大标题落在按钮下方。
    let top_pad = if scoped {
        crate::root::header_back_inset() + theme::GAP_XL
    } else {
        theme::GAP_XL
    };

    let title = header_title(filtering, scope.as_deref());
    let meta = header_meta(filtering, count, total);
    let eyebrow = header_eyebrow(filtering, kind, from_list);
    let yesplay = theme::is_yesplay();

    let mut bar = div()
        .flex_none()
        .flex()
        .items_end()
        .gap(px(theme::GAP_MD))
        .pt(px(if headed_elsewhere { 0.0 } else { top_pad }))
        .pb(px(theme::GAP_MD))
        .pl(px(back_inset))
        .pr(px(theme::GAP_XL))
        .when(!headed_elsewhere && !yesplay, |bar| {
            bar.border_b_1().border_color(theme::border())
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(6.))
                // 扫描指示与页头归属无关，`headed_elsewhere` 时仍要画。
                .when(!headed_elsewhere, |col| {
                    col.when(!yesplay, |col| {
                        col.child(crate::common::section::eyebrow(eyebrow))
                    })
                    .child(crate::common::section::page_title(title).flex_shrink_1())
                    .child(crate::common::section::field_band(meta))
                })
                .children(scanning.map(scan_indicator)),
        );

    if shows_actions(scoped, in_search) {
        bar = bar
            .child(view_switch(&library, shell))
            .child(div().flex_none().w(px(1.)).h(px(16.)).bg(theme::border()));

        let import_lib = library.clone();
        bar = bar.child(
            button_shell_animated("header-import", ButtonKind::Primary, window, cx)
                .tooltip(crate::common::tooltip::builder("导入音乐"))
                .child(icon_inherit(Glyph::Import, 14.))
                .child("导入")
                .on_click(move |_, _, cx| {
                    import_lib.update(cx, LibraryEntity::open_dialog);
                }),
        );
        bar = bar.child(sort_menu(library.clone(), total, sort_key, window, cx));
    }

    // 两个视图级开关都只留在曲库页工具条里。详情页走头图的「更多操作」，搜索页不提供多选。
    if !headed_elsewhere && count > 0 {
        bar = bar
            .child(follow_toggle(library.clone(), follow))
            .child(selection_toggle(list.clone(), selecting));
    }

    if shows_actions(scoped, in_search) && total > 0 {
        bar = bar.child(clear_button(library, list));
    }

    bar
}

/// 曲目 / 专辑 / 艺术家 的一体化分段胶囊。当前页（曲目）用抬升滑块，其余是纯文字入口。
fn view_switch(library: &Entity<LibraryEntity>, shell: &Entity<ShellEntity>) -> Div {
    let labels = NavSection::LIBRARY;
    let max_chars = labels
        .iter()
        .map(|section| section.label().chars().count())
        .max()
        .unwrap_or(1);
    let seg_w = max_chars as f32 * theme::FONT_BODY + 2.0 * theme::GAP_MD;

    let mut track = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(3.))
        .h(px(32.))
        .rounded(px(theme::radius_controls()))
        .bg(theme::sunken())
        .border_1()
        .border_color(theme::border());

    for target in labels.iter().copied() {
        let active = target == NavSection::Tracks;
        let nav_shell = shell.clone();
        let nav_library = library.clone();
        track = track.child(
            div()
                .id(SharedString::from(format!("tracks-tab-{target:?}")))
                .w(px(seg_w))
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(theme::radius_controls()))
                .cursor_pointer()
                .text_size(px(theme::FONT_BODY))
                .font_weight(if active {
                    theme::WEIGHT_TITLE
                } else {
                    theme::WEIGHT_TRACK
                })
                .text_color(if active {
                    theme::trace()
                } else {
                    theme::text_muted()
                })
                .when(active, |el| el.bg(theme::raised()).shadow(seg_shadow()))
                .when(!active, |el| {
                    el.hover(|style| style.text_color(theme::text()))
                })
                .on_click(move |_, _, cx| {
                    if !active {
                        crate::shell::go_to(target, &nav_shell, &nav_library, cx);
                    }
                })
                .child(target.label()),
        );
    }

    track
}

/// 滑块的一层很轻的投影，让它在凹槽里像浮起来一点点。
fn seg_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(0x0000_0022).into(),
        offset: point(px(0.0), px(1.0)),
        blur_radius: px(3.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// 轻量 Toggle Pill：关闭态透明底、悬停浮现；开启态学院色柔底 + 描边 + 文字，右侧一点圆灯。
/// 状态色用 `trace`：终末地浅色下 accent 是纯黄，压在白底上看不清。
fn toggle_pill(
    id: &'static str,
    glyph: Glyph,
    label: &'static str,
    on: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let state = theme::trace();
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .h(px(32.))
        .px(px(theme::GAP_MD))
        .rounded(px(theme::radius_controls()))
        .border_1()
        .border_color(if on { state } else { theme::transparent() })
        .bg(if on {
            theme::accent_soft()
        } else {
            theme::transparent()
        })
        .text_size(px(theme::FONT_BODY))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(if on { state } else { theme::text_muted() })
        .cursor_pointer()
        .hover(move |style| {
            if on {
                style.text_color(state)
            } else {
                style.bg(theme::hover()).text_color(theme::text())
            }
        })
        .on_click(on_click)
        .child(icon_inherit(glyph, 14.))
        .child(label)
        .when(on, |el| {
            el.child(div().flex_none().size(px(6.)).rounded_full().bg(state))
        })
}

/// 「跟随播放」开关。只管自动推进，手动点歌本来就会把那一行滚进视野。
fn follow_toggle(library: Entity<LibraryEntity>, on: bool) -> impl IntoElement {
    toggle_pill(
        "header-follow",
        Glyph::ArrowRight,
        "跟随播放",
        on,
        move |_, _, cx| {
            library.update(cx, |library, cx| {
                let on = !library.list_follows_playback();
                library.set_list_follows_playback(on, cx);
            });
        },
    )
    .tooltip(crate::common::tooltip::builder(
        "自动切歌时把当前曲滚进视野",
    ))
}

/// 多选开关，只出现在曲库页工具条里。
pub(super) fn selection_toggle(list: WeakEntity<TrackList>, selecting: bool) -> impl IntoElement {
    toggle_pill(
        "header-select",
        Glyph::Check,
        if selecting { "退出多选" } else { "多选" },
        selecting,
        move |_, _, cx| {
            list.update(cx, TrackList::toggle_selection_mode).ok();
        },
    )
}

/// 清空：低调的危险 Ghost，只有悬停才露出柔和警示红。
fn clear_button(library: Entity<LibraryEntity>, list: WeakEntity<TrackList>) -> impl IntoElement {
    div()
        .id("header-clear")
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .h(px(32.))
        .px(px(theme::GAP_MD))
        .rounded(px(theme::radius_controls()))
        .text_size(px(theme::FONT_BODY))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(theme::text_muted())
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(theme::danger().opacity(0.12))
                .text_color(theme::danger())
        })
        .tooltip(crate::common::tooltip::builder("清空曲库"))
        .on_click(move |_, _, cx| {
            let previous = library.update(cx, LibraryEntity::clear);
            list.update(cx, |_, cx| cx.emit(TrackListEvent::Cleared(previous)))
                .ok();
        })
        .child(icon_inherit(Glyph::Trash, 14.))
        .child("清空")
}

/// 扫描读数。目录走完之前分母不明，只能报「正在清点」；走到头了才给真比值，不画假进度。
fn scan_counts(found: usize, total: usize) -> String {
    if total == 0 {
        "正在清点文件".to_owned()
    } else {
        format!("已读 {} / 共 {}", thousands(found), thousands(total))
    }
}

/// 扫描进度指示。状态块 + 墨字 = 需要注意，不用红绿。
fn scan_indicator(progress: ScanProgress) -> impl IntoElement {
    let mark = if theme::is_shittim() {
        crate::common::shittim::halo_spinner("scan-halo", 14.0, true).into_any_element()
    } else {
        div()
            .flex_none()
            .size(px(8.))
            // trace：终末地浅色取墨，深色取黄；accent 的纯黄在浅色底上是一个看不见的方块。
            .bg(theme::trace())
            .into_any_element()
    };

    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .child(mark)
        .child(
            div()
                .flex_none()
                .text_size(px(theme::FONT_CAPTION))
                .font_weight(theme::WEIGHT_BUTTON)
                .text_color(theme::text())
                .child("正在扫描"),
        )
        .child(crate::common::section::field(scan_counts(
            progress.found,
            progress.total,
        )))
}

/// 排序入口。不用 `context_menu`。它只在右键打开，左键点击没有响应。
fn sort_menu(
    library: Entity<LibraryEntity>,
    total: usize,
    current: SortKey,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if total == 0 {
        return div().into_any_element();
    }

    let trigger = crate::common::button::button_shell_animated(
        "sort-menu",
        crate::common::button::ButtonKind::Outline,
        window,
        cx,
    )
    .tooltip(crate::common::tooltip::builder("排序方式"))
    .child(icon_inherit(Glyph::Sort, 14.))
    .child(current.label())
    .child(icon_inherit(Glyph::ChevronDown, 12.));

    // 菜单项在闭包里现造。`PopupMenuItem` 不是 `Clone`（内含 `Box<dyn Fn>`），而 builder 会被反复调用。
    crate::common::menu::dropdown(trigger, Anchor::TopRight, move |menu, _window, _cx| {
        let library = library.clone();
        let mut menu = menu;
        for key in SortKey::ALL {
            let library = library.clone();
            let checked = if key == current { "✓ " } else { "" };
            menu = menu.item(
                PopupMenuItem::new(format!("{checked}{}", key.label())).on_click(
                    move |_, _, cx| {
                        library.update(cx, |library, cx| library.sort_by(key, cx));
                    },
                ),
            );
        }
        menu
    })
}

#[cfg(test)]
mod tests {
    use super::{
        can_reorder, header_eyebrow, header_meta, header_title, scan_counts, shows_actions,
    };
    use crate::entities::ScopeKind;

    /// 分母不明时不得伪造进度。
    #[test]
    fn scan_counts_stays_honest_until_the_total_is_known() {
        assert_eq!(scan_counts(0, 0), "正在清点文件");
        assert_eq!(scan_counts(34, 1200), "已读 34 / 共 1,200");
        assert_eq!(
            scan_counts(1195, 1195),
            "已读 1,195 / 共 1,195",
            "补扫的分母是真正要读的份数，不是磁盘上找到的份数"
        );
    }

    #[test]
    fn reorder_needs_a_playlist_a_still_list_and_something_to_move() {
        assert!(can_reorder(true, false, 2));
        assert!(!can_reorder(true, false, 1), "一行没什么可排的");
        assert!(!can_reorder(true, true, 20), "搜索筛出来的行不该拖");
        assert!(
            !can_reorder(false, false, 20),
            "曲库 / 专辑 / 艺术家的位置不由用户定"
        );
    }

    #[test]
    fn actions_only_belong_to_the_library_page() {
        assert!(!shows_actions(true, false), "详情页不该有排序 / 清空");
        assert!(!shows_actions(false, true), "搜索页不该有排序 / 清空");
        assert!(shows_actions(false, false), "曲库列表页要有排序 / 清空");
        assert!(!shows_actions(true, true), "详情页 + 搜索页也不该有");
    }

    #[test]
    fn detail_page_titles_the_thing_you_entered() {
        assert_eq!(
            header_title(false, Some("Chill Studio")),
            "Chill Studio",
            "详情页的大标题就是专辑 / 艺术家的名字，不是搜索结果文案"
        );
        assert_eq!(header_eyebrow(false, ScopeKind::Album, false), "Album");
        assert_eq!(header_eyebrow(false, ScopeKind::Artist, false), "Artist");
        assert_eq!(header_eyebrow(false, ScopeKind::All, true), "Playlist");
    }

    #[test]
    fn plain_library_titles_the_whole_collection() {
        assert_eq!(header_title(false, None), "曲库");
        assert_eq!(header_meta(false, 24, 24), "24 首");
        assert_eq!(header_eyebrow(false, ScopeKind::All, false), "Library");
    }

    #[test]
    fn searching_wins_over_the_scope_it_happens_inside() {
        assert_eq!(header_title(true, Some("Chill Studio")), "搜索结果");
        assert_eq!(header_meta(true, 1, 24), "找到 1 / 24 首");
        assert_eq!(header_eyebrow(true, ScopeKind::Album, true), "Search");
    }

    #[test]
    fn summary_never_renders_an_empty_title() {
        for filtering in [true, false] {
            for scope in [None, Some(""), Some("某个名字")] {
                for (count, total) in [(0usize, 0usize), (0, 24), (3, 24), (9, 9)] {
                    assert!(
                        !header_title(filtering, scope).trim().is_empty(),
                        "filtering={filtering} scope={scope:?} 时标题成了空串"
                    );
                    assert!(
                        !header_meta(filtering, count, total).trim().is_empty(),
                        "filtering={filtering} count={count} total={total} 时字段成了空串"
                    );
                }
            }
        }
    }
}
