//! 插件声明式页面的块渲染，涵盖文本、按钮、二维码、图片与卡片行。

use super::*;

impl PluginPageView {
    pub(super) fn render_block(
        &mut self,
        index: usize,
        block: &Block,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let plugin_id = self
            .current(cx)
            .map_or_else(String::new, |page| page.plugin_id);
        match block {
            Block::Heading { text, level } => {
                let font_size = if *level <= 1 {
                    theme::FONT_TITLE + 2.0
                } else {
                    theme::FONT_TITLE
                };
                div()
                    .pt(px(theme::GAP_MD))
                    .text_size(px(font_size))
                    .font_weight(theme::WEIGHT_TITLE)
                    .text_color(theme::text())
                    .child(text.clone())
                    .into_any_element()
            }
            Block::Paragraph { text } => div()
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text_muted())
                .child(text.clone())
                .into_any_element(),
            Block::Banner { text, tone } => banner(text.clone(), *tone),
            Block::SearchBar { .. } => div()
                .id(("plugin-search", index))
                .w_full()
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(theme::SEARCH_H))
                        .px(px(theme::GAP_MD))
                        .rounded(px(theme::radius_md()))
                        .bg(theme::elevated())
                        .border_1()
                        .border_color(theme::border())
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(icon_inherit(Glyph::Search, 15.))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.search_input)
                                    .appearance(false)
                                    .cleanable(true),
                            ),
                        ),
                )
                .child(
                    div()
                        .id(("plugin-search-go", index))
                        .flex_none()
                        .h(px(theme::SEARCH_H))
                        .px(px(theme::GAP_LG))
                        .rounded(px(theme::radius_md()))
                        .bg(theme::accent())
                        .text_color(theme::text_on_accent())
                        .text_size(px(theme::FONT_CAPTION))
                        .font_weight(theme::WEIGHT_BUTTON)
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .hover(|style| style.opacity(0.88))
                        .on_click(cx.listener(|this, _, _, cx| this.submit_search(cx)))
                        .child("搜索"),
                )
                .into_any_element(),
            Block::Button {
                label,
                action_id,
                primary,
            } => div()
                .w_full()
                .flex()
                .items_center()
                .child(Self::render_button(
                    index, &plugin_id, label, action_id, *primary, cx,
                ))
                .into_any_element(),
            Block::TrackTable { items } => self.track_table(index, &plugin_id, items, cx),
            Block::HeroRow { cards } => self.hero_cards_row(index, &plugin_id, cards, cx),
            Block::QuickGrid { cards } => self.quick_cards_row(index, &plugin_id, cards, cx),
            Block::Shelf { title, cards } => {
                if title.starts_with("hero:") {
                    self.hero_cards_row(index, &plugin_id, cards, cx)
                } else if title.starts_with("quick:") {
                    self.quick_cards_row(index, &plugin_id, cards, cx)
                } else {
                    let mut row = div().w_full().flex().flex_col().gap(px(theme::GAP_MD));
                    if !title.trim().is_empty() {
                        row = row.child(
                            div()
                                .pt(px(theme::GAP_SM))
                                .text_size(px(theme::FONT_TITLE))
                                .font_weight(theme::WEIGHT_TITLE)
                                .text_color(theme::text())
                                .child(title.clone()),
                        );
                    }
                    row = row.child(self.card_row(index + 1, &plugin_id, cards, cx));
                    row.into_any_element()
                }
            }
            Block::CardGrid { cards } => self.card_row(index, &plugin_id, cards, cx),
            Block::Tabs { tabs } => {
                let mut row = div().flex().flex_wrap().gap(px(theme::GAP_XS));
                for (tab_idx, tab) in tabs.iter().enumerate() {
                    let tab_plugin = plugin_id.clone();
                    let tab_id = tab.id.clone();
                    let tab_label = tab.label.clone();
                    let selected = tab.selected;
                    row = row.child(
                        div()
                            .id(ElementId::NamedInteger(
                                SharedString::from(format!("plugin-tab-{index}")),
                                tab_idx as u64,
                            ))
                            .px(px(theme::GAP_MD))
                            .py(px(theme::GAP_XS))
                            .rounded(px(theme::radius_sm()))
                            .text_size(px(theme::FONT_CAPTION))
                            .cursor_pointer()
                            .border_1()
                            .border_color(if selected {
                                theme::accent()
                            } else {
                                theme::border()
                            })
                            .when(selected, |el| {
                                el.bg(theme::accent()).text_color(theme::text_on_accent())
                            })
                            .when(!selected, |el| {
                                el.bg(theme::elevated())
                                    .text_color(theme::text_muted())
                                    .hover(|style| {
                                        style.bg(theme::hover()).text_color(theme::text())
                                    })
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.action(
                                    tab_plugin.clone(),
                                    tab_id.clone(),
                                    tab_label.clone(),
                                    cx,
                                );
                            }))
                            .child(tab.label.clone()),
                    );
                }
                row.into_any_element()
            }
            Block::QrCode {
                data,
                caption,
                poll_interval_ms,
            } => self.render_qr_block(index, data, caption.as_deref(), *poll_interval_ms, cx),
            Block::Image {
                bytes,
                alt,
                poll_interval_ms,
                ..
            } => self.render_image_block(bytes, alt.as_deref(), *poll_interval_ms, cx),
        }
    }

    fn render_qr_block(
        &mut self,
        index: usize,
        data: &str,
        caption: Option<&str>,
        poll_interval_ms: Option<u32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let qr = self.cached_qr(data, cx);
        let copy_data = data.to_owned();
        let mut card = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::GAP_SM))
            .p(px(theme::GAP_LG))
            .rounded(px(theme::radius_md()))
            .bg(theme::elevated())
            .border_1()
            .border_color(theme::border())
            .child(
                div()
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(theme::WEIGHT_SUBTITLE)
                    .text_color(theme::text())
                    .child(caption.unwrap_or("请使用对应 App 扫码登录").to_owned()),
            );

        if let Some((image, _px)) = qr {
            card = card.child(
                div()
                    .p(px(8.))
                    .rounded(px(theme::radius_sm()))
                    .bg(rgb(0xFFFFFF))
                    .border_1()
                    .border_color(theme::border())
                    .child(
                        img(ImageSource::Render(image))
                            .size(px(QR_DISPLAY_PX))
                            .object_fit(ObjectFit::Contain),
                    ),
            );
        } else {
            card = card.child(
                div()
                    .p(px(theme::GAP_MD))
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(if data.is_empty() {
                        "二维码内容为空".to_owned()
                    } else {
                        format!("二维码内容超出编码容量：{data}")
                    }),
            );
        }

        if let Some(ms) = poll_interval_ms {
            let clamped = u64::from(ms).clamp(MIN_POLL_MS, MAX_POLL_MS);
            let secs = (clamped as f64 / 1000.0).max(0.5);
            card = card.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_faint())
                    .child(format!("等待扫码确认 · 每 {secs:.1} 秒自动刷新状态")),
            );
        }

        if !copy_data.is_empty() {
            card = card.child(
                div()
                    .id(("plugin-qr-copy", index))
                    .px(px(theme::GAP_MD))
                    .py(px(theme::GAP_XS))
                    .rounded(px(theme::radius_sm()))
                    .border_1()
                    .border_color(theme::border())
                    .cursor_pointer()
                    .text_size(px(theme::FONT_MICRO))
                    .text_color(theme::text_muted())
                    .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_data.clone()));
                        this.toast.update(cx, |toast, cx| {
                            toast.show_plain("已复制二维码链接", cx);
                        });
                    }))
                    .child("复制扫码链接"),
            );
        }

        card.into_any_element()
    }

    pub(super) fn render_button(
        index: usize,
        plugin_id: &str,
        label: &str,
        action_id: &str,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let action_id = action_id.to_owned();
        let plugin_id = plugin_id.to_owned();
        div()
            .id(("plugin-button", index))
            .flex_none()
            .h(px(34.))
            .rounded(px(theme::radius_md()))
            .px(px(theme::GAP_LG))
            .flex()
            .items_center()
            .gap(px(theme::GAP_XS))
            .cursor_pointer()
            .text_size(px(theme::FONT_CAPTION))
            .font_weight(theme::WEIGHT_BUTTON)
            .bg(if primary {
                theme::accent()
            } else {
                theme::elevated()
            })
            .border_1()
            .border_color(if primary {
                theme::accent()
            } else {
                theme::border()
            })
            .text_color(if primary {
                theme::text_on_accent()
            } else {
                theme::text()
            })
            .hover(|style| style.opacity(0.88))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.action(plugin_id.clone(), action_id.clone(), String::new(), cx);
            }))
            .child(label.to_owned())
            .into_any_element()
    }

    fn render_image_block(
        &mut self,
        bytes: &[u8],
        alt: Option<&str>,
        poll_interval_ms: Option<u32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let decoded = self.cached_image(bytes, cx);
        let mut card = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::GAP_SM))
            .p(px(theme::GAP_MD))
            .rounded(px(theme::radius_md()))
            .bg(theme::elevated())
            .border_1()
            .border_color(theme::border());

        if let Some((image, w, h)) = decoded {
            let max_w = 320.0f32;
            let max_h = 240.0f32;
            let scale = (max_w / w as f32).min(max_h / h as f32).min(1.0);
            let draw_w = (w as f32 * scale).max(48.0);
            let draw_h = (h as f32 * scale).max(48.0);
            card = card.child(
                img(ImageSource::Render(image))
                    .w(px(draw_w))
                    .h(px(draw_h))
                    .rounded(px(theme::radius_sm()))
                    .object_fit(ObjectFit::Contain),
            );
        } else {
            card = card.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(alt.map_or_else(
                        || format!("无法解码插件图像（{} 字节）", bytes.len()),
                        str::to_owned,
                    )),
            );
        }

        if let Some(caption) = alt {
            card = card.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(caption.to_owned()),
            );
        }
        if let Some(ms) = poll_interval_ms {
            let clamped = u64::from(ms).clamp(MIN_POLL_MS, MAX_POLL_MS);
            let secs = (clamped as f64 / 1000.0).max(0.5);
            card = card.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_faint())
                    .child(format!("每 {secs:.1} 秒自动刷新")),
            );
        }
        card.into_any_element()
    }

    /// 首页双列 Hero 大卡（例如「每日推荐」「今天从《…》听起」），左侧大标题与药丸播放按钮，右侧展示封面。
    fn hero_cards_row(
        &self,
        index: usize,
        plugin_id: &str,
        cards: &[Card],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div().w_full().flex().flex_wrap().gap(px(theme::GAP_MD));
        for (card_index, card) in cards.iter().enumerate() {
            let open_plugin = plugin_id.to_owned();
            let open_card = card.clone();
            let open_action = card
                .action_id
                .clone()
                .unwrap_or_else(|| "open_card".to_owned());
            let play_plugin = plugin_id.to_owned();
            let play_id = card.id.clone();
            let cover = remote_cover_thumb(
                &self.covers,
                Some(plugin_id),
                card.cover_url.as_deref(),
                104.0,
                theme::radius_md(),
                Glyph::Music,
                cx,
            );
            let card_el = div()
                .id(ElementId::NamedInteger(
                    SharedString::from(format!("plugin-hero-{index}")),
                    card_index as u64,
                ))
                .flex_1()
                .min_w(px(300.))
                .h(px(148.))
                .px(px(theme::GAP_XL))
                .py(px(theme::GAP_LG))
                .rounded(px(theme::radius_lg()))
                .bg(theme::elevated())
                .border_1()
                .border_color(theme::border())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_LG))
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(kind) = native_detail_kind(&open_action) {
                        this.open_card_detail(&open_plugin, &open_card, kind, cx);
                    } else {
                        this.action(
                            open_plugin.clone(),
                            open_action.clone(),
                            open_card.id.clone(),
                            cx,
                        );
                    }
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(theme::FONT_TITLE + 4.0))
                                        .font_weight(theme::WEIGHT_TITLE)
                                        .text_color(theme::text())
                                        .child(card.title.clone()),
                                )
                                .when_some(card.subtitle.clone(), |col, subtitle| {
                                    col.child(
                                        div()
                                            .truncate()
                                            .text_size(px(theme::FONT_CAPTION))
                                            .text_color(theme::text_muted())
                                            .child(subtitle),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .id(ElementId::NamedInteger(
                                    SharedString::from(format!("plugin-hero-play-{index}")),
                                    card_index as u64,
                                ))
                                .relative()
                                .w(px(86.))
                                .h(px(32.))
                                .rounded(px(theme::radius_pill()))
                                .bg(theme::accent())
                                .text_color(theme::text_on_accent())
                                .text_size(px(theme::FONT_CAPTION))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(5.))
                                .cursor_pointer()
                                .hover(|style| style.opacity(0.9))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.play_collection(play_plugin.clone(), &play_id, cx);
                                }))
                                .child(icon_inherit(Glyph::Play, 12.))
                                .child("播放")
                                .when(theme::is_industrial(), |el| {
                                    el.child(crate::common::ornament::cut_br(
                                        theme::CUT_SM,
                                        theme::elevated(),
                                    ))
                                }),
                        ),
                )
                .child(cover);
            row = row.child(card_el);
        }
        row.into_any_element()
    }

    /// 首页三列快捷横卡（如「我喜欢的音乐」「推荐电台」「最近常听」），右侧带圆形播放键。
    fn quick_cards_row(
        &self,
        index: usize,
        plugin_id: &str,
        cards: &[Card],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div().w_full().flex().flex_wrap().gap(px(theme::GAP_MD));
        for (card_index, card) in cards.iter().enumerate() {
            let open_plugin = plugin_id.to_owned();
            let open_card = card.clone();
            let open_action = card
                .action_id
                .clone()
                .unwrap_or_else(|| "open_card".to_owned());
            let play_plugin = plugin_id.to_owned();
            let play_id = card.id.clone();
            let cover = remote_cover_thumb(
                &self.covers,
                Some(plugin_id),
                card.cover_url.as_deref(),
                48.0,
                theme::radius_sm(),
                Glyph::Music,
                cx,
            );
            let card_el = div()
                .id(ElementId::NamedInteger(
                    SharedString::from(format!("plugin-quick-{index}")),
                    card_index as u64,
                ))
                .flex_1()
                .min_w(px(210.))
                .h(px(68.))
                .px(px(theme::GAP_MD))
                .rounded(px(theme::radius_md()))
                .bg(theme::elevated())
                .border_1()
                .border_color(theme::border())
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(kind) = native_detail_kind(&open_action) {
                        this.open_card_detail(&open_plugin, &open_card, kind, cx);
                    } else {
                        this.action(
                            open_plugin.clone(),
                            open_action.clone(),
                            open_card.id.clone(),
                            cx,
                        );
                    }
                }))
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
                                .truncate()
                                .text_size(px(theme::FONT_BODY))
                                .font_weight(theme::WEIGHT_SUBTITLE)
                                .text_color(theme::text())
                                .child(card.title.clone()),
                        )
                        .when_some(card.subtitle.clone(), |col, subtitle| {
                            col.child(
                                div()
                                    .truncate()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_muted())
                                    .child(subtitle),
                            )
                        }),
                )
                .child(
                    div()
                        .id(ElementId::NamedInteger(
                            SharedString::from(format!("plugin-quick-play-{index}")),
                            card_index as u64,
                        ))
                        .flex_none()
                        .size(px(30.))
                        .rounded(px(theme::radius_pill()))
                        .bg(theme::bg())
                        .border_1()
                        .border_color(theme::border())
                        .text_color(theme::text())
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|style| {
                            style
                                .bg(theme::accent())
                                .border_color(theme::accent())
                                .text_color(theme::text_on_accent())
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.play_collection(play_plugin.clone(), &play_id, cx);
                        }))
                        .child(icon_inherit(Glyph::Play, 11.)),
                );
            row = row.child(card_el);
        }
        row.into_any_element()
    }

    fn card_row(
        &self,
        index: usize,
        plugin_id: &str,
        cards: &[Card],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let content_w = (self.shell.read(cx).center_width().min(theme::CONTENT_MAX_W)
            - theme::PAGE_PAD * 2.0)
            .max(180.0);
        let gap = theme::GAP_MD;
        let cols = ((content_w + gap) / (180.0 + gap)).floor().max(2.0) as usize;
        let card_w =
            ((content_w - gap * (cols.saturating_sub(1) as f32)) / (cols as f32)).max(120.0);
        let cover_h = (card_w - 8.0).max(112.0);

        let mut grid = div().w_full().flex().flex_col().gap(px(gap));
        for (row_idx, chunk) in cards.chunks(cols).enumerate() {
            let mut row = div().w_full().flex().gap(px(gap));
            for (col_idx, card) in chunk.iter().enumerate() {
                let card_index = row_idx * cols + col_idx;
                let plugin_id = plugin_id.to_owned();
                let open_card = card.clone();
                let action_id = card
                    .action_id
                    .clone()
                    .unwrap_or_else(|| "open_card".to_owned());
                let cover = remote_cover_fill(
                    &self.covers,
                    Some(plugin_id.as_str()),
                    card.cover_url.as_deref(),
                    cover_h,
                    theme::radius_md(),
                    Glyph::Album,
                    cx,
                );
                let item = div()
                    .id(ElementId::NamedInteger(
                        SharedString::from(format!("plugin-card-{index}")),
                        card_index as u64,
                    ))
                    .flex_1()
                    .min_w_0()
                    .p(px(4.))
                    .rounded(px(theme::radius_md()))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(kind) = native_detail_kind(&action_id) {
                            this.open_card_detail(&plugin_id, &open_card, kind, cx);
                        } else {
                            this.action(
                                plugin_id.clone(),
                                action_id.clone(),
                                open_card.id.clone(),
                                cx,
                            );
                        }
                    }))
                    .child(cover)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::FONT_BODY))
                            .font_weight(theme::WEIGHT_SUBTITLE)
                            .text_color(theme::text())
                            .child(card.title.clone()),
                    )
                    .when_some(card.subtitle.clone(), |item, subtitle| {
                        item.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child(subtitle),
                        )
                    });
                row = row.child(item);
            }
            for _ in chunk.len()..cols {
                row = row.child(div().flex_1().min_w_0());
            }
            grid = grid.child(row);
        }
        grid.into_any_element()
    }
}
