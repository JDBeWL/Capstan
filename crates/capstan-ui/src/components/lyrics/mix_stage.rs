use super::*;

/// 页面顶部，包含眉标、关闭按钮、标题、元信息与分隔线。
#[allow(clippy::too_many_arguments)]
pub(super) fn header(
    track: Option<&Track>,
    duration: Duration,
    wide: bool,
    tools: Div,
    origin: Option<&LyricOrigin>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    toast: &Entity<ToastEntity>,
    plugin_host: Option<&Arc<PluginHostManager>>,
) -> Div {
    let title = track.map_or("未在播放", |track| track.title.as_str());
    let shown_duration = track.and_then(|track| track.duration).unwrap_or(duration);

    div()
        .flex_none()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(crate::common::section::eyebrow("Lyrics"))
                .child(tools),
        )
        .child(
            div()
                .id("lyrics-title")
                .mt(px(theme::GAP_XS))
                .w_full()
                .min_w_0()
                .truncate()
                .text_size(px(theme::FONT_TITLE))
                .font_weight(theme::WEIGHT_TITLE)
                .text_color(theme::text())
                .tooltip(crate::common::tooltip::builder(title.to_owned()))
                .child(title.to_owned()),
        )
        .when(theme::is_industrial(), |col| {
            col.child(
                div()
                    .w(px(120.))
                    .mt(px(theme::GAP_SM))
                    .child(crate::common::ornament::tri_strip()),
            )
        })
        .child(div().mt(px(theme::GAP_XS)).child(meta_row(
            track,
            shown_duration,
            wide,
            origin,
            library,
            shell,
            toast,
            plugin_host,
        )))
        .child(
            div()
                .mt(px(theme::GAP_LG))
                .child(crate::common::section::rule()),
        )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn navigable_artist_field(
    id: &'static str,
    track: Option<&Track>,
    artist: Option<&str>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    toast: &Entity<ToastEntity>,
    plugin_host: Option<&Arc<PluginHostManager>>,
) -> Stateful<Div> {
    let nav_library = library.clone();
    let nav_shell = shell.clone();
    let nav_toast = toast.clone();
    let nav_host = plugin_host.cloned();
    let nav_track = track.cloned();
    div()
        .id(id)
        .min_w_0()
        .flex_shrink(1.0)
        .overflow_hidden()
        .child(crate::components::artist_links::artist_links(
            format!("{id}-links"),
            artist,
            " / ",
            move |name, _, _, cx| {
                nav_shell.update(cx, ShellEntity::close_lyrics);
                crate::components::plugin_page::open_track_artist(
                    nav_track.as_ref(),
                    &name,
                    nav_host.clone(),
                    &nav_shell,
                    &nav_library,
                    Some(&nav_toast),
                    cx,
                );
            },
        ))
}

/// 标题下方的元信息行，可截断文本字段，数值与规格保持单行。
#[allow(clippy::too_many_arguments)]
pub(super) fn meta_row(
    track: Option<&Track>,
    duration: Duration,
    wide: bool,
    origin: Option<&LyricOrigin>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    toast: &Entity<ToastEntity>,
    plugin_host: Option<&Arc<PluginHostManager>>,
) -> Div {
    // 无曲目时不显示艺术家，避免将空状态呈现为某首曲目。
    let Some(track) = track else {
        return div();
    };
    let mut row = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .overflow_hidden();
    let mut first = true;
    if let Some(origin) = origin {
        row = push_field(row, &mut first, origin.to_string(), false);
    }

    let artist = track.artist.as_deref();
    if !first {
        row = row.child(field_separator());
    }
    first = false;
    row = row.child(
        navigable_artist_field(
            "lyrics-meta-artist",
            Some(track),
            artist,
            library,
            shell,
            toast,
            plugin_host,
        )
        .font(theme::field_font())
        .text_size(px(theme::FONT_FIELD_SIZE))
        .text_color(theme::text_faint()),
    );
    if wide && let Some(album) = track.album.clone().filter(|s| !s.trim().is_empty()) {
        if !first {
            row = row.child(field_separator());
        }
        first = false;
        let nav_library = library.clone();
        let nav_shell = shell.clone();
        let nav_toast = toast.clone();
        let nav_host = plugin_host.cloned();
        let nav_track = track.clone();
        let album_label = album.clone();
        row = row.child(
            div()
                .id("lyrics-meta-album")
                .min_w_0()
                .truncate()
                .font(theme::field_font())
                .text_size(px(theme::FONT_FIELD_SIZE))
                .text_color(theme::text_faint())
                .cursor_pointer()
                .hover(|style| style.text_color(theme::text()).underline())
                .on_click(move |_, _, cx| {
                    nav_shell.update(cx, ShellEntity::close_lyrics);
                    crate::components::plugin_page::open_track_album(
                        Some(&nav_track),
                        &album,
                        nav_host.clone(),
                        &nav_shell,
                        &nav_library,
                        Some(&nav_toast),
                        cx,
                    );
                })
                .child(album_label),
        );
    }
    if duration > Duration::ZERO {
        row = push_field(row, &mut first, format_duration(duration), false);
    }
    if let Some(format) = track.format() {
        row = push_field(row, &mut first, format.to_uppercase(), false);
    }
    let audio = track.audio;
    if let Some(rate) = audio.sample_rate {
        row = push_field(row, &mut first, sample_rate_label(rate), false);
    }
    match (audio.bit_depth, audio.bitrate) {
        (Some(bits), _) if wide => {
            row = push_field(row, &mut first, format!("{bits} bit"), false);
        }
        (None, Some(kbps)) if wide => {
            row = push_field(row, &mut first, format!("{kbps} kbps"), false);
        }
        _ => {}
    }

    row
}

pub(super) fn push_field(row: Div, first: &mut bool, text: String, truncate: bool) -> Div {
    let row = if *first {
        row
    } else {
        row.child(field_separator())
    };
    *first = false;
    row.child(field_item(text, truncate))
}

pub(super) fn field_item(text: String, truncate: bool) -> Div {
    let item = div()
        .font(theme::field_font())
        .text_size(px(theme::FONT_FIELD_SIZE))
        .text_color(theme::text_faint());
    let item = if truncate {
        item.min_w_0().truncate()
    } else {
        item.flex_none()
    };
    item.child(text)
}

pub(super) fn field_separator() -> Div {
    div()
        .flex_none()
        .font(theme::field_font())
        .text_size(px(theme::FONT_FIELD_SIZE))
        .text_color(theme::border())
        .child("│")
}

/// 空状态眉标，沿用 [`crate::common::section::eyebrow`] 样式并增大字号。
pub(super) fn notice_eyebrow(text: &'static str) -> Div {
    if theme::is_textured() {
        return div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .flex_none()
                    .w(px(3.))
                    .h(px(12.))
                    .rounded_full()
                    .bg(theme::cyan()),
            )
            .child(
                div()
                    .font(theme::label_font())
                    .text_size(px(NOTICE_EYEBROW))
                    .font_weight(theme::WEIGHT_BUTTON)
                    .text_color(theme::text_faint())
                    .child(SharedString::from(text.to_uppercase())),
            );
    }

    div()
        .flex_none()
        .font(theme::label_font())
        .text_size(px(NOTICE_EYEBROW))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(theme::text_faint())
        .child(SharedString::from(format!("// {}", text.to_uppercase())))
}

/// 居中提示，用于加载中、歌词缺失与未播放状态。
pub(super) fn notice(
    eyebrow: &'static str,
    headline: &'static str,
    detail: Option<String>,
    loading: bool,
    reduce: bool,
) -> Div {
    let mark = if loading {
        div()
            .flex_none()
            .w(px(280.))
            .child(crate::common::anim::unknown_progress_with_motion(reduce))
            .into_any_element()
    } else {
        // 空状态以斜线纹替代边框，尺寸与眉标对齐以保持可见。
        div()
            .relative()
            .flex_none()
            .w(px(240.))
            .h(px(12.))
            .overflow_hidden()
            .child(crate::common::ornament::hatch_fill(
                theme::text().opacity(0.22),
            ))
            .into_any_element()
    };

    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(theme::GAP_MD))
        .child(mark)
        .child(notice_eyebrow(eyebrow))
        .child(
            div()
                .flex_none()
                .text_size(px(theme::FONT_DISPLAY))
                .font_weight(theme::WEIGHT_TITLE)
                .text_color(theme::text())
                .child(headline),
        )
        .when_some(detail, |block, detail| {
            block.child(
                div()
                    .flex_none()
                    .max_w(px(460.))
                    .text_center()
                    .line_height(px(theme::FONT_BODY * 1.6))
                    .text_size(px(theme::FONT_BODY))
                    .text_color(theme::text_muted())
                    .child(detail),
            )
        })
}

/// 可见窗口的上下行数，限制单帧渲染量。
pub(super) const VISIBLE_ROWS: usize = 8;

/// 当前句上下各 `VISIBLE_ROWS` 行的闭区间。没有当前句时从第一行起算。
pub(super) fn visible_window(active: Option<usize>, total: usize) -> (usize, usize) {
    let Some(last_line) = total.checked_sub(1) else {
        return (0, 0);
    };
    let anchor = active.unwrap_or(0).min(last_line);
    (
        anchor.saturating_sub(VISIBLE_ROWS),
        (anchor + VISIBLE_ROWS).min(last_line),
    )
}

/// 计算行顶边相对中线锚点的距离，含滚动偏移。
/// 正文与当前句共用高度表，确保两者定位逐像素一致。
pub(super) fn row_top(heights: &[f32], offset: f32, index: usize) -> f32 {
    heights[..index].iter().sum::<f32>() - offset
}

/// 内容坐标 `band_top..band_bottom` 覆盖到的行范围，闭区间。
/// 偏移始终在内容范围内，所以至少能命中一行；高度表为空时返回 `(0, 0)`。
pub(super) fn rows_in_band(heights: &[f32], band_top: f32, band_bottom: f32) -> (usize, usize) {
    let Some(last_index) = heights.len().checked_sub(1) else {
        return (0, 0);
    };
    let mut first = None;
    let mut last = last_index;
    let mut top = 0.0;
    for (index, height) in heights.iter().enumerate() {
        let bottom = top + height;
        if bottom > band_top && top < band_bottom {
            first.get_or_insert(index);
            last = index;
        }
        top = bottom;
        if top > band_bottom {
            break;
        }
    }
    (first.unwrap_or(last_index), last)
}

/// 手动滚动的可用范围是首行居中到末行居中。再往外没有内容可看。
pub(super) fn scroll_bounds(heights: &[f32]) -> (f32, f32) {
    let Some(last) = heights.last() else {
        return (0.0, 0.0);
    };
    let content: f32 = heights.iter().sum();
    (0.0, (content - last / 2.0).max(0.0))
}

/// 手动浏览是否已经过期。没有计时记录（理论上不会出现）按过期处理，
/// 宁可跟回去，也不要一直卡在一个没人认领的偏移上。
pub(super) fn manual_expired(since: Option<Instant>, now: Instant) -> bool {
    since.is_none_or(|at| now.saturating_duration_since(at) >= MANUAL_HOLD)
}

/// 绘制歌词行。`is_active` 决定字号与逐字上色，否则按普通文本绘制。
#[allow(clippy::too_many_arguments)]
pub(super) fn lyric_row(
    index: usize,
    line: &LyricLine,
    is_active: bool,
    word: Option<usize>,
    position: Duration,
    height: f32,
    budget: f32,
    base: f32,
    split: bool,
    anchor: usize,
    playback: &Entity<PlaybackEntity>,
    show_romaji: bool,
) -> Stateful<Div> {
    let distance = if is_active {
        0
    } else {
        index.abs_diff(anchor).max(1)
    };
    let opacity = match distance {
        0 => 1.0,
        1..=2 => OPACITY_NEAR,
        _ => OPACITY_FAR,
    };
    let size = if is_active { base } else { idle_size(base) };
    let original_box = line_box(size);

    let text_w = text_column(budget);
    let original = if is_active && !line.words.is_empty() {
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .when(!split, Styled::justify_center)
            .when(split, Styled::justify_start)
            .max_w(px(text_w))
            .min_w_0()
            .line_height(px(original_box))
            .text_size(px(size))
            .font_weight(theme::WEIGHT_TITLE)
            .text_color(theme::text())
            .children(word_spans(line, word, position))
    } else {
        div()
            .flex_none()
            .max_w(px(text_w))
            .min_w_0()
            .when(!split, Styled::text_center)
            .when(split, Styled::text_left)
            .line_height(px(original_box))
            .text_size(px(size))
            .font_weight(if is_active {
                theme::WEIGHT_TITLE
            } else {
                theme::WEIGHT_TRACK
            })
            .text_color(theme::text())
            .opacity(opacity)
            .child(wrap_text(&line.text, size, is_active, text_w))
    };

    // 可悬停、可点击的区域就是这块药丸本身。整行铺满正文列，但短句右边的空白不
    // 属于热区；若把空白也算进去，整条横带都会被当成选中。
    let mut pill = div()
        .id(SharedString::from(format!("lyric-pill-{index}")))
        .flex_none()
        .flex()
        .flex_col()
        .when(!split, Styled::items_center)
        .when(split, Styled::items_start)
        .px(px(theme::GAP_LG))
        .py(px(PILL_PAD_Y))
        .rounded(px(theme::radius_lg()))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_click(seek_handler(playback, line.start));

    // 罗马音紧邻原文上方，译文置于原文下方。
    for part in romaji_rows(line, show_romaji) {
        let trans_size = translation_size(size);
        pill = pill.child(
            div()
                .flex_none()
                .max_w(px(text_w))
                .min_w_0()
                .when(!split, Styled::text_center)
                .when(split, Styled::text_left)
                .line_height(px(line_box(trans_size)))
                .opacity(opacity)
                .text_size(px(trans_size))
                .text_color(theme::text_faint())
                .child(wrap_text(part, trans_size, false, text_w)),
        );
    }

    pill = pill.child(original);

    for part in translation_rows(line) {
        let trans_size = translation_size(size);
        let trans_box = line_box(trans_size);
        pill = pill.child(
            div()
                .flex_none()
                .max_w(px(text_w))
                .min_w_0()
                .when(!split, Styled::text_center)
                .when(split, Styled::text_left)
                .line_height(px(trans_box))
                .opacity(opacity)
                .text_size(px(trans_size))
                .text_color(theme::text_muted())
                .child(wrap_text(part, trans_size, false, text_w)),
        );
    }

    // 竖条只表示「唱到这一句」。若非当前行悬停也让它淡入，整条空白带随之变亮，
    // 无法与当前行区分。
    let marker = div()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w(px(if is_active { 3. } else { 2. }))
        .bg(theme::trace())
        .when(!is_active, |bar| bar.opacity(0.0));

    let inner = div()
        .relative()
        .flex()
        .flex_col()
        .when(!split, Styled::items_center)
        .when(split, Styled::items_start)
        // 容器使用完整预算，仅药丸扣除内边距，避免重复扣减导致临界句多折一行。
        .max_w(px(inner_max(budget)))
        .min_w_0()
        .child(pill)
        .when(!theme::is_plain(), |el| el.child(marker));

    div()
        .id(SharedString::from(format!("lyric-{index}")))
        .flex_none()
        .w_full()
        .h(px(height))
        .relative()
        .flex()
        .flex_col()
        .when(!split, Styled::items_center)
        .when(split, Styled::items_start)
        .justify_center()
        .when(!split, Styled::text_center)
        .when(split, Styled::text_left)
        .child(inner)
}

/// 逐字填充期间独立重绘的当前句视图，每帧仅处理一行文字。
/// 作为 `LyricsView` 的兄弟挂载，避免逐帧标脏导致整列歌词重排。
pub struct ActiveRow {
    view: WeakEntity<LyricsView>,
    /// 音频快照值与读取时刻。60 ms 快照需在本视图平滑，正文位置仅在换行时更新。
    pos_anchor: Option<(Duration, Instant)>,
    /// 上一帧是否在播放。暂停→恢复必须换锚，否则会把暂停时长外推进进度。
    was_playing: bool,
}

impl ActiveRow {
    pub(super) fn new(view: WeakEntity<LyricsView>) -> Self {
        Self {
            view,
            pos_anchor: None,
            was_playing: false,
        }
    }

    /// 把 60 ms 一跳的音频快照补成连续时间。两次快照之间按单调时钟外推，
    /// 新快照一到就以它为锚重新对齐，误差不超过一次快照间隔。
    /// 暂停时立即落锚、恢复时重新起算，不能沿用暂停前的锚点。
    pub(super) fn smooth_position(
        &mut self,
        raw: Duration,
        playing: bool,
        duration: Duration,
    ) -> Duration {
        let now = Instant::now();
        if !playing {
            // 暂停时进度就是快照值。顺便把「上一帧在播放」清掉，恢复时强制换锚。
            self.pos_anchor = Some((raw, now));
            self.was_playing = false;
            return raw.min(duration);
        }
        let anchored_at = match self.pos_anchor {
            // 同一份快照才继续外推；快照前进、后退或跳转都以新值为锚重新起算。
            // 暂停后 `was_playing` 为假，恢复时同样会换锚，不会把暂停时长算进进度。
            Some((value, at)) if self.was_playing && raw == value => at,
            _ => {
                self.pos_anchor = Some((raw, now));
                now
            }
        };
        self.was_playing = true;
        let elapsed = now.saturating_duration_since(anchored_at).min(MAX_SMOOTH);
        (raw + elapsed).min(duration)
    }
}

impl Render for ActiveRow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(view) = self.view.upgrade() else {
            return div().into_any_element();
        };
        let view = view.read(cx);
        // 遮罩关闭时独立缓存层不会随外层淡出，需立即清空。
        // 当前句由 `lyrics_body` 静态绘回正文列。
        if !view.shell.read(cx).shows_lyrics() {
            return div().into_any_element();
        }
        let (Some(lyrics), Some(index)) = (view.lyrics(), view.active) else {
            return div().into_any_element();
        };
        let (Some(line), Some(_)) = (lyrics.lines.get(index), view.idle_heights.get(index)) else {
            return div().into_any_element();
        };
        // 按当前行字号与字重直接计算高度，不依赖可能尚未更新的高度表。
        let height = row_height(line, true, view.budget, view.base, view.show_romaji);
        // 正文列的矩形由歌词屏在 prepaint 时写入。首帧尚未写入，不绘制。
        let (Some(origin), Some(body)) = (view.overlay_origin.get(), view.body_rect.get()) else {
            return div().into_any_element();
        };
        // `LyricsView` 仅在换行换字时更新，逐字进度须在本视图按帧计算。
        let (raw, playing, duration, mixing) = {
            let playback = view.playback.read(cx);
            (
                playback.position(),
                playback.is_playing(),
                playback.duration(),
                playback.is_mixing(),
            )
        };
        let position = self.smooth_position(raw, playing, duration);
        let width = f32::from(body.size.width);
        let body_h = f32::from(body.size.height);
        if width <= 0.0 || body_h <= 0.0 {
            return div().into_any_element();
        }

        // 使用与正文相同的锚线；当前行上方均为邻行，可直接使用邻行高度表。
        let top_in_body = body_h / 2.0 + row_top(&view.idle_heights, view.shown_offset, index);

        div()
            .absolute()
            .left(px(f32::from(body.origin.x - origin.x)))
            .top(px(f32::from(body.origin.y - origin.y)))
            .w(px(width))
            .h(px(body_h))
            .overflow_hidden()
            // 与静态列使用相同预览亮度，避免当前句与背景亮度分离。
            .opacity(view.lyrics_preview(mixing))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(top_in_body))
                    .flex()
                    .flex_col()
                    .when(!view.split, Styled::items_center)
                    .when(view.split, Styled::items_start)
                    .child(lyric_row(
                        index,
                        line,
                        true,
                        // 使用平滑位置，避免 10 Hz 的 `view.word` 导致换字滞后。
                        line.word_index(position),
                        position,
                        height,
                        view.budget,
                        view.base,
                        view.split,
                        index,
                        &view.playback,
                        view.show_romaji,
                    )),
            )
            .into_any_element()
    }
}
