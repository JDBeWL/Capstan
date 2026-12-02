use super::*;

/// 绘制当前格的亮字。已唱段为实心，交界处以逐像素透明度形成渐变。
pub(super) fn karaoke(text: SharedString, progress: f32, color: Hsla) -> AnyElement {
    canvas(
        move |bounds, window, _cx| {
            let style = window.text_style();
            let font = style.font();
            let size = style.font_size.to_pixels(window.rem_size());
            let width = f32::from(bounds.size.width);
            // 柔化带仅数十条一像素色带，其绘制成本低于整格重排。
            let band = (width * WIPE_FEATHER).max(1.0);
            let steps = band.ceil() as usize;
            let text_system = window.text_system();
            let lines = (0..=steps)
                .map(|k| {
                    let alpha = 1.0 - k as f32 / steps as f32;
                    text_system.shape_line(
                        text.clone(),
                        size,
                        &[TextRun {
                            len: text.len(),
                            font: font.clone(),
                            color: color.opacity(alpha),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        }],
                        None,
                    )
                })
                .collect::<Vec<_>>();
            (lines, band)
        },
        move |bounds, state, window, cx| {
            let (lines, band) = state;
            let origin = bounds.origin;
            let height = bounds.size.height;
            let width = f32::from(bounds.size.width);
            let cut = width * progress.clamp(0.0, 1.0);
            let solid = (cut - band).max(0.0);

            if solid > 0.0 {
                let clip = Bounds {
                    origin,
                    size: size(px(solid), height),
                };
                // `paint_layer` 不裁切内容，必须显式设置遮罩，否则各色带会画满整格。
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    lines[0]
                        .paint(origin, height, TextAlign::Left, None, window, cx)
                        .ok();
                });
            }

            let steps = lines.len().saturating_sub(1);
            if steps == 0 {
                return;
            }
            let step = band / steps as f32;
            for k in 0..steps {
                let from = solid + k as f32 * step;
                let to = (from + step).min(cut);
                if to <= from {
                    break;
                }
                let clip = Bounds {
                    origin: point(px(f32::from(origin.x) + from), origin.y),
                    size: size(px(to - from), height),
                };
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    lines[k + 1]
                        .paint(origin, height, TextAlign::Left, None, window, cx)
                        .ok();
                });
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .h_full()
    .w_full()
    .into_any_element()
}

/// 已唱字符整格点亮，未唱字符压暗，当前字符从左向右渐变填充。
pub(super) fn word_spans(
    line: &LyricLine,
    word: Option<usize>,
    position: Duration,
) -> Vec<AnyElement> {
    let sung = word.unwrap_or(0);
    line.words
        .iter()
        .enumerate()
        .map(|(index, part)| {
            if index < sung {
                return div()
                    .flex_none()
                    .opacity(1.0)
                    .child(part.text.clone())
                    .into_any_element();
            }
            if index > sung {
                return div()
                    .flex_none()
                    .opacity(OPACITY_UNSUNG)
                    .child(part.text.clone())
                    .into_any_element();
            }
            let width = part.end.saturating_sub(part.start);
            // 起止倒置时按零时长处理；字时长为零时视为已唱完，避免除零。
            // 暂停时保持当前填充比例。
            let played = if width.is_zero() {
                1.0
            } else {
                (position.saturating_sub(part.start).as_secs_f32() / width.as_secs_f32()).min(1.0)
            };
            // 压暗文本保留在正常流中以确定尺寸，亮字由 canvas 叠加。
            div()
                .flex_none()
                .relative()
                .child(
                    div()
                        .flex_none()
                        .opacity(OPACITY_UNSUNG)
                        .child(part.text.clone()),
                )
                .child(karaoke(
                    part.text.clone().into(),
                    played,
                    theme::text().into(),
                ))
                .into_any_element()
        })
        .collect()
}

/// 为元素添加上方落入动画，与遮罩淡入并行而非串联。
pub(super) fn drop_in<E>(id: &'static str, delay_ms: u64, offset: f32, el: E) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    let mut animations = Vec::with_capacity(2);
    if delay_ms > 0 {
        animations.push(Animation::new(Duration::from_millis(delay_ms)));
    }
    animations
        .push(Animation::new(Duration::from_millis(MOTION_IN_MS)).with_easing(theme::ease_snap()));

    el.with_animations(SharedString::from(id), animations, move |el, ix, t| {
        // 延迟阶段保持起点，后续阶段执行位移。
        let shown = if ix == 0 && delay_ms > 0 { 0.0 } else { t };
        el.relative().top(px(-offset * (1.0 - shown)))
    })
}

#[cfg(test)]
#[path = "ramp_tests/mod.rs"]
mod ramp_tests;
