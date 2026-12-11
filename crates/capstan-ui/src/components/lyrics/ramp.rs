use super::*;

/// 在已排好的词块上叠加亮色，扫光跨行时按视觉行顺序推进。
fn karaoke(word: &Rc<LyricText>, progress: f32) -> AnyElement {
    // 固定数量的色带共用同一份字形布局，避免字号越大、每帧塑形次数越多。
    const FEATHER_STEPS: usize = 8;

    if progress >= 1.0 {
        return word.element(TextAlign::Left);
    }
    let advance: f32 = word.visual_widths().map(f32::from).sum();
    let cut = advance * progress.clamp(0.0, 1.0);
    let band = (f32::from(word.width) * WIPE_FEATHER).max(1.0);
    let solid = (cut - band).max(0.0);
    let step = band / FEATHER_STEPS as f32;
    let layers = std::iter::once((0.0, solid, 1.0)).chain((0..FEATHER_STEPS).map(|index| {
        let left = solid + index as f32 * step;
        (
            left,
            (left + step).min(cut),
            1.0 - index as f32 / FEATHER_STEPS as f32,
        )
    }));

    div()
        .flex_none()
        .relative()
        .child(
            div()
                .opacity(OPACITY_UNSUNG)
                .child(word.element(TextAlign::Left)),
        )
        .children(
            layers
                .filter(|(left, right, _)| left < right)
                .map(|(left, right, alpha)| {
                    let word = Rc::clone(word);
                    div().absolute().inset_0().opacity(alpha).child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, (), window, cx| {
                                let mut advance = 0.0;
                                let mut y = bounds.origin.y;
                                for width in word.visual_widths().map(f32::from) {
                                    let from = (left - advance).clamp(0.0, width);
                                    let to = (right - advance).clamp(0.0, width);
                                    if to > from {
                                        let clip = Bounds {
                                            origin: point(bounds.origin.x + px(from), y),
                                            size: size(px(to - from), word.line_height),
                                        };
                                        window.with_content_mask(
                                            Some(ContentMask { bounds: clip }),
                                            |window| {
                                                word.paint(bounds, TextAlign::Left, window, cx);
                                            },
                                        );
                                    }
                                    advance += width;
                                    y += word.line_height;
                                    if advance >= right {
                                        break;
                                    }
                                }
                            },
                        )
                        .size_full(),
                    )
                }),
        )
        .into_any_element()
}

/// 显式绘制已分好的视觉行，避免 Flex 在绘制时重新计算断行。
pub(super) fn karaoke_rows(
    layout: &KaraokeLayout,
    line: &LyricLine,
    word: Option<usize>,
    position: Duration,
    split: bool,
) -> AnyElement {
    let sung = word.unwrap_or(0);
    div()
        .flex_none()
        .flex()
        .flex_col()
        .when(split, Styled::items_start)
        .when(!split, Styled::items_center)
        .children(layout.rows.iter().map(|row| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .children(row.clone().map(|index| {
                    let text = &layout.words[index];
                    match index.cmp(&sung) {
                        std::cmp::Ordering::Less => text.element(TextAlign::Left),
                        std::cmp::Ordering::Greater => div()
                            .flex_none()
                            .opacity(OPACITY_UNSUNG)
                            .child(text.element(TextAlign::Left))
                            .into_any_element(),
                        std::cmp::Ordering::Equal => {
                            let part = &line.words[index];
                            let length = part.end.saturating_sub(part.start);
                            let progress = if length.is_zero() {
                                1.0
                            } else {
                                position.saturating_sub(part.start).as_secs_f32()
                                    / length.as_secs_f32()
                            };
                            karaoke(text, progress)
                        }
                    }
                }))
        }))
        .into_any_element()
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
