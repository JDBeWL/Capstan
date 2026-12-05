use super::*;

pub(super) fn seek_handler(
    playback: &Entity<PlaybackEntity>,
    start: Duration,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let playback = playback.clone();
    move |_, _, cx| playback.update(cx, |playback, cx| playback.seek(start, cx))
}

/// 估算字符宽度。CJK、假名与全角标点按 1 em，ASCII 按 0.52 em，空格按 0.30 em。
/// 粗体额外乘以 1.06；仅用于折行，略微高估可减少实际渲染溢出。
pub(super) fn char_width(c: char, size: f32, bold: bool) -> f32 {
    let em = match c {
        ' ' => 0.30,
        c if c < '\u{2E80}' => 0.52,
        _ => 1.0,
    };
    em * size * if bold { 1.06 } else { 1.0 }
}

/// 一行在给定字号下的估计宽度。
pub(super) fn text_width(text: &str, size: f32, bold: bool) -> f32 {
    text.chars().map(|c| char_width(c, size, bold)).sum()
}

/// 判断字符后是否允许折行，使「越えたら」等短语不会被拆分到两行。
pub(super) fn breaks_after(c: char) -> bool {
    matches!(
        c,
        '、' | '，' | '。' | '！' | '？' | '；' | '：' | '…' | ' '
    )
}

/// 标点断点的最小行宽占比，避免过早断行导致上一行过短。
pub(super) const BREAK_MIN_RATIO: f32 = 0.45;

/// 文本可容纳时原样返回，否则贪心折行并优先使用标点断点。
pub(super) fn wrap_text(text: &str, size: f32, bold: bool, column: f32) -> String {
    // 有词边界的语言交给文本系统断行，手工按字符切会拆开单词。
    if text_width(text, size, bold) <= column || !text.chars().any(|c| c >= '\u{2E80}') {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut rows: Vec<String> = Vec::new();
    let mut start = 0;
    let mut width = 0.0;
    // 记录最近可用断点及其行宽。
    let mut preferred: Option<(usize, f32)> = None;

    for (index, ch) in chars.iter().enumerate() {
        width += char_width(*ch, size, bold);
        if width > column && index > start {
            let cut = match preferred {
                Some((cut, cut_width))
                    if cut > start
                        && cut_width <= column
                        && cut_width >= column * BREAK_MIN_RATIO =>
                {
                    cut
                }
                _ => index,
            };
            rows.push(
                chars[start..cut]
                    .iter()
                    .collect::<String>()
                    .trim_end()
                    .to_owned(),
            );
            start = cut;
            width = chars[start..=index]
                .iter()
                .map(|c| char_width(*c, size, bold))
                .sum();
            preferred = None;
        }
        if breaks_after(*ch) {
            preferred = Some((index + 1, width));
        }
    }
    rows.push(
        chars[start..]
            .iter()
            .collect::<String>()
            .trim_end()
            .to_owned(),
    );
    rows.join("\n")
}

/// 根据窗口、侧栏与右面板状态推算正文宽度；渲染期无法直接取得元素实际宽度。
pub(super) fn text_budget(window: f32, sidebar: f32, panel_open: bool) -> f32 {
    let panel = if panel_open {
        theme::GUTTER + theme::RIGHT_PANEL_W
    } else {
        0.0
    };
    (window - 2.0 * theme::GUTTER - sidebar - panel - 2.0 * theme::GAP_XL - 2.0 * theme::GAP_LG)
        .max(0.0)
}

/// 邻行字号按基准比例缩小，并限制在可读下限以上。
pub(super) fn idle_size(base: f32) -> f32 {
    (base * IDLE_RATIO).round().max(IDLE_FLOOR)
}

pub(super) fn visual_rows(text: &str, size: f32, budget: f32, bold: bool) -> usize {
    (text_width(text, size, bold) / budget.max(1.0))
        .ceil()
        .max(1.0) as usize
}

pub(super) fn translation_size(original: f32) -> f32 {
    original - TRANSLATION_STEP
}

/// 药丸内文字宽度，需扣除左右各一个 `GAP_LG` 的内边距。
pub(super) fn text_column(budget: f32) -> f32 {
    (budget - 2.0 * theme::GAP_LG).max(1.0)
}

/// 药丸外层宽度上限。容器与药丸各扣一次内边距，结果才与折行宽度一致。
pub(super) fn inner_max(budget: f32) -> f32 {
    budget
}

/// 文字盒同时作为 `line_height` 与元素高度，使布局不依赖字体度量。
/// 盒高随字号等比变化，可保持不同字号行的墨迹中心等距。
pub(super) fn line_box(size: f32) -> f32 {
    (size * LINE_BOX_RATIO).round()
}

pub(super) fn text_rows(text: Option<&str>) -> Vec<&str> {
    text.map(|text| text.lines().filter(|row| !row.trim().is_empty()).collect())
        .unwrap_or_default()
}

/// 提取非空译文行，各行的换行情况分别参与高度计算。
pub(super) fn translation_rows(line: &LyricLine) -> Vec<&str> {
    text_rows(line.translation.as_deref())
}

/// 罗马音与译文是两路独立内容；关闭罗马音不能把译文一起藏掉。
pub(super) fn romaji_rows(line: &LyricLine, show_romaji: bool) -> Vec<&str> {
    if show_romaji {
        text_rows(line.romaji.as_deref())
    } else {
        Vec::new()
    }
}

pub(super) fn has_romaji(lyrics: &Lyrics) -> bool {
    lyrics.lines.iter().any(|line| {
        line.romaji
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
    })
}

/// 计算原文、译文与可选罗马音的总高度。次级文字使用常规字重。
pub(super) fn pill_height(
    line: &LyricLine,
    size: f32,
    budget: f32,
    bold: bool,
    show_romaji: bool,
) -> f32 {
    let trans = translation_size(size);
    let column = text_column(budget);
    let original: usize = wrap_text(&line.text, size, bold, column)
        .lines()
        .map(|row| visual_rows(row, size, column, bold))
        .sum();
    let secondary = translation_rows(line)
        .into_iter()
        .chain(romaji_rows(line, show_romaji))
        .map(|row| visual_rows(row, trans, column, false) as f32 * line_box(trans))
        .sum::<f32>();
    original as f32 * line_box(size) + secondary
}

/// 按当前行或邻行对应的字号与字重计算药丸高度，并附加固定行间距。
pub(super) fn row_height(
    line: &LyricLine,
    is_active: bool,
    budget: f32,
    base: f32,
    show_romaji: bool,
) -> f32 {
    let size = if is_active { base } else { idle_size(base) };
    pill_height(line, size, budget, is_active, show_romaji) + 2.0 * PILL_PAD_Y + ROW_GAP
}

/// 计算当前行中心到列顶部的距离，用于从中线锚点定位长歌词列。
pub(super) fn active_center_from_top(heights: &[f32], active: usize) -> f32 {
    let Some(last) = heights.len().checked_sub(1) else {
        return 0.0;
    };
    let active = active.min(last);
    heights[..active].iter().sum::<f32>() + heights[active] / 2.0
}

/// 将采样率格式化为千赫，不能整除 1000 时保留一位小数。
pub(super) fn sample_rate_label(rate: u32) -> String {
    if rate.is_multiple_of(1000) {
        format!("{} kHz", rate / 1000)
    } else {
        format!("{:.1} kHz", rate as f32 / 1000.0)
    }
}

/// 分栏歌词舞台的响应式几何参数，同时受可用宽度与视口高度约束。
#[derive(Clone, Copy, Debug)]
pub(super) struct SplitStage {
    pub(super) pad_x: f32,
    pub(super) gap: f32,
    pub(super) cover_px: f32,
    pub(super) left_w: f32,
}

/// 根据可用宽高推导分栏舞台的封面尺寸、列宽与间距；封面高度不超过剩余垂直空间，避免矮宽屏裁剪。
pub(super) fn split_stage_metrics(avail_w: f32, avail_h: f32) -> SplitStage {
    let (target_cover, pad_x, gap): (f32, f32, f32) = if avail_w >= 1640.0 {
        (460.0, 72.0, 88.0)
    } else if avail_w >= 1340.0 {
        (400.0, 64.0, 72.0)
    } else if avail_w >= 1060.0 {
        (340.0, 48.0, 56.0)
    } else {
        (270.0, 40.0, 44.0)
    };
    let max_cover_by_h = (avail_h - 248.0).clamp(240.0, 500.0);
    let cover_px = target_cover.min(max_cover_by_h);
    SplitStage {
        pad_x,
        gap,
        cover_px,
        left_w: cover_px + 20.0,
    }
}

pub(super) fn split_budget(avail_w: f32, stage: SplitStage) -> f32 {
    let inner_w = avail_w.min(theme::CONTENT_MAX_W);
    (inner_w - 2.0 * stage.pad_x - stage.left_w - stage.gap).max(220.0)
}

#[cfg(test)]
mod tests {
    use super::{split_budget, split_stage_metrics};

    #[test]
    fn split_stage_scales_on_wide_displays_and_respects_height_cap() {
        let standard = split_stage_metrics(1280.0, 608.0);
        let wide = split_stage_metrics(1920.0, 968.0);
        assert!(
            wide.cover_px > standard.cover_px,
            "1080p 宽屏封面 {} 应大于 720p 默认窗口 {}",
            wide.cover_px,
            standard.cover_px
        );
        assert!(
            split_budget(1920.0, wide) > split_budget(1280.0, standard),
            "宽屏歌词列预算应随容器宽度增长"
        );

        let short_ultrawide = split_stage_metrics(1920.0, 560.0);
        assert!(
            short_ultrawide.cover_px <= 320.0,
            "矮宽屏封面 {} 必须受视口高度约束，避免纵向裁剪",
            short_ultrawide.cover_px
        );
    }
}
