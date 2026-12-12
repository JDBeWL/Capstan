//! 侧栏导航项与底部工具项的渲染与激活判据。
//! 默认主题使用柔和胶囊底与强调字色，工业与贴图主题沿用滑块底板与眉标。

use capstan_plugin_host::PluginHostManager;

use crate::common::{anim, thousands, tooltip};
use crate::entities::{LibraryEntity, Scope};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};
use crate::theme;

/// 主导航项之间的纵向间距，滑块步进与列表排布共用此值。
pub(super) const NAV_GAP: f32 = 2.0;
/// 图标态方形按钮边长，与展开态工具行高及 64px 图标栏的左右留白保持平衡。
pub(super) const ICON_TILE: f32 = 36.0;

/// 展开态主导航单行高度；默认主题为紧凑单行，工业与贴图主题留出英文眉标空间。
pub(super) fn nav_item_height() -> f32 {
    if theme::is_plain() {
        40.0
    } else {
        theme::SIDEBAR_ITEM_H
    }
}

/// 底部工具项单行高度，略低于主导航以区分视觉层级。
pub(super) fn utility_item_height() -> f32 {
    if theme::is_plain() { 36.0 } else { 40.0 }
}

/// 导航项选中态前景色；默认主题取强调文字色，工业与贴图主题取底板反白或墨字。
pub(super) fn active_fg() -> Rgba {
    if theme::is_plain() {
        theme::active_row_fg()
    } else {
        theme::text_on_accent()
    }
}

/// 当前主题是否真的能画出贴图选中底板。第三方贴图主题若没有 `nav.active_plate`
/// 槽位也没有同名贴图，就必须退回纯色选中行，否则选中项会完全看不见。
pub(super) fn uses_texture_plate() -> bool {
    theme::is_textured()
        && crate::common::shittim_assets::available(
            crate::common::shittim_assets::AssetId::NavigatorBg,
        )
}

/// 贴图槽位是否自带前导指示条。槽位已经绘制时不再手动画第二条。
fn slot_draws_indicator() -> bool {
    matches!(
        crate::theme::SurfaceRenderer::slot("nav.active_plate"),
        Some(capstan_theme::Slot::Slice3 {
            leading_indicator: Some(_),
            ..
        })
    )
}

/// 主导航项的前景色必须与 [`slide_plate`] 实际绘制的底板匹配：
/// 贴图底板与工业强调底板用强调色上的文字，纯色选中行用选中行前景。
pub(super) fn nav_active_fg() -> Rgba {
    if uses_texture_plate() || (!theme::is_plain() && !theme::is_textured()) {
        theme::text_on_accent()
    } else {
        theme::active_row_fg()
    }
}

/// 悬停进入导航项时的回调，供曲库项重播计数落定动画。
pub(super) type HoverEnter = Box<dyn Fn(&mut Window, &mut App)>;

/// 主导航项外观参数。
pub(super) struct NavItemSpec<'a> {
    pub(super) id: ElementId,
    pub(super) glyph: Glyph,
    pub(super) english: &'a str,
    pub(super) label: String,
    pub(super) count: Option<NavCount>,
    pub(super) selected: bool,
    pub(super) on_hover: Option<HoverEnter>,
}

pub(super) struct NavCount {
    pub(super) value: usize,
    pub(super) epoch: u64,
}

/// 本地来源主导航的当前激活下标，其中 0 为首页、1 为曲库、2 为音乐库。
/// 处于收藏或自建歌单作用域时仍归属「音乐库」，其余曲库切面归属「曲库」。
pub(super) fn local_active_index(nav: NavSection, scope: &Scope) -> Option<usize> {
    let in_collection = matches!(scope, Scope::Favorites | Scope::Collection(_));
    if nav == NavSection::Home {
        Some(0)
    } else if nav == NavSection::Library || (nav.in_library() && in_collection) {
        Some(2)
    } else if nav.in_library() {
        Some(1)
    } else {
        None
    }
}

/// 插件异常或安全模式摘要，用于在侧栏「设置」入口上给出非侵入提示。
pub(super) fn plugin_alert(
    host: Option<&PluginHostManager>,
) -> Option<(&'static str, &'static str)> {
    let overview = host?.status_overview();
    if overview.safe_mode {
        Some(("安全模式", "安全模式已开启，第三方插件已暂停"))
    } else if overview.tripped > 0 || overview.load_errors > 0 {
        Some(("异常", "存在已熔断或加载异常的插件"))
    } else {
        None
    }
}

/// 把插件导航页声明的内置图标名映射到宿主矢量字形，避免插件注入任意 SVG。
pub(super) fn plugin_page_glyph(icon: Option<&str>) -> Glyph {
    match icon.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("home") => Glyph::Home,
        Some("search") => Glyph::Search,
        Some("album" | "disc") => Glyph::Album,
        Some("artist" | "user") => Glyph::Artist,
        Some("list" | "playlist") => Glyph::List,
        Some("queue") => Glyph::Queue,
        Some("heart" | "favorite" | "like") => Glyph::Heart,
        Some("clock" | "recent" | "history") => Glyph::Clock,
        Some("folder" | "files") => Glyph::Folder,
        Some("lyrics") => Glyph::Lyrics,
        Some("settings") => Glyph::Settings,
        _ => Glyph::Music,
    }
}

/// 导航列表的滑动激活底板，覆盖展开态与图标态。
pub(super) fn slide_plate(top: f32, height: f32, icon_only: bool) -> AnyElement {
    let mut plate = div().absolute().left_0().top(px(top)).h(px(height));
    plate = if icon_only {
        plate.w(px(ICON_TILE))
    } else {
        plate.w_full()
    };

    if uses_texture_plate() {
        let mut textured =
            plate
                .shadow(theme::card_shadow())
                .child(crate::common::shittim_assets::slice3(
                    crate::common::shittim_assets::AssetId::NavigatorBg,
                    crate::common::shittim_assets::plate_bake(),
                ));
        if !icon_only && !slot_draws_indicator() {
            textured = textured.child(
                div()
                    .absolute()
                    .left(px(4.))
                    .top(px(9.))
                    .bottom(px(9.))
                    .w(px(3.))
                    .rounded_full()
                    .bg(theme::text_on_accent()),
            );
        }
        return textured.into_any_element();
    }

    if theme::is_plain() || theme::is_textured() {
        return plate
            .rounded(px(theme::radius_sm()))
            .bg(theme::active_row_bg())
            .into_any_element();
    }

    plate
        .rounded(px(theme::radius_sm()))
        .bg(theme::accent())
        .child(crate::common::ornament::cut_br(
            theme::CUT_SM,
            theme::window_base(),
        ))
        .into_any_element()
}

/// 展开态主导航行，不自带选中底色（由外层 [`slide_plate`] 绘制）。
pub(super) fn nav_row(
    spec: NavItemSpec<'_>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let NavItemSpec {
        id,
        glyph,
        english,
        label,
        count,
        selected,
        on_hover,
    } = spec;

    let plain = theme::is_plain();
    let textured = theme::is_textured();
    let selected_fg = nav_active_fg();
    let row_h = nav_item_height();

    let mut row = div()
        .id(id)
        .relative()
        .flex_none()
        .w_full()
        .h(px(row_h))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .gap(px(theme::GAP_MD))
        .px(px(theme::GAP_MD))
        .pr(px(theme::GAP_MD + theme::cut_inset(theme::CUT_SM)))
        .cursor_pointer()
        .tab_index(crate::common::button::TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Tab)
        .aria_selected(selected)
        .when(selected, |el| el.text_color(selected_fg))
        .when(!selected, |el| el.text_color(theme::text_muted()))
        .hover(move |style| {
            if selected {
                style.text_color(selected_fg)
            } else {
                style.bg(theme::sidebar_hover()).text_color(theme::text())
            }
        })
        .on_click(on_click)
        .child(
            div()
                .flex_none()
                .w(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .when(selected && theme::is_builtin_default(), |el| {
                    el.text_color(theme::trace())
                })
                .child(icon_inherit(glyph, 17.)),
        );

    if plain {
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(theme::FONT_BODY))
                .font_weight(if selected {
                    theme::WEIGHT_TITLE
                } else {
                    theme::WEIGHT_BUTTON
                })
                .child(label),
        );
    } else {
        let eyebrow = if selected {
            crate::common::section::eyebrow_colored(
                english,
                if textured {
                    selected_fg.opacity(0.85)
                } else {
                    selected_fg
                },
                selected_fg,
            )
        } else {
            crate::common::section::eyebrow(english)
        };
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(eyebrow)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::FONT_BODY))
                        .font_weight(theme::WEIGHT_BUTTON)
                        .child(label),
                ),
        );
    }

    if let Some(NavCount { value, epoch }) = count {
        let count_color = if selected {
            if plain {
                selected_fg.opacity(0.82)
            } else {
                selected_fg
            }
        } else {
            theme::text_faint()
        };
        if theme::is_industrial() {
            let counter = div()
                .flex_none()
                .font(theme::field_font())
                .text_size(px(theme::FONT_EYEBROW))
                .text_color(count_color);
            let duration = if epoch == 0 {
                anim::MOTION_SCRAMBLE_MS
            } else {
                anim::MOTION_SCRAMBLE_HOVER_MS
            };
            row = row.child(anim::scramble_content(
                SharedString::from(format!("side-count-{value}-{epoch}")),
                0,
                duration,
                counter,
                move |progress| anim::scramble(&thousands(value), progress),
            ));
        } else if value > 0 {
            row = row.child(
                div()
                    .flex_none()
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(count_color)
                    .child(thousands(value)),
            );
        }
    }

    if let Some(on_hover) = on_hover {
        row = row.on_hover(move |hovered, window, cx| {
            if *hovered {
                on_hover(window, cx);
            }
        });
    }

    row.into_any_element()
}

/// 展开态底部工具项，独立绘制选中态与可选状态徽标。
pub(super) fn utility_row(
    id: &'static str,
    glyph: Glyph,
    label: &'static str,
    selected: bool,
    badge: Option<(&'static str, &'static str)>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let plain = theme::is_plain();
    let active_text = active_fg();
    let active_fill = if plain {
        theme::active_row_bg()
    } else {
        theme::accent()
    };

    let mut row = div()
        .id(id)
        .relative()
        .flex_none()
        .w_full()
        .h(px(utility_item_height()))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .gap(px(theme::GAP_MD))
        .px(px(theme::GAP_MD))
        .pr(px(theme::GAP_MD + theme::cut_inset(theme::CUT_SM)))
        .cursor_pointer()
        .tab_index(crate::common::button::TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .aria_label(label)
        .when(selected, |el| el.bg(active_fill).text_color(active_text))
        .when(!selected, |el| el.text_color(theme::text_muted()))
        .hover(move |style| {
            if selected {
                style.text_color(active_text)
            } else {
                style.bg(theme::sidebar_hover()).text_color(theme::text())
            }
        })
        .on_click(on_click)
        .child(
            div()
                .flex_none()
                .w(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .when(selected && theme::is_builtin_default(), |el| {
                    el.text_color(theme::trace())
                })
                .child(icon_inherit(glyph, 16.)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(theme::FONT_BODY))
                .font_weight(if selected {
                    theme::WEIGHT_TITLE
                } else {
                    theme::WEIGHT_BUTTON
                })
                .child(label),
        );

    if selected && !plain {
        row = row.child(crate::common::ornament::cut_br(
            theme::CUT_SM,
            theme::window_base(),
        ));
    }

    if let Some((badge_text, tip)) = badge {
        let (badge_fill, badge_ink) = if selected && !plain {
            (theme::control(), theme::text_on_control())
        } else {
            (theme::accent(), theme::text_on_accent())
        };
        row = row
            .child(
                div()
                    .flex_none()
                    .px(px(6.))
                    .py(px(1.5))
                    .rounded(px(theme::radius_sm()))
                    .bg(badge_fill)
                    .text_color(badge_ink)
                    .text_size(px(theme::FONT_MICRO))
                    .font_weight(theme::WEIGHT_BUTTON)
                    .child(badge_text),
            )
            .tooltip(tooltip::builder(tip));
    }

    row.into_any_element()
}

/// 图标态方形导航或工具按钮；`draw_bg` 为 `false` 时由外层滑块绘制选中底。
pub(super) fn icon_tile(
    id: impl Into<ElementId>,
    glyph: Glyph,
    tip: String,
    selected: bool,
    draw_bg: bool,
    alert_dot: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let plain = theme::is_plain();
    let active_text = if theme::is_builtin_default() {
        theme::trace()
    } else {
        active_fg()
    };
    let active_fill = if plain {
        theme::active_row_bg()
    } else {
        theme::accent()
    };

    let mut tile = div()
        .id(id)
        .relative()
        .flex_none()
        .size(px(ICON_TILE))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .tab_index(crate::common::button::TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .aria_label(tip.clone())
        .when(selected && draw_bg, |el| el.bg(active_fill))
        .when(selected, |el| el.text_color(active_text))
        .when(!selected, |el| el.text_color(theme::text_muted()))
        .hover(move |style| {
            if selected {
                style.text_color(active_text)
            } else {
                style.bg(theme::sidebar_hover()).text_color(theme::text())
            }
        })
        .on_click(on_click)
        .child(icon_inherit(glyph, 17.))
        .tooltip(tooltip::builder(tip));

    if selected && draw_bg && !plain {
        tile = tile.child(crate::common::ornament::cut_br(
            theme::CUT_SM,
            theme::window_base(),
        ));
    }

    if alert_dot {
        tile = tile.child(
            div()
                .absolute()
                .top(px(6.))
                .right(px(6.))
                .size(px(6.))
                .rounded_full()
                .bg(if selected && !plain {
                    theme::text_on_accent()
                } else {
                    theme::accent()
                }),
        );
    }

    tile.into_any_element()
}

/// 跳转到本地主区段；若已停留在该区段且无作用域，仅收起歌词遮罩。
pub(super) fn navigate_local(
    target: NavSection,
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
    cx: &mut App,
) {
    let current = shell.read(cx).nav_section();
    let scoped = library.read(cx).scope().is_scoped();
    if current == target && !scoped {
        shell.update(cx, ShellEntity::close_lyrics);
        return;
    }
    crate::shell::go_to(target, shell, library, cx);
}

#[cfg(test)]
mod tests {
    use super::local_active_index;
    use crate::entities::Scope;
    use crate::shell::NavSection;
    use capstan_core::CollectionId;

    #[test]
    fn local_nav_maps_sections_and_collection_scopes_consistently() {
        assert_eq!(local_active_index(NavSection::Home, &Scope::All), Some(0));
        assert_eq!(local_active_index(NavSection::Tracks, &Scope::All), Some(1));
        assert_eq!(local_active_index(NavSection::Albums, &Scope::All), Some(1));
        assert_eq!(
            local_active_index(NavSection::Artists, &Scope::All),
            Some(1)
        );
        assert_eq!(
            local_active_index(NavSection::Tracks, &Scope::Album("A".to_owned())),
            Some(1)
        );
        assert_eq!(
            local_active_index(NavSection::Library, &Scope::All),
            Some(2)
        );
        assert_eq!(
            local_active_index(NavSection::Tracks, &Scope::Favorites),
            Some(2),
            "我喜欢的音乐属于音乐库，进入详情时仍应点亮「音乐库」"
        );
        assert_eq!(
            local_active_index(NavSection::Tracks, &Scope::Collection(CollectionId(7))),
            Some(2),
            "自建歌单属于音乐库，进入详情时仍应点亮「音乐库」"
        );
        assert_eq!(local_active_index(NavSection::Search, &Scope::All), None);
        assert_eq!(local_active_index(NavSection::Settings, &Scope::All), None);
    }
}
