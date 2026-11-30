//! 一次性入场与未知进度。时长与曲线取自 `theme`，不使用回弹。
//! gpui 的 `Animation` 没有 delay，错开用一段不改样式的先行动画拼出来。

use std::sync::Arc;
use std::time::{Duration, Instant};

use capstan_core::TrackId;

use crate::platform::*;
use crate::theme;

/// 列表行错开，38ms 一行。
pub const STAGGER_ROW_MS: u64 = 38;
/// 换内容后等用户停手再错开入场；这段时间用来合并连续输入。
pub const STAGGER_DEBOUNCE_MS: u64 = 180;
/// 一次入场只照顾首屏这些行；滚出去再回来不重播。
pub const STAGGER_ROWS: usize = 12;
/// 错开窗口，超过它就不再把新挂载的行算进这次入场。
pub const STAGGER_WINDOW_MS: u64 = 900;
/// 大块内容错开，100ms 一块。
pub const STAGGER_BLOCK_MS: u64 = 100;
/// 首屏数据比骨架晚 120ms 开始。
pub const DATA_DELAY_MS: u64 = 120;
/// 逐行亮起与表面出现。
pub const MOTION_COME_MS: u64 = 320;
/// 封面解码完成后的淡入。
pub const MOTION_COVER_MS: u64 = 180;
/// 未知进度条跑完一圈。
pub const MOTION_LOADER_MS: u64 = 1200;
/// 字标推入，慢起硬停。
pub const MOTION_DRIVE_MS: u64 = 620;
/// 字标第二行相对第一行的错开。
pub const WORDMARK_STAGGER_MS: u64 = 140;
/// 首屏三色条扫过。
pub const MOTION_SWEEP_MS: u64 = 600;
/// 读数乱码落定。
pub const MOTION_SCRAMBLE_MS: u64 = 600;
/// 悬停时读数重新落定。
pub const MOTION_SCRAMBLE_HOVER_MS: u64 = 360;
/// 分段控件与页签的墨块滑动。
pub const MOTION_SEG_MS: u64 = 280;
/// 导航当前块滑动，与换页同档。
pub const MOTION_NAV_MS: u64 = 360;

/// 出现。透明 + 从左侧滑到位，按当前风格取对应曲线。
pub fn enter<E>(
    id: impl Into<ElementId>,
    delay_ms: u64,
    duration_ms: u64,
    offset: f32,
    el: E,
) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    reveal(
        el,
        id.into(),
        delay_ms,
        duration_ms,
        offset,
        theme::ease_ui_snap(),
    )
}

/// 换页。Endfield 用页面色盖板擦除；Shittim 用轻快对角线浮现。
pub fn page_enter<E>(id: impl Into<ElementId>, el: E) -> AnimationElement<E>
where
    E: Styled + ParentElement + IntoElement + 'static,
{
    let shittim = theme::is_shittim();
    el.with_animation(
        id,
        Animation::new(Duration::from_millis(theme::motion_page_ms()))
            .with_easing(theme::ease_ui()),
        move |el, t| {
            let revealed = t.clamp(0.0, 1.0);
            if shittim {
                return el
                    .relative()
                    .opacity(revealed)
                    .left(px(-8.0 * (1.0 - revealed)))
                    .top(px(10.0 * (1.0 - revealed)));
            }
            el.relative().child(
                canvas(
                    |_bounds, _window, _cx| (),
                    move |bounds, (), window, _cx| {
                        if revealed >= 1.0 {
                            return;
                        }
                        let x = f32::from(bounds.origin.x);
                        let y = f32::from(bounds.origin.y);
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        if w <= 0.0 || h <= 0.0 {
                            return;
                        }
                        let cover_w = w * (1.0 - revealed);
                        let cover_x = x + w - cover_w;
                        let mut cover = Path::new(point(px(cover_x), px(y)));
                        cover.line_to(point(px(x + w), px(y)));
                        cover.line_to(point(px(x + w), px(y + h)));
                        cover.line_to(point(px(cover_x), px(y + h)));
                        window.paint_path(cover, theme::bg());

                        let edge = 2.0;
                        let mut line = Path::new(point(px(cover_x), px(y)));
                        line.line_to(point(px(cover_x + edge), px(y)));
                        line.line_to(point(px(cover_x + edge), px(y + h)));
                        line.line_to(point(px(cover_x), px(y + h)));
                        window.paint_path(line, theme::text().opacity(0.85));
                    },
                )
                .absolute()
                .inset_0(),
            )
        },
    )
}

/// 字标推入。透明 + 从左侧滑到位。
pub fn drive<E>(id: impl Into<ElementId>, delay_ms: u64, el: E) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    reveal(
        el,
        id.into(),
        delay_ms,
        MOTION_DRIVE_MS,
        16.0,
        theme::ease_ui(),
    )
}

/// 分段控件的当前块位置，索引之间按当前风格曲线插值。
pub fn segment_slide(
    id: impl Into<ElementId>,
    index: usize,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    slide(id, index, theme::motion_seg_ms(), window, cx)
}

/// 导航的当前块位置。
pub fn nav_slide(id: impl Into<ElementId>, index: usize, window: &mut Window, cx: &mut App) -> f32 {
    slide(id, index, theme::motion_nav_ms(), window, cx)
}

fn slide(
    id: impl Into<ElementId>,
    index: usize,
    duration_ms: u64,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    motion::transition(
        (id.into(), SharedString::from("segment")),
        index as f32,
        motion::Transition::new(Duration::from_millis(duration_ms)).ease(theme::ease_ui()),
        window,
        cx,
    )
}

/// 切歌时封面交叉淡化的时长。蔚蓝档案轻快，终末地更硬更快，默认居中。
pub fn cover_fade_ms() -> u64 {
    match theme::style() {
        theme::UiStyle::Shittim => 200,
        theme::UiStyle::Endfield => 160,
        theme::UiStyle::Default => 240,
    }
}

/// 切歌过渡的共享状态。曲目序号驱动文字入场，封面序号只在封面真正就绪时推进一次，
/// 旧封面留作交叉淡化的底层，直到新封面淡入完成才释放。
pub struct CoverSwap {
    track_key: u64,
    fade_key: u64,
    dir: i8,
    prev: Option<Arc<RenderImage>>,
    /// 新封面还没在屏上出现过。只有它为真时「就绪」才需要重开淡入。
    pending_top: bool,
    /// 旧封面可释放的时刻。`None` 表示新封面尚未就绪，旧图必须继续垫着。
    release_at: Option<Instant>,
    /// 新封面已经显示过，由混音三阶段动画放大铺满。下一帧直接落位，不再淡入。
    adopted: bool,
}

impl Default for CoverSwap {
    fn default() -> Self {
        Self::new()
    }
}

impl CoverSwap {
    pub const fn new() -> Self {
        Self {
            track_key: 0,
            fade_key: 0,
            dir: 1,
            prev: None,
            pending_top: false,
            release_at: None,
            adopted: false,
        }
    }

    pub const fn track_seq(&self) -> u64 {
        self.track_key
    }

    pub const fn dir(&self) -> i8 {
        self.dir
    }

    /// 切到新一曲。`shown` 是切歌前屏上的封面；取不到时保留更早那张，不能用空值盖掉有效旧图。
    pub fn on_track(&mut self, dir: i8, shown: Option<Arc<RenderImage>>) {
        if let Some(image) = shown {
            self.prev = Some(image);
        }
        self.track_key = self.track_key.wrapping_add(1);
        self.fade_key = self.fade_key.wrapping_add(1);
        self.dir = dir;
        self.pending_top = true;
        self.release_at = None;
        self.adopted = false;
    }

    /// 新封面已由其他动效显示，例如混音三阶段编排。下一帧直接落位。
    /// 否则混音收尾时同一张封面会从透明重新淡入，产生短暂闪烁。
    pub fn adopt_shown(&mut self) {
        self.prev = None;
        self.pending_top = false;
        self.release_at = None;
        self.adopted = true;
    }

    /// 丢弃旧封面与待淡入状态，序号继续前进。序号单调，避免清空后复用早已播完的动画键。
    pub fn clear(&mut self) {
        self.prev = None;
        self.pending_top = false;
        self.release_at = None;
        self.adopted = false;
    }

    fn fade_seq(&self) -> u64 {
        self.fade_key
    }

    /// 新封面第一次可用时重开淡入动画并开始释放计时。骨架期间不碰，旧图留在底层。
    fn mark_ready(&mut self, duration_ms: u64) {
        if !self.pending_top {
            return;
        }
        self.pending_top = false;
        self.fade_key = self.fade_key.wrapping_add(1);
        self.release_at = Some(Instant::now() + Duration::from_millis(duration_ms));
    }

    /// 顶层确定为最终画面（首字块等），旧封面没有继续垫着的意义。
    fn settle(&mut self) {
        self.prev = None;
        self.pending_top = false;
        self.release_at = None;
    }

    /// 取仍应垫在底下的旧封面。`top_ready` 为假表示顶层还是骨架，不能释放。
    fn underlay(&mut self, top_ready: bool, duration_ms: u64) -> Option<Arc<RenderImage>> {
        if top_ready {
            self.mark_ready(duration_ms);
        }
        if self.release_at.is_some_and(|at| Instant::now() >= at) {
            self.prev = None;
            self.release_at = None;
        }
        self.prev.clone()
    }
}

/// 封面槽的切歌过渡。顶层新封面按序号淡入；新封面还在解码时直接显示旧封面，
/// 不闪骨架。`pending` 为假表示 `placeholder` 就是最终画面（无封面），旧图立即让位。
/// 返回绝对定位、铺满父格的一层，父容器需自带圆角与裁切。
pub fn cover_crossfade(
    id: &'static str,
    swap: &mut CoverSwap,
    next: Option<Arc<RenderImage>>,
    placeholder: AnyElement,
    pending: bool,
    radius: f32,
    reduce: bool,
) -> AnyElement {
    if reduce {
        swap.settle();
        return next.map_or(placeholder, |image| image_fill(image, radius));
    }
    if next.is_none() && !pending {
        swap.settle();
        return placeholder;
    }
    if swap.adopted {
        return next.map_or(placeholder, |image| image_fill(image, radius));
    }
    let duration = cover_fade_ms();
    let prev = swap.underlay(next.is_some(), duration);
    match (prev, next) {
        (None, None) => placeholder,
        (Some(prev), None) => image_fill(prev, radius),
        (prev, Some(image)) => {
            let mut stack = div().absolute().inset_0();
            if let Some(prev) = prev {
                stack = stack.child(image_fill(prev, radius));
            }
            stack
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .with_animation(
                            SharedString::from(format!("{id}-{}", swap.fade_seq())),
                            Animation::new(Duration::from_millis(duration))
                                .with_easing(theme::ease_ui_std()),
                            Styled::opacity,
                        )
                        .child(image_fill(image, radius)),
                )
                .into_any_element()
        }
    }
}

fn image_fill(image: Arc<RenderImage>, radius: f32) -> AnyElement {
    img(ImageSource::Render(image))
        .size_full()
        .rounded(px(radius))
        .object_fit(ObjectFit::Cover)
        .into_any_element()
}

/// 展示曲目的换题时刻。混音跨过一半时展示曲目从 A 换成 B，键随之推进一次，
/// 视图以它作为曲目信息动画的键；底栏与歌词页因此能在同一拍换题。
/// 普通切歌同样会推进：那时展示曲目也真的换了。
#[derive(Default)]
pub struct MetaHandoff {
    shown: Option<TrackId>,
    seq: u64,
}

impl MetaHandoff {
    /// 记录本帧展示的曲目，返回当前换题键。变了才推进，重复渲染不会重播动画。
    pub fn key(&mut self, shown: Option<TrackId>) -> u64 {
        if self.shown != shown {
            self.shown = shown;
            self.seq = self.seq.wrapping_add(1);
        }
        self.seq
    }

    /// 不做动画地接受当前曲目。续播这类「不算一次切歌」的场景用它落位。
    pub const fn accept(&mut self, shown: Option<TrackId>) {
        self.shown = shown;
    }
}

/// 双轨混音融合的参数。`drift` 是前曲左退的像素量，`size` 是封面边长（后曲从右侧整张宽度推入）。
#[derive(Clone, Copy)]
pub struct MixBlend {
    pub progress: f32,
    pub drift: f32,
    pub size: f32,
    pub reduce: bool,
}

pub(crate) fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 混音期的换碟：前曲保持清晰、缓慢左退并在后半程微暗，后曲从右侧整张推入盖住它。
/// 两张封面始终各自锐利，不叠成脏重影；后曲左缘带一层投影，交接时有明确的层次。
/// 只由传入的进度驱动，视图不持动画状态；`reduce` 时直接显示后曲。
pub fn mix_blend_cover(
    prev: Option<Arc<RenderImage>>,
    next: Option<Arc<RenderImage>>,
    placeholder: AnyElement,
    radius: f32,
    blend: MixBlend,
) -> AnyElement {
    let MixBlend {
        progress,
        drift,
        size,
        reduce,
    } = blend;
    let p = progress.clamp(0.0, 1.0);
    if reduce {
        return next
            .or(prev)
            .map_or(placeholder, |image| image_fill(image, radius));
    }
    match (prev, next) {
        (None, None) => placeholder,
        (Some(prev), None) => image_fill(prev, radius),
        (None, Some(next)) => image_fill(next, radius),
        (Some(prev), Some(next)) => {
            let eased = smoothstep(p);
            // 后半程才把前曲压暗一档，前半程两张都保持原样。
            let dim = 0.2 * smoothstep(((p - 0.5) * 2.0).clamp(0.0, 1.0));
            div()
                .absolute()
                .inset_0()
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .left(px(-drift * eased))
                        .opacity(1.0 - dim)
                        .child(image_fill(prev, radius)),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .left(px(size * (1.0 - eased)))
                        .shadow(vec![BoxShadow {
                            color: rgba(0x0000_0059).into(),
                            offset: point(px(-14.0), px(0.0)),
                            blur_radius: px(24.0),
                            spread_radius: px(0.0),
                            inset: false,
                        }])
                        .child(image_fill(next, radius)),
                )
                .into_any_element()
        }
    }
}

/// 胶囊上的两首曲目信息。
#[derive(Clone, Copy)]
pub struct MixInfo<'a> {
    pub prev: &'a str,
    pub next: &'a str,
    pub prev_bpm: Option<f32>,
    pub next_bpm: Option<f32>,
}

/// 混音胶囊的显隐窗口。开始后淡入，结束后再留一档淡出时间，随后从元素树摘掉。
/// 画在封面内部、绝对定位，不占任何排版空间。
#[derive(Default)]
pub struct MixPresence {
    was_mixing: bool,
    hide_at: Option<Instant>,
}

impl MixPresence {
    pub const fn new() -> Self {
        Self {
            was_mixing: false,
            hide_at: None,
        }
    }

    /// 返回本帧显隐系数。混音时为 1，停止后在 `fade_ms` 内线性降至 0。
    /// 调用方直接写入 `opacity`；元素动画会随落点或 id 变化重启，导致胶囊重新淡入。
    /// `mixing` 仅在混音正在进行且音频输出时取真。
    pub fn level(&mut self, mixing: bool, fade_ms: u64) -> f32 {
        if mixing {
            self.was_mixing = true;
            self.hide_at = None;
            return 1.0;
        }
        if self.was_mixing {
            self.was_mixing = false;
            self.hide_at = Some(Instant::now() + Duration::from_millis(fade_ms));
        }
        let Some(at) = self.hide_at else {
            return 0.0;
        };
        let now = Instant::now();
        if now >= at {
            self.hide_at = None;
            return 0.0;
        }
        let fade = Duration::from_millis(fade_ms.max(1)).as_secs_f32();
        (at.saturating_duration_since(now).as_secs_f32() / fade).clamp(0.0, 1.0)
    }

    /// 本帧是否还要挂载胶囊。
    pub fn visible(&mut self, mixing: bool, fade_ms: u64) -> bool {
        self.level(mixing, fade_ms) > 0.0
    }
}

/// 混音期悬浮在封面内的玻璃胶囊：三根呼吸音柱 + 极简文案。
/// 文案只在前后 BPM 都已知且不同时展开，避免把工具百分比写进画面。
/// `compact` 用于底栏那种小封面，只留音柱。
pub fn mix_capsule(
    id: &'static str,
    info: MixInfo<'_>,
    compact: bool,
    reduce: bool,
    interactive: bool,
) -> Stateful<Div> {
    let bpm = match (info.prev_bpm, info.next_bpm) {
        (Some(a), Some(b)) if (a - b).abs() >= 0.5 => Some(format!("{a:.0} → {b:.0} BPM")),
        _ => None,
    };
    let tip = match (bpm.as_deref(), info.prev_bpm, info.next_bpm) {
        (Some(bpm), _, _) => format!("{} → {} · {bpm}", info.prev, info.next),
        (None, Some(a), Some(b)) => format!("{} → {} · {a:.0} → {b:.0} BPM", info.prev, info.next),
        _ => format!("{} → {}", info.prev, info.next),
    };
    let text = match &bpm {
        Some(bpm) => format!("AutoMix · {bpm}"),
        None => "AutoMix".to_owned(),
    };

    let fg = rgba(0xffff_ffee);
    let bar = |height: f32| {
        div()
            .w(px(1.5))
            .h(px(height))
            .rounded_full()
            .bg(fg)
            .into_any_element()
    };
    let bars: AnyElement = if reduce {
        div()
            .flex_none()
            .flex()
            .items_end()
            .gap(px(1.5))
            .h(px(8.))
            .child(bar(3.5))
            .child(bar(5.5))
            .child(bar(4.5))
            .into_any_element()
    } else {
        div()
            .flex_none()
            .flex()
            .items_end()
            .gap(px(1.5))
            .h(px(8.))
            .with_animation(
                SharedString::from(format!("{id}-bars")),
                Animation::new(Duration::from_millis(760)).repeat(),
                move |row, t| {
                    let amp = |phase: f32| 0.5 + 0.5 * (t * std::f32::consts::TAU + phase).sin();
                    row.children([0.0, 2.0, 4.0].into_iter().map(move |phase| {
                        div()
                            .w(px(1.5))
                            .h(px(2.5 + 5.0 * amp(phase)))
                            .rounded_full()
                            .bg(fg)
                    }))
                },
            )
            .into_any_element()
    };

    let mut capsule = div()
        .id(id)
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .rounded_full()
        .bg(rgba(0x121a_289e))
        .border_1()
        .border_color(rgba(0xffff_ff29))
        .overflow_hidden()
        .child(bars);
    if compact {
        capsule = capsule.px(px(4.)).py(px(3.));
    } else {
        capsule = capsule.gap(px(5.)).px(px(8.)).py(px(4.)).child(
            div()
                .font(theme::ui_font())
                .text_size(px(theme::FONT_MICRO))
                .font_weight(theme::WEIGHT_BUTTON)
                .text_color(fg)
                .child(text),
        );
    }
    // 淡出后元素可能等下一次重绘才摘掉。此时去掉悬停提示，不可见的胶囊不参与交互。
    if interactive {
        capsule.tooltip(crate::common::tooltip::builder(tip))
    } else {
        capsule
    }
}

/// 按混音态淡入淡出胶囊。结束那一帧由 [`MixPresence`] 再留 200ms，随后从树里摘掉。
pub fn mix_capsule_fade<E>(id: &'static str, mixing: bool, reduce: bool, el: E) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    if reduce {
        return el.into_any_element();
    }
    el.with_animation(
        SharedString::from(format!("{id}-fade-{mixing}")),
        Animation::new(Duration::from_millis(200)).with_easing(theme::ease_ui_std()),
        move |el, t| el.opacity(if mixing { t } else { 1.0 - t }),
    )
    .into_any_element()
}

/// 混音期垫在大封面背后的弥散光晕。颜色由主体强调色缓缓过渡到冰青辅色，
/// 只靠低透明度阴影铺开，不画任何线条。`reduce` 时停在静态冰青。
pub fn mix_halo(progress: f32, radius: f32, reduce: bool, mixing: bool) -> AnyElement {
    let p = progress.clamp(0.0, 1.0);
    let layer = |color: Rgba, alpha: f32| {
        div()
            .absolute()
            .inset(px(-14.0))
            .rounded(px(radius + 12.0))
            .opacity(alpha)
            .shadow(vec![BoxShadow {
                color: color.opacity(0.16).into(),
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(30.0),
                spread_radius: px(10.0),
                inset: false,
            }])
    };
    let mut halo = div().absolute().inset_0();
    if reduce {
        halo = halo.child(layer(theme::cyan(), 0.6));
        return halo.into_any_element();
    }
    halo = halo
        .child(layer(theme::accent(), (1.0 - p) * 0.9))
        .child(layer(theme::cyan(), p * 0.9));
    halo.with_animation(
        SharedString::from(format!("mix-halo-{mixing}")),
        Animation::new(Duration::from_millis(200)).with_easing(theme::ease_ui_std()),
        move |el, t| el.opacity(if mixing { t } else { 1.0 - t }),
    )
    .into_any_element()
}

/// 只淡入、不位移的换内容过渡。歌词列必须用它：正文列矩形被当前句层按帧读取，
/// 纵向位移会让当前句与静态列错位。
pub fn swap_fade<E>(id: &'static str, seq: u64, duration_ms: u64, reduce: bool, el: E) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    if reduce {
        return el.into_any_element();
    }
    el.with_animation(
        SharedString::from(format!("{id}-{seq}")),
        Animation::new(Duration::from_millis(duration_ms)).with_easing(theme::ease_ui_std()),
        Styled::opacity,
    )
    .into_any_element()
}

/// 信息换入的节奏。位移方向由调用方给的 `dir` 决定，这里只管时长、起点距离与错开。
#[derive(Clone, Copy)]
pub struct SwapMotion {
    pub duration_ms: u64,
    pub delay_ms: u64,
    pub offset: f32,
}

/// 曲目信息换入。下一曲自下而上、上一曲自上而下；终末地改成横向切入。
/// `reduce` 时直接换内容。
pub fn track_swap<E>(
    id: &'static str,
    seq: u64,
    dir: i8,
    motion: SwapMotion,
    reduce: bool,
    el: E,
) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    if reduce {
        return el.into_any_element();
    }
    let SwapMotion {
        duration_ms,
        delay_ms,
        offset,
    } = motion;
    let horizontal = theme::is_endfield();
    let offset = if horizontal { 10.0 } else { offset };
    let shift = f32::from(dir) * offset;
    let mut animations = Vec::with_capacity(2);
    if delay_ms > 0 {
        animations.push(Animation::new(Duration::from_millis(delay_ms)));
    }
    animations.push(
        Animation::new(Duration::from_millis(duration_ms.min(240)))
            .with_easing(theme::ease_ui_snap()),
    );

    el.with_animations(
        SharedString::from(format!("{id}-{seq}")),
        animations,
        move |el, ix, t| {
            let shown = if ix == 0 && delay_ms > 0 { 0.0 } else { t };
            let rest = (1.0 - shown).max(0.0);
            el.opacity(shown)
                .relative()
                .top(px(if horizontal { 0.0 } else { shift * rest }))
                .left(px(if horizontal { shift * rest } else { 0.0 }))
        },
    )
    .into_any_element()
}

/// 乱码落定。progress 从 0 到 1，数字逐位从左往右锁定，未锁定的位持续翻滚。
pub fn scramble(text: &str, progress: f32) -> String {
    if progress >= 1.0 {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let locked = (progress * chars.len() as f32).floor() as usize;
    let tick = (progress * 60.0) as u32;
    chars
        .iter()
        .enumerate()
        .map(|(index, ch)| {
            if !ch.is_ascii_digit() || index < locked {
                return *ch;
            }
            let salt = (index as u32)
                .wrapping_mul(0x9E37_79B9)
                .wrapping_add(tick.wrapping_mul(0x85EB_CA6B));
            char::from_digit((salt >> 16) % 10, 10).unwrap_or('0')
        })
        .collect()
}

/// 数据入场 + 乱码落定。延迟期间只占位不显示，之后按 duration 线性锁定。
/// `build` 每帧拿到 0→1 的进度，用 [`scramble`] 生成当前文字。
pub fn scramble_content<E, C>(
    id: impl Into<ElementId>,
    delay_ms: u64,
    duration_ms: u64,
    el: E,
    build: impl Fn(f32) -> C + 'static,
) -> AnimationElement<E>
where
    E: Styled + ParentElement + IntoElement + 'static,
    C: IntoElement + 'static,
{
    let mut animations = Vec::with_capacity(2);
    if delay_ms > 0 {
        animations.push(Animation::new(Duration::from_millis(delay_ms)));
    }
    animations.push(Animation::new(Duration::from_millis(duration_ms)));

    el.with_animations(id, animations, move |el, ix, t| {
        let waiting = delay_ms > 0 && ix == 0;
        let progress = if waiting { 0.0 } else { t };
        el.opacity(if waiting { 0.0 } else { 1.0 })
            .child(build(progress))
    })
}

fn reveal<E>(
    el: E,
    id: ElementId,
    delay_ms: u64,
    duration_ms: u64,
    offset: f32,
    easing: impl Fn(f32) -> f32 + 'static,
) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    let mut animations = Vec::with_capacity(2);
    if delay_ms > 0 {
        animations.push(Animation::new(Duration::from_millis(delay_ms)));
    }
    animations.push(Animation::new(Duration::from_millis(duration_ms)).with_easing(easing));

    el.with_animations(id, animations, move |el, ix, t| {
        // 延迟那一段停在起始状态；最后一段才真正动。
        let shown = if ix == 0 && delay_ms > 0 { 0.0 } else { t };
        el.opacity(shown)
            .relative()
            .left(px(-offset * (1.0 - shown)))
    })
}

/// 不知道进度的加载条。Endfield 为 24 格黄块条，Shittim 为同心光环与冰青流光条。
pub fn unknown_progress() -> AnyElement {
    unknown_progress_with_motion(false)
}

/// 根据系统减少动态偏好决定加载指示器是否持续动画。
pub fn unknown_progress_with_motion(reduce: bool) -> AnyElement {
    const CELLS: usize = 24;
    const RUN: usize = 6;

    if theme::is_shittim() {
        let bar = if reduce {
            div()
                .flex_1()
                .h(px(6.))
                .rounded_full()
                .bg(theme::elevated())
                .child(
                    div()
                        .h_full()
                        .w(relative(0.35))
                        .rounded_full()
                        .bg(theme::cyan()),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .h(px(6.))
                .rounded_full()
                .bg(theme::elevated())
                .overflow_hidden()
                .with_animation(
                    "shittim-unknown-bar",
                    Animation::new(Duration::from_millis(MOTION_LOADER_MS)).repeat(),
                    |track, t| {
                        let pos = (t * 1.3 - 0.3).clamp(0.0, 0.72);
                        track.child(
                            div()
                                .relative()
                                .left(relative(pos))
                                .w(relative(0.28))
                                .h_full()
                                .rounded_full()
                                .bg(linear_gradient(
                                    90.0,
                                    linear_color_stop(theme::accent(), 0.0),
                                    linear_color_stop(theme::cyan(), 1.0),
                                )),
                        )
                    },
                )
                .into_any_element()
        };

        return div()
            .flex_none()
            .w_full()
            .max_w(px(360.))
            .flex()
            .items_center()
            .gap(px(theme::GAP_MD))
            .child(crate::common::shittim::halo_spinner(
                "unknown-halo",
                32.0,
                !reduce,
            ))
            .child(bar)
            .into_any_element();
    }

    div()
        .flex_none()
        .w_full()
        .max_w(px(360.))
        .h(px(10.))
        .flex()
        .gap(px(2.))
        .with_animation(
            "unknown-progress",
            Animation::new(Duration::from_millis(MOTION_LOADER_MS)).repeat(),
            |bar, t| {
                let head = ((t * CELLS as f32) as usize) % CELLS;
                bar.children((0..CELLS).map(move |i| {
                    let lit = (i + CELLS - head) % CELLS < RUN;
                    div().flex_1().h_full().bg(if lit {
                        theme::accent()
                    } else {
                        theme::elevated()
                    })
                }))
            },
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::CoverSwap;

    #[test]
    fn 切歌推进曲目序号并记住方向() {
        let mut swap = CoverSwap::new();
        let before = swap.track_seq();
        swap.on_track(-1, None);
        assert_eq!(swap.track_seq(), before + 1);
        assert_eq!(swap.dir(), -1);
    }

    #[test]
    fn 封面就绪后重复渲染不再重开淡入() {
        let mut swap = CoverSwap::new();
        swap.on_track(1, None);
        let key = swap.fade_seq();
        swap.mark_ready(240);
        assert_eq!(swap.fade_seq(), key + 1);
        swap.mark_ready(240);
        assert_eq!(swap.fade_seq(), key + 1);
    }

    #[test]
    fn 骨架期间不启动释放计时() {
        let mut swap = CoverSwap::new();
        swap.on_track(1, None);
        assert!(swap.underlay(false, 0).is_none());
        assert!(swap.release_at.is_none());
    }

    /// 胶囊的显隐是系数，不是动画：混音中恒为 1，收尾只往下走，窗口过后彻底归零。
    #[test]
    fn 混音胶囊的余辉只减不增() {
        let mut presence = super::MixPresence::new();
        assert_eq!(presence.level(true, 200), 1.0);
        assert_eq!(presence.level(true, 200), 1.0, "混音中不该有半亮的时候");

        let first = presence.level(false, 200);
        assert!(first > 0.9, "刚停下时还在亮着，实际 {first}");
        let second = presence.level(false, 200);
        assert!(second <= first, "余辉只能衰减，不能回弹");

        std::thread::sleep(std::time::Duration::from_millis(210));
        assert_eq!(presence.level(false, 200), 0.0, "窗口过后必须归零");
        assert!(!presence.visible(false, 200));
    }
}
