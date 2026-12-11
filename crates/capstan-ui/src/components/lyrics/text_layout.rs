use std::ops::Range;

use super::*;

/// GPUI 的换行结果同时用于槽位高度和文字绘制。
pub(super) struct LyricText {
    lines: Vec<WrappedLine>,
    pub(super) width: Pixels,
    pub(super) height: Pixels,
    pub(super) line_height: Pixels,
}

impl LyricText {
    fn new(text: &str, style: &TextStyle, column: Pixels, system: &WindowTextSystem) -> Rc<Self> {
        let font_size = style.font_size.to_pixels(px(1.));
        let line_height = px(line_box(f32::from(font_size)));
        let lines = match system.shape_text(
            text.into(),
            font_size,
            &[style.to_run(text.len())],
            Some(column),
            None,
        ) {
            Ok(lines) => lines.into_vec(),
            Err(error) => {
                log::warn!("歌词排版失败：{error}");
                Vec::new()
            }
        };
        let width = lines
            .iter()
            .map(|line| line.width())
            .fold(px(0.), Pixels::max);
        let height = lines.iter().map(|line| line.size(line_height).height).sum();
        Rc::new(Self {
            lines,
            width,
            height,
            line_height,
        })
    }

    pub(super) fn paint(
        &self,
        bounds: Bounds<Pixels>,
        align: TextAlign,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut origin = bounds.origin;
        for line in &self.lines {
            line.paint(origin, self.line_height, align, Some(bounds), window, cx)
                .ok();
            origin.y += line.size(self.line_height).height;
        }
    }

    pub(super) fn element(self: &Rc<Self>, align: TextAlign) -> AnyElement {
        let text = Rc::clone(self);
        canvas(
            |_, _, _| {},
            move |bounds, (), window, cx| text.paint(bounds, align, window, cx),
        )
        .flex_none()
        .w(self.width)
        .h(self.height)
        .into_any_element()
    }

    /// 按视觉行返回可见宽度，超宽词块的扫光可依次扫过每一行。
    pub(super) fn visual_widths(&self) -> impl Iterator<Item = Pixels> + '_ {
        self.lines.iter().flat_map(move |line| {
            let mut start = px(0.);
            line.wrap_boundaries()
                .iter()
                .map(|boundary| {
                    line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix]
                        .position
                        .x
                })
                .chain(std::iter::once(line.unwrapped_layout.width))
                .map(move |end| {
                    let width = (end - start).clamp(px(0.), self.width);
                    start = end;
                    width
                })
        })
    }
}

pub(super) enum LyricOriginal {
    Text(Rc<LyricText>),
    Karaoke(KaraokeLayout),
}

pub(super) struct KaraokeLayout {
    pub(super) words: Vec<Rc<LyricText>>,
    pub(super) rows: Vec<Range<usize>>,
}

fn pack_words(widths: impl IntoIterator<Item = Pixels>, column: Pixels) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut row_start = 0;
    let mut used = px(0.);
    let mut end = 0;
    for (index, width) in widths.into_iter().enumerate() {
        if index > row_start && used + width > column {
            rows.push(row_start..index);
            row_start = index;
            used = px(0.);
        }
        used += width;
        end = index + 1;
    }
    if row_start < end {
        rows.push(row_start..end);
    }
    rows
}

pub(super) struct LyricRowLayout {
    pub(super) original: LyricOriginal,
    pub(super) translation: Option<Rc<LyricText>>,
    pub(super) romaji: Option<Rc<LyricText>>,
    pub(super) height: f32,
}

impl LyricRowLayout {
    pub(super) fn new(
        line: &LyricLine,
        active: bool,
        budget: f32,
        base: f32,
        show_romaji: bool,
        system: &WindowTextSystem,
    ) -> Self {
        let column = px(text_column(budget));
        let size = if active { base } else { idle_size(base) };
        let font = theme::ui_font();
        let mut style = TextStyle {
            font_family: font.family,
            font_features: font.features,
            font_fallbacks: font.fallbacks,
            font_style: font.style,
            font_weight: if active {
                theme::WEIGHT_TITLE
            } else {
                theme::WEIGHT_TRACK
            },
            font_size: px(size).into(),
            color: theme::text().into(),
            ..Default::default()
        };
        let (original, original_height) = if active && !line.words.is_empty() {
            let words = line
                .words
                .iter()
                .map(|word| LyricText::new(&word.text, &style, column, system))
                .collect::<Vec<_>>();
            let rows = pack_words(
                words.iter().map(|word| {
                    if word.height > word.line_height {
                        column
                    } else {
                        word.width
                    }
                }),
                column,
            );
            let height = rows
                .iter()
                .filter_map(|row| words[row.clone()].iter().map(|word| word.height).max())
                .sum();
            (
                LyricOriginal::Karaoke(KaraokeLayout { words, rows }),
                height,
            )
        } else {
            let text = LyricText::new(&line.text, &style, column, system);
            let height = text.height;
            (LyricOriginal::Text(text), height)
        };
        style.font_weight = theme::WEIGHT_TRACK;
        style.font_size = px(translation_size(size)).into();
        style.color = theme::text_muted().into();
        let translation = secondary_text(&translation_rows(line), &style, column, system);
        style.color = theme::text_faint().into();
        let romaji = secondary_text(&romaji_rows(line, show_romaji), &style, column, system);
        let secondary_height: Pixels = translation
            .iter()
            .chain(&romaji)
            .map(|text| text.height)
            .sum();
        let height = f32::from(original_height + secondary_height) + 2.0 * PILL_PAD_Y + ROW_GAP;
        Self {
            original,
            translation,
            romaji,
            height,
        }
    }
}

fn secondary_text(
    rows: &[&str],
    style: &TextStyle,
    column: Pixels,
    system: &WindowTextSystem,
) -> Option<Rc<LyricText>> {
    (!rows.is_empty()).then(|| LyricText::new(&rows.join("\n"), style, column, system))
}

#[cfg(test)]
mod tests {
    use super::pack_words;
    use crate::platform::px;

    #[test]
    fn timed_words_pack_using_each_words_width() {
        assert_eq!(pack_words([px(51.); 3], px(100.)), [0..1, 1..2, 2..3]);
        assert_eq!(pack_words([px(50.); 3], px(100.)), [0..2, 2..3]);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_lyric_layout_reuses_wrapped_text_and_timed_geometry() {
        use std::sync::Arc;
        use std::time::Duration;

        use capstan_core::{LyricLine, LyricWord};

        use super::{LyricOriginal, LyricRowLayout};
        use crate::components::lyrics::{PILL_PAD_Y, ROW_GAP};
        use crate::platform::{TextSystem, WindowTextSystem};
        use crate::settings::LyricSize;
        use crate::theme::GAP_LG;

        let platform = gpui_platform::current_platform(false);
        let system = WindowTextSystem::new(Arc::new(TextSystem::new(platform.text_system())));
        let line = LyricLine {
            start: Duration::ZERO,
            end: Duration::from_secs(4),
            text: "I follow the shoreline until morning 我沿着海岸一直走到天亮".to_owned(),
            translation: Some("The first translation\n \nSecond translation".to_owned()),
            romaji: Some("ichi ni san".to_owned()),
            words: vec![],
        };
        let huge = LyricSize::Huge.base();
        let wide = LyricRowLayout::new(&line, true, 2000.0, huge, false, &system);
        let narrow = LyricRowLayout::new(&line, true, 180.0, huge, false, &system);
        let narrow_small =
            LyricRowLayout::new(&line, true, 180.0, LyricSize::Small.base(), false, &system);
        let LyricOriginal::Text(original) = &narrow.original else {
            panic!("expected ordinary text");
        };
        assert!(original.height > original.line_height);
        assert!(narrow.height > wide.height);
        assert!(narrow.height > narrow_small.height);
        assert_eq!(wide.translation.as_ref().unwrap().lines.len(), 2);
        let with_romaji = LyricRowLayout::new(&line, true, 180.0, huge, true, &system);
        assert_eq!(
            with_romaji.height - narrow.height,
            f32::from(with_romaji.romaji.as_ref().unwrap().height)
        );
        assert_eq!(
            narrow.height,
            f32::from(original.height + narrow.translation.as_ref().unwrap().height)
                + 2.0 * PILL_PAD_Y
                + ROW_GAP
        );

        let mut timed = line;
        timed.translation = None;
        let word = LyricWord {
            start: Duration::ZERO,
            end: Duration::from_secs(1),
            text: "morning ".to_owned(),
        };
        timed.words = vec![word.clone(), word.clone(), word];
        let wide_timed = LyricRowLayout::new(&timed, true, 2000.0, huge, false, &system);
        let LyricOriginal::Karaoke(wide_karaoke) = &wide_timed.original else {
            panic!("expected timed text");
        };
        assert!(wide_karaoke.words[0].width > px(0.));
        let column = f32::from(wide_karaoke.words[0].width) * 1.6;
        let budget = column + 2.0 * GAP_LG;
        let packed = LyricRowLayout::new(&timed, true, budget, huge, false, &system);
        let LyricOriginal::Karaoke(packed_karaoke) = &packed.original else {
            panic!("expected timed text");
        };
        assert_eq!(packed_karaoke.rows, [0..1, 1..2, 2..3]);
        assert_eq!(
            packed.height,
            f32::from(packed_karaoke.words[0].line_height) * 3.0 + 2.0 * PILL_PAD_Y + ROW_GAP
        );

        timed.words[1].text = "abcdefghijklmnop".repeat(3);
        let packed = LyricRowLayout::new(&timed, true, budget, huge, false, &system);
        let LyricOriginal::Karaoke(packed_karaoke) = &packed.original else {
            panic!("expected timed text");
        };
        assert_eq!(packed_karaoke.rows, [0..1, 1..2, 2..3]);
        let long_word = &packed_karaoke.words[1];
        assert!(long_word.height > long_word.line_height);
        assert_eq!(
            long_word.visual_widths().count() as f32 * f32::from(long_word.line_height),
            f32::from(long_word.height)
        );
        assert_eq!(
            packed.height,
            f32::from(
                packed_karaoke
                    .words
                    .iter()
                    .map(|word| word.height)
                    .sum::<crate::platform::Pixels>()
            ) + 2.0 * PILL_PAD_Y
                + ROW_GAP
        );
    }
}
