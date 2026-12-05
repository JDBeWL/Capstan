//! 组件绘制入口。

use super::*;

impl Render for LyricPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(track) = self.track.clone() else {
            return div().into_any_element();
        };
        let width = f32::from(window.viewport_size().width);
        let narrow = width < NARROW_W;
        let pane = visible_narrow_pane(width, self.narrow_pane).unwrap_or(NarrowPane::Candidates);
        let applying = self.is_applying(cx);
        let candidates = filter_candidates(&self.candidates, &self.providers);

        let mut sources = div().flex().flex_wrap().gap(px(theme::GAP_SM));
        for provider in LyricProvider::all() {
            let selected = self.providers.contains(&provider);
            let source = button_shell(
                SharedString::from(format!("lyric-source-{provider}")),
                if selected {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Ghost
                },
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_provider(provider, cx)))
            // 选中标记是贴着左内缘的一根细竖条，和歌词当前行、侧栏选中项同一套语言。
            // 勾号在这么小的字号上更像数学符号，和整体气质对不上。
            .when(selected, |el| el.child(crate::common::mark::edge(6., 8.)))
            .child(provider.label());
            sources = sources.child(source);
        }
        // 来源与预览页签共用一行：两者都是 `button_shell`，高度天然一致，
        // 右侧歌词列表也能和左侧候选列表从同一高度起排。
        let sources_row = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_MD))
            .when(narrow, Styled::flex_wrap)
            .child(sources)
            .when(!narrow, |row| {
                row.child(preview_tabs_row(self.preview_tab, cx))
            });

        // 宽度按最长的文案定死。两个输入框是 `flex_1`，按钮一宽就吃它们的份额：
        // 文案在「搜索」与「搜索中…」之间切换时，整行输入框会跟着变宽变窄。
        let search_button = button_shell("lyric-picker-search", ButtonKind::Primary)
            .justify_center()
            .min_w(px(SEARCH_BTN_W))
            .child(if matches!(self.pending, Some(PendingRequest::Search(_))) {
                "搜索中…"
            } else {
                "搜索"
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.submit_search(window, cx);
            }));
        let search_row = div()
            .flex()
            // 底部对齐，不靠猜标签行的行高。按钮与输入框同高（`BTN_H`），
            // 之前用固定的 `pt` 去对标签下沿，字号一变就整体上浮几像素。
            .items_end()
            .gap(px(theme::GAP_MD))
            .when(narrow, Styled::flex_wrap)
            .child(input_field("歌名", &self.title_input))
            .child(input_field("歌手", &self.artist_input))
            .child(div().flex_none().child(search_button));

        let mut candidate_rows = div().flex().flex_col().gap(px(theme::GAP_SM));
        for candidate in &candidates {
            let key = CandidateKey::of(candidate);
            let selected = self.selected.as_ref() == Some(&key);
            let mut meta = candidate_metadata_lines(candidate);
            if let Some(duration) = candidate.duration {
                meta.push(format_duration(duration));
            }
            meta.push(format!("匹配 {}%", candidate.score));
            let clicked_candidate = candidate.clone();
            let row = div()
                .id(SharedString::from(format!(
                    "lyric-candidate-{}-{}",
                    candidate.provider, candidate.provider_song_id
                )))
                .tab_index(TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Button)
                .aria_selected(selected)
                .aria_label(format!(
                    "{} · {} · {}",
                    candidate.provider.label(),
                    candidate.title,
                    candidate.artists.join(" / ")
                ))
                .w_full()
                .p(px(theme::GAP_MD))
                .flex()
                .flex_col()
                .gap(px(3.))
                .rounded(px(theme::radius_sm()))
                .border_1()
                .border_color(if selected {
                    theme::accent()
                } else {
                    theme::border()
                })
                .bg(if selected {
                    theme::active_row_bg()
                } else {
                    theme::elevated()
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_candidate(clicked_candidate.clone(), cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(
                            div()
                                .text_size(px(theme::FONT_TAG))
                                .text_color(theme::text_muted())
                                .child(candidate.provider.label()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme::text())
                                .font_weight(theme::WEIGHT_BUTTON)
                                .child(candidate.title.clone()),
                        ),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child(candidate.artists.join(" / ")),
                )
                .children(meta.into_iter().map(|text| {
                    div()
                        .text_size(px(theme::FONT_TAG))
                        .text_color(theme::text_faint())
                        .child(text)
                }));
            candidate_rows = candidate_rows.child(row);
        }
        if candidates.is_empty() && self.search_error.is_none() {
            // 搜索期间也要留这一行。空着的话候选区高度会掉下去，整个弹窗先缩后涨，
            // 搜完才撑开一次才符合预期。文案随状态换，占位高度不变。
            let message = if matches!(self.pending, Some(PendingRequest::Search(_))) {
                "正在搜索…"
            } else if self.candidates.is_empty() {
                "输入歌名或歌手搜索"
            } else {
                "当前来源无结果"
            };
            candidate_rows = candidate_rows.child(
                div()
                    .p(px(theme::GAP_XL))
                    .text_align(TextAlign::Center)
                    .text_color(theme::text_muted())
                    .child(message),
            );
        }
        if let Some(error) = &self.search_error {
            candidate_rows = candidate_rows.child(
                div()
                    .p(px(theme::GAP_MD))
                    .text_color(theme::like_accent())
                    .child(error.clone()),
            );
        }
        for (provider, error) in &self.errors {
            let message = error_message(error);
            let provider = *provider;
            candidate_rows = candidate_rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .text_size(px(theme::FONT_CAPTION))
                    .child(
                        div()
                            .flex_1()
                            .text_color(theme::like_accent())
                            .child(format!("{}：{message}", provider.label())),
                    )
                    .child(text_button(
                        SharedString::from(format!("lyric-retry-{provider}")),
                        "重试",
                        ButtonKind::Ghost,
                        cx.listener(move |this, _, window, cx| this.submit_search(window, cx)),
                    )),
            );
        }
        let candidate_panel = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(format!("候选 · {}", candidates.len())),
            )
            .child(scroll_pane(
                &self.candidate_scroll,
                "lyric-candidate-scroll",
                candidate_rows.into_any_element(),
            ));

        let preview_body: AnyElement = if let Some(error) = &self.preview_error {
            div()
                .m(px(theme::GAP_LG))
                .text_color(theme::like_accent())
                .child(error.clone())
                .into_any_element()
        } else if let Some(document) = &self.preview {
            match self.preview_tab {
                PreviewTab::Effect => {
                    let mut lines = div().flex().flex_col().gap(px(theme::GAP_SM));
                    for line in &document.lyrics.lines {
                        let mut words = div().flex().flex_wrap().gap(px(2.));
                        for word in &line.words {
                            words = words.child(
                                div()
                                    .px(px(2.))
                                    .rounded(px(theme::radius_sm()))
                                    .bg(theme::active_row_bg())
                                    .flex()
                                    .flex_col()
                                    .child(word.text.clone())
                                    .child(
                                        div()
                                            .text_size(px(theme::FONT_TAG))
                                            .text_color(theme::text_faint())
                                            .child(format!(
                                                "{}–{} ms",
                                                word.start.as_millis(),
                                                word.end.as_millis()
                                            )),
                                    ),
                            );
                        }
                        lines = lines.child(
                            div()
                                .p(px(theme::GAP_SM))
                                .rounded(px(theme::radius_sm()))
                                .bg(theme::elevated())
                                .child(
                                    div()
                                        .text_size(px(theme::FONT_TAG))
                                        .text_color(theme::text_faint())
                                        .child(format_duration(line.start)),
                                )
                                .child(if line.words.is_empty() {
                                    div().child(line.text.clone())
                                } else {
                                    div().child(words)
                                })
                                .when(line.romaji.is_some(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(theme::FONT_CAPTION))
                                            .text_color(theme::text_faint())
                                            .child(line.romaji.clone().unwrap_or_default()),
                                    )
                                })
                                .when(line.translation.is_some(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(theme::FONT_CAPTION))
                                            .text_color(theme::text_muted())
                                            .child(line.translation.clone().unwrap_or_default()),
                                    )
                                }),
                        );
                    }
                    lines.into_any_element()
                }
                PreviewTab::Lrc => raw_preview(&document.lrc_preview),
                PreviewTab::Ass => raw_preview(&document.ass_preview),
            }
        } else if matches!(self.pending, Some(PendingRequest::Preview(_))) {
            empty_preview("正在读取候选歌词…")
        } else {
            empty_preview("选择候选查看预览")
        };
        let preview_panel = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_SM))
            .when(narrow, |panel| {
                panel.child(preview_tabs_row(self.preview_tab, cx))
            })
            .when_some(self.preview.as_ref(), |panel, document| {
                panel.child(
                    div()
                        .flex()
                        .gap(px(theme::GAP_MD))
                        .text_size(px(theme::FONT_TAG))
                        .text_color(theme::text_faint())
                        .child(match document.source_format {
                            SourceFormat::Lrc => "LRC",
                            SourceFormat::Qrc => "QRC",
                            SourceFormat::Yrc => "YRC",
                            SourceFormat::Krc => "KRC",
                            SourceFormat::Ass => "ASS",
                        })
                        .when(document.has_word_timing, |el| el.child("逐字"))
                        .when(document.has_translation, |el| el.child("翻译"))
                        .child(romaji_coverage(document)),
                )
            })
            .child(scroll_pane(
                &self.preview_scroll,
                "lyric-preview-scroll",
                preview_body,
            ));

        let content: AnyElement = if narrow {
            let mut tabs = div().flex().gap(px(theme::GAP_SM));
            for (id, label, value) in [
                ("lyric-pane-candidates", "候选", NarrowPane::Candidates),
                ("lyric-pane-preview", "预览", NarrowPane::Preview),
            ] {
                let active = pane == value;
                tabs = tabs.child(tab(id, label, active).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.narrow_pane = value;
                        cx.notify();
                    },
                )));
            }
            div()
                .flex()
                .flex_col()
                .min_h_0()
                .flex_1()
                .gap(px(theme::GAP_SM))
                .child(tabs)
                .child(match pane {
                    NarrowPane::Candidates => candidate_panel.into_any_element(),
                    NarrowPane::Preview => preview_panel.into_any_element(),
                })
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .gap(px(theme::GAP_LG))
                .child(candidate_panel)
                .child(preview_panel)
                .into_any_element()
        };

        let save_temporary = text_button(
            "lyric-save-temporary",
            "仅临时",
            if self.save_to_disk {
                ButtonKind::Ghost
            } else {
                ButtonKind::Secondary
            },
            cx.listener(|this, _, _, cx| {
                if !this.is_applying(cx) && this.replace_path.is_none() {
                    this.save_to_disk = false;
                    cx.notify();
                }
            }),
        );
        let save_disk = text_button(
            "lyric-save-disk",
            "写入硬盘",
            if self.save_to_disk {
                ButtonKind::Secondary
            } else {
                ButtonKind::Ghost
            },
            cx.listener(|this, _, _, cx| {
                if !this.is_applying(cx) && this.replace_path.is_none() {
                    this.save_to_disk = true;
                    cx.notify();
                }
            }),
        );
        let can_apply = self.preview.is_some() && self.selected.is_some() && !applying;
        let apply = text_button(
            "lyric-picker-apply",
            if applying {
                "正在保存…"
            } else {
                "应用歌词"
            },
            ButtonKind::Primary,
            cx.listener(|this, _, _, cx| this.apply_selected(None, cx)),
        );
        let mut footer = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_MD))
            .child(
                div()
                    .flex()
                    .gap(px(theme::GAP_SM))
                    .child(save_temporary)
                    .child(save_disk),
            )
            .child(
                div()
                    .flex()
                    .gap(px(theme::GAP_SM))
                    .when(can_apply, |el| el.child(apply))
                    .child(text_button(
                        "lyric-picker-cancel",
                        "取消",
                        ButtonKind::Ghost,
                        cx.listener(|this, _, _, cx| this.close(cx)),
                    )),
            );
        if let Some(path) = &self.replace_path {
            footer = footer.child(
                div()
                    .w_full()
                    .p(px(theme::GAP_MD))
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::active_row_bg())
                    .flex()
                    .flex_col()
                    .gap(px(theme::GAP_SM))
                    .child(
                        div()
                            .text_color(theme::text())
                            .child("已有侧文件，要替换它吗？"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .child(path.display().to_string()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(theme::GAP_SM))
                            .child(text_button(
                                "lyric-confirm-replace",
                                "备份并替换",
                                ButtonKind::Primary,
                                cx.listener(|this, _, _, cx| {
                                    this.apply_selected(Some(ReplaceMode::Backup), cx);
                                }),
                            ))
                            // 旧侧文件不要了就直接覆盖。不可回退，所以不设成主按钮。
                            .child(text_button(
                                "lyric-confirm-overwrite",
                                "直接替换（不备份）",
                                ButtonKind::Secondary,
                                cx.listener(|this, _, _, cx| {
                                    this.apply_selected(Some(ReplaceMode::Overwrite), cx);
                                }),
                            ))
                            .child(text_button(
                                "lyric-cancel-replace",
                                "保留原文件",
                                ButtonKind::Ghost,
                                cx.listener(|this, _, _, cx| {
                                    this.replace_path = None;
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }
        if let Some(error) = &self.apply_error {
            footer = footer.child(
                div()
                    .w_full()
                    .text_color(theme::like_accent())
                    .child(error.clone()),
            );
        }

        div()
            .id("lyric-picker-backdrop")
            .absolute()
            .inset_0()
            .bg(theme::scrim())
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.))
            .occlude()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close(cx);
                }
            }))
            .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
            .child(
                div()
                    .id("lyric-picker-dialog")
                    .w(px(1100.))
                    .max_w_full()
                    .max_h(px(
                        (f32::from(window.viewport_size().height) - 48.0).max(280.0)
                    ))
                    .bg(theme::panel())
                    .border_1()
                    .border_color(theme::border())
                    .p(px(theme::GAP_LG))
                    .flex()
                    .flex_col()
                    .gap(px(theme::GAP_MD))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(theme::GAP_MD))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(crate::common::section::eyebrow(
                                        "Lyric Picker / 手动选择",
                                    ))
                                    .child(
                                        div().truncate().font_weight(theme::WEIGHT_TITLE).child(
                                            format!(
                                                "{} · {}",
                                                track.title,
                                                track.artist.as_deref().unwrap_or("未知艺术家")
                                            ),
                                        ),
                                    ),
                            )
                            .child(
                                crate::common::button::IconButton::new(
                                    "lyric-picker-close",
                                    Glyph::Cross,
                                )
                                .label("关闭歌词选择")
                                .enabled(!applying)
                                .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                                .hover_progress(window, cx)
                                .render(),
                            ),
                    )
                    .child(search_row)
                    .child(sources_row)
                    .child(content)
                    .child(footer),
            )
            .into_any_element()
    }
}

fn preview_tabs_row(current: PreviewTab, cx: &mut Context<LyricPicker>) -> Div {
    let mut row = div().flex().gap(px(theme::GAP_SM));
    for (id, label, value) in [
        ("lyric-preview-effect", "效果", PreviewTab::Effect),
        ("lyric-preview-lrc", "LRC", PreviewTab::Lrc),
        ("lyric-preview-ass", "ASS", PreviewTab::Ass),
    ] {
        let active = current == value;
        row = row.child(
            tab(id, label, active).on_click(cx.listener(move |this, _, _, cx| {
                this.preview_tab = value;
                cx.notify();
            })),
        );
    }
    row
}

fn raw_preview(text: &str) -> AnyElement {
    div()
        .m(px(theme::GAP_MD))
        .font(Font {
            family: "monospace".into(),
            ..theme::field_font()
        })
        .text_size(px(theme::FONT_CAPTION))
        .line_height(px(theme::FONT_BODY * 1.5))
        .text_color(theme::text_muted())
        .children(
            text.lines()
                .map(|line| div().h(px(theme::FONT_BODY * 1.5)).child(line.to_owned())),
        )
        .into_any_element()
}
