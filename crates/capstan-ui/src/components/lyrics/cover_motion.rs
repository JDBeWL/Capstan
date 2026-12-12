use super::*;

/// 双碟编排里单张封面的一帧。原点在舞台左上角，单位都是逻辑像素。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CoverFrame {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) size: f32,
    pub(super) opacity: f32,
}

/// 三阶段封面编排结果，包含两张封面、胶囊与底部连线亮度。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DualCoverLayout {
    pub(super) prev: CoverFrame,
    pub(super) next: CoverFrame,
    /// `AutoMix` 胶囊的不透明度。分裂站稳后淡入，后曲一放大就快速退净。
    pub(super) capsule: f32,
    /// 底部能量连线的亮度。
    pub(super) rail: f32,
}

/// 入场拆分与退场接管的进度边界，用于调整两段过渡时长。
pub(super) const SPLIT_END: f32 = 0.14;
pub(super) const HANDOFF_BEGIN: f32 = 0.86;
/// 胶囊在阶段三前四分之一退场，避免遮挡放大中的封面。
pub(super) const CAPSULE_OUT: f32 = 0.25;
/// 并排时两张封面之间的净空。
pub(super) const PAIR_GAP: f32 = 12.0;
/// 中段后曲封面的不透明度，交接结束时升至 1。
pub(super) const FOCUS_SECONDARY: f32 = 0.68;

/// 进度位于端点时返回对应端点值，保证首尾帧与常态单张一致。
pub(super) fn lerp(from: f32, to: f32, t: f32) -> f32 {
    if t <= 0.0 {
        from
    } else if t >= 1.0 {
        to
    } else {
        from + (to - from) * t
    }
}

pub(super) fn ease_out_cubic(t: f32) -> f32 {
    let rest = 1.0 - t.clamp(0.0, 1.0);
    1.0 - rest * rest * rest
}

pub(super) fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        let rest = -2.0 * t + 2.0;
        1.0 - rest * rest * rest / 2.0
    }
}

/// 在缓动中叠加匀速位移，避免末段速度过低导致整像素画面出现单像素级抖动。
/// 纯三次缓出的最后 1% 距离约占两成时长，不足以形成可见的连续位移。
pub(super) fn travel(t: f32, ease: impl Fn(f32) -> f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    ease(t) * (1.0 - TRAVEL_FLOOR) + t * TRAVEL_FLOOR
}

/// 匀速位移的占比，兼顾末段可见速度与缓动效果。
pub(super) const TRAVEL_FLOOR: f32 = 0.16;

/// 按舞台边长 `stage` 与混音进度 `p` 计算双封面三段编排，不读取视图或主题状态。
/// 中段固定整数几何，仅改变亮度，避免亚像素位移在整像素画面上形成抖动。
/// 进度为零时等价于前曲单张，为一时等价于后曲单张。
pub(super) fn dual_cover_layout(stage: f32, p: f32) -> DualCoverLayout {
    let s = stage.max(1.0);
    // 并排基准取整，避免中段产生亚像素位移。
    let pair = ((s - PAIR_GAP) / 2.0).floor().max(1.0);
    let pair_y = ((s - pair) / 2.0).floor();
    let p = p.clamp(0.0, 1.0);
    // 连线的呼吸，两端熄灭、正中过半时最亮，与重心交接同步。
    let glow = (std::f32::consts::PI * p).sin() * 0.7;

    if p <= SPLIT_END {
        // 入场拆分，前曲缩至并排尺寸，后曲从右侧进入。
        let u = travel(p / SPLIT_END, ease_out_cubic);
        let prev_size = lerp(s, pair, u);
        let next_size = lerp(pair * 0.82, pair, u);
        DualCoverLayout {
            prev: CoverFrame {
                x: 0.0,
                // 纵向落点直接收在整数基准上，中段接过来时才不会跳半像素。
                y: lerp((s - prev_size) / 2.0, pair_y, u),
                size: prev_size,
                opacity: 1.0,
            },
            next: CoverFrame {
                x: lerp(s - next_size + 24.0, s - pair, u),
                y: lerp((s - next_size) / 2.0, pair_y, u),
                size: next_size,
                opacity: lerp(0.0, FOCUS_SECONDARY, u),
            },
            // 后曲站稳后胶囊再淡入，避免与封面同时吸引注意。
            capsule: smoothstep(((u - 0.4) / 0.6).clamp(0.0, 1.0)),
            rail: glow * u * u,
        }
    } else if p <= HANDOFF_BEGIN {
        // 中段固定几何，仅通过亮度与流光完成交接。
        let u = smoothstep((p - SPLIT_END) / (HANDOFF_BEGIN - SPLIT_END));
        DualCoverLayout {
            prev: CoverFrame {
                x: 0.0,
                y: pair_y,
                size: pair,
                opacity: lerp(1.0, 0.50, u),
            },
            next: CoverFrame {
                x: s - pair,
                y: pair_y,
                size: pair,
                opacity: lerp(FOCUS_SECONDARY, 1.0, u),
            },
            capsule: 1.0,
            rail: glow,
        }
    } else {
        // 退场接管，后曲放大至整张，前曲左移消隐。
        // 胶囊按阶段三独立计时，提前退场以避免遮挡放大中的封面。
        let t = (p - HANDOFF_BEGIN) / (1.0 - HANDOFF_BEGIN);
        let u = travel(t, ease_in_out_cubic);
        let prev_size = lerp(pair, pair * 0.80, u);
        let next_size = lerp(pair, s, u);
        DualCoverLayout {
            prev: CoverFrame {
                x: lerp(0.0, -24.0, u),
                y: lerp(pair_y, (s - prev_size) / 2.0, u),
                size: prev_size,
                opacity: lerp(0.50, 0.0, u),
            },
            next: CoverFrame {
                x: lerp(s - pair, 0.0, u),
                y: lerp(pair_y, (s - next_size) / 2.0, u),
                size: next_size,
                opacity: 1.0,
            },
            capsule: 1.0 - smoothstep((t / CAPSULE_OUT).clamp(0.0, 1.0)),
            rail: glow * (1.0 - u),
        }
    }
}

/// 计算胶囊本帧的阶段值，`paired` 来自双碟编排，`None` 表示当前为单张。
/// 减动态时静置双碟直接满亮；单张混音满亮，非混音状态沿用余辉值。
/// 收尾沿用上一帧阶段值，避免单张封面上重新点亮。
pub(super) fn capsule_stage(
    paired: Option<f32>,
    reduce: bool,
    mixing: bool,
    remembered: f32,
) -> f32 {
    match paired {
        Some(_) if reduce => 1.0,
        Some(frames) => frames,
        None if mixing => 1.0,
        None => remembered,
    }
}

/// 双碟下方那条极细的能量连线。落在 S×S 舞台内部的留白里，不撑开外层排版。
/// 光段随进度从左向右流过，进度本身是平滑过的，这里不必再补动画。
pub(super) fn mix_rail(stage: f32, p: f32, alpha: f32) -> AnyElement {
    let d = (stage - PAIR_GAP) / 2.0;
    let y = f32::midpoint(stage, d) + 14.0;
    let width = (stage - 16.0).max(1.0);
    div()
        .absolute()
        .left(px(8.))
        .top(px(y))
        .w(px(width))
        .h(px(2.))
        .rounded(px(theme::radius_pill()))
        .bg(theme::text().opacity(0.06))
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative((-0.3 + 1.3 * p).clamp(-0.3, 1.0)))
                .w(relative(0.26))
                .rounded(px(theme::radius_pill()))
                .bg(if theme::is_textured() {
                    theme::progress_tip()
                } else {
                    theme::progress_fill()
                }
                .opacity(alpha)),
        )
        .into_any_element()
}
