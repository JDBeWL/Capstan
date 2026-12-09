//! 插件页主渲染入口，包含页面外壳、头部、消息区与块列表。

use super::*;

impl Render for PluginPageView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(cx);
        let page = self.current(cx);
        let sibling_pages: Vec<PluginPageRef> = page
            .as_ref()
            .map(|current| {
                self.shell
                    .read(cx)
                    .plugin_pages()
                    .iter()
                    .filter(|entry| entry.plugin_id == current.plugin_id)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let is_active_source = page.as_ref().is_some_and(|current| {
            self.shell.read(cx).active_source().plugin_id() == Some(current.plugin_id.as_str())
        });
        let title = page.as_ref().map_or_else(
            || "插件".to_owned(),
            |page| {
                if is_active_source {
                    page.title.clone()
                } else {
                    page.plugin_name.clone()
                }
            },
        );
        let subtitle = page.as_ref().and_then(|page| {
            if is_active_source {
                None
            } else {
                (page.title != page.plugin_name && sibling_pages.len() <= 1)
                    .then(|| page.title.clone())
            }
        });
        let customize_plugin = page.as_ref().map(|entry| entry.plugin_id.clone());

        let mut body = div()
            .w_full()
            .max_w(px(theme::CONTENT_MAX_W))
            .mx_auto()
            .px(px(theme::PAGE_PAD))
            .pt(px(if theme::is_plain() {
                theme::GAP_LG
            } else {
                theme::GAP_XL
            }))
            .pb(px(theme::GAP_XL * 1.5))
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD));

        body = body.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(theme::FONT_TITLE + 4.0))
                                .font_weight(FontWeight::EXTRA_BOLD)
                                .text_color(theme::text())
                                .child(title),
                        )
                        .when_some(subtitle, |col, subtitle| {
                            col.child(
                                div()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_muted())
                                    .child(subtitle),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .when_some(customize_plugin, |row, plugin_id| {
                            let shell = self.shell.clone();
                            row.child(
                                div()
                                    .id("plugin-page-customize")
                                    .flex_none()
                                    .h(px(30.))
                                    .px(px(theme::GAP_MD))
                                    .rounded(px(theme::radius_sm()))
                                    .border_1()
                                    .border_color(theme::border())
                                    .bg(theme::elevated())
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .cursor_pointer()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_muted())
                                    .hover(|style| {
                                        style.bg(theme::hover()).text_color(theme::text())
                                    })
                                    .on_click(move |_, _, cx| {
                                        shell.update(cx, |shell, cx| {
                                            shell.open_plugin_settings(Some(plugin_id.clone()), cx);
                                        });
                                    })
                                    .child(icon_inherit(Glyph::Settings, 13.))
                                    .child("插件设置"),
                            )
                        })
                        .child(
                            div()
                                .id("plugin-page-refresh")
                                .flex_none()
                                .h(px(30.))
                                .px(px(theme::GAP_MD))
                                .rounded(px(theme::radius_sm()))
                                .border_1()
                                .border_color(theme::border())
                                .bg(theme::elevated())
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .cursor_pointer()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                                .on_click(cx.listener(|this, _, _, cx| this.reload(cx)))
                                .child(icon_inherit(Glyph::Refresh, 13.))
                                .child("刷新"),
                        ),
                ),
        );

        if sibling_pages.len() > 1 && !is_active_source {
            let current_page_id = page
                .as_ref()
                .map(|current| current.page_id.as_str())
                .unwrap_or_default();
            let mut tabs = div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(theme::GAP_SM));
            for (index, entry) in sibling_pages.into_iter().enumerate() {
                let active = entry.page_id == current_page_id;
                let shell = self.shell.clone();
                let target = entry.clone();
                tabs = tabs.child(
                    div()
                        .id(("plugin-subpage-tab", index))
                        .h(px(30.))
                        .px(px(theme::GAP_MD))
                        .rounded(px(theme::radius_sm()))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(theme::FONT_CAPTION))
                        .font_weight(if active {
                            theme::WEIGHT_BUTTON
                        } else {
                            FontWeight::NORMAL
                        })
                        .bg(if active {
                            theme::accent()
                        } else {
                            theme::elevated()
                        })
                        .text_color(if active {
                            theme::text_on_accent()
                        } else {
                            theme::text()
                        })
                        .when(!active, |tab| {
                            tab.border_1()
                                .border_color(theme::border())
                                .hover(|style| style.bg(theme::hover()))
                        })
                        .on_click(move |_, _, cx| {
                            shell
                                .update(cx, |shell, cx| shell.open_plugin_page(target.clone(), cx));
                        })
                        .child(entry.title),
                );
            }
            body = body.child(tabs);
        }

        if let Some(error) = &self.error {
            body = body.child(banner(error.clone(), BannerTone::Error));
        } else if self.loading {
            body = body.child(
                div()
                    .py(px(theme::GAP_XL))
                    .text_color(theme::text_muted())
                    .child("正在读取插件页面…"),
            );
        } else if self.blocks.is_empty() {
            body = body.child(
                div()
                    .py(px(theme::GAP_XL))
                    .text_color(theme::text_muted())
                    .child("插件没有返回任何内容。"),
            );
        } else {
            let blocks = Arc::clone(&self.blocks);
            let plugin_id = page
                .as_ref()
                .map_or_else(String::new, |entry| entry.plugin_id.clone());
            let mut index = 0;
            while index < blocks.len() {
                if matches!(blocks[index], Block::Button { .. }) {
                    // 连续的按钮块横向排列（窄窗口下自动换行），避免纵向堆叠占据多余高度。
                    let mut row = div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(theme::GAP_SM));
                    while let Some(Block::Button {
                        label,
                        action_id,
                        primary,
                    }) = blocks.get(index)
                    {
                        row = row.child(Self::render_button(
                            index, &plugin_id, label, action_id, *primary, cx,
                        ));
                        index += 1;
                    }
                    body = body.child(row);
                    continue;
                }
                body = body.child(self.render_block(index, &blocks[index], cx));
                index += 1;
            }
        }

        let scroll_view = div()
            .id("plugin-page-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(body);

        div()
            .relative()
            .size_full()
            .child(scroll_view)
            .child(crate::common::scroll::scrollbar(
                &self.scroll,
                "plugin-page-scrollbar",
            ))
            .into_any_element()
    }
}
