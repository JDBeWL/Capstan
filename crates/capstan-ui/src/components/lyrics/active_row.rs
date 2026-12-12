use super::*;

impl LyricsView {
    /// 绘制左栏封面舞台与曲目信息。
    /// `current` 为音频层当前曲，`display` 为展示曲目；混音期封面按进度交接，文字过半换题。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn split_left_pane(
        &mut self,
        current: Option<&Track>,
        display: Option<&Track>,
        duration: Duration,
        left_w: f32,
        cover_px: f32,
        reduce: bool,
        mix_p: f32,
        mixing: bool,
        info_seq: u64,
        cx: &mut App,
    ) -> AnyElement {
        let prev_track = self.playback.read(cx).previous_track().cloned();

        let mut next_image = None;
        let mut pending = false;
        let mut placeholder =
            crate::common::cover::monogram(Some('♪'), cover_px, theme::radius_lg());
        if let Some(t) = current {
            let state = crate::common::cover::cover_state_for_track(&self.covers, t, cover_px, cx);
            let initial = crate::common::cover::initial_of(&t.title);
            match state {
                crate::common::cover::Cover::Ready(image) => {
                    next_image = Some(image);
                    placeholder =
                        crate::common::cover::monogram(initial, cover_px, theme::radius_lg());
                }
                crate::common::cover::Cover::Missing => {
                    placeholder =
                        crate::common::cover::monogram(initial, cover_px, theme::radius_lg());
                }
                crate::common::cover::Cover::Pending => {
                    pending = true;
                    placeholder = crate::common::cover::skeleton(cover_px, theme::radius_lg())
                        .into_any_element();
                }
            }
        }
        self.shown_cover.clone_from(&next_image);

        let prev_cover = prev_track.as_ref().and_then(|t| {
            let covers = self.covers.read(cx);
            covers
                .ready(t.id, cover_px)
                .or_else(|| covers.fallback_ready(t.id, cover_px))
        });
        // 缺少任一封面时退回单张，避免并排布局出现空位。
        let pair_images = match (&prev_cover, &next_image) {
            (Some(prev), Some(next)) if mixing => Some((Arc::clone(prev), Arc::clone(next))),
            _ => None,
        };
        // 双碟回到单张时直接落位，避免后曲已放大后再次淡入。
        let left_dual = self.was_dual && pair_images.is_none();
        if left_dual {
            self.swap.adopt_shown();
        }
        self.was_dual = pair_images.is_some();
        let cover_el = if mixing {
            // 混音期单张位显示退场曲，双张布局由其分裂形成。
            match prev_cover.as_ref().or(next_image.as_ref()) {
                Some(image) => img(ImageSource::Render(Arc::clone(image)))
                    .size_full()
                    .rounded(px(theme::radius_lg()))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => placeholder,
            }
        } else {
            crate::common::anim::cover_crossfade(
                "lyrics-cover",
                &mut self.swap,
                next_image,
                placeholder,
                pending,
                theme::radius_lg(),
                reduce,
            )
        };

        let title = display.map_or("未在播放".to_owned(), |t| t.title.clone());
        let artist_raw = display.and_then(|t| t.artist.clone());
        let liked = display.is_some_and(|t| self.library.read(cx).is_liked(cx, t.id));
        let track_id = display.map(|t| t.id);

        let like_lib = self.library.clone();
        let heart = div()
            .id("lyrics-split-like")
            .flex_none()
            .size(px(34.))
            .rounded(px(theme::radius_sm()))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_color(if liked {
                theme::like_accent()
            } else {
                theme::text_muted()
            })
            .hover(|s| s.bg(theme::hover()))
            .on_click(move |_, _, cx| {
                if let Some(id) = track_id {
                    like_lib.update(cx, |library, cx| {
                        library.toggle_like(id, cx);
                    });
                }
            })
            .child(icon_inherit(
                if liked {
                    Glyph::HeartFilled
                } else {
                    Glyph::Heart
                },
                18.,
            ));

        let artist_el: AnyElement = navigable_artist_field(
            "lyrics-split-artist",
            display,
            artist_raw.as_deref(),
            &self.library,
            &self.shell,
            &self.toast,
            self.plugin_host.as_ref(),
        )
        .text_size(px(theme::FONT_SUBTITLE))
        .text_color(theme::text_muted())
        .into_any_element();

        // 分栏时以专辑名补足底栏元信息；无专辑也保留等高占位，避免换题时封面位移。
        let album_row = div()
            .h(px(theme::FONT_CAPTION * 1.5))
            .flex()
            .items_center()
            .min_w_0();
        let album_el: AnyElement = match display
            .and_then(|t| t.album.clone())
            .filter(|album| !album.trim().is_empty())
        {
            Some(album) => {
                let nav_lib = self.library.clone();
                let nav_shell = self.shell.clone();
                let nav_toast = self.toast.clone();
                let nav_host = self.plugin_host.clone();
                let nav_track = display.cloned();
                let album_label = album.clone();
                album_row
                    .child(
                        div()
                            .id("lyrics-split-album")
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_faint())
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme::text()))
                            .on_click(move |_, _, cx| {
                                nav_shell.update(cx, ShellEntity::close_lyrics);
                                crate::components::plugin_page::open_track_album(
                                    nav_track.as_ref(),
                                    &album,
                                    nav_host.clone(),
                                    &nav_shell,
                                    &nav_lib,
                                    Some(&nav_toast),
                                    cx,
                                );
                            })
                            .child(album_label),
                    )
                    .into_any_element()
            }
            None => album_row.into_any_element(),
        };

        let has_track = display.is_some();

        let info = div()
            .w(px(cover_px))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .id("lyrics-split-title")
                            .flex_1()
                            .min_w_0()
                            // 标题保持单行，避免信息块增高后挤压封面位置。
                            .truncate()
                            .text_size(px(22.))
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .text_color(theme::text())
                            .tooltip(crate::common::tooltip::builder(title.clone()))
                            .child(title),
                    )
                    .when(has_track, |row| row.child(heart)),
            )
            .when(theme::is_industrial(), |col| {
                col.child(
                    div()
                        .w(px(120.))
                        .my(px(2.))
                        .child(crate::common::ornament::tri_strip()),
                )
            })
            .child(artist_el)
            .child(album_el)
            .child(meta_compact(display, duration))
            .child(
                div()
                    .h(px(theme::FONT_CAPTION * 1.5))
                    .flex()
                    .items_center()
                    .when_some(self.origin.as_ref(), |row, origin| {
                        row.child(
                            div()
                                .px(px(theme::GAP_XS))
                                .rounded(px(theme::radius_sm()))
                                .bg(theme::tag_bg())
                                .text_size(px(theme::FONT_TAG))
                                .text_color(theme::tag_fg())
                                .child(format!("歌词 · {origin}")),
                        )
                    }),
            );
        // 序号在混音过半时推进，驱动标题在同一进度点换题。
        let info = crate::common::anim::track_swap(
            "lyrics-info",
            info_seq,
            self.swap.dir(),
            crate::common::anim::SwapMotion {
                duration_ms: 220,
                delay_ms: 0,
                offset: 8.0,
            },
            reduce,
            info,
        );

        // 暂停时冻结混音进度与音柱动画，避免界面仍显示为正在出声。
        let capsule_live = mixing && self.playback.read(cx).is_playing();
        let level = self.mix_capsule.level(capsule_live, 200);
        // 减动态时取消余辉渐变，仅在余辉窗口内满亮。
        let capsule_level = if reduce {
            f32::from(level > 0.0)
        } else {
            level
        };
        let capsule_visible = capsule_level > 0.0;
        let (prev_bpm, cur_bpm) = {
            let analysis = self.analysis.read(cx);
            (
                prev_track
                    .as_ref()
                    .and_then(|t| analysis.get(t.id))
                    .map(|a| a.bpm),
                current.and_then(|t| analysis.get(t.id)).map(|a| a.bpm),
            )
        };

        let mix_info = crate::common::anim::MixInfo {
            prev: prev_track.as_ref().map_or("上一首", |t| t.title.as_str()),
            next: current.map_or("未在播放", |t| t.title.as_str()),
            prev_bpm,
            next_bpm: cur_bpm,
        };
        let mut cover_stack = div().relative().size(px(cover_px));
        if capsule_visible {
            cover_stack = cover_stack.child(crate::common::anim::mix_halo(
                mix_p,
                theme::radius_lg(),
                reduce,
                capsule_live,
            ));
        }

        // 胶囊的固定落点，右半格的底边再收 6px。全是整数，整段过渡都不变。
        let pair_side = ((cover_px - PAIR_GAP) / 2.0).floor();
        let pair_y = ((cover_px - pair_side) / 2.0).floor();
        let pair_bottom = (cover_px - pair_y - pair_side).max(0.0) + 6.0;

        let dual = pair_images.map(|(prev, next)| (prev, next, dual_cover_layout(cover_px, mix_p)));
        // 双碟图像将被移入元素树，先保留当前帧的编排状态。
        let paired = dual.is_some();

        // 胶囊透明度由编排阶段值与混音余辉共同决定。
        // 单张阶段沿用离开双碟时的值，避免收尾再次点亮。
        let stage = capsule_stage(
            dual.as_ref().map(|(_, _, frames)| frames.capsule),
            reduce,
            mixing,
            self.capsule_stage,
        );
        if mixing || paired {
            self.capsule_stage = stage;
        }
        let capsule_alpha = stage * capsule_level;
        // 离开双碟后的余辉沿用原落点，避免移动到底角时闪烁。
        let (capsule_right, capsule_bottom) = if paired || left_dual {
            (6.0, pair_bottom)
        } else {
            (12.0, 12.0)
        };

        match dual {
            // 混音进度驱动封面分裂、交接与后曲接管。
            Some((prev_image, next_image, frames)) if !reduce => {
                // 圆角随封面尺寸变化，放大至整张时恢复常规圆角。
                let frame_el = |image: Arc<RenderImage>, frame: CoverFrame| {
                    let radius = lerp(
                        theme::radius_md(),
                        theme::radius_lg(),
                        (frame.size / cover_px).clamp(0.0, 1.0),
                    );
                    div()
                        .absolute()
                        .left(px(frame.x))
                        .top(px(frame.y))
                        .size(px(frame.size))
                        .rounded(px(radius))
                        .overflow_hidden()
                        .bg(theme::elevated())
                        .shadow(theme::card_shadow())
                        .opacity(frame.opacity)
                        .child(
                            img(ImageSource::Render(image))
                                .size_full()
                                .rounded(px(radius))
                                .object_fit(ObjectFit::Cover),
                        )
                };
                let next_el = frame_el(next_image, frames.next);
                // 先绘制连线，后曲放大后自然遮挡，无需另算透明度。
                if frames.rail > 0.01 {
                    cover_stack = cover_stack.child(mix_rail(cover_px, mix_p, frames.rail));
                }
                // 仅入场与退场阶段封面相交，按阶段调整绘制顺序以保持遮挡关系。
                // 切换顺序时两图恰好不相交，不会显露图层变化。
                let prev_el = frame_el(prev_image, frames.prev);
                cover_stack = if mix_p > HANDOFF_BEGIN {
                    cover_stack.child(prev_el).child(next_el)
                } else {
                    cover_stack.child(next_el).child(prev_el)
                };
            }
            // 减动态时两图静置并排，标题仍在混音过半时换题。
            Some((prev_image, next_image, _)) => {
                let side = ((cover_px - PAIR_GAP) / 2.0).floor();
                let y = ((cover_px - side) / 2.0).floor();
                let still = |image: Arc<RenderImage>, x: f32| {
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .size(px(side))
                        .rounded(px(theme::radius_lg()))
                        .overflow_hidden()
                        .bg(theme::elevated())
                        .shadow(theme::card_shadow())
                        .child(
                            img(ImageSource::Render(image))
                                .size_full()
                                .rounded(px(theme::radius_lg()))
                                .object_fit(ObjectFit::Cover),
                        )
                };
                cover_stack = cover_stack
                    .child(still(prev_image, 0.0))
                    .child(still(next_image, cover_px - side));
            }
            // 非混音或图像不足时使用常规单张。
            None => {
                cover_stack =
                    cover_stack.child(crate::common::cover::playback_frame(cover_el, cover_px));
            }
        }

        // 胶囊固定于舞台整数坐标，仅改变透明度，避免随封面缩放产生字形抖动。
        if capsule_alpha > 0.004 {
            cover_stack = cover_stack.child(
                crate::common::anim::mix_capsule(
                    "lyrics-mix",
                    mix_info,
                    // 并排时胶囊只占半格，窄封面上留不下整句文案。
                    paired && cover_px < 320.0,
                    reduce,
                    capsule_live,
                )
                .absolute()
                .right(px(capsule_right))
                .bottom(px(capsule_bottom))
                .opacity(capsule_alpha),
            );
        }

        div()
            .flex_none()
            .w(px(left_w))
            .flex()
            .flex_col()
            .gap(px(22.))
            .child(cover_stack)
            .child(info)
            .into_any_element()
    }
}

/// 封面下方的规格行，包含无损标签、格式、采样率与时长，无规格时不显示。
pub(super) fn meta_compact(track: Option<&Track>, duration: Duration) -> AnyElement {
    let Some(track) = track else {
        return div().into_any_element();
    };
    let shown = track.duration.unwrap_or(duration);
    let mut parts: Vec<String> = Vec::new();
    if let Some(fmt) = track.format() {
        parts.push(fmt.to_uppercase());
    }
    if let Some(rate) = track.audio.sample_rate {
        parts.push(sample_rate_label(rate));
    }
    if shown > Duration::ZERO {
        parts.push(format_duration(shown));
    }
    let quality = track.quality();
    div()
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .when(quality != Quality::Lossy, |row| {
            row.child(
                div()
                    .flex_none()
                    .px(px(theme::GAP_XS + 2.0))
                    .py(px(1.))
                    .rounded(px((theme::radius_sm() * 0.67).round()))
                    .bg(theme::tag_bg())
                    .text_size(px(theme::FONT_TAG))
                    .font_weight(theme::WEIGHT_BUTTON)
                    .text_color(theme::tag_fg())
                    .child(if quality == Quality::HiRes {
                        "HI-RES"
                    } else {
                        "LOSSLESS"
                    }),
            )
        })
        .child(
            div()
                .font(theme::field_font())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_faint())
                .child(parts.join(" · ")),
        )
        .into_any_element()
}

impl LyricsView {
    /// 按缓存的行高排布歌词，并通过滚动偏移将当前句置于容器中央。
    /// 当前句由兄弟视图绘制，正文仅留等高槽位；`closing` 为真时当前句层已清空，
    /// 改由正文静态绘制，使整屏随遮罩一起淡出。
    pub(super) fn lyrics_body(
        &self,
        lyrics: &Rc<Lyrics>,
        closing: bool,
        preview: f32,
        wheel: impl Fn(&ScrollEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let Some(last_row) = self.row_offsets.len().checked_sub(1) else {
            return div().size_full().into_any_element();
        };
        let anchor = self.active.unwrap_or(0).min(last_row);
        // 手动浏览时，视口附近的歌词仍需清晰。实际播放行继续由独立视图标记。
        let reading = if let Some(offset) = self.manual_offset {
            self.row_offsets.rows_in_band(offset, offset).0
        } else {
            anchor
        };
        let viewport = self.body_rect.get().map(|rect| f32::from(rect.size.height));
        let (view_first, view_last) = self.rows_in_view().unwrap_or((anchor, anchor));
        // 缓动和首帧布局各留几行余量，手动翻页时只排布视口附近。
        let first = view_first.saturating_sub(VISIBLE_ROWS);
        let last = (view_last + VISIBLE_ROWS).min(last_row);
        let above = self.row_offsets.top(first);
        let below = self.row_offsets.top(last_row + 1) - self.row_offsets.top(last + 1);

        let mut column = div()
            .relative()
            .flex()
            .flex_col()
            .when(!self.split, Styled::items_center)
            .when(self.split, Styled::items_start)
            .w_full()
            .min_w_0()
            // 偏移由 `Scroll` 按时间计算，避免动画系统在期间逐帧重绘窗口。
            .top(px(-self.shown_offset))
            .child(div().flex_none().h(px(above)));

        for (offset, line) in lyrics.lines[first..=last].iter().enumerate() {
            let index = first + offset;
            // 为兄弟视图预留等高空位；退场时该视图已清空，改由正文静态绘制。
            if self.active == Some(index) {
                let slot = if let Some(layout) = self.active_layout(index).filter(|_| closing) {
                    // 退场期间冻结在最后一次记录的逐字进度。
                    lyric_row(
                        index,
                        line,
                        layout,
                        true,
                        self.word.filter(|w| *w < line.words.len()),
                        Duration::ZERO,
                        self.split,
                        anchor,
                        &self.playback,
                    )
                    .into_any_element()
                } else {
                    div()
                        .flex_none()
                        .w_full()
                        .h(px(
                            self.row_offsets.top(index + 1) - self.row_offsets.top(index)
                        ))
                        .into_any_element()
                };
                column = column.child(slot);
                continue;
            }
            let layout = &self.idle_layouts[index];
            let visibility = viewport.map_or(1.0, |height| {
                lyric_edge_opacity(
                    self.row_offsets.center(index) - self.shown_offset,
                    layout.height,
                    height,
                )
            });
            if visibility <= 0.01 {
                // 不给完全淡出的句子留下可点击区域。
                column = column.child(div().flex_none().h(px(layout.height)));
                continue;
            }
            column = column.child(
                lyric_row(
                    index,
                    line,
                    layout,
                    false,
                    None,
                    Duration::ZERO,
                    self.split,
                    reading,
                    &self.playback,
                )
                .opacity(visibility),
            );
        }
        column = column.child(div().flex_none().h(px(below)));

        // 记录正文列矩形，供 `ActiveRow` 使用相同区域定位与裁切。
        let body_cell = Rc::clone(&self.body_rect);
        let view = self.frame_tick.clone();
        let capture_body = move |bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut App| {
            let previous = body_cell.replace(Some(bounds));
            // 首次排版和调整窗口高度后，按新视口补画一次边缘。
            if previous.is_none_or(|old| old.size.height != bounds.size.height) {
                window.on_next_frame(move |_, cx| {
                    view.update(cx, |_, cx| cx.notify()).ok();
                });
            }
        };

        div()
            .id("lyrics-scroll")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .on_scroll(wheel)
            // 预览亮度置于内容过渡内部，避免其动画值覆盖外层透明度。
            .opacity(preview)
            .child(
                canvas(capture_body, |_bounds, _state, _window, _cx| {})
                    .absolute()
                    .size_full(),
            )
            // 使用容器中线上的零高锚点，避免依赖溢出盒子的居中语义。
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(relative(0.5))
                    .h(px(0.0))
                    .child(column),
            )
            .into_any_element()
    }
}
