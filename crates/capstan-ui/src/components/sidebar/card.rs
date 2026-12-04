//! 侧边栏的两张卡片与卡片内部的小件；图标态下整栏由 [`Sidebar::render_icons`] 画。

use std::rc::Rc;

use crate::common::{anim, thousands, tooltip};
use crate::entities::LibraryEntity;
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{NavSection, SidebarState};
use crate::theme;

use super::Sidebar;
use super::entries::{Listing, SideEntry, lib_row};
use super::nav::{
    LibraryItem, NavDeps, active_index, home_item, icon_index, lib_fallback_item, library_item,
    library_item_selected,
};

const CARD_PAD: f32 = 8.0;
/// 下卡片虚拟列表最多渲染的行数。
const LIB_MAX_ROWS: usize = 1000;

impl Sidebar {
    /// 顶部。字标加首页、曲库两项，定高不参与滚动。
    pub(super) fn home_card(
        &self,
        state: SidebarState,
        counts: (usize, usize, usize),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let labels = state.shows_labels();
        let section = self.shell.read(cx).nav_section();
        let scoped = self.library.read(cx).scope().is_scoped();
        let mut card = div()
            .flex_none()
            .flex()
            .flex_col()
            .bg(theme::window_base())
            .px(px(CARD_PAD))
            .pb(px(CARD_PAD));

        if labels {
            card = card.child(brand_row());
        }

        let deps = || NavDeps {
            shell: self.shell.clone(),
            library: self.library.clone(),
        };

        // 悬停曲库行时把 epoch 加一。计数换 id 重播一次乱码，移出不重播。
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

        let shittim = theme::is_textured();
        let mut rail = div().flex_none().relative().flex().flex_col();
        if let Some(index) = active_index(section, scoped) {
            let slide = anim::nav_slide(SharedString::from("side-nav"), index, window, cx);
            let plate = if shittim {
                div()
                    .absolute()
                    .left_0()
                    .top(px(slide * theme::SIDEBAR_ITEM_H))
                    .w_full()
                    .h(px(theme::SIDEBAR_ITEM_H))
                    .shadow(theme::card_shadow())
                    .child(crate::common::shittim_assets::slice3(
                        crate::common::shittim_assets::AssetId::NavigatorBg,
                        crate::common::shittim_assets::plate_bake(),
                    ))
                    .child(
                        div()
                            .absolute()
                            .left(px(4.))
                            .top(px(9.))
                            .bottom(px(9.))
                            .w(px(3.))
                            .rounded_full()
                            .bg(theme::text_on_accent()),
                    )
            } else {
                div()
                    .absolute()
                    .left_0()
                    .top(px(slide * theme::SIDEBAR_ITEM_H))
                    .w_full()
                    .h(px(theme::SIDEBAR_ITEM_H))
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::accent())
                    .child(crate::common::ornament::cut_br(
                        theme::CUT_SM,
                        theme::window_base(),
                    ))
            };
            rail = rail.child(plate);
        }

        rail = rail
            .child(home_item(
                "side-home",
                "首页",
                labels,
                section == NavSection::Home,
                deps(),
            ))
            .child(library_item(
                LibraryItem {
                    id: "side-library",
                    label: "曲库",
                    show_label: labels,
                    selected: library_item_selected(section, scoped),
                    count: counts.0,
                    epoch: self.count_epoch,
                    on_hover: Some(Box::new(bump_epoch)),
                },
                deps(),
            ));

        card.child(rail).into_any_element()
    }

    /// 流媒体音乐来源激活时的顶部导航卡片，显示品牌字标与该来源声明的主导航页。
    pub(super) fn remote_nav_card(
        &self,
        state: SidebarState,
        plugin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let labels = state.shows_labels();
        let (pages, current_page_id) = {
            let shell = self.shell.read(cx);
            let pages = shell
                .active_source_info()
                .map(|info| info.pages.clone())
                .unwrap_or_default();
            let current = (shell.nav_section() == NavSection::PluginPage)
                .then(|| shell.plugin_page().map(|page| page.page_id.clone()))
                .flatten();
            (pages, current)
        };
        let mut card = div()
            .flex_none()
            .flex()
            .flex_col()
            .bg(theme::window_base())
            .px(px(CARD_PAD))
            .pb(px(CARD_PAD));

        if labels {
            card = card.child(brand_row());
        }

        let active_idx = current_page_id.as_deref().and_then(|active_id| {
            pages
                .iter()
                .position(|page| page.page_id.as_str() == active_id)
        });
        let shittim = theme::is_textured();
        let mut rail = div().flex_none().relative().flex().flex_col();
        if let Some(index) = active_idx {
            let slide = anim::nav_slide(
                SharedString::from(format!("side-nav-{plugin_id}")),
                index,
                window,
                cx,
            );
            let plate = if shittim {
                div()
                    .absolute()
                    .left_0()
                    .top(px(slide * theme::SIDEBAR_ITEM_H))
                    .w_full()
                    .h(px(theme::SIDEBAR_ITEM_H))
                    .shadow(theme::card_shadow())
                    .child(crate::common::shittim_assets::slice3(
                        crate::common::shittim_assets::AssetId::NavigatorBg,
                        crate::common::shittim_assets::plate_bake(),
                    ))
                    .child(
                        div()
                            .absolute()
                            .left(px(4.))
                            .top(px(9.))
                            .bottom(px(9.))
                            .w(px(3.))
                            .rounded_full()
                            .bg(theme::text_on_accent()),
                    )
            } else {
                div()
                    .absolute()
                    .left_0()
                    .top(px(slide * theme::SIDEBAR_ITEM_H))
                    .w_full()
                    .h(px(theme::SIDEBAR_ITEM_H))
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::accent())
                    .child(crate::common::ornament::cut_br(
                        theme::CUT_SM,
                        theme::window_base(),
                    ))
            };
            rail = rail.child(plate);
        }

        let selected_fg = theme::text_on_accent();
        for (index, page) in pages.into_iter().enumerate() {
            let selected = active_idx == Some(index);
            let shell = self.shell.clone();
            let target = page.clone();
            let eyebrow_text = page.page_id.to_ascii_uppercase();
            let eyebrow = if selected {
                crate::common::section::eyebrow_colored(
                    &eyebrow_text,
                    if shittim {
                        selected_fg.opacity(0.85)
                    } else {
                        selected_fg
                    },
                    selected_fg,
                )
            } else {
                crate::common::section::eyebrow(&eyebrow_text)
            };
            let row = div()
                .id(("side-source-page", index))
                .relative()
                .flex_none()
                .h(px(theme::SIDEBAR_ITEM_H))
                .rounded(px(theme::radius_sm()))
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .px(px(theme::GAP_MD))
                .pr(px(theme::GAP_MD + theme::cut_inset(theme::CUT_SM)))
                .cursor_pointer()
                .when(selected, |item| item.text_color(selected_fg))
                .when(!selected, |item| item.text_color(theme::text_muted()))
                .hover(|style| {
                    if selected {
                        style.text_color(selected_fg)
                    } else {
                        style.bg(theme::elevated()).text_color(theme::text())
                    }
                })
                .on_click(move |_, _, cx| {
                    shell.update(cx, |shell, cx| shell.open_plugin_page(target.clone(), cx));
                })
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(20.))
                        .child(icon_inherit(plugin_page_glyph(page.icon.as_deref()), 18.)),
                )
                .child(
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
                                .child(page.title),
                        ),
                );
            rail = rail.child(row);
        }

        card.child(rail).into_any_element()
    }

    /// 流媒体音乐来源激活时的下卡片，展示该来源的歌单、收藏与合集目录。
    pub(super) fn remote_library_card(
        &mut self,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let source_info = self.shell.read(cx).active_source_info().cloned();
        let source_name = source_info
            .as_ref()
            .map_or_else(|| plugin_id.to_owned(), |info| info.name.clone());
        let connected = source_info.as_ref().is_some_and(|info| info.connected);
        let supports_auth = source_info.as_ref().is_some_and(|info| info.supports_auth);
        let active_detail_node = self
            .shell
            .read(cx)
            .plugin_detail()
            .filter(|detail| detail.plugin_id == plugin_id)
            .map(|detail| detail.node_id.clone());

        let refresh_plugin = plugin_id.to_owned();
        let customize_plugin = plugin_id.to_owned();
        let customize_shell = self.shell.clone();
        let header = div()
            .flex_none()
            .h(px(48.))
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(crate::common::section::eyebrow("Streaming Library"))
                    .child(crate::common::section::section_heading("你的音乐库")),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_XS))
                    .child(header_action(
                        "side-remote-refresh",
                        Glyph::Refresh,
                        "刷新歌单",
                        cx.listener(move |this, _, _, cx| {
                            this.fetch_remote_roots(refresh_plugin.clone(), cx);
                        }),
                    ))
                    .child(header_action(
                        "side-remote-customize",
                        Glyph::Plugins,
                        "客制化与账号",
                        move |_, _, cx| {
                            customize_shell.update(cx, |shell, cx| {
                                shell.open_plugin_center(Some(customize_plugin.clone()), cx);
                            });
                        },
                    )),
            );

        if self.remote_loading && self.remote_roots.is_empty() {
            return card_shell(true)
                .child(header)
                .child(
                    div()
                        .px(px(theme::GAP_SM))
                        .py(px(theme::GAP_MD))
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_faint())
                        .child("正在读取歌单…"),
                )
                .into_any_element();
        }

        if let Some(error) = &self.remote_error
            && self.remote_roots.is_empty()
        {
            let retry_plugin = plugin_id.to_owned();
            return card_shell(true)
                .child(header)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(theme::GAP_SM))
                        .px(px(theme::GAP_SM))
                        .py(px(theme::GAP_MD))
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child(error.clone()),
                        )
                        .child(
                            div()
                                .id("side-remote-retry")
                                .cursor_pointer()
                                .text_size(px(theme::FONT_CAPTION))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .text_color(theme::text())
                                .hover(|style| style.bg(theme::elevated()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.fetch_remote_roots(retry_plugin.clone(), cx);
                                }))
                                .child("重试加载"),
                        ),
                )
                .into_any_element();
        }

        if self.remote_roots.is_empty() {
            let login_plugin = plugin_id.to_owned();
            let login_shell = self.shell.clone();
            let hint = if supports_auth && !connected {
                format!("尚未登录{source_name}账号")
            } else {
                "当前来源还没有可展示的歌单".to_owned()
            };
            let cta = if supports_auth && !connected {
                "前往登录与客制化"
            } else {
                "打开插件客制化"
            };
            return card_shell(true)
                .child(header)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(theme::GAP_SM))
                        .px(px(theme::GAP_SM))
                        .py(px(theme::GAP_MD))
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_faint())
                                .child(hint),
                        )
                        .child(
                            div()
                                .id("side-remote-login")
                                .cursor_pointer()
                                .mx(px(-4.))
                                .px(px(4.))
                                .py(px(2.))
                                .rounded(px(theme::radius_sm()))
                                .text_size(px(theme::FONT_CAPTION))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .text_color(theme::text())
                                .hover(|style| style.bg(theme::elevated()))
                                .on_click(move |_, _, cx| {
                                    login_shell.update(cx, |shell, cx| {
                                        shell.open_plugin_center(Some(login_plugin.clone()), cx);
                                    });
                                })
                                .child(cta),
                        ),
                )
                .into_any_element();
        }

        let roots: Rc<Vec<capstan_plugin_api::MediaItem>> = Rc::new(self.remote_roots.clone());
        let row_count = roots.len().min(LIB_MAX_ROWS);
        let plugin_owned = plugin_id.to_owned();
        let sidebar_entity = cx.entity().downgrade();
        let list = uniform_list("side-remote-library-list", row_count, {
            let roots = Rc::clone(&roots);
            let shell = self.shell.clone();
            let covers = self.covers.clone();
            let source_name = source_name.clone();
            let active_detail_node = active_detail_node.clone();
            move |range, _window, cx| {
                range
                    .map(|ix| {
                        let item = &roots[ix];
                        let node_id = item.id.as_str().to_owned();
                        let selected = active_detail_node.as_deref() == Some(node_id.as_str());
                        let kind_label = match item.kind {
                            capstan_plugin_api::MediaKind::Album => "专辑",
                            capstan_plugin_api::MediaKind::Artist => "艺术家",
                            capstan_plugin_api::MediaKind::Radio => "电台",
                            _ => "歌单",
                        };
                        let subtitle = item
                            .subtitle
                            .clone()
                            .or_else(|| item.artist.clone())
                            .unwrap_or_else(|| kind_label.to_owned());
                        let cover = crate::components::plugin_page::remote_cover_thumb(
                            &covers,
                            item.cover_url.as_deref(),
                            36.0,
                            theme::radius_sm(),
                            Glyph::Music,
                            cx,
                        );
                        let detail = crate::shell::PluginDetailRef {
                            plugin_id: plugin_owned.clone(),
                            plugin_name: source_name.clone(),
                            node_id: node_id.clone(),
                            title: item.title.clone(),
                            subtitle: item.subtitle.clone(),
                            cover_url: item.cover_url.clone(),
                            kind_label: kind_label.to_owned(),
                        };
                        let open_shell = shell.clone();
                        let play_sidebar = sidebar_entity.clone();
                        let play_plugin = plugin_owned.clone();
                        let play_node = node_id;
                        let group_name = SharedString::from(format!("side-remote-row-g-{ix}"));
                        div()
                            .id(("side-remote-row", ix))
                            .group(group_name.clone())
                            .w_full()
                            .h(px(52.))
                            .px(px(theme::GAP_SM))
                            .rounded(px(theme::radius_sm()))
                            .flex()
                            .items_center()
                            .gap(px(theme::GAP_SM))
                            .cursor_pointer()
                            .when(selected, |row| row.bg(theme::active_row_bg()))
                            .hover(|style| {
                                if selected {
                                    style.bg(theme::active_row_bg())
                                } else {
                                    style.bg(theme::elevated())
                                }
                            })
                            .on_click(move |_, _, cx| {
                                open_shell.update(cx, |shell, cx| {
                                    shell.open_plugin_detail(detail.clone(), cx);
                                });
                            })
                            .child(cover)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(theme::FONT_BODY))
                                            .font_weight(if selected {
                                                theme::WEIGHT_TITLE
                                            } else {
                                                theme::WEIGHT_BUTTON
                                            })
                                            .text_color(if selected {
                                                theme::active_row_fg()
                                            } else {
                                                theme::text()
                                            })
                                            .child(item.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(theme::FONT_CAPTION))
                                            .text_color(theme::text_muted())
                                            .child(subtitle),
                                    ),
                            )
                            .child(
                                div()
                                    .id(("side-remote-play", ix))
                                    .flex_none()
                                    .size(px(26.))
                                    .rounded(px(theme::radius_pill()))
                                    .bg(theme::accent())
                                    .text_color(theme::text_on_accent())
                                    .opacity(0.0)
                                    .group_hover(group_name, |style| style.opacity(1.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme::accent_hover()))
                                    .tooltip(tooltip::builder("播放此歌单"))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let _ = play_sidebar.update(cx, |sidebar, cx| {
                                            sidebar.play_remote_collection(
                                                play_plugin.clone(),
                                                play_node.clone(),
                                                cx,
                                            );
                                        });
                                    })
                                    .child(icon_inherit(Glyph::Play, 11.)),
                            )
                            .into_any_element()
                    })
                    .collect()
            }
        })
        .flex_1()
        .min_h_0()
        .into_any_element();

        card_shell(true)
            .child(header)
            .child(list)
            .into_any_element()
    }

    /// 「你的音乐库」卡片，标题行 + Chip 筛选 + 专辑与艺术家列表。
    pub(super) fn library_card(
        &mut self,
        state: SidebarState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let labels = state.shows_labels();
        let nav = self.shell.read(cx).nav_section();
        let effective = self.effective_listing(nav);

        let entries = self.entries(nav, cx);

        let header = lib_header(labels, &self.library);

        if !labels {
            // 图标态放不下带缩略图的行，退回到单个「库」图标。
            return card_shell(false)
                .child(header)
                .child(lib_fallback_item(
                    nav.in_library(),
                    NavDeps {
                        shell: self.shell.clone(),
                        library: self.library.clone(),
                    },
                ))
                .into_any_element();
        }

        let chips = Self::chips_row(effective, state.width(), window, cx);

        if entries.is_empty() {
            return card_shell(true)
                .child(header)
                .child(chips)
                .child(empty_hint(self.library.clone()))
                .into_any_element();
        }

        // 防御性截断。`item_count` 过大时 `uniform_list` 的总高溢出成负数，列表一进来就滚到底。
        let rows: Rc<Vec<SideEntry>> = entries;
        let row_count = rows.len().min(LIB_MAX_ROWS);

        // `min_h_0` 不能省。少了它 `uniform_list` 的最小高度会被内容撑到全高，卡片滚不动。
        let list = uniform_list("side-library-list", row_count, {
            let rows = Rc::clone(&rows);
            let shell = self.shell.clone();
            let library = self.library.clone();
            let covers = self.covers.clone();
            move |range, window, cx| {
                range
                    .map(|ix| {
                        lib_row(
                            rows[ix].clone(),
                            shell.clone(),
                            library.clone(),
                            &covers,
                            window,
                            cx,
                        )
                    })
                    .collect()
            }
        })
        .flex_1()
        .min_h_0()
        .into_any_element();

        card_shell(true)
            .child(header)
            .child(chips)
            .child(list)
            .into_any_element()
    }

    /// 「你的音乐库」标题下的切角 Chip 行，用于手动切换下卡片列歌单、艺术家还是专辑。
    fn chips_row(
        effective: Listing,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let gap = theme::GAP_XS;
        let chip_w = (width - 2.0 * CARD_PAD - 2.0 * gap) / 3.0;
        let active = match effective {
            Listing::Collections => 0,
            Listing::Artists => 1,
            Listing::Albums => 2,
        };
        let slide = anim::segment_slide(SharedString::from("side-lib-chips"), active, window, cx);

        let mut row = div()
            .id("side-lib-chips")
            .relative()
            .flex_none()
            .flex()
            .gap(px(gap))
            .pb(px(theme::GAP_SM));

        let shittim = theme::is_textured();
        let dark = theme::mode().is_dark();
        let radius = theme::radius_sm();
        for index in 0..3 {
            let bg_slot = div()
                .absolute()
                .left(px(index as f32 * (chip_w + gap)))
                .top_0()
                .w(px(chip_w))
                .h(px(28.));
            let bg_slot = if shittim {
                bg_slot.child(crate::common::shittim_assets::slice3(
                    crate::common::shittim_assets::AssetId::TabBg,
                    crate::common::shittim_assets::BakeMode::SurfaceAdaptive { dark },
                ))
            } else {
                bg_slot.rounded(px(radius)).bg(theme::elevated()).child(
                    crate::common::ornament::cut_br(theme::CUT_SM, theme::window_base()),
                )
            };
            row = row.child(bg_slot);
        }
        let active_slot = div()
            .absolute()
            .left(px(slide * (chip_w + gap)))
            .top_0()
            .w(px(chip_w))
            .h(px(28.));
        let active_slot = if shittim {
            active_slot.child(crate::common::shittim_assets::slice3(
                crate::common::shittim_assets::AssetId::TabSelectedBg,
                crate::common::shittim_assets::plate_bake(),
            ))
        } else {
            active_slot.rounded(px(radius)).bg(theme::accent()).child(
                crate::common::ornament::cut_br(theme::CUT_SM, theme::window_base()),
            )
        };
        row = row.child(active_slot);

        let active_fg = theme::text_on_accent();
        let mut labels = div().flex_none().flex().gap(px(gap)).h(px(28.));
        for (index, (id, label, listing)) in [
            ("side-chip-collections", "歌单", Listing::Collections),
            ("side-chip-artists", "艺术家", Listing::Artists),
            ("side-chip-albums", "专辑", Listing::Albums),
        ]
        .into_iter()
        .enumerate()
        {
            // 字色跟着滑块走，滑动中间不会有一半时间字压在对比不足的底色上。
            let under = (slide - index as f32).abs() < 0.5;
            labels = labels.child(
                div()
                    .id(id)
                    .w(px(chip_w))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(theme::FONT_CAPTION))
                    .font_weight(theme::WEIGHT_BUTTON)
                    .cursor_pointer()
                    .text_color(if under {
                        active_fg
                    } else {
                        theme::text_muted()
                    })
                    .when(!under, |chip| {
                        chip.hover(|style| style.text_color(theme::text()))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.set_listing(listing, cx)))
                    .child(label),
            );
        }

        row.child(labels).into_any_element()
    }

    /// 图标态（56px）的整栏渲染。
    pub(super) fn render_icons(
        &self,
        state: SidebarState,
        counts: (usize, usize, usize),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (section, active_source, source_info, current_page) = {
            let shell = self.shell.read(cx);
            (
                shell.nav_section(),
                shell.active_source().clone(),
                shell.active_source_info().cloned(),
                shell.plugin_page().cloned(),
            )
        };

        let mut card = div()
            .flex_none()
            .w(px(state.width()))
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::window_base())
            .border_r_1()
            .border_color(theme::border())
            // 图标态没有字标行兜底，上留白要和左右一致，首页按钮才不会贴住顶栏。
            .p(px(CARD_PAD));

        if !active_source.is_local()
            && let Some(source) = source_info
        {
            let mut rail = div()
                .flex_none()
                .flex()
                .flex_col()
                .w(px(theme::SIDEBAR_ITEM_H))
                .gap(px(theme::GAP_XS));
            for (index, page) in source.pages.into_iter().enumerate() {
                let selected = section == NavSection::PluginPage
                    && current_page.as_ref().is_some_and(|cur| {
                        cur.plugin_id == page.plugin_id && cur.page_id == page.page_id
                    });
                let shell = self.shell.clone();
                let target = page.clone();
                let tip = format!("{} · {}", page.title, source.name);
                rail = rail.child(
                    div()
                        .id(("side-source-icon", index))
                        .flex_none()
                        .size(px(theme::SIDEBAR_ITEM_H))
                        .rounded(px(theme::radius_sm()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(if selected {
                            theme::text_on_accent()
                        } else {
                            theme::text_muted()
                        })
                        .when(selected, |el| el.bg(theme::accent()))
                        .hover(|style| {
                            if selected {
                                style.text_color(theme::text_on_accent())
                            } else {
                                style.bg(theme::elevated()).text_color(theme::text())
                            }
                        })
                        .on_click(move |_, _, cx| {
                            shell
                                .update(cx, |shell, cx| shell.open_plugin_page(target.clone(), cx));
                        })
                        .child(icon_inherit(plugin_page_glyph(page.icon.as_deref()), 18.))
                        .tooltip(tooltip::builder(tip)),
                );
            }
            let manage_shell = self.shell.clone();
            let manage_plugin = source.plugin_id.clone();
            let plugins_selected = section == NavSection::Plugins;
            rail = rail
                .child(
                    div()
                        .mx(px(theme::GAP_SM))
                        .my(px(theme::GAP_XS))
                        .h(px(1.))
                        .bg(theme::border_soft()),
                )
                .child(
                    div()
                        .id("side-source-customize-icon")
                        .flex_none()
                        .size(px(theme::SIDEBAR_ITEM_H))
                        .rounded(px(theme::radius_sm()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(if plugins_selected {
                            theme::text_on_accent()
                        } else {
                            theme::text_muted()
                        })
                        .when(plugins_selected, |el| el.bg(theme::accent()))
                        .hover(|style| style.bg(theme::elevated()).text_color(theme::text()))
                        .on_click(move |_, _, cx| {
                            manage_shell.update(cx, |shell, cx| {
                                shell.open_plugin_center(Some(manage_plugin.clone()), cx);
                            });
                        })
                        .child(icon_inherit(Glyph::Plugins, 17.))
                        .tooltip(tooltip::builder(format!("{} · 客制化与账号", source.name))),
                );
            return card.child(rail).into_any_element();
        }

        let deps = || NavDeps {
            shell: self.shell.clone(),
            library: self.library.clone(),
        };

        // 两块图标之间隔一条细线。细线画在黄块之前（下层），中间用等高空档占位：
        // 黄块从上面滑过时不会把线截成两段。
        let step = theme::SIDEBAR_ITEM_H + theme::GAP_XS * 2.0 + 1.0;
        let mut rail = div()
            .flex_none()
            .relative()
            .flex()
            .flex_col()
            .w(px(theme::SIDEBAR_ITEM_H));

        rail = rail.child(
            div()
                .absolute()
                .left(px(theme::GAP_SM))
                .top(px(theme::SIDEBAR_ITEM_H + theme::GAP_XS))
                .w(px(theme::SIDEBAR_ITEM_H - theme::GAP_SM * 2.0))
                .h(px(1.))
                .bg(theme::border_soft()),
        );

        if let Some(index) = icon_index(section) {
            let slide = anim::nav_slide(SharedString::from("side-nav-icons"), index, window, cx);
            let marker = div()
                .absolute()
                .left_0()
                .top(px(slide * step))
                .size(px(theme::SIDEBAR_ITEM_H));
            let marker = if theme::is_textured() {
                marker.child(crate::common::shittim_assets::slice3(
                    crate::common::shittim_assets::AssetId::NavigatorBg,
                    crate::common::shittim_assets::plate_bake(),
                ))
            } else {
                marker
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::accent())
                    .child(crate::common::ornament::cut_br(
                        theme::CUT_SM,
                        theme::window_base(),
                    ))
            };
            rail = rail.child(marker);
        }

        rail = rail
            .child(home_item(
                "side-home-icon",
                "首页",
                false,
                section == NavSection::Home,
                deps(),
            ))
            .child(div().flex_none().h(px(step - theme::SIDEBAR_ITEM_H)))
            .child(lib_fallback_item(section.in_library(), deps()));
        card = card.child(rail);

        let (tracks, albums, artists) = counts;
        let label = format!(
            "音乐库 │ {} 首 / {} 张专辑 / {} 位艺术家",
            thousands(tracks),
            thousands(albums),
            thousands(artists)
        );
        card.id("side-icons")
            .tooltip(tooltip::builder(label))
            .into_any_element()
    }
}

/// 把插件导航页声明的内置图标名映射到宿主矢量字形，避免插件注入任意 SVG。
fn plugin_page_glyph(icon: Option<&str>) -> Glyph {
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

/// 下卡片外壳。`fills` = true 时占满剩余高度（展开态列表要滚动），false 时按内容定高（图标态）。
/// 左右内边距与导航卡片相同。标题、Chip 与列表块共用一条边线。
fn card_shell(fills: bool) -> Div {
    let card = div()
        .flex()
        .flex_col()
        .min_h_0()
        .bg(theme::window_base())
        .px(px(CARD_PAD));

    if fills {
        card.flex_1()
    } else {
        card.flex_none()
    }
}

/// 品牌 C。GPUI 只取 SVG 的 alpha 蒙版，填色由 `text_color` 决定；
/// 内径收到 46，让 15px 下的环宽对齐 21px 字标。
const BRAND_C_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-1 -1 178 178"><path d="M162.628 134.633A88 88 0 1 1 162.628 41.367L127.010 63.624A46 46 0 1 0 127.010 112.376Z"/></svg>"#;
const BRAND_C_SIZE: f32 = 15.0;
const BRAND_DOT: f32 = 4.0;

fn brand_mark() -> impl IntoElement {
    // 点比原几何外移 2 个单位，落在开口中央，不蹭 C 的下臂。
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

/// 侧栏顶部的字标。C 作首字母，点留在开口里，Shittim 下左附夏莱徽章、右附当前学院名牌。
fn brand_row() -> AnyElement {
    let shittim = theme::is_textured();
    let crest_color = theme::accent_rgb();

    div()
        .flex_none()
        .h(px(56.))
        .flex()
        .items_center()
        .gap(px(0.))
        .px(px(4.))
        .when(shittim, |row| {
            row.child(
                div()
                    .mr(px(6.))
                    .child(crate::common::shittim_assets::icon_asset(
                        crate::common::shittim_assets::AssetId::SchaleCrest,
                        crate::common::shittim_assets::BakeMode::Tint {
                            color: crest_color,
                            alpha: 235,
                        },
                        20.0,
                    )),
            )
        })
        .child(brand_mark())
        .child(
            div()
                .font(theme::label_font())
                .text_size(px(21.))
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_color(theme::text())
                .child("APSTAN"),
        )
        .when(shittim, |row| {
            row.child(
                div()
                    .relative()
                    .ml_auto()
                    .px(px(10.))
                    .py(px(2.))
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
                            .text_size(px(theme::FONT_MICRO))
                            .font_weight(theme::WEIGHT_TITLE)
                            .text_color(theme::text_on_accent())
                            .child(theme::variant_label().unwrap_or_else(|| "RECENT".to_owned())),
                    ),
            )
        })
        .into_any_element()
}

/// 下卡片标题行。`// LIBRARY` + 中文粗体 + 导入按钮，这一行本身不参与选中。
fn lib_header(labels: bool, library: &Entity<LibraryEntity>) -> AnyElement {
    let mut row = div()
        .flex_none()
        .h(px(48.))
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM));

    if labels {
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(crate::common::section::eyebrow("Your Library"))
                .child(crate::common::section::section_heading("你的音乐库")),
        );

        row = row.child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .child(header_action("side-lib-add", Glyph::Plus, "导入音乐", {
                    let library = library.clone();
                    move |_, _, cx| library.update(cx, LibraryEntity::open_dialog)
                })),
        );
    }

    row.into_any_element()
}

/// 标题行右侧的小切角按钮。
fn header_action(
    id: &'static str,
    glyph: Glyph,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .relative()
        .flex_none()
        .size(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(theme::text_muted())
        .hover(|style| style.bg(theme::elevated()).text_color(theme::text()))
        .on_click(on_click)
        .child(icon_inherit(glyph, 16.))
        .tooltip(tooltip::builder(label))
        .into_any_element()
}

/// 空曲库提示，一句说明 + 一个可点的导入入口。
fn empty_hint(library: Entity<LibraryEntity>) -> AnyElement {
    div()
        .id("side-lib-empty")
        .flex_col()
        .gap(px(theme::GAP_SM))
        .px(px(theme::GAP_SM))
        .py(px(theme::GAP_MD))
        .child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_faint())
                .child("还没有音乐"),
        )
        .child(
            div()
                .id("side-lib-empty-import")
                .cursor_pointer()
                // 悬停时增加 chip 底色，文字保持可辨识的墨色。
                // 浅色主题中黄字与纸色对比度仅 1.05:1。
                .mx(px(-4.))
                .px(px(4.))
                .text_size(px(theme::FONT_CAPTION))
                .font_weight(theme::WEIGHT_BUTTON)
                .text_color(theme::text())
                .hover(|style| style.bg(theme::elevated()))
                .on_click(move |_, _, cx| library.update(cx, LibraryEntity::open_dialog))
                .child("导入音乐"),
        )
        .into_any_element()
}
