//! 侧边栏的展开态与图标态布局。
//! 展开态按「品牌与搜索」「主导航」「工具与底部音乐来源切换」三段排布，图标态保留全部入口。

use std::sync::Arc;

use crate::common::{anim, thousands, tooltip};
use crate::components::source_switcher::{local_source_icon, plugin_source_visual};
use crate::entities::Scope;
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{
    MusicSource, MusicSourceInfo, NavSection, PluginPageRef, ShellEntity, SidebarState,
};
use crate::theme;

use super::nav::{
    ICON_TILE, NAV_GAP, NavCount, NavItemSpec, icon_tile, local_active_index, nav_item_height,
    nav_row, navigate_local, plugin_alert, plugin_page_glyph, slide_plate, utility_row,
};
use super::{Sidebar, SidebarFrame};

const SIDEBAR_PAD: f32 = theme::GAP_MD;
const SIDEBAR_TOP_PAD: f32 = theme::GAP_SM;
const BRAND_H: f32 = 36.0;
const TOP_GAP: f32 = theme::GAP_SM;
const SOURCE_CARD_H: f32 = 46.0;
const SOURCE_FOOTER_PAD_Y: f32 = 10.0;
const ICONS_TOP_PAD: f32 = 10.0;
const SOURCE_POPOVER_GAP: f32 = 6.0;

/// 音源切换浮层的左下角锚点（`left`, `bottom`），展开态紧贴底部来源卡片上方、图标态贴靠图标条右侧底部。
#[must_use]
pub(crate) fn source_popover_origin(state: SidebarState) -> (f32, f32) {
    if state.shows_labels() {
        (
            SIDEBAR_PAD,
            theme::BOTTOM_BAR_H + SOURCE_FOOTER_PAD_Y + SOURCE_CARD_H + SOURCE_POPOVER_GAP,
        )
    } else {
        (
            theme::SIDEBAR_ICON_W + SOURCE_POPOVER_GAP,
            theme::BOTTOM_BAR_H + ICONS_TOP_PAD,
        )
    }
}

impl Sidebar {
    /// 展开态（232px）完整导航侧栏。
    pub(super) fn render_expanded(
        &self,
        frame: &SidebarFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let search_w = (frame.state.width() - 2.0 * SIDEBAR_PAD).max(120.0);

        let top = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(TOP_GAP))
            .px(px(SIDEBAR_PAD))
            .pt(px(SIDEBAR_TOP_PAD))
            .pb(px(10.))
            .child(brand_row())
            .child(
                self.search.clone().cached(
                    StyleRefinement::default()
                        .w(px(search_w))
                        .h(px(theme::SEARCH_H)),
                ),
            );

        let middle = match frame.active_source.plugin_id() {
            Some(plugin_id) => self.remote_nav_section(
                plugin_id,
                frame.source_info.as_ref(),
                frame.nav,
                frame.active_page_id.as_deref(),
                window,
                cx,
            ),
            None => self.local_nav_section(frame.nav, &frame.scope, frame.track_count, window, cx),
        };

        let bottom = self.utility_section(frame.nav);
        let source_footer = div()
            .flex_none()
            .px(px(SIDEBAR_PAD))
            .py(px(SOURCE_FOOTER_PAD_Y))
            .child(source_switcher_card(
                &frame.active_source,
                frame.source_info.as_ref(),
                frame.source_avatar.clone(),
                frame.track_count,
                frame.switcher_open,
                self.shell.clone(),
            ));

        div()
            .flex_none()
            .w(px(frame.state.width()))
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::window_base())
            .border_r_1()
            .border_color(theme::border())
            .child(top)
            .child(sidebar_divider())
            .child(middle)
            .child(sidebar_divider())
            .child(bottom)
            .child(sidebar_divider())
            .child(source_footer)
            .into_any_element()
    }

    /// 本地来源的展开态主导航：首页、曲库与音乐库。
    fn local_nav_section(
        &self,
        nav: NavSection,
        scope: &Scope,
        track_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = local_active_index(nav, scope);
        let item_h = nav_item_height();
        let step = item_h + NAV_GAP;

        let bump_epoch = {
            let sidebar = cx.entity().downgrade();
            move |_window: &mut Window, cx: &mut App| {
                sidebar
                    .update(cx, |sidebar, cx| {
                        sidebar.count_epoch = sidebar.count_epoch.wrapping_add(1);
                        cx.notify();
                    })
                    .ok();
            }
        };

        let mut rail = div().relative().flex().flex_col().gap(px(NAV_GAP));
        if let Some(index) = active {
            let slide = anim::nav_slide(SharedString::from("side-nav-local"), index, window, cx);
            rail = rail.child(slide_plate(slide * step, item_h, false));
        }

        let home_shell = self.shell.clone();
        let home_library = self.library.clone();
        let catalog_shell = self.shell.clone();
        let catalog_library = self.library.clone();
        let library_shell = self.shell.clone();
        let library_entity = self.library.clone();

        rail = rail
            .child(nav_row(
                NavItemSpec {
                    id: ElementId::from("side-home"),
                    glyph: Glyph::Home,
                    english: "Home",
                    label: "首页".to_owned(),
                    count: None,
                    selected: active == Some(0),
                    on_hover: None,
                },
                move |_, _, cx| navigate_local(NavSection::Home, &home_shell, &home_library, cx),
            ))
            .child(nav_row(
                NavItemSpec {
                    id: ElementId::from("side-catalog"),
                    glyph: Glyph::Album,
                    english: "Catalog",
                    label: "曲库".to_owned(),
                    count: Some(NavCount {
                        value: track_count,
                        epoch: self.count_epoch,
                    }),
                    selected: active == Some(1),
                    on_hover: Some(Box::new(bump_epoch)),
                },
                move |_, _, cx| {
                    navigate_local(NavSection::Tracks, &catalog_shell, &catalog_library, cx);
                },
            ))
            .child(nav_row(
                NavItemSpec {
                    id: ElementId::from("side-library"),
                    glyph: Glyph::Music,
                    english: "Library",
                    label: "音乐库".to_owned(),
                    count: None,
                    selected: active == Some(2),
                    on_hover: None,
                },
                move |_, _, cx| {
                    navigate_local(NavSection::Library, &library_shell, &library_entity, cx);
                },
            ));

        div()
            .id("side-nav-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(SIDEBAR_PAD))
            .pt(px(10.))
            .pb(px(8.))
            .flex()
            .flex_col()
            .child(section_caption("Navigate", "浏览"))
            .child(rail)
            .into_any_element()
    }

    /// 流媒体音乐来源激活时的展开态主导航，渲染该来源声明的全部页面。
    fn remote_nav_section(
        &self,
        plugin_id: &str,
        source_info: Option<&MusicSourceInfo>,
        nav: NavSection,
        active_page_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let source_name = source_info.map_or(plugin_id, |info| info.name.as_str());
        let pages: Vec<PluginPageRef> = source_info
            .map(|info| info.pages.clone())
            .unwrap_or_default();

        if pages.is_empty() {
            let needs_auth = source_info.is_some_and(|info| info.supports_auth && !info.connected);
            let target_id = plugin_id.to_owned();
            let shell = self.shell.clone();
            return div()
                .flex_1()
                .min_h_0()
                .px(px(SIDEBAR_PAD))
                .pt(px(10.))
                .pb(px(8.))
                .flex()
                .flex_col()
                .gap(px(theme::GAP_SM))
                .child(section_caption("Source", source_name))
                .child(
                    div()
                        .px(px(10.))
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child(if needs_auth {
                            "该来源需要登录后才能浏览页面。"
                        } else {
                            "该来源暂未声明导航页面。"
                        }),
                )
                .child(
                    div()
                        .id("side-source-configure")
                        .mx(px(6.))
                        .px(px(10.))
                        .py(px(7.))
                        .rounded(px(theme::radius_sm()))
                        .bg(theme::elevated())
                        .text_size(px(theme::FONT_CAPTION))
                        .font_weight(theme::WEIGHT_BUTTON)
                        .text_color(theme::text())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::hover()))
                        .on_click(move |_, _, cx| {
                            shell.update(cx, |shell, cx| {
                                shell.open_plugin_center(Some(target_id.clone()), cx);
                            });
                        })
                        .child(if needs_auth {
                            "前往登录与配置"
                        } else {
                            "打开插件配置"
                        }),
                )
                .into_any_element();
        }

        let active_idx = (nav == NavSection::PluginPage)
            .then(|| {
                active_page_id.and_then(|active_id| {
                    pages
                        .iter()
                        .position(|page| page.page_id.as_str() == active_id)
                })
            })
            .flatten();
        let item_h = nav_item_height();
        let step = item_h + NAV_GAP;

        let mut rail = div().relative().flex().flex_col().gap(px(NAV_GAP));
        if let Some(index) = active_idx {
            let slide = anim::nav_slide(
                SharedString::from(format!("side-nav-{plugin_id}")),
                index,
                window,
                cx,
            );
            rail = rail.child(slide_plate(slide * step, item_h, false));
        }

        for (index, page) in pages.into_iter().enumerate() {
            let selected = active_idx == Some(index);
            let shell = self.shell.clone();
            let target = page.clone();
            let english = page.page_id.to_ascii_uppercase();
            rail = rail.child(nav_row(
                NavItemSpec {
                    id: ElementId::NamedInteger(
                        SharedString::from("side-source-page"),
                        index as u64,
                    ),
                    glyph: plugin_page_glyph(page.icon.as_deref()),
                    english: &english,
                    label: page.title,
                    count: None,
                    selected,
                    on_hover: None,
                },
                move |_, _, cx| {
                    shell.update(cx, |shell, cx| {
                        if shell.nav_section() == NavSection::PluginPage
                            && shell.plugin_page().is_some_and(|cur| {
                                cur.plugin_id == target.plugin_id && cur.page_id == target.page_id
                            })
                        {
                            shell.close_lyrics(cx);
                        } else {
                            shell.open_plugin_page(target.clone(), cx);
                        }
                    });
                },
            ));
        }

        div()
            .id("side-nav-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(SIDEBAR_PAD))
            .pt(px(10.))
            .pb(px(8.))
            .flex()
            .flex_col()
            .child(section_caption("Source", source_name))
            .child(rail)
            .into_any_element()
    }

    /// 展开态底部固定工具区：插件中心与设置。
    fn utility_section(&self, nav: NavSection) -> AnyElement {
        let alert = plugin_alert(self.plugin_host.as_deref());
        let plugins_shell = self.shell.clone();
        let settings_shell = self.shell.clone();
        let settings_library = self.library.clone();

        div()
            .flex_none()
            .px(px(SIDEBAR_PAD))
            .py(px(8.))
            .flex()
            .flex_col()
            .gap(px(NAV_GAP))
            .child(utility_row(
                "side-plugins",
                Glyph::Plugins,
                "插件中心",
                nav == NavSection::Plugins,
                alert,
                move |_, _, cx| {
                    plugins_shell.update(cx, |shell, cx| {
                        if shell.nav_section() == NavSection::Plugins
                            && shell.plugin_center_target().is_none()
                        {
                            shell.close_lyrics(cx);
                        } else {
                            shell.open_plugin_center(None, cx);
                        }
                    });
                },
            ))
            .child(utility_row(
                "side-settings",
                Glyph::Settings,
                "设置",
                nav == NavSection::Settings,
                None,
                move |_, _, cx| {
                    crate::root::toggle_settings(&settings_shell, &settings_library, cx);
                },
            ))
            .into_any_element()
    }

    /// 图标态（64px）整栏渲染，按「搜索」「主导航」「插件中心、设置与底部音乐来源」三段排布。
    pub(super) fn render_icons(
        &self,
        frame: &SidebarFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let source_trigger = icon_source_button(
            &frame.active_source,
            frame.source_info.as_ref(),
            frame.source_avatar.clone(),
            frame.switcher_open,
            self.shell.clone(),
        );
        let search_shell = self.shell.clone();
        let search_library = self.library.clone();
        let search_box = self.search.clone();
        let search_btn = icon_tile(
            "side-icon-search",
            Glyph::Search,
            "搜索".to_owned(),
            frame.nav == NavSection::Search,
            true,
            false,
            move |_, window, cx| {
                crate::shell::go_to(NavSection::Search, &search_shell, &search_library, cx);
                search_box.update(cx, |search, cx| search.focus(window, cx));
            },
        );

        let middle = match frame.active_source.plugin_id() {
            Some(plugin_id) => self.remote_icon_rail(
                plugin_id,
                frame.source_info.as_ref(),
                frame.nav,
                frame.active_page_id.as_deref(),
                window,
                cx,
            ),
            None => self.local_icon_rail(frame.nav, &frame.scope, frame.track_count, window, cx),
        };

        let alert = plugin_alert(self.plugin_host.as_deref());
        let plugins_tip = match alert {
            Some((_, tip)) => format!("插件中心 · {tip}"),
            None => "插件中心".to_owned(),
        };
        let plugins_shell = self.shell.clone();
        let settings_shell = self.shell.clone();
        let settings_library = self.library.clone();

        div()
            .flex_none()
            .w(px(frame.state.width()))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .py(px(ICONS_TOP_PAD))
            .bg(theme::window_base())
            .border_r_1()
            .border_color(theme::border())
            .child(search_btn)
            .child(icon_divider())
            .child(middle)
            .child(icon_divider())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .child(icon_tile(
                        "side-icon-plugins",
                        Glyph::Plugins,
                        plugins_tip,
                        frame.nav == NavSection::Plugins,
                        true,
                        alert.is_some(),
                        move |_, _, cx| {
                            plugins_shell.update(cx, |shell, cx| {
                                if shell.nav_section() == NavSection::Plugins
                                    && shell.plugin_center_target().is_none()
                                {
                                    shell.close_lyrics(cx);
                                } else {
                                    shell.open_plugin_center(None, cx);
                                }
                            });
                        },
                    ))
                    .child(icon_tile(
                        "side-icon-settings",
                        Glyph::Settings,
                        "设置".to_owned(),
                        frame.nav == NavSection::Settings,
                        true,
                        false,
                        move |_, _, cx| {
                            crate::root::toggle_settings(&settings_shell, &settings_library, cx);
                        },
                    )),
            )
            .child(icon_divider())
            .child(source_trigger)
            .into_any_element()
    }

    fn local_icon_rail(
        &self,
        nav: NavSection,
        scope: &Scope,
        track_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = local_active_index(nav, scope);
        let step = ICON_TILE + NAV_GAP;

        let mut rail = div()
            .relative()
            .flex_none()
            .flex()
            .flex_col()
            .w(px(ICON_TILE))
            .gap(px(NAV_GAP));

        if let Some(index) = active {
            let slide = anim::nav_slide(SharedString::from("side-icon-local"), index, window, cx);
            rail = rail.child(slide_plate(slide * step, ICON_TILE, true));
        }

        let home_shell = self.shell.clone();
        let home_library = self.library.clone();
        let catalog_shell = self.shell.clone();
        let catalog_library = self.library.clone();
        let library_shell = self.shell.clone();
        let library_entity = self.library.clone();

        rail = rail
            .child(icon_tile(
                "side-icon-home",
                Glyph::Home,
                "首页".to_owned(),
                active == Some(0),
                false,
                false,
                move |_, _, cx| navigate_local(NavSection::Home, &home_shell, &home_library, cx),
            ))
            .child(icon_tile(
                "side-icon-catalog",
                Glyph::Album,
                format!("曲库 │ {} 首", thousands(track_count)),
                active == Some(1),
                false,
                false,
                move |_, _, cx| {
                    navigate_local(NavSection::Tracks, &catalog_shell, &catalog_library, cx);
                },
            ))
            .child(icon_tile(
                "side-icon-library",
                Glyph::Music,
                "音乐库".to_owned(),
                active == Some(2),
                false,
                false,
                move |_, _, cx| {
                    navigate_local(NavSection::Library, &library_shell, &library_entity, cx);
                },
            ));

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .child(rail)
            .into_any_element()
    }

    fn remote_icon_rail(
        &self,
        plugin_id: &str,
        source_info: Option<&MusicSourceInfo>,
        nav: NavSection,
        active_page_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let source_name = source_info.map_or(plugin_id, |info| info.name.as_str());
        let pages: Vec<PluginPageRef> = source_info
            .map(|info| info.pages.clone())
            .unwrap_or_default();

        if pages.is_empty() {
            let target = plugin_id.to_owned();
            let shell = self.shell.clone();
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .child(icon_tile(
                    "side-icon-source-config",
                    Glyph::Music,
                    format!("{source_name} · 前往配置"),
                    false,
                    true,
                    false,
                    move |_, _, cx| {
                        shell.update(cx, |shell, cx| {
                            shell.open_plugin_center(Some(target.clone()), cx);
                        });
                    },
                ))
                .into_any_element();
        }

        let active_idx = (nav == NavSection::PluginPage)
            .then(|| {
                active_page_id.and_then(|active_id| {
                    pages
                        .iter()
                        .position(|page| page.page_id.as_str() == active_id)
                })
            })
            .flatten();
        let step = ICON_TILE + NAV_GAP;

        let mut rail = div()
            .relative()
            .flex_none()
            .flex()
            .flex_col()
            .w(px(ICON_TILE))
            .gap(px(NAV_GAP));

        if let Some(index) = active_idx {
            let slide = anim::nav_slide(
                SharedString::from(format!("side-icon-{plugin_id}")),
                index,
                window,
                cx,
            );
            rail = rail.child(slide_plate(slide * step, ICON_TILE, true));
        }

        for (index, page) in pages.into_iter().enumerate() {
            let selected = active_idx == Some(index);
            let shell = self.shell.clone();
            let target = page.clone();
            let tip = format!("{} · {source_name}", page.title);
            rail = rail.child(icon_tile(
                ElementId::NamedInteger(SharedString::from("side-icon-source-page"), index as u64),
                plugin_page_glyph(page.icon.as_deref()),
                tip,
                selected,
                false,
                false,
                move |_, _, cx| {
                    shell.update(cx, |shell, cx| {
                        if shell.nav_section() == NavSection::PluginPage
                            && shell.plugin_page().is_some_and(|cur| {
                                cur.plugin_id == target.plugin_id && cur.page_id == target.page_id
                            })
                        {
                            shell.close_lyrics(cx);
                        } else {
                            shell.open_plugin_page(target.clone(), cx);
                        }
                    });
                },
            ));
        }

        div()
            .id("side-icon-nav-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .child(rail)
            .into_any_element()
    }
}

/// 展开态底部的「音乐来源」切换胶囊，已登录时展示用户头像与来源角标，其余回退品牌图标。
fn source_switcher_card(
    active: &MusicSource,
    info: Option<&MusicSourceInfo>,
    avatar: Option<Arc<RenderImage>>,
    track_count: usize,
    open: bool,
    shell: Entity<ShellEntity>,
) -> AnyElement {
    let bg = if open {
        theme::elevated()
    } else if theme::is_plain() {
        theme::sunken()
    } else {
        theme::panel()
    };

    let (leading, name, subtitle, tip) =
        if let (MusicSource::Plugin { .. }, Some(source)) = (active, info) {
            (
                plugin_source_visual(source, avatar, 28.0, 7.0, bg),
                source.name.clone(),
                source.status_summary.clone(),
                format!("当前来源：{} · 点击切换音乐来源", source.name),
            )
        } else {
            let sub = if track_count > 0 {
                format!("{} 首曲目", thousands(track_count))
            } else {
                "本地曲库".to_owned()
            };
            (
                local_source_icon(28.0, 7.0),
                "本地音乐".to_owned(),
                sub,
                "当前来源：本地音乐 · 点击切换音乐来源".to_owned(),
            )
        };

    div()
        .id("side-source-switcher")
        .relative()
        .flex_none()
        .w_full()
        .h(px(SOURCE_CARD_H))
        .px(px(10.))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .gap(px(10.))
        .cursor_pointer()
        .role(Role::Button)
        .aria_label("切换音乐来源")
        .bg(bg)
        .border_1()
        .border_color(if open {
            theme::border_strong()
        } else {
            theme::border()
        })
        .hover(|style| {
            style
                .bg(theme::elevated())
                .border_color(theme::border_strong())
        })
        .on_click(move |_, _, cx| {
            shell.update(cx, ShellEntity::toggle_source_switcher);
        })
        .tooltip(tooltip::builder(tip))
        .child(leading)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::FONT_BODY))
                        .font_weight(theme::WEIGHT_BUTTON)
                        .text_color(theme::text())
                        .child(name),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::FONT_MICRO + 1.0))
                        .text_color(theme::text_muted())
                        .child(subtitle),
                ),
        )
        .child(
            div()
                .flex_none()
                .text_color(theme::text_muted())
                .child(icon_inherit(Glyph::ChevronsUpDown, 14.)),
        )
        .child(crate::common::ornament::cut_br(
            theme::CUT_SM,
            theme::window_base(),
        ))
        .into_any_element()
}

/// 图标态底部的「音乐来源」切换图标按钮。
fn icon_source_button(
    active: &MusicSource,
    info: Option<&MusicSourceInfo>,
    avatar: Option<Arc<RenderImage>>,
    open: bool,
    shell: Entity<ShellEntity>,
) -> AnyElement {
    let ring_bg = if open {
        theme::elevated()
    } else {
        theme::window_base()
    };
    let (leading, tip) = if let (MusicSource::Plugin { .. }, Some(source)) = (active, info) {
        (
            plugin_source_visual(source, avatar, 28.0, 7.0, ring_bg),
            format!(
                "当前来源：{}（{}）· 点击切换",
                source.name, source.status_summary
            ),
        )
    } else {
        (
            local_source_icon(24.0, 6.0),
            "当前来源：本地音乐 · 点击切换".to_owned(),
        )
    };

    div()
        .id("side-icon-source")
        .flex_none()
        .size(px(ICON_TILE))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .role(Role::Button)
        .aria_label("切换音乐来源")
        .bg(if open {
            theme::elevated()
        } else {
            theme::transparent()
        })
        .border_1()
        .border_color(if open {
            theme::border_strong()
        } else {
            theme::transparent()
        })
        .hover(|style| style.bg(theme::elevated()).border_color(theme::border()))
        .on_click(move |_, _, cx| {
            shell.update(cx, ShellEntity::toggle_source_switcher);
        })
        .tooltip(tooltip::builder(tip))
        .child(leading)
        .into_any_element()
}

/// 导航分区轻标题；默认主题使用安静小字，工业与贴图主题沿用眉标样式。
fn section_caption(english: &str, label: &str) -> AnyElement {
    let inner = if theme::is_plain() {
        div()
            .min_w_0()
            .truncate()
            .text_size(px(theme::FONT_CAPTION - 1.0))
            .font_weight(theme::WEIGHT_BUTTON)
            .text_color(theme::text_faint())
            .child(label.to_owned())
            .into_any_element()
    } else {
        crate::common::section::eyebrow(english).into_any_element()
    };

    div()
        .flex_none()
        .px(px(theme::GAP_MD))
        .pb(px(6.))
        .child(inner)
        .into_any_element()
}

fn sidebar_divider() -> AnyElement {
    if theme::is_textured()
        && crate::common::shittim_assets::available(
            crate::common::shittim_assets::AssetId::TitleDivider,
        )
    {
        div()
            .flex_none()
            .px(px(8.))
            .child(crate::common::shittim_assets::title_divider(
                theme::mode().is_dark(),
            ))
            .into_any_element()
    } else {
        div()
            .flex_none()
            .mx(px(SIDEBAR_PAD))
            .h(px(1.))
            .bg(theme::border_soft())
            .into_any_element()
    }
}

fn icon_divider() -> AnyElement {
    div()
        .flex_none()
        .w(px(28.))
        .h(px(1.))
        .my(px(8.))
        .bg(theme::border_soft())
        .into_any_element()
}

/// 品牌 C。GPUI 只取 SVG 的 alpha 蒙版，填色由 `text_color` 决定；
/// 内径收到 46，让 14px 下的环宽对齐 19px 字标。
const BRAND_C_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-1 -1 178 178"><path d="M162.628 134.633A88 88 0 1 1 162.628 41.367L127.010 63.624A46 46 0 1 0 127.010 112.376Z"/></svg>"#;
const BRAND_C_SIZE: f32 = 14.0;
const BRAND_DOT: f32 = 3.8;

fn brand_mark() -> impl IntoElement {
    let dot_center = BRAND_C_SIZE * 169.0 / 178.0;
    let dot_offset = dot_center - BRAND_DOT / 2.0 - BRAND_C_SIZE;

    div()
        .flex_none()
        .flex()
        .items_center()
        .child(
            Icon::default()
                .data(BRAND_C_SVG.as_bytes())
                .with_size(px(BRAND_C_SIZE))
                .text_color(theme::text()),
        )
        .child(
            div()
                .flex_none()
                .ml(px(dot_offset))
                .size(px(BRAND_DOT))
                .rounded(px(theme::radius_pill()))
                .bg(if theme::is_textured() {
                    theme::cyan()
                } else {
                    theme::accent()
                }),
        )
}

/// 侧栏顶部字标。贴图主题仅在右侧展示当前变体名牌，不在字标左侧绘制徽章图标。
fn brand_row() -> AnyElement {
    let shittim = crate::common::shittim_assets::available(
        crate::common::shittim_assets::AssetId::NavigatorBg,
    );

    div()
        .flex_none()
        .h(px(BRAND_H))
        .flex()
        .items_center()
        .gap(px(0.))
        .px(px(4.))
        .child(brand_mark())
        .child(
            div()
                .font(theme::label_font())
                .text_size(px(19.))
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_color(theme::text())
                .child("APSTAN"),
        )
        .when(shittim, |row| {
            row.child(
                div()
                    .relative()
                    .ml_auto()
                    .h(px(22.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(crate::common::shittim_assets::slice3(
                        crate::common::shittim_assets::AssetId::NavigatorBg,
                        crate::common::shittim_assets::plate_bake(),
                    ))
                    .child(
                        div()
                            .relative()
                            .text_size(px(theme::FONT_CAPTION))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_on_accent())
                            .child(theme::variant_label().unwrap_or_else(|| "RECENT".to_owned())),
                    ),
            )
        })
        .into_any_element()
}
