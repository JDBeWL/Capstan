use super::*;

pub(super) fn seek_handler(
    playback: &Entity<PlaybackEntity>,
    start: Duration,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let playback = playback.clone();
    move |_, _, cx| playback.update(cx, |playback, cx| playback.seek(start, cx))
}

/// 从歌词层宽度扣除单栏排版留白。
pub(super) fn text_budget(available: f32) -> f32 {
    (available - 2.0 * (theme::GUTTER + theme::GAP_XL + theme::GAP_LG)).max(0.0)
}

/// 邻行字号按基准比例缩小，并限制在可读下限以上。
pub(super) fn idle_size(base: f32) -> f32 {
    (base * IDLE_RATIO).round().max(IDLE_FLOOR)
}

pub(super) fn translation_size(original: f32) -> f32 {
    (original * TRANSLATION_RATIO)
        .round()
        .max(TRANSLATION_FLOOR)
}

/// 每隔一行降低一级。原文、译文与罗马音使用相同的距离基准。
pub(super) fn lyric_opacity(distance: usize) -> f32 {
    match distance {
        0 => 1.0,
        1 => OPACITY_NEAR,
        2 => 0.46,
        _ => 0.32,
    }
}

/// 按文字实际落入视口的高度淡出。跨多行的长句只在最后一小段离开时淡出。
pub(super) fn lyric_edge_opacity(center: f32, height: f32, viewport: f32) -> f32 {
    let text = (height - ROW_GAP - 2.0 * PILL_PAD_Y).max(1.0);
    let visible = f32::midpoint(viewport, text) - center.abs();
    smoothstep(visible / text.min(56.0).min(viewport).max(1.0))
}

/// 药丸内文字宽度，需扣除左右各一个 `GAP_LG` 的内边距。
pub(super) fn text_column(budget: f32) -> f32 {
    (budget - 2.0 * theme::GAP_LG).max(1.0)
}

/// 文字盒同时作为 `line_height` 与元素高度，使布局不依赖字体度量。
/// 盒高随字号等比变化，可保持不同字号行的墨迹中心等距。
pub(super) fn line_box(size: f32) -> f32 {
    (size * LINE_BOX_RATIO).round()
}

pub(super) fn text_rows(text: Option<&str>) -> Vec<&str> {
    text.map_or_default(|text| text.lines().filter(|row| !row.trim().is_empty()).collect())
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

/// 邻行的累计高度只在重新排版时构建。换句时只记录新当前句增加的高度。
#[derive(Default)]
pub(super) struct RowOffsets {
    edges: Vec<f32>,
    active: Option<(usize, f32)>,
}

impl RowOffsets {
    pub(super) fn rebuild(&mut self, heights: impl IntoIterator<Item = f32>) {
        self.edges.clear();
        self.edges.push(0.0);
        self.edges
            .extend(heights.into_iter().scan(0.0, |top, height| {
                *top += height;
                Some(*top)
            }));
        self.active = None;
    }

    pub(super) fn set_active(&mut self, row: Option<(usize, f32)>) {
        self.active = row
            .map(|(index, height)| (index, height - (self.edges[index + 1] - self.edges[index])));
    }

    pub(super) fn len(&self) -> usize {
        self.edges.len().saturating_sub(1)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn top(&self, index: usize) -> f32 {
        self.edges[index]
            + self
                .active
                .filter(|(row, _)| *row < index)
                .map_or(0.0, |(_, delta)| delta)
    }

    pub(super) fn center(&self, index: usize) -> f32 {
        self.len().checked_sub(1).map_or(0.0, |last| {
            let index = index.min(last);
            f32::midpoint(self.top(index), self.top(index + 1))
        })
    }

    pub(super) fn scroll_bounds(&self) -> (f32, f32) {
        (0.0, self.center(self.len().saturating_sub(1)))
    }

    /// 内容坐标带所覆盖的首尾行。落在边界上但没有露出的行不算在内。
    pub(super) fn rows_in_band(&self, top: f32, bottom: f32) -> (usize, usize) {
        let last = self.len().saturating_sub(1);
        let first = self
            .partition(|edge| edge <= top)
            .saturating_sub(1)
            .min(last);
        let end = self
            .partition(|edge| edge < bottom)
            .saturating_sub(1)
            .min(last);
        (first, end.max(first))
    }

    fn partition(&self, before: impl Fn(f32) -> bool) -> usize {
        if let Some((row, delta)) = self.active {
            let (leading, trailing) = self.edges.split_at(row + 1);
            let first = leading.partition_point(|edge| before(*edge));
            if first == leading.len() {
                first + trailing.partition_point(|edge| before(*edge + delta))
            } else {
                first
            }
        } else {
            self.edges.partition_point(|edge| before(*edge))
        }
    }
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
