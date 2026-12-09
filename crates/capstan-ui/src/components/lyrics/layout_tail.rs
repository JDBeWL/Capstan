use super::*;

impl LyricsView {
    pub(super) fn lyrics_tools(
        &self,
        has_romaji: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut tools = div().flex().items_center().gap(px(theme::GAP_SM));
        if self.manual_offset.is_some() {
            // 手动浏览中。给一个明确的出口，否则只能靠点歌词行（会跳转）或拖进度条回去。
            tools = tools.child(
                crate::common::button::button_shell(
                    "lyrics-follow-now",
                    crate::common::button::ButtonKind::Secondary,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.resume_follow();
                    cx.notify();
                }))
                .child("回到当前"),
            );
        }
        if has_romaji {
            let settings = self.settings.clone();
            tools = tools.child(
                crate::common::button::button_shell(
                    "lyrics-romaji-toggle",
                    if self.show_romaji {
                        crate::common::button::ButtonKind::Secondary
                    } else {
                        crate::common::button::ButtonKind::Ghost
                    },
                )
                .on_click(move |_, _, cx| {
                    settings.update(cx, |settings, cx| {
                        let show = !settings.lyrics_show_romaji();
                        settings.set_lyrics_show_romaji(show, cx);
                    });
                })
                .child(if self.show_romaji {
                    "罗马音 · 开"
                } else {
                    "罗马音"
                }),
            );
        }
        let picker = self.lyric_picker.clone();
        let playback = self.playback.clone();
        let settings = self.settings.clone();
        let lyrics_entity = self.lyrics_entity.clone();
        let shell = self.shell.clone();
        tools = tools
            .child(
                crate::common::button::button_shell(
                    "lyrics-search",
                    crate::common::button::ButtonKind::Ghost,
                )
                .on_click({
                    let picker = picker.clone();
                    move |_, window, cx| {
                        if let Some(track) = playback.read(cx).current().cloned() {
                            let settings = settings.read(cx).settings();
                            picker.update(cx, |picker, cx| {
                                picker.open(track, settings, window, cx);
                            });
                        }
                    }
                })
                .child(icon_inherit(Glyph::Search, 13.))
                .child("搜索歌词"),
            )
            .child(
                crate::common::button::IconButton::new("lyrics-close", Glyph::Cross)
                    .label("关闭歌词")
                    .box_size(30.)
                    .glyph_size(14.)
                    .on_click(move |_, _, cx| {
                        close_lyrics_or_picker(&shell, &picker, &lyrics_entity, cx);
                    })
                    .hover_progress(window, cx)
                    .render(),
            );
        tools
    }

    pub(super) fn retry_lyrics(&mut self, cx: &mut Context<Self>) {
        self.lyrics_entity.update(cx, LyricsEntity::retry);
    }

    pub(super) fn search_lyrics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(track) = self.playback.read(cx).current().cloned() {
            let settings = self.settings.read(cx).settings();
            self.lyric_picker.update(cx, |picker, cx| {
                picker.open(track, settings, window, cx);
            });
        }
    }
}

pub(crate) fn close_lyrics_or_picker(
    shell: &Entity<ShellEntity>,
    picker: &Entity<LyricPicker>,
    lyrics_entity: &Entity<LyricsEntity>,
    cx: &mut App,
) {
    if lyrics_entity.read(cx).is_applying() {
        return;
    }
    if picker.read(cx).is_open() {
        picker.update(cx, LyricPicker::close);
    } else {
        shell.update(cx, ShellEntity::toggle_lyrics);
    }
}

pub(super) fn notice_with_actions(notice: Div, actions: Vec<AnyElement>) -> Div {
    notice.child(
        div()
            .flex()
            .flex_wrap()
            .justify_center()
            .gap(px(theme::GAP_SM))
            .children(actions),
    )
}

impl Render for LyricsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (track, display, duration, mixing, playing, raw_mix) = {
            let playback = self.playback.read(cx);
            (
                playback.current().cloned(),
                // 混音前半段标题仍属退场曲，与耳朵里听到的多数派一致。
                playback.display_track().cloned(),
                playback.duration(),
                playback.is_mixing(),
                playback.is_playing(),
                playback.mix_progress(),
            )
        };
        // 平滑后的混音进度。三阶段几何、标题交接与歌词预览都以它为同一根时间轴。
        let mix_p = self.advance_mix(mixing, raw_mix, playing);
        // 连续几何需逐帧绘制。固定间隔定时器无法覆盖 120/144 Hz，会重复使用上一帧。
        // 每帧请求下一次绘制，使动画节奏与显示器刷新率一致。
        if (mixing && playing) || self.scroll.is_animating() {
            let view = self.frame_tick.clone();
            // 当前句是独立缓存的兄弟视图，偏移每帧都在变，不同步通知它就会停在旧位置。
            let active = self.active_row.clone();
            window.on_next_frame(move |_, cx| {
                view.update(cx, |_, cx| cx.notify()).ok();
                active.update(cx, |_, cx| cx.notify());
            });
        }
        let info_seq = self.meta.key(display.as_ref().map(|t| t.id));
        let (avail_w, single_budget) = {
            let shell = self.shell.read(cx);
            let panel_docked = shell.right_panel().is_some() && !shell.right_panel_overlays();
            let panel = if panel_docked {
                theme::RIGHT_PANEL_W
            } else {
                0.0
            };
            // 歌词遮罩覆盖顶栏与侧栏，横向可用宽度仅扣除停靠中的右面板。
            let avail = (shell.width() - panel).max(0.0);
            let single = text_budget(shell.width(), 0.0, panel_docked);
            (avail, single)
        };
        let split = avail_w >= SPLIT_MIN_W;
        let avail_h =
            (f32::from(window.viewport_size().height) - theme::TOP_BAR_H - theme::BOTTOM_BAR_H)
                .max(320.0);
        let stage = split_stage_metrics(avail_w, avail_h);
        let budget = if split {
            split_budget(avail_w, stage)
        } else {
            single_budget
        };

        self.split = split;
        self.budget = budget;
        // 高度必须先建好再算偏移。首帧或改宽时，偏移若取旧高度表，滚动会先跳一下再回正。
        let ready = match &self.state {
            Loaded::Ready(lyrics) => Some(Rc::clone(lyrics)),
            _ => None,
        };
        if let Some(lyrics) = &ready
            && self.ensure_heights(lyrics, budget, self.base)
        {
            // 宽度或歌词变了，旧偏移对应的是另一套像素坐标，直接吸附不补间。
            self.scroll_snap = true;
        }

        let anchor = self.active.unwrap_or(0);
        let offset = active_center_from_top(&self.heights, anchor);
        if let Some(manual) = self.manual_offset {
            // 手动浏览期间不做补间，也不跟着换行跑；画面停在用户放下的位置。
            // 改字号、改宽之后高度表会换一套，旧偏移要重新夹一次，否则会停在内容外面。
            let (min, max) = scroll_bounds(&self.heights);
            let manual = manual.clamp(min, max);
            self.manual_offset = Some(manual);
            self.scroll.jump_to(manual);
            self.scroll_snap = false;
        } else if self.scroll_snap {
            self.scroll.jump_to(offset);
            self.scroll_snap = false;
        } else {
            self.scroll.animate_to(offset);
        }
        self.shown_offset = self.scroll.value();
        // 滚动缓动由节拍器推进；本帧若刚起一段缓动，就在这里把任务拉起来。
        self.ensure_sweep_clock(cx);

        let has_romaji = self.lyrics().is_some_and(has_romaji);
        let tools = self.lyrics_tools(has_romaji, window, cx);
        let reduce = cx.reduce_motion();
        let closing = !self.shell.read(cx).shows_lyrics();
        // 滚轮浏览歌词，滚轮向上看更早的句子。手动滚过之后暂停跟随播放，
        // 否则每换一行画面都会被拽回当前句，根本看不了前后文。
        let wheel = cx.listener(|this, event: &ScrollEvent, _window, cx| {
            let delta = match event.delta {
                ScrollDelta::Pixels(delta) => f32::from(delta.y),
                ScrollDelta::Lines(delta) => delta.y * WHEEL_LINE_HEIGHT,
            };
            if delta == 0.0 || this.heights.is_empty() {
                return;
            }
            let (min, max) = scroll_bounds(&this.heights);
            let from = this.manual_offset.unwrap_or(this.shown_offset);
            let next = (from - delta).clamp(min, max);
            if this.manual_offset != Some(next) {
                this.manual_offset = Some(next);
                // 每次滚轮都把保质期重新起算，手一直没停就是还在读。
                this.manual_at = Some(Instant::now());
                // 当前句挂在兄弟视图上，手动滚动是瞬时的，要单独通知它跟到新位置。
                this.refresh_active_row(cx);
                cx.notify();
            }
        });
        let body = match (&self.state, track.as_ref()) {
            (Loaded::Ready(lyrics), Some(_)) => {
                self.lyrics_body(lyrics, closing, self.lyrics_preview(mixing), wheel)
            }
            (Loaded::Loading, _) => notice(
                "Loading",
                "正在加载歌词",
                Some("加载完成后将自动显示".to_owned()),
                true,
                reduce,
            )
            .into_any_element(),
            (_, None) | (Loaded::Idle, _) => notice(
                "Idle",
                "暂无播放曲目",
                Some("播放曲目后将显示歌词".to_owned()),
                false,
                reduce,
            )
            .into_any_element(),
            (Loaded::Missing, Some(_)) => notice_with_actions(
                notice("No Lyrics", "暂无歌词", None, false, reduce),
                vec![
                    crate::common::button::text_button(
                        "lyrics-retry",
                        "重试",
                        crate::common::button::ButtonKind::Secondary,
                        cx.listener(|this, _, _, cx| this.retry_lyrics(cx)),
                    )
                    .into_any_element(),
                    crate::common::button::text_button(
                        "lyrics-missing-search",
                        "搜索歌词",
                        crate::common::button::ButtonKind::Primary,
                        cx.listener(|this, _, window, cx| this.search_lyrics(window, cx)),
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
            (Loaded::Failed(message), Some(_)) => notice_with_actions(
                notice(
                    "Lyrics Error",
                    "歌词加载失败",
                    Some(message.clone()),
                    false,
                    reduce,
                ),
                vec![
                    crate::common::button::text_button(
                        "lyrics-failed-retry",
                        "重试",
                        crate::common::button::ButtonKind::Secondary,
                        cx.listener(|this, _, _, cx| this.retry_lyrics(cx)),
                    )
                    .into_any_element(),
                    crate::common::button::text_button(
                        "lyrics-failed-search",
                        "搜索歌词",
                        crate::common::button::ButtonKind::Primary,
                        cx.listener(|this, _, window, cx| this.search_lyrics(window, cx)),
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
        };

        let origin_cell = Rc::clone(&self.overlay_origin);
        let capture_origin = move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
            origin_cell.set(Some(bounds.origin));
        };

        let inner: AnyElement = if split {
            let left_pane = self.split_left_pane(
                track.as_ref(),
                display.as_ref(),
                duration,
                stage.left_w,
                stage.cover_px,
                reduce,
                mix_p,
                mixing,
                info_seq,
                cx,
            );
            let tools = tools;

            let lyrics_col = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .py(px(theme::GAP_XL))
                .child(body);
            let lyrics_col = if reduce {
                lyrics_col.into_any_element()
            } else {
                crate::common::anim::swap_fade(
                    "lyrics-stage",
                    self.swap.track_seq(),
                    320,
                    false,
                    lyrics_col,
                )
            };

            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .pt(px(theme::TOP_BAR_H))
                .child(
                    div()
                        .size_full()
                        .max_w(px(theme::CONTENT_MAX_W))
                        .mx_auto()
                        .px(px(stage.pad_x))
                        .py(px(24.))
                        .flex()
                        .items_center()
                        .gap(px(stage.gap))
                        .child(left_pane)
                        .child(lyrics_col),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(theme::TOP_BAR_H + 10.0))
                        .right(px(24.))
                        .child(tools),
                )
                .into_any_element()
        } else {
            let head = header(
                display.as_ref(),
                duration,
                budget >= 640.0,
                tools,
                self.origin.as_ref(),
                &self.library,
                &self.shell,
                &self.toast,
                self.plugin_host.as_ref(),
            );
            let head = if reduce {
                head.into_any_element()
            } else {
                drop_in("lyrics-head", 0, 8.0, head).into_any_element()
            };
            let body = div()
                .flex_1()
                .min_h_0()
                .flex()
                .py(px(theme::GAP_XL))
                .child(body);
            let body = if reduce {
                body.into_any_element()
            } else {
                crate::common::anim::swap_fade(
                    "lyrics-stage",
                    self.swap.track_seq(),
                    320,
                    false,
                    body,
                )
            };
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .px(px(theme::GAP_XL))
                .pt(px(theme::TOP_BAR_H + theme::GAP_MD))
                .pb(px(theme::GAP_LG))
                .child(head)
                .child(body)
                .into_any_element()
        };

        div()
            .id("lyrics-overlay")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme::bg())
            .when(!theme::is_industrial(), |el| {
                el.child(div().absolute().inset_0().bg(linear_gradient(
                    180.0,
                    linear_color_stop(theme::active_row_bg().opacity(0.45), 0.0),
                    linear_color_stop(theme::transparent(), 1.0),
                )))
            })
            .child(
                canvas(capture_origin, |_bounds, _state, _window, _cx| {})
                    .absolute()
                    .size_full(),
            )
            .child(crate::common::ornament::page_backdrop())
            .child(inner)
            .with_animation(
                "lyrics-overlay-in",
                Animation::new(Duration::from_millis(200)).with_easing(theme::ease_std()),
                Styled::opacity,
            )
    }
}
