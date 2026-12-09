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
const SOURCE_CARD_H: f32 = 40.0;
const SOURCE_FOOTER_PAD_Y: f32 = 8.0;
const ICONS_TOP_PAD: f32 = theme::GUTTER;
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
    /// 展开态（232px）导航侧栏；品牌字标与搜索框已移至顶栏，侧栏直接展示主导航与底部工具区。
    pub(super) fn render_expanded(
        &self,
        frame: &SidebarFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let plain = theme::is_plain();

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
            .pt(px(if plain { 2.0 } else { SOURCE_FOOTER_PAD_Y }))
            .pb(px(SOURCE_FOOTER_PAD_Y))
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
            .bg(theme::sidebar_bg())
            // 默认主题下右侧内嵌圆角画布自带表面层级，侧栏不再叠加硬边线。
            .when(!plain, |col| {
                col.border_r_1().border_color(theme::border())
            })
            .child(middle)
            .when(!plain, |col| col.child(sidebar_divider()))
            .child(bottom)
            .when(!plain, |col| col.child(sidebar_divider()))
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

        let top_pad = if theme::is_plain() { 2.0 } else { 10.0 };
        div()
            .id("side-nav-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(SIDEBAR_PAD))
            .pt(px(top_pad))
            .pb(px(8.))
            .flex()
            .flex_col()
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
        let pages: Vec<PluginPageRef> = source_info
            .map(|info| info.pages.clone())
            .unwrap_or_default();

        if pages.is_empty() {
            let needs_auth = source_info.is_some_and(|info| info.supports_auth && !info.connected);
            let target_id = plugin_id.to_owned();
            let shell = self.shell.clone();
            let top_pad = if theme::is_plain() { 2.0 } else { 10.0 };
            return div()
                .flex_1()
                .min_h_0()
                .px(px(SIDEBAR_PAD))
                .pt(px(top_pad))
                .pb(px(8.))
                .flex()
                .flex_col()
                .gap(px(theme::GAP_SM))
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

        let top_pad = if theme::is_plain() { 2.0 } else { 10.0 };
        div()
            .id("side-nav-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(SIDEBAR_PAD))
            .pt(px(top_pad))
            .pb(px(8.))
            .flex()
            .flex_col()
            .child(rail)
            .into_any_element()
    }

    /// 展开态底部固定工具区：插件中心与设置。
    fn utility_section(&self, nav: NavSection) -> AnyElement {
        let alert = plugin_alert(self.plugin_host.as_deref());
        let plugins_shell = self.shell.clone();
        let settings_shell = self.shell.clone();
        let settings_library = self.library.clone();
        let plain = theme::is_plain();

        div()
            .flex_none()
            .px(px(SIDEBAR_PAD))
            .pt(px(8.))
            .pb(px(if plain { 4.0 } else { 8.0 }))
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
        let show_icon_search =
            !crate::components::top_bar::top_bar_shows_search(frame.window_width);
        let search_btn = show_icon_search.then(|| {
            let search_shell = self.shell.clone();
            let search_library = self.library.clone();
            let search_box = self.search.clone();
            icon_tile(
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
            )
        });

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

        let plain = theme::is_plain();

        div()
            .flex_none()
            .w(px(frame.state.width()))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            // 顶部微留 4px 与右侧卡片上缘保持呼吸感，底部与卡片下槽（8px）齐平。
            .pt(px(if plain { 4.0 } else { ICONS_TOP_PAD }))
            .pb(px(ICONS_TOP_PAD))
            .bg(theme::sidebar_bg())
            .when(!plain, |col| {
                col.border_r_1().border_color(theme::border())
            })
            .when_some(search_btn, |col, btn| {
                col.child(btn).child(if plain {
                    div().flex_none().h(px(theme::GAP_SM)).into_any_element()
                } else {
                    icon_divider()
                })
            })
            .child(middle)
            .when(!plain, |col| col.child(icon_divider()))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(NAV_GAP))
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
            .child(if plain {
                div().flex_none().h(px(NAV_GAP)).into_any_element()
            } else {
                icon_divider()
            })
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

/// 展开态底部的「音乐来源」切换入口：已登录时单行展示头像（带来源角标）与账号名，
/// 未登录或本地曲库时回退来源名称与状态摘要；默认主题采用无边框轻交互行。
fn source_switcher_card(
    active: &MusicSource,
    info: Option<&MusicSourceInfo>,
    avatar: Option<Arc<RenderImage>>,
    track_count: usize,
    open: bool,
    shell: Entity<ShellEntity>,
) -> AnyElement {
    let plain = theme::is_plain();
    let bg = if plain {
        if open {
            theme::sidebar_hover()
        } else {
            theme::transparent()
        }
    } else if open {
        theme::elevated()
    } else {
        theme::panel()
    };
    // 头像角标外环需要不透明底色遮住头像边缘；默认主题与侧栏同色，工业与贴图沿用卡片底色。
    let ring_bg = if plain {
        theme::sidebar_bg()
    } else {
        bg
    };

    let (leading, name, subtitle, tip) =
        if let (MusicSource::Plugin { .. }, Some(source)) = (active, info) {
            let account = source
                .connected
                .then(|| source.account_name.as_deref().map(str::trim))
                .flatten()
                .filter(|account| !account.is_empty());
            let (title, sub, tip) = if let Some(account) = account {
                (
                    account.to_owned(),
                    None,
                    format!("{account}（{}）· 点击切换音乐来源", source.name),
                )
            } else {
                let status = source.status_summary.trim();
                (
                    source.name.clone(),
                    (!status.is_empty()).then(|| status.to_owned()),
                    format!("当前来源：{} · 点击切换音乐来源", source.name),
                )
            };
            (
                plugin_source_visual(source, avatar, 26.0, 7.0, ring_bg),
                title,
                sub,
                tip,
            )
        } else {
            let sub = (track_count > 0).then(|| format!("{} 首曲目", thousands(track_count)));
            (
                local_source_icon(26.0, 7.0),
                "本地音乐".to_owned(),
                sub,
                "当前来源：本地音乐 · 点击切换音乐来源".to_owned(),
            )
        };

    let label_block = if let Some(subtitle) = subtitle {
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
            )
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(px(theme::FONT_BODY))
            .font_weight(theme::WEIGHT_BUTTON)
            .text_color(theme::text())
            .child(name)
            .into_any_element()
    };

    let mut card = div()
        .id("side-source-switcher")
        .relative()
        .flex_none()
        .w_full()
        .h(px(SOURCE_CARD_H))
        .px(px(theme::GAP_MD))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .gap(px(10.))
        .cursor_pointer()
        .role(Role::Button)
        .aria_label("切换音乐来源")
        .bg(bg);

    if plain {
        card = card.hover(|style| style.bg(theme::sidebar_hover()));
    } else {
        card = card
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
            });
    }

    card.on_click(move |_, _, cx| {
        shell.update(cx, ShellEntity::toggle_source_switcher);
    })
    .tooltip(tooltip::builder(tip))
    .child(leading)
    .child(label_block)
    .child(
        div()
            .flex_none()
            .text_color(theme::text_faint())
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
    let plain = theme::is_plain();
    let ring_bg = if plain {
        theme::sidebar_bg()
    } else if open {
        theme::elevated()
    } else {
        theme::window_base()
    };
    let (leading, tip) = if let (MusicSource::Plugin { .. }, Some(source)) = (active, info) {
        let account = source
            .connected
            .then(|| source.account_name.as_deref().map(str::trim))
            .flatten()
            .filter(|account| !account.is_empty());
        let tip = match account {
            Some(account) => format!("{account}（{}）· 点击切换", source.name),
            None => format!(
                "当前来源：{}（{}）· 点击切换",
                source.name, source.status_summary
            ),
        };
        (
            plugin_source_visual(source, avatar, 26.0, 7.0, ring_bg),
            tip,
        )
    } else {
        (
            local_source_icon(24.0, 6.0),
            "当前来源：本地音乐 · 点击切换".to_owned(),
        )
    };

    let mut btn = div()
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
            theme::sidebar_hover()
        } else {
            theme::transparent()
        });

    if plain {
        btn = btn.hover(|style| style.bg(theme::sidebar_hover()));
    } else {
        btn = btn
            .border_1()
            .border_color(if open {
                theme::border_strong()
            } else {
                theme::transparent()
            })
            .hover(|style| style.bg(theme::elevated()).border_color(theme::border()));
    }

    btn.on_click(move |_, _, cx| {
        shell.update(cx, ShellEntity::toggle_source_switcher);
    })
    .tooltip(tooltip::builder(tip))
    .child(leading)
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
const BRAND_C_SIZE: f32 = 13.5;
const BRAND_DOT: f32 = 3.6;

fn brand_mark_sized(c_size: f32, dot: f32) -> impl IntoElement {
    let dot_center = c_size * 169.0 / 178.0;
    let dot_offset = dot_center - dot / 2.0 - c_size;

    div()
        .flex_none()
        .flex()
        .items_center()
        .child(
            Icon::default()
                .data(BRAND_C_SVG.as_bytes())
                .with_size(px(c_size))
                .text_color(theme::text()),
        )
        .child(
            div()
                .flex_none()
                .ml(px(dot_offset))
                .size(px(dot))
                .rounded(px(theme::radius_pill()))
                .bg(if theme::is_textured() {
                    theme::cyan()
                } else {
                    theme::accent()
                }),
        )
}

fn brand_mark() -> impl IntoElement {
    brand_mark_sized(BRAND_C_SIZE, BRAND_DOT)
}

/// 折叠态左上角的品牌 C 标（带强调色圆点），作为图标栏顶部的视觉锚点。
pub(crate) fn brand_badge() -> AnyElement {
    div()
        .flex_none()
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .child(brand_mark_sized(17.0, 4.4))
        .into_any_element()
}

/// 侧栏顶部字标，现随侧栏通高排布于顶栏左段；贴图主题在右侧展示当前变体名牌。
pub(crate) fn brand_row() -> AnyElement {
    let shittim = crate::common::shittim_assets::available(
        crate::common::shittim_assets::AssetId::NavigatorBg,
    );

    div()
        .flex_none()
        .h_full()
        .flex()
        .items_center()
        .gap(px(0.))
        .pl(px(4.))
        .child(brand_mark())
        .child(
            div()
                .font(theme::label_font())
                .text_size(px(18.))
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_color(theme::text())
                .child("APSTAN"),
        )
        .when(shittim, |row| {
            row.child(
                div()
                    .relative()
                    .ml(px(8.))
                    .h(px(20.))
                    .px(px(8.))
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
                            .text_size(px(theme::FONT_CAPTION - 1.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_on_accent())
                            .child(theme::variant_label().unwrap_or_else(|| "RECENT".to_owned())),
                    ),
            )
        })
        .into_any_element()
}
