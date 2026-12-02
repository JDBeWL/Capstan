//! 歌词全屏视图。盖在主区卡片上，当前句居中、逐字点亮、点击跳转。
//! 重绘只有两个来源，即换行与换字各一次，以及正在填的那一格每 `SWEEP_STEP` 一次。
//! 后者只在确有一格字正在被填时推帧，其余时间这一屏静止。

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use capstan_core::{LyricLine, Lyrics, Quality, Track, format_duration};

use crate::common::anim::{CoverSwap, MetaHandoff, MixPresence, smoothstep};
use crate::components::{LyricPicker, SettingsEntity};
use crate::cover::CoverCache;
use crate::entities::{
    AnalysisEntity, LibraryEntity, LyricOrigin, LyricsEntity, LyricsState, MIX_TITLE_HANDOFF,
    PlaybackEntity, PlaybackEvent, Scope, error_message,
};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::ShellEntity;
use crate::theme;

pub(crate) const SPLIT_MIN_W: f32 = 820.0;

/// 文字盒高与字号的比例。gpui 默认行高为字号的 1.618 倍，会使原文盒明显高于译文盒。
const LINE_BOX_RATIO: f32 = 1.3;
/// 药丸的上下内边距，左右内边距使用 `GAP_LG`。
const PILL_PAD_Y: f32 = theme::GAP_XS;
/// 相邻两行的净间距。字号档位与当前行状态不影响该间距。
const ROW_GAP: f32 = 22.0;
/// 邻行相对当前行的字号比例，避免固定像素差在小字号档下压缩过多。
const IDLE_RATIO: f32 = 0.7;
/// 邻行字号的可读下限，用于防止设置异常导致字号过小。
const IDLE_FLOOR: f32 = 16.0;
/// 译文相对原文的字号差，单位为像素。
const TRANSLATION_STEP: f32 = 4.0;
/// 近邻行的不透明度，替代 gpui 元素样式不支持的 `blur` 雾化效果。
const OPACITY_NEAR: f32 = 0.5;
/// 远邻行的不透明度。
const OPACITY_FAR: f32 = 0.22;
/// 未唱字符的不透明度，必须高于邻行以保持可读性。
const OPACITY_UNSUNG: f32 = 0.6;
const _: () = assert!(OPACITY_UNSUNG > OPACITY_NEAR);
/// 已唱段末尾的柔化带宽度，单位为字符格宽度；约三分之一字身可形成连续渐变。
const WIPE_FEATHER: f32 = 0.35;
/// 逐字填充的刷新间隔。单字时长 150–400 ms，60 Hz 下每格更新 9 至 24 次，
/// 更高频率难以分辨且只增加开销。
const SWEEP_STEP: Duration = Duration::from_millis(16);
/// 两次音频快照之间最多补多少时间。超过就等新快照，避免卡顿后外推过冲再回跳。
const MAX_SMOOTH: Duration = Duration::from_millis(150);

/// 换行滚动的刷新间隔。后端采用 `Present(0)`，呈现不等垂直同步，需提高绘制频率，
/// 避免 60 Hz 合成时重复使用同一帧。
const SCROLL_STEP: Duration = Duration::from_millis(12);

/// 换行滚动时长，采用起步快、接近目标时减速且不回弹的缓动。
const SCROLL_SECONDS: f32 = 0.26;
/// 缓动结束后的补帧额度。渲染前已检查 `is_animating`，需包含到达终点的那一帧。
const SCROLL_SETTLE: Duration = Duration::from_millis(24);

/// 滚轮一格折算的像素。平台给的是「行数」，按三行左右的高度换算，
/// 与常见列表的手感一致。
const WHEEL_LINE_HEIGHT: f32 = 56.0;

/// 手动浏览的保留时长。滚过之后先按用户的意思停住，但只停这么久：
/// 再往后播放翻到下一句，视线就该交还给当前句，否则歌词会一直停在半空，
/// 还得用户自己去点「回到当前」。
const MANUAL_HOLD: Duration = Duration::from_secs(3);

/// 空状态眉标字号，比正文的 `// ...` 大一档以保持视觉层级。
const NOTICE_EYEBROW: f32 = 15.0;
/// 入场位移时长，晚于遮罩淡入开始。
const MOTION_IN_MS: u64 = 320;

#[derive(Clone, Debug)]
enum Loaded {
    Idle,
    Loading,
    Ready(Rc<Lyrics>),
    /// 确认没有同名 `.lrc` / `.ass`，或读不出内容。
    Missing,
    Failed(String),
}

/// 相同 `Arc` 的重复通知复用已排布的 `Rc<Lyrics>`，避免重复克隆。
fn map_lyrics_state(
    state: &LyricsState,
    previous: Option<(&Arc<capstan_lyrics::LyricDocument>, &Rc<Lyrics>)>,
) -> (Loaded, Option<LyricOrigin>) {
    match state {
        LyricsState::Idle => (Loaded::Idle, None),
        LyricsState::Loading => (Loaded::Loading, None),
        LyricsState::Ready(resolved) => {
            let loaded = match previous {
                Some((document, lyrics)) if Arc::ptr_eq(document, &resolved.document) => {
                    Loaded::Ready(Rc::clone(lyrics))
                }
                _ => Loaded::Ready(Rc::new(resolved.document.lyrics.clone())),
            };
            (loaded, Some(resolved.origin.clone()))
        }
        LyricsState::Missing => (Loaded::Missing, None),
        LyricsState::Failed(error) => (Loaded::Failed(error_message(error).to_owned()), None),
    }
}

fn same_document(
    previous: Option<&Arc<capstan_lyrics::LyricDocument>>,
    next: Option<&Arc<capstan_lyrics::LyricDocument>>,
) -> bool {
    match (previous, next) {
        (Some(previous), Some(next)) => Arc::ptr_eq(previous, next),
        (None, None) => true,
        _ => false,
    }
}

fn map_initial_entity_state(
    state: &LyricsState,
) -> (
    Loaded,
    Option<LyricOrigin>,
    Option<Arc<capstan_lyrics::LyricDocument>>,
) {
    let (loaded, origin) = map_lyrics_state(state, None);
    let document = match state {
        LyricsState::Ready(resolved) => Some(Arc::clone(&resolved.document)),
        _ => None,
    };
    (loaded, origin, document)
}

/// 歌词列按时间缓动的滚动位置，由逐字节拍推进，避免每帧重绘整个窗口。
struct Scroll {
    from: f32,
    to: f32,
    started: Option<Instant>,
}

impl Scroll {
    fn value(&self) -> f32 {
        let Some(started) = self.started else {
            return self.to;
        };
        let t = (started.elapsed().as_secs_f32() / SCROLL_SECONDS).min(1.0);
        // 三次缓出，起步快、接近目标时减速。
        let eased = 1.0 - (1.0 - t).powi(3);
        self.from + (self.to - self.from) * eased
    }

    /// 目标变了才重开一段缓动。半像素以内视为没变，避免高度取整带来的抖动。
    fn animate_to(&mut self, to: f32) {
        if (to - self.to).abs() < 0.5 {
            return;
        }
        self.from = self.value();
        self.to = to;
        self.started = Some(Instant::now());
    }

    /// 换曲时直接定位，避免新歌词沿用上一首的滚动偏移。
    fn jump_to(&mut self, to: f32) {
        self.from = to;
        self.to = to;
        self.started = None;
    }

    fn is_animating(&self) -> bool {
        let Some(started) = self.started else {
            return false;
        };
        started.elapsed().as_secs_f32() < SCROLL_SECONDS + SCROLL_SETTLE.as_secs_f32()
    }
}

pub struct LyricsView {
    playback: Entity<PlaybackEntity>,
    shell: Entity<ShellEntity>,
    covers: Entity<CoverCache>,
    library: Entity<LibraryEntity>,
    /// 读 BPM 用。混音状态条要显示前后曲的速度。
    analysis: Entity<AnalysisEntity>,
    lyrics_entity: Entity<LyricsEntity>,
    lyric_picker: Entity<LyricPicker>,
    settings: Entity<SettingsEntity>,
    state: Loaded,
    /// 上一份实体文档；仅用于相同 `Arc` 的重复通知复用 `Rc<Lyrics>`。
    document: Option<Arc<capstan_lyrics::LyricDocument>>,
    /// 只用于既有封面交叉淡化识别换曲，不参与歌词加载。
    playback_path: Option<PathBuf>,
    origin: Option<LyricOrigin>,
    show_romaji: bool,
    /// 当前行与当前字。只在它们变化时 `notify`，把跟随进度的重绘压到每句每字一次。
    active: Option<usize>,
    word: Option<usize>,
    /// 逐字填充节拍器。只在需要连续刷新时运行，条件消失即退出，见 [`Self::ensure_sweep_clock`]。
    sweep_clock: Option<Task<()>>,
    /// 节拍器任务是否仍在跑。任务退出时自行置假，下次需要时重新拉起。
    sweep_live: bool,
    /// 邻行高度表，按歌词、正文宽度、字号与罗马音开关缓存，见 [`Self::ensure_heights`]。
    /// 缓存避免每帧对整首歌词重新折行。
    idle_heights: Vec<f32>,
    /// 实际排布高度，在 `idle_heights` 副本中替换当前行的高度。
    heights: Vec<f32>,
    /// `idle_heights` 的缓存键，歌词以 `Rc` 地址标识，换曲后地址即改变。
    heights_key: Option<(usize, f32, u32, bool)>,
    /// `heights` 尚未按当前 `active` 重建。换行、换歌词、改宽都会置位。
    heights_stale: bool,
    /// 列的滚动位置。换行时缓动过去，暂停时仍会走完。
    scroll: Scroll,
    /// 当前句视图。逐字节拍只通知它；它挂在遮罩层上与本视图并列，不是本视图的子树。
    active_row: Entity<ActiveRow>,
    /// 遮罩原点，以窗口坐标表示。结合正文列矩形可换算当前句的绘制坐标。
    overlay_origin: Rc<Cell<Option<Point<Pixels>>>>,
    /// 正文列矩形，以窗口坐标表示。
    body_rect: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// 正文列宽预算。`render` 写一次，本视图与当前句读它定折行点。
    budget: f32,
    /// 当前句的基准字号。来自设置的歌词字号，整列共用；窄窗口靠折行，不降字号。
    base: f32,
    /// 当前帧是否采用左右分栏排版，供 `ActiveRow` 同步对齐方式。
    split: bool,
    /// 本帧的滚动偏移。本视图据此平移整列，当前句据此把行定位到同一条锚线上。
    shown_offset: f32,
    /// 用户手动滚过之后的偏移。`Some` 表示暂停跟随播放，画面停在用户正在看的位置；
    /// 换曲、点歌词跳转或点「回到当前」时归零，重新跟着唱到的那句走。
    manual_offset: Option<f32>,
    /// 最后一次手动滚动或点击「回到当前」的时刻，用于 [`MANUAL_HOLD`] 的计时。
    /// 与 `manual_offset` 同生同灭。
    manual_at: Option<Instant>,
    /// 下一帧把滚动直接落到目标而不是缓动。换曲时置位，见 [`Scroll::jump_to`]。
    scroll_snap: bool,
    /// 歌词屏开着还是关着。关闭瞬间要显式刷新当前句层，见 [`Self::sync_active`]。
    active_visible: bool,
    /// 上一帧遮罩是否展开。重新打开的那一帧要把滚动直接吸附到当前句，见 [`Self::sync_active`]。
    was_open: bool,
    /// 切歌过渡：封面交叉淡化与信息滑入共用同一份序号与方向。
    swap: CoverSwap,
    /// 展示曲目的换题序号。混音跨过 `MIX_TITLE_HANDOFF` 时推进一次，点标题的换题动效。
    meta: MetaHandoff,
    /// 混音进度推进器，将 20 Hz 快照转换为连续时间轴。
    mix_ramp: MixRamp,
    /// 推进器的上一拍时刻，用来按真实间隔累加活动时钟。
    mix_at: Option<Instant>,
    /// 混音胶囊的显隐窗口。
    mix_capsule: MixPresence,
    /// 上一帧胶囊的阶段值。双碟合并为单张后，余辉沿该值继续衰减。
    capsule_stage: f32,
    /// 自身弱句柄，供 `render` 的帧时钟请求下一帧。
    frame_tick: WeakEntity<LyricsView>,
    /// 上一帧是否采用双碟编排，用于在收尾帧直接定位封面。
    was_dual: bool,
    /// 混音结束后等淡出播完再通知一帧，把胶囊和它的音柱动画摘掉。
    #[allow(dead_code)]
    mix_hide: Option<Task<()>>,
    /// 上一次渲染时屏上的大封面，切歌时留作交叉淡化的底层。
    shown_cover: Option<Arc<RenderImage>>,
    _subs: Vec<Subscription>,
}

/// 混音进度推进器。音频快照为 20 Hz 且量化到千分之一，低通仍会产生周期性速度波动。
/// 进度在采样数上线性增长，因此对最近快照作最小二乘估计斜率，按斜率匀速推进，
/// 快照仅用于缓慢纠偏，使展示速度保持连续。
#[derive(Clone, Copy, Debug)]
struct MixRamp {
    /// 交给渲染的展示值。
    shown: f32,
    /// 最近一档快照值。
    raw: f32,
    /// 只在出声时累加的活动时钟，样本按它计时。
    clock: f32,
    /// 最近六档快照，每档包含时刻与进度，约覆盖 0.3 s，摊薄量化误差。
    samples: [(f32, f32); 6],
    count: usize,
    /// 距最近一档快照的活动秒数。目标和它一起外推，快照的台阶才不会漏到画面上。
    since_raw: f32,
    /// 估出来的每秒增量。0 表示还没估出来。
    rate: f32,
    /// 是否已收到首档快照，用于区分混音起步与中途打开歌词页。
    started: bool,
}

impl Default for MixRamp {
    fn default() -> Self {
        Self {
            shown: 0.0,
            raw: 0.0,
            clock: 0.0,
            samples: [(0.0, 0.0); 6],
            count: 0,
            since_raw: 0.0,
            rate: 0.0,
            started: false,
        }
    }
}

impl MixRamp {
    /// 连续目标的纠偏时间常数，抑制帧量化噪声引起的速度波动。
    const PULL_SECS: f32 = 0.12;
    /// 斜率尚未可用时的纠偏时间常数，避免台阶目标导致启动滞后。
    const BOOT_SECS: f32 = 0.06;
    /// 外推时长上限，防止掉帧恢复后进度突进。
    const HORIZON: f32 = 0.12;
    /// 斜率估计所需的最少快照数。两档仅相隔 0.05 s，量化误差会显著放大。
    const MIN_SAMPLES: usize = 3;

    fn reset(&mut self) {
        *self = Self::default();
    }

    /// 推进一帧，返回展示值。`dt` 是距上一拍的真实间隔，`advance` 为假表示没在出声。
    fn step(&mut self, raw: f32, dt: f32, advance: bool) -> f32 {
        // 暂停时保持画面定格，不对齐快照值，避免暂停瞬间出现进度回跳。
        if !advance {
            return self.shown;
        }
        let raw = raw.clamp(0.0, 1.0);
        let dt = dt.clamp(0.0, 0.25);
        self.clock += dt;
        self.since_raw += dt;

        if !self.started {
            // 混音起步时从零开始，容忍首档快照已有几十毫秒的延迟，避免封面突然缩小。
            // 中途打开歌词页时进度已较大，直接对齐当前值，不重播之前的过渡。
            self.started = true;
            self.shown = if raw < 0.05 { 0.0 } else { raw };
            self.raw = raw;
            self.push(raw);
            return self.shown;
        }
        if raw + 0.02 < self.raw {
            // 快照倒退表明时间轴已重置，丢弃估计状态并直接对齐当前值。
            self.reset();
            self.started = true;
            self.shown = raw;
            self.push(raw);
            return self.shown;
        }
        if raw > self.raw + 1e-4 {
            self.raw = raw;
            self.since_raw = 0.0;
            self.push(raw);
            if let Some(slope) = self.slope() {
                // 滑动窗口估计的新斜率只占六成，避免速度随快照波动。
                self.rate = if self.rate > 0.0 {
                    self.rate * 0.4 + slope * 0.6
                } else {
                    slope
                };
            }
        }

        // 按斜率补足两档快照之间的连续目标，使纠偏不随快照间隔脉动。
        let target = (raw + self.rate * self.since_raw.min(Self::HORIZON)).min(1.0);
        self.shown += self.rate * dt;
        // 匀速推进，再缓慢纠正展示值与目标之间的残差。
        let tau = if self.rate > 0.0 {
            Self::PULL_SECS
        } else {
            Self::BOOT_SECS
        };
        let pull = 1.0 - 0.5f32.powf(dt / tau);
        self.shown += (target - self.shown) * pull;
        self.shown = self.shown.clamp(0.0, 1.0);
        self.shown
    }

    fn push(&mut self, value: f32) {
        if self.count == self.samples.len() {
            self.samples.copy_within(1.., 0);
            self.count -= 1;
        }
        self.samples[self.count] = (self.clock, value);
        self.count += 1;
    }

    /// 以最小二乘估计窗口内的进度斜率，窗口不足时返回 `None`。
    fn slope(&self) -> Option<f32> {
        if self.count < Self::MIN_SAMPLES {
            return None;
        }
        let (t0, p0) = self.samples[0];
        let n = self.count as f32;
        let (mut sum_t, mut sum_p) = (0.0, 0.0);
        for &(t, p) in &self.samples[..self.count] {
            sum_t += t - t0;
            sum_p += p - p0;
        }
        let (mean_t, mean_p) = (sum_t / n, sum_p / n);
        let (mut cov, mut var) = (0.0, 0.0);
        for &(t, p) in &self.samples[..self.count] {
            let offset = (t - t0) - mean_t;
            cov += offset * ((p - p0) - mean_p);
            var += offset * offset;
        }
        (var > 1e-6).then(|| (cov / var).max(0.0))
    }
}

impl LyricsView {
    pub fn new(
        playback: Entity<PlaybackEntity>,
        shell: Entity<ShellEntity>,
        covers: Entity<CoverCache>,
        library: Entity<LibraryEntity>,
        analysis: Entity<AnalysisEntity>,
        lyrics_entity: Entity<LyricsEntity>,
        lyric_picker: Entity<LyricPicker>,
        settings: &Entity<SettingsEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        // 进度只触发播放实体的 `notify`，不发送事件，因此使用 `observe`。
        let observe = cx.observe(&playback, |this, _, cx| this.on_playback(cx));
        // 暂停时播放实体不通知，需在外壳状态变化时同步当前句。
        let watch = cx.observe(&shell, |this, _, cx| this.sync_active(cx));
        // 字号变化后作废旧缓存键并请求重绘，高度表将在渲染时重建。
        let size_watch = cx.observe(settings, |this, settings, cx| {
            let base = settings.read(cx).lyric_size().base();
            if (base - this.base).abs() > f32::EPSILON {
                this.base = base;
                this.heights_key = None;
                this.heights_stale = false;
                this.scroll_snap = true;
                cx.notify();
            }
            let romaji = settings.read(cx).lyrics_show_romaji();
            if romaji != this.show_romaji {
                this.show_romaji = romaji;
                this.invalidate_romaji_heights(cx);
            }
        });
        let entity_watch = cx.observe(&lyrics_entity, |this, _, cx| this.sync_entity_state(cx));
        let base = settings.read(cx).lyric_size().base();
        let show_romaji = settings.read(cx).lyrics_show_romaji();
        let (state, origin, document) = map_initial_entity_state(lyrics_entity.read(cx).state());
        let cover_sub = cx.observe(&covers, |this, _, cx| {
            if this.shell.read(cx).shows_lyrics() {
                cx.notify();
            }
        });
        let lib_sub = cx.observe(&library, |this, _, cx| {
            if this.shell.read(cx).shows_lyrics() {
                cx.notify();
            }
        });
        // 离线分析可能晚于开屏完成，结果到达时需刷新 BPM 显示。
        let analysis_sub = cx.observe(&analysis, |this, _, cx| {
            if this.shell.read(cx).shows_lyrics() {
                cx.notify();
            }
        });
        // 混音起止各点燃一帧：开始这一帧之后由 `render` 里的 `on_next_frame` 逐帧接力，
        // 结束这一帧负责把胶囊与其音柱动画从树里摘掉。
        let mix_sub = cx.subscribe(&playback, |this, _, event: &PlaybackEvent, cx| {
            // 用户跳转（点歌词行、拖进度条、快进快退）就是把注意力放回这一句，
            // 手动浏览到此结束，画面重新跟着播放走。
            if matches!(event, PlaybackEvent::Sought) {
                if this.manual_offset.take().is_some() {
                    this.manual_at = None;
                    this.scroll_snap = false;
                    cx.notify();
                }
                return;
            }
            if !matches!(event, PlaybackEvent::MixingChanged) {
                return;
            }
            if this.playback.read(cx).is_mixing() {
                this.mix_hide = None;
            } else {
                // 页面关闭时无法依赖渲染收尾，需清除旧底图，避免下次打开重复淡入。
                if !this.shell.read(cx).shows_lyrics() {
                    this.swap.adopt_shown();
                }
                let executor = cx.background_executor().clone();
                this.mix_hide = Some(cx.spawn(async move |this, cx| {
                    executor.timer(Duration::from_millis(220)).await;
                    this.update(cx, |_, cx| cx.notify()).ok();
                }));
            }
            if this.shell.read(cx).shows_lyrics() {
                // 当前句是兄弟视图，混音态变化需立即刷新，否则会保留旧预览亮度。
                this.refresh_active_row(cx);
                cx.notify();
            }
        });
        // 当前句仅持有弱句柄，状态统一保存在本视图，避免重复维护。
        let weak = cx.weak_entity();
        let active_row = cx.new(|_| ActiveRow::new(weak.clone()));
        Self {
            playback,
            shell,
            covers,
            library,
            analysis,
            lyrics_entity,
            lyric_picker,
            settings: settings.clone(),
            state,
            document,
            playback_path: None,
            origin,
            show_romaji,
            active: None,
            word: None,
            sweep_clock: None,
            sweep_live: false,
            heights: Vec::new(),
            idle_heights: Vec::new(),
            heights_key: None,
            heights_stale: false,
            scroll: Scroll {
                from: 0.0,
                to: 0.0,
                started: None,
            },
            active_row,
            overlay_origin: Rc::new(Cell::new(None)),
            body_rect: Rc::new(Cell::new(None)),
            budget: 0.0,
            base,
            split: false,
            shown_offset: 0.0,
            manual_offset: None,
            manual_at: None,
            scroll_snap: false,
            active_visible: false,
            was_open: false,
            swap: CoverSwap::new(),
            meta: MetaHandoff::default(),
            mix_ramp: MixRamp::default(),
            mix_at: None,
            mix_capsule: MixPresence::new(),
            capsule_stage: 0.0,
            frame_tick: weak,
            was_dual: false,
            mix_hide: None,
            shown_cover: None,
            _subs: vec![
                observe,
                watch,
                size_watch,
                entity_watch,
                cover_sub,
                lib_sub,
                analysis_sub,
                mix_sub,
            ],
        }
    }

    /// 当前句是否处于逐字演唱区间。仅该区间需要连续刷新。
    /// 不采用 10 Hz 更新的 `word` 作为判据，避免换字滞后导致提前停帧。
    fn sweep_running(&self, cx: &App) -> bool {
        if !self.shell.read(cx).shows_lyrics() || !self.playback.read(cx).is_playing() {
            return false;
        }
        let Loaded::Ready(lyrics) = &self.state else {
            return false;
        };
        let Some(line) = self.active.and_then(|index| lyrics.lines.get(index)) else {
            return false;
        };
        let (Some(first), Some(last)) = (line.words.first(), line.words.last()) else {
            return false;
        };
        let position = self.playback.read(cx).position();
        position >= first.start && position < last.end
    }

    /// 当前是否需要连续刷新：滚动缓动未走完，或当前句正在逐字演唱。
    fn needs_clock(&self, cx: &App) -> bool {
        self.scroll.is_animating() || self.sweep_running(cx)
    }

    /// 按需拉起逐字节拍器。每次唤醒先自检，条件不再满足就退出；
    /// 因此歌词页关闭、暂停或停在句间时，主线程不会被 16ms 定时器空转。
    fn ensure_sweep_clock(&mut self, cx: &mut Context<Self>) {
        if !self.needs_clock(cx) {
            // 丢弃未完成的任务即取消；已完成的任务在这里释放也无害。
            self.sweep_clock = None;
            self.sweep_live = false;
            return;
        }
        if self.sweep_live {
            return;
        }
        self.sweep_live = true;
        let executor = cx.background_executor().clone();
        let clock = cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some(step)) = this.update(cx, |this, cx| {
                    let scrolling = this.scroll.is_animating();
                    let sweeping = this.sweep_running(cx);
                    if !scrolling && !sweeping {
                        return None;
                    }
                    if scrolling {
                        // 整列随滚动偏移平移，必须重绘。
                        cx.notify();
                    }
                    if sweeping {
                        // 当前句是兄弟视图，单独通知不会标脏整列。
                        this.active_row.update(cx, |_, cx| cx.notify());
                    }
                    Some(if scrolling { SCROLL_STEP } else { SWEEP_STEP })
                }) else {
                    break;
                };
                executor.timer(step).await;
            }
            // 任务退出后允许下一个满足条件的唤醒重新拉起。
            let _ = this.update(cx, |this, _| this.sweep_live = false);
        });
        self.sweep_clock = Some(clock);
    }

    /// 已解析好的歌词。当前句每帧从它读取，取不到即为空状态。
    fn lyrics(&self) -> Option<&Lyrics> {
        match &self.state {
            Loaded::Ready(lyrics) => Some(lyrics),
            Loaded::Idle | Loaded::Loading | Loaded::Missing | Loaded::Failed(_) => None,
        }
    }

    /// 当前偏移下真正落在正文框里的行范围，供手动浏览时扩大绘制窗口。
    /// 首帧还没有正文矩形，返回空范围（`first > last`），由当前句附近那一段兜底。
    fn rows_in_view(&self) -> (usize, usize) {
        let Some(body) = self.body_rect.get() else {
            return (usize::MAX, 0);
        };
        if self.heights.is_empty() {
            return (usize::MAX, 0);
        }
        // 列顶 = 正文框中线 - 偏移，所以内容坐标 [偏移 - 半高, 偏移 + 半高] 就是可见带。
        let half = f32::from(body.size.height) / 2.0;
        rows_in_band(
            &self.heights,
            self.shown_offset - half,
            self.shown_offset + half,
        )
    }

    /// 推进混音进度并返回展示值，混音结束时归零。
    /// 仅由 `render` 调用，`dt` 取自相邻渲染帧的真实间隔，不受独立定时器干扰。
    fn advance_mix(&mut self, mixing: bool, raw: f32, playing: bool) -> f32 {
        if !mixing {
            self.mix_ramp.reset();
            self.mix_at = None;
            return 0.0;
        }
        let now = Instant::now();
        let dt = self
            .mix_at
            .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f32());
        self.mix_at = Some(now);
        self.mix_ramp.step(raw, dt, playing)
    }

    /// 混音前半段后曲的歌词先压暗预览，跨到后半段随标题换题一起亮起：
    /// 左封面重心右移、左下标题翻页、右侧歌词点亮，三件事在同一个进度点上共振。
    fn lyrics_preview(&self, mixing: bool) -> f32 {
        if !mixing {
            return 1.0;
        }
        let shown = self.mix_ramp.shown;
        if shown < MIX_TITLE_HANDOFF {
            lerp(0.25, 0.45, shown / MIX_TITLE_HANDOFF)
        } else {
            lerp(
                0.45,
                1.0,
                (shown - MIX_TITLE_HANDOFF) / (1.0 - MIX_TITLE_HANDOFF),
            )
        }
    }

    /// 歌词、宽度或字号变化时重建邻行高度表，换行时仅更新副本中的当前行。
    /// 返回 `true` 表示缓存已重建，调用方应直接吸附滚动位置。
    fn ensure_heights(&mut self, lyrics: &Rc<Lyrics>, budget: f32, base: f32) -> bool {
        // 字号纳入缓存键，防止设置变更后继续使用旧行高。
        let key = (
            Rc::as_ptr(lyrics) as usize,
            budget,
            base.to_bits(),
            self.show_romaji,
        );
        let rebuilt = self.heights_key != Some(key);
        if rebuilt {
            self.idle_heights = lyrics
                .lines
                .iter()
                .map(|line| row_height(line, false, budget, base, self.show_romaji))
                .collect();
            self.heights_key = Some(key);
            self.heights_stale = true;
        }
        if self.heights_stale {
            self.heights.clear();
            self.heights.extend_from_slice(&self.idle_heights);
            if let Some(index) = self.active.filter(|index| *index < self.heights.len()) {
                self.heights[index] =
                    row_height(&lyrics.lines[index], true, budget, base, self.show_romaji);
            }
            self.heights_stale = false;
        }
        rebuilt
    }

    /// 作废与当前这份歌词绑定的派生数据。换曲与换歌词都必须调用，
    /// 否则高度表会用上一首的行高排这一首。
    fn forget_lyrics(&mut self, cx: &mut Context<Self>) {
        self.active = None;
        self.word = None;
        self.idle_heights.clear();
        self.heights.clear();
        self.heights_key = None;
        self.heights_stale = false;
        // 丢弃旧歌的滚动进度，新歌词出现时按自己的高度表直接定位。
        self.scroll.jump_to(0.0);
        self.shown_offset = 0.0;
        self.manual_offset = None;
        self.manual_at = None;
        self.scroll_snap = true;
        self.refresh_active_row(cx);
    }

    /// 播放实体每次 `notify` 都会走到这里，约 10Hz；歌词内容只由实体通知更新。
    fn on_playback(&mut self, cx: &mut Context<Self>) {
        let current = self
            .playback
            .read(cx)
            .current()
            .map(|track| track.path.clone());
        match current {
            Some(path) if self.playback_path.as_deref() != Some(path.as_path()) => {
                self.playback_path = Some(path);
                // 混音期的双封面由进度直接驱动，普通交叉淡化的旧图状态作废。
                if self.playback.read(cx).is_mixing() {
                    self.swap.clear();
                } else {
                    let dir = self.library.read(cx).switch_dir();
                    self.swap.on_track(dir, self.shown_cover.clone());
                }
            }
            None => {
                self.playback_path = None;
                self.shown_cover = None;
                self.swap.clear();
            }
            Some(_) => {}
        }
        self.sync_active(cx);
    }

    fn sync_entity_state(&mut self, cx: &mut Context<Self>) {
        let entity = self.lyrics_entity.read(cx);
        let state = entity.state();
        let next_document = match state {
            LyricsState::Ready(resolved) => Some(Arc::clone(&resolved.document)),
            _ => None,
        };
        let previous = self.document.as_ref().zip(match &self.state {
            Loaded::Ready(lyrics) => Some(lyrics),
            _ => None,
        });
        let (state, origin) = map_lyrics_state(state, previous);
        let changed = !same_document(self.document.as_ref(), next_document.as_ref());
        self.document = next_document;
        self.origin = origin;
        self.state = state;
        if changed {
            self.forget_lyrics(cx);
        }
        cx.notify();
        // 暂停时播放实体不会再通知，结果到达后必须补算当前句。
        self.sync_active(cx);
    }

    fn invalidate_romaji_heights(&mut self, cx: &mut Context<Self>) {
        self.heights_key = None;
        self.heights_stale = true;
        self.scroll_snap = true;
        self.refresh_active_row(cx);
        cx.notify();
    }

    /// 当前句逐字层，作为兄弟视图挂载，见 [`ActiveRow`]。
    pub fn active_row(&self) -> &Entity<ActiveRow> {
        &self.active_row
    }

    /// 换行、换词或换歌词后刷新当前句。
    fn refresh_active_row(&self, cx: &mut Context<Self>) {
        self.active_row.update(cx, |_, cx| cx.notify());
    }

    /// 结束手动浏览，画面重新跟着唱到的那一句走。偏移与计时必须同进同退。
    fn resume_follow(&mut self) {
        self.manual_offset = None;
        self.manual_at = None;
    }

    /// 重算当前行与当前字。遮罩关着就不动，两者都没变也不重绘。
    fn sync_active(&mut self, cx: &mut Context<Self>) {
        let showing = self.shell.read(cx).shows_lyrics();
        if showing != self.active_visible {
            self.active_visible = showing;
            // 当前句独立缓存，需显式刷新以跟随遮罩开关，避免关闭后仍显示高亮句。
            self.refresh_active_row(cx);
        }
        if showing && !self.was_open {
            // 关闭期间播放位置可能已变化，打开时直接吸附，避免从旧位置缓慢滚回。
            self.scroll_snap = true;
            self.refresh_active_row(cx);
        }
        self.was_open = showing;
        if !showing {
            self.ensure_sweep_clock(cx);
            return;
        }
        let Loaded::Ready(lyrics) = &self.state else {
            self.ensure_sweep_clock(cx);
            return;
        };
        let position = self.playback.read(cx).position();
        let next = lyrics.active_index(position);
        let next_word = next.and_then(|index| lyrics.lines[index].word_index(position));
        if next != self.active {
            self.active = next;
            self.word = next_word;
            // 仅当前行高度变化，邻行高度表保持不变。
            self.heights_stale = true;
            // 手动浏览有保质期：停够 `MANUAL_HOLD` 之后播放翻到下一句，视线就该交还。
            // 只认换行做触发点，不按时间强行拉回，免得用户正读到一半画面被抽走。
            if self.manual_offset.is_some() && manual_expired(self.manual_at, Instant::now()) {
                self.resume_follow();
            }
            // 换行影响整列的字号与透明度，两处视图均需重绘。
            self.refresh_active_row(cx);
            cx.notify();
        } else if next_word != self.word {
            self.word = next_word;
            // 换字时只有当前句的字色变化，静态行不动。
            self.refresh_active_row(cx);
        }
        // 进入或离开逐字区间时启停节拍器，句间与暂停态不占用主线程定时器。
        self.ensure_sweep_clock(cx);
    }
}

fn seek_handler(
    playback: &Entity<PlaybackEntity>,
    start: Duration,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let playback = playback.clone();
    move |_, _, cx| playback.update(cx, |playback, cx| playback.seek(start, cx))
}

/// 估算字符宽度。CJK、假名与全角标点按 1 em，ASCII 按 0.52 em，空格按 0.30 em。
/// 粗体额外乘以 1.06；仅用于折行，略微高估可减少实际渲染溢出。
fn char_width(c: char, size: f32, bold: bool) -> f32 {
    let em = match c {
        ' ' => 0.30,
        c if c < '\u{2E80}' => 0.52,
        _ => 1.0,
    };
    em * size * if bold { 1.06 } else { 1.0 }
}

/// 一行在给定字号下的估计宽度。
fn text_width(text: &str, size: f32, bold: bool) -> f32 {
    text.chars().map(|c| char_width(c, size, bold)).sum()
}

/// 判断字符后是否允许折行，使「越えたら」等短语不会被拆分到两行。
fn breaks_after(c: char) -> bool {
    matches!(
        c,
        '、' | '，' | '。' | '！' | '？' | '；' | '：' | '…' | ' '
    )
}

/// 标点断点的最小行宽占比，避免过早断行导致上一行过短。
const BREAK_MIN_RATIO: f32 = 0.45;

/// 文本可容纳时原样返回，否则贪心折行并优先使用标点断点。
fn wrap_text(text: &str, size: f32, bold: bool, column: f32) -> String {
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
fn text_budget(window: f32, sidebar: f32, panel_open: bool) -> f32 {
    let panel = if panel_open {
        theme::GUTTER + theme::RIGHT_PANEL_W
    } else {
        0.0
    };
    (window - 2.0 * theme::GUTTER - sidebar - panel - 2.0 * theme::GAP_XL - 2.0 * theme::GAP_LG)
        .max(0.0)
}

/// 邻行字号按基准比例缩小，并限制在可读下限以上。
fn idle_size(base: f32) -> f32 {
    (base * IDLE_RATIO).round().max(IDLE_FLOOR)
}

fn visual_rows(text: &str, size: f32, budget: f32, bold: bool) -> usize {
    (text_width(text, size, bold) / budget.max(1.0))
        .ceil()
        .max(1.0) as usize
}

fn translation_size(original: f32) -> f32 {
    original - TRANSLATION_STEP
}

/// 药丸内文字宽度，需扣除左右各一个 `GAP_LG` 的内边距。
fn text_column(budget: f32) -> f32 {
    (budget - 2.0 * theme::GAP_LG).max(1.0)
}

/// 药丸外层宽度上限。容器与药丸各扣一次内边距，结果才与折行宽度一致。
fn inner_max(budget: f32) -> f32 {
    budget
}

/// 文字盒同时作为 `line_height` 与元素高度，使布局不依赖字体度量。
/// 盒高随字号等比变化，可保持不同字号行的墨迹中心等距。
fn line_box(size: f32) -> f32 {
    (size * LINE_BOX_RATIO).round()
}

fn text_rows(text: Option<&str>) -> Vec<&str> {
    text.map(|text| text.lines().filter(|row| !row.trim().is_empty()).collect())
        .unwrap_or_default()
}

/// 提取非空译文行，各行的换行情况分别参与高度计算。
fn translation_rows(line: &LyricLine) -> Vec<&str> {
    text_rows(line.translation.as_deref())
}

/// 罗马音与译文是两路独立内容；关闭罗马音不能把译文一起藏掉。
fn romaji_rows(line: &LyricLine, show_romaji: bool) -> Vec<&str> {
    if show_romaji {
        text_rows(line.romaji.as_deref())
    } else {
        Vec::new()
    }
}

fn has_romaji(lyrics: &Lyrics) -> bool {
    lyrics.lines.iter().any(|line| {
        line.romaji
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
    })
}

/// 计算原文、译文与可选罗马音的总高度。次级文字使用常规字重。
fn pill_height(line: &LyricLine, size: f32, budget: f32, bold: bool, show_romaji: bool) -> f32 {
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
fn row_height(line: &LyricLine, is_active: bool, budget: f32, base: f32, show_romaji: bool) -> f32 {
    let size = if is_active { base } else { idle_size(base) };
    pill_height(line, size, budget, is_active, show_romaji) + 2.0 * PILL_PAD_Y + ROW_GAP
}

/// 计算当前行中心到列顶部的距离，用于从中线锚点定位长歌词列。
fn active_center_from_top(heights: &[f32], active: usize) -> f32 {
    let Some(last) = heights.len().checked_sub(1) else {
        return 0.0;
    };
    let active = active.min(last);
    heights[..active].iter().sum::<f32>() + heights[active] / 2.0
}

/// 将采样率格式化为千赫，不能整除 1000 时保留一位小数。
fn sample_rate_label(rate: u32) -> String {
    if rate.is_multiple_of(1000) {
        format!("{} kHz", rate / 1000)
    } else {
        format!("{:.1} kHz", rate as f32 / 1000.0)
    }
}

fn split_budget(avail_w: f32, left_w: f32) -> f32 {
    let inner_w = avail_w.min(theme::CONTENT_MAX_W);
    (inner_w - 96.0 - left_w - 56.0).max(220.0)
}

/// 双碟编排里单张封面的一帧。原点在舞台左上角，单位都是逻辑像素。
#[derive(Clone, Copy, Debug, PartialEq)]
struct CoverFrame {
    x: f32,
    y: f32,
    size: f32,
    opacity: f32,
}

/// 三阶段封面编排结果，包含两张封面、胶囊与底部连线亮度。
#[derive(Clone, Copy, Debug, PartialEq)]
struct DualCoverLayout {
    prev: CoverFrame,
    next: CoverFrame,
    /// `AutoMix` 胶囊的不透明度。分裂站稳后淡入，后曲一放大就快速退净。
    capsule: f32,
    /// 底部能量连线的亮度。
    rail: f32,
}

/// 入场拆分与退场接管的进度边界，用于调整两段过渡时长。
const SPLIT_END: f32 = 0.14;
const HANDOFF_BEGIN: f32 = 0.86;
/// 胶囊在阶段三前四分之一退场，避免遮挡放大中的封面。
const CAPSULE_OUT: f32 = 0.25;
/// 并排时两张封面之间的净空。
const PAIR_GAP: f32 = 12.0;
/// 中段后曲封面的不透明度，交接结束时升至 1。
const FOCUS_SECONDARY: f32 = 0.68;

/// 进度位于端点时返回对应端点值，保证首尾帧与常态单张一致。
fn lerp(from: f32, to: f32, t: f32) -> f32 {
    if t <= 0.0 {
        from
    } else if t >= 1.0 {
        to
    } else {
        from + (to - from) * t
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let rest = 1.0 - t.clamp(0.0, 1.0);
    1.0 - rest * rest * rest
}

fn ease_in_out_cubic(t: f32) -> f32 {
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
fn travel(t: f32, ease: impl Fn(f32) -> f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    ease(t) * (1.0 - TRAVEL_FLOOR) + t * TRAVEL_FLOOR
}

/// 匀速位移的占比，兼顾末段可见速度与缓动效果。
const TRAVEL_FLOOR: f32 = 0.16;

/// 按舞台边长 `stage` 与混音进度 `p` 计算双封面三段编排，不读取视图或主题状态。
/// 中段固定整数几何，仅改变亮度，避免亚像素位移在整像素画面上形成抖动。
/// 进度为零时等价于前曲单张，为一时等价于后曲单张。
fn dual_cover_layout(stage: f32, p: f32) -> DualCoverLayout {
    let s = stage.max(1.0);
    // 并排基准取整，避免中段产生亚像素位移。
    let pair = ((s - PAIR_GAP) / 2.0).floor().max(1.0);
    let pair_y = ((s - pair) / 2.0).floor();
    let p = p.clamp(0.0, 1.0);
    // 连线的呼吸：两端熄灭、正中过半时最亮，与重心交接同步。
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
fn capsule_stage(paired: Option<f32>, reduce: bool, mixing: bool, remembered: f32) -> f32 {
    match paired {
        Some(_) if reduce => 1.0,
        Some(frames) => frames,
        None if mixing => 1.0,
        None => remembered,
    }
}

/// 双碟下方那条极细的能量连线。落在 S×S 舞台内部的留白里，不撑开外层排版。
/// 光段随进度从左向右流过，进度本身是平滑过的，这里不必再补动画。
fn mix_rail(stage: f32, p: f32, alpha: f32) -> AnyElement {
    let d = (stage - PAIR_GAP) / 2.0;
    let y = f32::midpoint(stage, d) + 14.0;
    let width = (stage - 16.0).max(1.0);
    div()
        .absolute()
        .left(px(8.))
        .top(px(y))
        .w(px(width))
        .h(px(2.))
        .rounded_full()
        .bg(theme::text().opacity(0.06))
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative((-0.3 + 1.3 * p).clamp(-0.3, 1.0)))
                .w(relative(0.26))
                .rounded_full()
                .bg(theme::cyan().opacity(alpha)),
        )
        .into_any_element()
}

impl LyricsView {
    fn lyrics_tools(&self, has_romaji: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut tools = div().flex().items_center().gap(px(theme::GAP_SM));
        if self.manual_offset.is_some() {
            // 手动浏览中。给一个明确的出口：否则只能靠点歌词行（会跳转）或拖进度条回去。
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

    fn retry_lyrics(&mut self, cx: &mut Context<Self>) {
        self.lyrics_entity.update(cx, LyricsEntity::retry);
    }

    fn search_lyrics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

fn notice_with_actions(notice: Div, actions: Vec<AnyElement>) -> Div {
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
            let avail = (shell.width() - shell.sidebar().width() - panel).max(0.0);
            let single = text_budget(
                shell.width(),
                shell.sidebar().width(),
                shell.right_panel().is_some(),
            );
            (avail, single)
        };
        let split = avail_w >= SPLIT_MIN_W;
        let left_w = if avail_w >= 1060.0 { 360.0 } else { 290.0 };
        let cover_px = if avail_w >= 1060.0 { 340.0 } else { 270.0 };
        let budget = if split {
            split_budget(avail_w, left_w)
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
        // 滚轮浏览歌词：滚轮向上看更早的句子。手动滚过之后暂停跟随播放，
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
                // 每次滚轮都把保质期重新起算：手一直没停就是还在读。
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
                left_w,
                cover_px,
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
                .child(
                    div()
                        .size_full()
                        .max_w(px(theme::CONTENT_MAX_W))
                        .mx_auto()
                        .px(px(48.))
                        .py(px(32.))
                        .flex()
                        .items_center()
                        .gap(px(56.))
                        .child(left_pane)
                        .child(lyrics_col),
                )
                .child(div().absolute().top(px(20.)).right(px(24.)).child(tools))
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
                .pt(px(theme::GAP_XL))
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
            .when(!theme::is_endfield(), |el| {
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
            .child(crate::common::ornament::tri_strip())
            .child(inner)
            .with_animation(
                "lyrics-overlay-in",
                Animation::new(Duration::from_millis(200)).with_easing(theme::ease_std()),
                Styled::opacity,
            )
    }
}

impl LyricsView {
    /// 绘制左栏封面舞台与曲目信息。
    /// `current` 为音频层当前曲，`display` 为展示曲目；混音期封面按进度交接，文字过半换题。
    #[allow(clippy::too_many_arguments)]
    fn split_left_pane(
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
            let state =
                crate::common::cover::cover_state(&self.covers, &self.library, t.id, cover_px, cx);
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

        let prev_cover = prev_track
            .as_ref()
            .and_then(|t| self.covers.read(cx).ready(t.id, cover_px));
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
        let liked = display.is_some_and(|t| self.library.read(cx).is_liked(t.id));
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
            artist_raw.as_deref(),
            &self.library,
            &self.shell,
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
                                crate::shell::enter_scope_from_here(
                                    Scope::Album(album.clone()),
                                    &nav_shell,
                                    &nav_lib,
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

        let cover_shadow = vec![BoxShadow {
            color: rgba(0x0000_0036).into(),
            offset: point(px(0.0), px(14.0)),
            blur_radius: px(32.0),
            spread_radius: px(0.0),
            inset: false,
        }];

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
        let single = div()
            .absolute()
            .inset_0()
            .rounded(px(theme::radius_lg()))
            .overflow_hidden()
            .bg(theme::elevated())
            .shadow(cover_shadow.clone())
            .child(cover_el);

        let mut cover_stack = div().relative().size(px(cover_px));
        if capsule_visible {
            cover_stack = cover_stack.child(crate::common::anim::mix_halo(
                mix_p,
                theme::radius_lg(),
                reduce,
                capsule_live,
            ));
        }

        // 胶囊的固定落点：右半格的底边再收 6px。全是整数，整段过渡都不变。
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
                        .shadow(cover_shadow.clone())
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
                cover_stack = cover_stack.child(single);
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
fn meta_compact(track: Option<&Track>, duration: Duration) -> AnyElement {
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
    /// 按 [`row_height`] 排布歌词正文，并通过滚动偏移将当前句置于容器中央。
    /// 当前句由兄弟视图绘制，正文仅留等高槽位；`closing` 为真时当前句层已清空，
    /// 改由正文静态绘制，使整屏随遮罩一起淡出。
    fn lyrics_body(
        &self,
        lyrics: &Rc<Lyrics>,
        closing: bool,
        preview: f32,
        wheel: impl Fn(&ScrollEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let anchor = self.active.unwrap_or(0);
        // 当前句附近这一段的必须画：当前句由兄弟视图叠在上面，静态列要给它留出等高占位。
        let (active_first, active_last) = visible_window(self.active, lyrics.lines.len());
        // 手动浏览时视口可能已经离开当前句很远，把偏移对应的那一段也算进来。
        let (view_first, view_last) = self.rows_in_view();
        let first = active_first.min(view_first);
        let last = active_last.max(view_last);
        let above: f32 = self.heights[..first].iter().sum();
        let below: f32 = self.heights[last + 1..].iter().sum();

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

        for (index, line) in lyrics
            .lines
            .iter()
            .enumerate()
            .skip(first)
            .take(last + 1 - first)
        {
            // 为兄弟视图预留等高空位；退场时该视图已清空，改由正文静态绘制。
            if self.active == Some(index) {
                let slot = if closing {
                    // 退场期间冻结在最后一次记录的逐字进度。
                    lyric_row(
                        index,
                        line,
                        true,
                        self.word.filter(|w| *w < line.words.len()),
                        Duration::ZERO,
                        self.heights[index],
                        self.budget,
                        self.base,
                        self.split,
                        anchor,
                        &self.playback,
                        self.show_romaji,
                    )
                    .into_any_element()
                } else {
                    div()
                        .flex_none()
                        .w_full()
                        .h(px(self.heights[index]))
                        .into_any_element()
                };
                column = column.child(slot);
                continue;
            }
            column = column.child(lyric_row(
                index,
                line,
                false,
                None,
                Duration::ZERO,
                self.heights[index],
                self.budget,
                self.base,
                self.split,
                anchor,
                &self.playback,
                self.show_romaji,
            ));
        }
        column = column.child(div().flex_none().h(px(below)));

        // 记录正文列矩形，供 `ActiveRow` 使用相同区域定位与裁切。
        let body_cell = Rc::clone(&self.body_rect);
        let capture_body = move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
            body_cell.set(Some(bounds));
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

/// 页面顶部，包含眉标、关闭按钮、歌名、元信息与分隔线。
fn header(
    track: Option<&Track>,
    duration: Duration,
    wide: bool,
    tools: Div,
    origin: Option<&LyricOrigin>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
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
        .child(div().mt(px(theme::GAP_XS)).child(meta_row(
            track,
            shown_duration,
            wide,
            origin,
            library,
            shell,
        )))
        .child(
            div()
                .mt(px(theme::GAP_LG))
                .child(crate::common::section::rule()),
        )
}

fn navigable_artist_field(
    id: &'static str,
    artist: Option<&str>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
) -> Stateful<Div> {
    let nav_library = library.clone();
    let nav_shell = shell.clone();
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
                crate::shell::enter_scope_from_here(
                    Scope::Artist(name),
                    &nav_shell,
                    &nav_library,
                    cx,
                );
            },
        ))
}

/// 歌名下方的元信息行，可截断文本字段，数值与规格保持单行。
fn meta_row(
    track: Option<&Track>,
    duration: Duration,
    wide: bool,
    origin: Option<&LyricOrigin>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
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
        navigable_artist_field("lyrics-meta-artist", artist, library, shell)
            .font(theme::field_font())
            .text_size(px(theme::FONT_FIELD_SIZE))
            .text_color(theme::text_faint()),
    );
    if wide && let Some(album) = track.album.clone() {
        row = push_field(row, &mut first, album, true);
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

fn push_field(row: Div, first: &mut bool, text: String, truncate: bool) -> Div {
    let row = if *first {
        row
    } else {
        row.child(field_separator())
    };
    *first = false;
    row.child(field_item(text, truncate))
}

fn field_item(text: String, truncate: bool) -> Div {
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

fn field_separator() -> Div {
    div()
        .flex_none()
        .font(theme::field_font())
        .text_size(px(theme::FONT_FIELD_SIZE))
        .text_color(theme::border())
        .child("│")
}

/// 空状态眉标，沿用 [`crate::common::section::eyebrow`] 样式并增大字号。
fn notice_eyebrow(text: &'static str) -> Div {
    if theme::is_shittim() {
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
fn notice(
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
const VISIBLE_ROWS: usize = 8;

/// 当前句上下各 `VISIBLE_ROWS` 行的闭区间。没有当前句时从第一行起算。
fn visible_window(active: Option<usize>, total: usize) -> (usize, usize) {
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
fn row_top(heights: &[f32], offset: f32, index: usize) -> f32 {
    heights[..index].iter().sum::<f32>() - offset
}

/// 内容坐标 `band_top..band_bottom` 覆盖到的行范围，闭区间。
/// 偏移始终在内容范围内，所以至少能命中一行；高度表为空时返回 `(0, 0)`。
fn rows_in_band(heights: &[f32], band_top: f32, band_bottom: f32) -> (usize, usize) {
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

/// 手动滚动的可用范围：首行居中到末行居中。再往外没有内容可看。
fn scroll_bounds(heights: &[f32]) -> (f32, f32) {
    let Some(last) = heights.last() else {
        return (0.0, 0.0);
    };
    let content: f32 = heights.iter().sum();
    (0.0, (content - last / 2.0).max(0.0))
}

/// 手动浏览是否已经过期。没有计时记录（理论上不会出现）按过期处理，
/// 宁可跟回去，也不要一直卡在一个没人认领的偏移上。
fn manual_expired(since: Option<Instant>, now: Instant) -> bool {
    since.is_none_or(|at| now.saturating_duration_since(at) >= MANUAL_HOLD)
}

/// 绘制歌词行。`is_active` 决定字号与逐字上色，否则按普通文本绘制。
#[allow(clippy::too_many_arguments)]
fn lyric_row(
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

    // 可悬停、可点击的区域就是这块药丸本身。整行铺满正文列，但短句右边并没有字，
    // 那片空白以前跟着高亮、点一下还会跳行，看起来像整条横带被选中。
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
                .child(part.to_owned()),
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
                .child(part.to_owned()),
        );
    }

    // 竖条只表示「唱到这一句」。以前非当前行悬停也会让它淡入，整条空白带都跟着亮，
    // 和当前行几乎分不出来。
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
        .when(!theme::is_default(), |el| el.child(marker));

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
    fn new(view: WeakEntity<LyricsView>) -> Self {
        Self {
            view,
            pos_anchor: None,
            was_playing: false,
        }
    }

    /// 把 60 ms 一跳的音频快照补成连续时间。两次快照之间按单调时钟外推，
    /// 新快照一到就以它为锚重新对齐，误差不超过一次快照间隔。
    /// 暂停时立即落锚、恢复时重新起算，不能沿用暂停前的锚点。
    fn smooth_position(&mut self, raw: Duration, playing: bool, duration: Duration) -> Duration {
        let now = Instant::now();
        if !playing {
            // 暂停：进度就是快照值。顺便把“上一帧在播放”清掉，恢复时强制换锚。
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

/// 绘制当前格的亮字。已唱段为实心，交界处以逐像素透明度形成渐变。
fn karaoke(text: SharedString, progress: f32, color: Hsla) -> AnyElement {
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
fn word_spans(line: &LyricLine, word: Option<usize>, position: Duration) -> Vec<AnyElement> {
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
fn drop_in<E>(id: &'static str, delay_ms: u64, offset: f32, el: E) -> AnimationElement<E>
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
mod tests {
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use super::{
        CAPSULE_OUT, CoverFrame, HANDOFF_BEGIN, LINE_BOX_RATIO, Loaded, MixRamp, PAIR_GAP,
        PILL_PAD_Y, ROW_GAP, SPLIT_END, TRANSLATION_STEP, WIPE_FEATHER, active_center_from_top,
        capsule_stage, dual_cover_layout, has_romaji, idle_size, inner_max, line_box,
        map_lyrics_state, pill_height, romaji_rows, row_height, same_document, sample_rate_label,
        text_budget, text_column, text_width, translation_rows, translation_size, visual_rows,
        wrap_text,
    };
    use crate::entities::{LyricOrigin, LyricsState, ResolvedLyrics};
    use crate::settings::LyricSize;
    use crate::theme;
    use capstan_core::{LyricLine, LyricWord};
    use capstan_lyrics::{LyricDocument, SourceFormat};
    use std::sync::Arc;

    const H: f32 = 60.0;
    const T: f32 = 24.0;

    fn line(text: &str, translation: Option<&str>, words: usize) -> LyricLine {
        LyricLine {
            start: Duration::ZERO,
            end: Duration::from_secs(4),
            text: text.to_owned(),
            translation: translation.map(str::to_owned),
            romaji: None,
            words: (0..words)
                .map(|index| LyricWord {
                    start: Duration::from_millis(index as u64 * 200),
                    end: Duration::from_millis(index as u64 * 200 + 200),
                    text: "字".to_owned(),
                })
                .collect(),
        }
    }

    /// 覆盖最大字号档的宽预算。
    const WIDE: f32 = 1500.0;
    /// 最小窗口预算，对应 560 px 窗宽与图标侧栏。
    const NARROW: f32 = 150.0;
    /// 默认档的基准字号。
    const BASE: f32 = 30.0;

    #[test]
    fn entity_ready_preserves_word_timing_and_romaji_without_rebuilding_same_document() {
        let mut timed = line("字", None, 1);
        timed.romaji = Some("ji".to_owned());
        let document = Arc::new(LyricDocument {
            lyrics: capstan_core::Lyrics {
                lines: vec![timed],
                ..Default::default()
            },
            source_format: SourceFormat::Lrc,
            has_word_timing: true,
            has_translation: false,
            has_romaji: true,
            lrc_preview: "[00:00.00]字".to_owned(),
            ass_preview: String::new(),
        });
        let resolved = Arc::new(ResolvedLyrics {
            track_id: capstan_core::TrackId(7),
            document: Arc::clone(&document),
            origin: LyricOrigin::Temporary {
                provider: capstan_lyrics::LyricProvider::QqMusic,
            },
        });
        let (loaded, origin) = map_lyrics_state(&LyricsState::Ready(Arc::clone(&resolved)), None);
        let Loaded::Ready(lyrics) = loaded else {
            panic!("Ready must remain renderable");
        };
        assert_eq!(lyrics.lines[0].words[0].text, "字");
        assert_eq!(lyrics.lines[0].romaji.as_deref(), Some("ji"));
        assert_eq!(origin, Some(resolved.origin.clone()));

        let before = Rc::as_ptr(&lyrics);
        let (again, _) =
            map_lyrics_state(&LyricsState::Ready(resolved), Some((&document, &lyrics)));
        let Loaded::Ready(again) = again else {
            panic!("same document must remain Ready");
        };
        assert_eq!(
            Rc::as_ptr(&again),
            before,
            "unrelated notifications rebuilt lyrics"
        );
    }

    #[test]
    fn document_identity_uses_arc_identity_not_equal_contents() {
        let document = Arc::new(LyricDocument {
            lyrics: capstan_core::Lyrics::default(),
            source_format: SourceFormat::Lrc,
            has_word_timing: false,
            has_translation: false,
            has_romaji: false,
            lrc_preview: String::new(),
            ass_preview: String::new(),
        });
        let same = Arc::clone(&document);
        let equal_contents = Arc::new((*document).clone());
        assert!(same_document(Some(&document), Some(&same)));
        assert!(!same_document(Some(&document), Some(&equal_contents)));
        assert!(!same_document(Some(&document), None));
    }

    #[test]
    fn romaji_rows_are_independent_from_translation_and_ignore_blank_lines() {
        let mut row = line("字", Some("译文一\n\n译文二"), 0);
        row.romaji = Some("\nji\n \n".to_owned());
        assert_eq!(translation_rows(&row), ["译文一", "译文二"]);
        assert_eq!(romaji_rows(&row, true), ["ji"]);
        assert!(romaji_rows(&row, false).is_empty());
        let without_romaji = line("plain", None, 0);
        assert!(!has_romaji(&capstan_core::Lyrics {
            lines: vec![without_romaji],
            ..Default::default()
        }));
    }

    #[test]
    fn romaji_toggle_requires_nonempty_line_romaji() {
        let mut actual = line("字", None, 0);
        actual.romaji = Some("ji".to_owned());
        assert!(has_romaji(&capstan_core::Lyrics {
            lines: vec![actual],
            ..Default::default()
        }));
    }

    /// 歌词没有罗马音时不显示开关。本地歌词不再自动补罗马音，
    /// 见 `entities::lyrics::local_document`。
    #[test]
    fn lyrics_without_romaji_do_not_enable_toggle() {
        let lyrics = capstan_core::Lyrics {
            lines: vec![line("がっこう", None, 0), line("東京へ", None, 0)],
            ..Default::default()
        };
        assert!(lyrics.lines.iter().all(|line| line.romaji.is_none()));
        assert!(!has_romaji(&lyrics));
    }

    #[test]
    fn romaji_adds_its_own_wrapped_height_only_when_enabled() {
        let mut row = line("字", Some("译文"), 0);
        row.romaji = Some("ji".to_owned());
        let off = row_height(&row, true, WIDE, BASE, false);
        let on = row_height(&row, true, WIDE, BASE, true);
        assert_eq!(on - off, line_box(translation_size(BASE)));
        assert_eq!(row_height(&row, true, WIDE, BASE, false), off);
    }

    /// 字号仅由设置决定，不受预算与句子长度影响。
    #[test]
    fn 字号只由设置决定() {
        assert_eq!(BASE, LyricSize::Normal.base(), "默认档应当就是测试基准");
        let bases: Vec<f32> = LyricSize::ALL.iter().map(|size| size.base()).collect();
        assert!(
            bases.windows(2).all(|window| window[1] > window[0]),
            "档位必须严格递增，改设置才有可见差别：{bases:?}"
        );
        for size in LyricSize::ALL {
            let base = size.base();
            assert!(
                (24.0..=theme::FONT_HERO + 4.0).contains(&base),
                "{size:?} 档的基准 {base} 越界"
            );
            assert!(
                base - idle_size(base) >= 4.0,
                "{:?} 档：当前句 {base}、邻句 {}，差太小看不出来",
                size,
                idle_size(base)
            );
        }
    }

    /// 窄预算通过增加折行容纳文本，不改变字号。
    #[test]
    fn 窄预算靠折行而不是缩字() {
        let text = "最後の最後まで初心に麗らかでありますように";
        let row = line(text, None, 0);
        let wide = row_height(&row, true, WIDE, BASE, false);
        let narrow = row_height(&row, true, NARROW, BASE, false);
        assert_eq!(
            visual_rows(text, BASE, WIDE, true),
            1,
            "宽窗口里这句该是一行"
        );
        assert!(
            visual_rows(text, BASE, NARROW, true) > 3,
            "窄窗口应当折成多行，实测 {} 行",
            visual_rows(text, BASE, NARROW, true)
        );
        assert!(narrow > wide, "窄预算没靠折行腾出高度：{narrow} vs {wide}");
        // 行盒高度由字号决定，与折行行数无关。
        assert_eq!(line_box(BASE), (BASE * LINE_BOX_RATIO).round());
    }

    /// 槽位高度必须覆盖全部视觉行，否则后续行会被裁切。
    #[test]
    fn 长句按行数占位() {
        let budget = 608.0;
        let size = BASE;
        assert_eq!(
            visual_rows(&"字".repeat(30), size, budget, true),
            2,
            "30 em 在 {budget}px 里放不下两行都不止"
        );
        let short = line("短句", None, 0);
        let long = line(&"字".repeat(30), None, 0);
        assert!(
            row_height(&long, true, budget, BASE, false)
                >= 2.0 * line_box(size) + 2.0 * PILL_PAD_Y + ROW_GAP,
            "两行的句子只留了一行高：{}",
            row_height(&long, true, budget, BASE, false)
        );
        assert!(
            row_height(&long, true, budget, BASE, false)
                > row_height(&short, true, budget, BASE, false)
        );
    }

    /// 长句优先在标点后折行，避免拆分短语。
    #[test]
    fn 长句折行时优先断在标点处() {
        let size = 26.0;
        let column = 600.0;
        let text = "目前にして押し寄せてくる最後の痛みを、ああ越えたら";
        let wrapped = wrap_text(text, size, true, column);
        let rows: Vec<&str> = wrapped.lines().collect();
        assert_eq!(rows.len(), 2, "断点不对：{wrapped}");
        assert!(rows[0].ends_with('、'), "第一行没断在标点后：{wrapped}");
        for row in &rows {
            assert!(
                text_width(row, size, true) <= column,
                "折行后仍然超宽：{row}"
            );
        }
        assert_eq!(
            wrap_text("短句", size, true, column),
            "短句",
            "放得下就不该动它"
        );
    }

    /// 英文交由文本系统按词边界折行，避免拆开单词。
    #[test]
    fn 英文不手工折行() {
        let text = "a very long english line that has no business being split mid-word";
        assert_eq!(wrap_text(text, 26.0, true, 300.0), text);
    }

    /// 没有标点的长句照样要折行，只是断点由字符决定。
    #[test]
    fn 没有标点也能折行() {
        let column = 600.0;
        let wrapped = wrap_text(&"字".repeat(30), 26.0, true, column);
        assert_eq!(wrapped.lines().count(), 2, "{wrapped}");
        assert!(
            wrapped
                .lines()
                .all(|row| text_width(row, 26.0, true) <= column)
        );
    }

    /// 正文宽度需扣除药丸内边距，避免文字贴边。
    #[test]
    fn 正文列宽扣掉药丸内边距() {
        assert_eq!(text_column(500.0), 500.0 - 2.0 * theme::GAP_LG);
        assert_eq!(text_column(10.0), 1.0, "极窄窗口不能扣成 0 或负数");
    }

    /// 药丸的内边距只能扣一次：列上限扣掉左右内边距后，必须正好等于折行估算的列宽。
    /// 否则临界长度的句子会按估算放得下、实际却多折一行。
    #[test]
    fn 列上限扣掉药丸内边距正好等于折行列宽() {
        for budget in [WIDE, 608.0, 355.0] {
            assert_eq!(
                inner_max(budget) - 2.0 * theme::GAP_LG,
                text_column(budget),
                "预算 {budget}：药丸内文字宽与折行估算不一致，临界句会多折一行"
            );
        }
    }

    /// 相邻行的视觉净间距不随文本长度或当前行状态变化。
    #[test]
    fn 邻行净间距不随句子长短变化() {
        let budget = 608.0;
        let short = line("日々", None, 0);
        let long = line("最後の最後まで初心に麗らかでありますように", None, 0);
        let slack = |row: &LyricLine| {
            row_height(row, false, budget, BASE, false)
                - (pill_height(row, idle_size(BASE), budget, false, false) + 2.0 * PILL_PAD_Y)
        };
        assert_eq!(
            slack(&short),
            slack(&long),
            "长短句的留白不一致：{} vs {}",
            slack(&short),
            slack(&long)
        );
        assert_eq!(slack(&short), ROW_GAP, "邻行净间距应恒为 ROW_GAP");
    }

    /// 译文需按自身字号计算行数，不能仅依据原文预留高度。
    #[test]
    fn 译文行按自己的字号数行数() {
        let budget = 608.0;
        let size = BASE;
        let trans = translation_size(size);
        let plain = line("答えは もう", None, 0);
        let bilingual = line("答えは もう", Some(&"我的回答是的".repeat(6)), 0);
        assert!(
            row_height(&bilingual, true, budget, BASE, false)
                >= row_height(&plain, true, budget, BASE, false) + line_box(trans),
            "长译文没多占行数：{} vs {}",
            row_height(&bilingual, true, budget, BASE, false),
            row_height(&plain, true, budget, BASE, false)
        );
    }

    #[test]
    fn 宽度估算按全角半角分档() {
        assert!(text_width("ああああ", 20.0, false) > text_width("aaaa", 20.0, false));
        assert!(text_width("    ", 20.0, false) < text_width("aaaa", 20.0, false));
        assert!(text_width("同一句", 20.0, true) > text_width("同一句", 20.0, false));
        assert_eq!(text_width("", 32.0, true), 0.0, "空行不该占宽度");
    }

    /// 正文预算需扣除 `root.rs` 中的全部布局留白，避免句尾被裁切。
    #[test]
    fn 预算从窗口宽一路扣到正文() {
        let wide = text_budget(1920.0, theme::SIDEBAR_W, false);
        assert!(
            wide > 1500.0,
            "最大化窗口该给正文留下 1500px 以上，实测 {wide}"
        );
        assert!(
            text_budget(1920.0, theme::SIDEBAR_W, true) + theme::GUTTER + theme::RIGHT_PANEL_W
                == wide,
            "右面板展开时要正好扣掉一格面板宽"
        );
        assert!(
            text_budget(560.0, theme::SIDEBAR_ICON_W, true) > 0.0,
            "最小窗口不能扣成负数"
        );
        assert_eq!(
            text_budget(100.0, theme::SIDEBAR_W, true),
            0.0,
            "扣穿了要夹到 0"
        );
    }

    #[test]
    fn 译文只比原文小四像素() {
        for size in LyricSize::ALL {
            let original = size.base();
            assert_eq!(
                translation_size(original),
                original - TRANSLATION_STEP,
                "{size:?} 档的译文差得不对"
            );
            assert!(
                translation_size(idle_size(original)) >= 12.0,
                "邻句的译文小到读不清：{}",
                translation_size(idle_size(original))
            );
        }
    }

    #[test]
    fn 柔化带占小半个字身() {
        let band = std::hint::black_box(WIPE_FEATHER);
        assert!(
            (0.2..=0.6).contains(&band),
            "带太窄和硬切没区别，太宽整个字都泡在渐变里：{band}"
        );
    }

    /// 手动滚动的范围：首行居中到末行居中。再往外没有内容，硬滚只会露出空白。
    #[test]
    fn 手动滚动被夹在内容范围内() {
        let heights = vec![H; 3];
        assert_eq!(super::scroll_bounds(&heights), (0.0, 2.5 * H));
        assert_eq!(super::scroll_bounds(&[]), (0.0, 0.0), "空列不能 panic");
    }

    /// 手动浏览时视口可能离当前句很远，绘制窗口要按偏移算，否则那片区域是空白。
    #[test]
    fn 可见窗口跟着滚动偏移走() {
        let heights = vec![H; 5];
        // 可见带覆盖第 1、2 行，边界上的第 3 行不算。
        assert_eq!(
            super::rows_in_band(&heights, H, 3.0 * H),
            (1, 2),
            "带内首尾都算，边界外不算"
        );
        assert_eq!(super::rows_in_band(&heights, -H, H), (0, 0), "顶部只露首行");
        assert_eq!(
            super::rows_in_band(&heights, 4.0 * H, 6.0 * H),
            (4, 4),
            "滚到底也要画出末行"
        );
        assert_eq!(super::rows_in_band(&[], 0.0, H), (0, 0), "空列不能 panic");
    }

    /// 手动浏览有 3 秒保质期：期内换行不抢画面，过期后换行就交还跟随。
    #[test]
    fn 手动浏览过三秒后换行就重新跟随() {
        let now = Instant::now();
        assert!(
            !super::manual_expired(Some(now), now),
            "刚滚完就换行，用户还在读，不能抢画面"
        );
        assert!(
            !super::manual_expired(Some(now), now + Duration::from_millis(2_900)),
            "差一点点也算还没过期"
        );
        assert!(
            super::manual_expired(Some(now), now + super::MANUAL_HOLD),
            "正好满 3 秒就该交还"
        );
        assert!(
            super::manual_expired(None, now),
            "没有计时记录时宁可跟回去，也别卡在无主偏移上"
        );
    }

    #[test]
    fn 均匀行高时中心距离就是行号加半格() {
        for count in 1..10 {
            let heights = vec![H; count];
            for active in 0..count {
                assert_eq!(
                    active_center_from_top(&heights, active),
                    (active as f32 + 0.5) * H,
                    "{count} 行第 {active} 行的锚距不对"
                );
            }
        }
        assert_eq!(active_center_from_top(&[], 3), 0.0, "空列不能 panic");
        // 换曲瞬间可能残留旧序号，越界输入必须限制在末行。
        let heights = vec![H; 3];
        assert_eq!(active_center_from_top(&heights, 99), 2.5 * H);
    }

    #[test]
    fn 换行时锚距按上一行的实际高度推进() {
        let uniform = vec![H; 8];
        for active in 0..7 {
            assert_eq!(
                active_center_from_top(&uniform, active + 1)
                    - active_center_from_top(&uniform, active),
                H,
                "行高统一时换一句恰好走一行高，弹簧每步位移才等距"
            );
        }
        // 上一行增高会改变下一行的锚距，不能假设固定行高。
        let mut mixed = vec![H; 8];
        mixed[3] = H + T;
        assert_eq!(
            active_center_from_top(&mixed, 4) - active_center_from_top(&mixed, 3),
            H + T / 2.0
        );
    }

    #[test]
    fn 当前行下方的行不影响它是否居中() {
        // 锚距仅取决于列顶至当前行中心，后续行高不影响居中。
        let base = vec![H; 7];
        let mut below = base.clone();
        below[5] += 3.0 * T;
        assert_eq!(
            active_center_from_top(&base, 2),
            active_center_from_top(&below, 2)
        );

        // 当前行上方的行增高，锚距等量增加。
        let mut above = base.clone();
        above[1] += T;
        assert_eq!(
            active_center_from_top(&above, 2) - active_center_from_top(&base, 2),
            T
        );

        // 当前行自身增高仅按一半计入锚距，以保持中心对齐。
        let mut own = base.clone();
        own[2] += T;
        assert_eq!(
            active_center_from_top(&own, 2) - active_center_from_top(&base, 2),
            T / 2.0
        );
    }

    #[test]
    fn 行高各自装得下自己的药丸() {
        let plain = line("原文原文", None, 0);
        let bilingual = line("原文原文", Some("译文译文"), 0);
        let trans_box = line_box(translation_size(BASE));
        assert!(
            row_height(&bilingual, true, WIDE, BASE, false)
                > row_height(&plain, true, WIDE, BASE, false),
            "多一行译文就要多占一行"
        );
        assert_eq!(
            row_height(&bilingual, true, WIDE, BASE, false)
                - row_height(&plain, true, WIDE, BASE, false),
            trans_box,
            "译文行按自己的字号加高"
        );

        let three_languages = line("原文", Some("译文一\n译文二"), 0);
        assert_eq!(translation_rows(&three_languages), ["译文一", "译文二"]);
        assert_eq!(
            translation_rows(&line("原文", Some("  \n \n"), 0)),
            [] as [&str; 0]
        );
        assert_eq!(
            row_height(&three_languages, true, WIDE, BASE, false)
                - row_height(&line("原文", None, 0), true, WIDE, BASE, false),
            2.0 * trans_box
        );

        // 当前行与邻行均按各自字号、字重验证槽位可完整容纳药丸。
        for chars in [3usize, 14, 15, 24, 25, 60] {
            let text = "字".repeat(chars);
            for translation in [None, Some("译文译文"), Some(&"译".repeat(50) as &str)] {
                let row = line(&text, translation, 0);
                for budget in [WIDE, NARROW, 320.0, 608.0] {
                    for (is_active, size, bold) in
                        [(true, BASE, true), (false, idle_size(BASE), false)]
                    {
                        let pill = pill_height(&row, size, budget, bold, false) + 2.0 * PILL_PAD_Y;
                        assert!(
                            pill + ROW_GAP
                                <= row_height(&row, is_active, budget, BASE, false) + 0.5,
                            "{chars} 字 / 译文 {translation:?} / 预算 {budget} / 字号 {size} 顶出槽位：{pill} > {}",
                            row_height(&row, is_active, budget, BASE, false) - ROW_GAP
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn 双语行的墨迹中心落在药丸中心() {
        // 各盒墨迹居中后，联合中心按墨迹高度加权。
        let ink_center = |boxes: &[f32], sizes: &[f32]| -> f32 {
            let mut tops = vec![0.0];
            for box_h in &boxes[..boxes.len() - 1] {
                let next = tops.last().unwrap() + box_h;
                tops.push(next);
            }
            let inks: Vec<f32> = sizes.iter().map(|size| size * 0.9).collect();
            let total: f32 = inks.iter().sum();
            inks.iter()
                .zip(&tops)
                .zip(boxes)
                .map(|((ink, top), box_h)| ink * (top + box_h / 2.0))
                .sum::<f32>()
                / total
        };
        let middle = |boxes: &[f32]| boxes.iter().sum::<f32>() / 2.0;

        let size = BASE;
        let sizes = [size, translation_size(size)];
        let boxes = [line_box(sizes[0]), line_box(sizes[1])];
        assert!(
            (ink_center(&boxes, &sizes) - middle(&boxes)).abs() < 0.5,
            "等比盒高的墨迹中心 {} 应等于内容中心 {}",
            ink_center(&boxes, &sizes),
            middle(&boxes)
        );

        let old = [sizes[0] * 1.618, 26.0];
        assert!(
            ink_center(&old, &sizes) > middle(&old) + 3.0,
            "固定译文盒应把墨迹压低（旧 bug）"
        );
    }

    #[test]
    fn 文字盒随字号等比缩放() {
        assert_eq!(line_box(20.0), (20.0 * LINE_BOX_RATIO).round());
        assert!(line_box(28.0) > 26.0, "28px 的译文盒不能矮过旧的固定 26px");
        assert!(line_box(32.0) > line_box(28.0));
    }

    #[test]
    fn 未唱到的字比唱过的淡() {
        let karaoke = line("甲乙", None, 3);
        assert_eq!(karaoke.word_index(Duration::ZERO), Some(0));
        assert_eq!(karaoke.word_index(Duration::from_millis(400)), Some(2));
        // 越过行尾后仍停留在最后一格。
        assert_eq!(karaoke.word_index(Duration::from_secs(9)), Some(2));
        // 无逐字信息的行返回 `None`，由界面整行点亮。
        assert_eq!(line("甲乙", None, 0).word_index(Duration::ZERO), None);
    }

    #[test]
    fn 采样率写成千赫() {
        assert_eq!(sample_rate_label(48_000), "48 kHz");
        assert_eq!(sample_rate_label(44_100), "44.1 kHz");
        assert_eq!(sample_rate_label(96_000), "96 kHz");
        assert_eq!(sample_rate_label(192_000), "192 kHz");
    }

    /// 混音起点的封面必须与常态单张一致，避免过渡开始时跳变。
    #[test]
    fn 混音起点就是常态单张() {
        for stage in [340.0f32, 270.0] {
            let layout = dual_cover_layout(stage, 0.0);
            assert_eq!(
                layout.prev,
                CoverFrame {
                    x: 0.0,
                    y: 0.0,
                    size: stage,
                    opacity: 1.0
                },
                "{stage}px 舞台：起点必须正好是整张前曲"
            );
            assert_eq!(
                layout.next.opacity, 0.0,
                "{stage}px 舞台：后曲起点必须完全透明"
            );
            assert!(layout.capsule.abs() < 0.001, "胶囊起点不该已经亮起");
        }
    }

    /// 中点处两图视觉权重平衡，几何对称与标题换题使用同一进度。
    #[test]
    fn 混音中点半程两张打平() {
        for stage in [340.0f32, 270.0] {
            let layout = dual_cover_layout(stage, 0.5);
            let (a, b) = (layout.prev, layout.next);
            let side = (stage - PAIR_GAP) / 2.0;
            assert_eq!(a.x, 0.0, "前曲始终贴左");
            assert!(
                (b.x + b.size - stage).abs() < 0.01,
                "{stage}px 舞台：后曲右缘应贴齐舞台，实际 {}",
                b.x + b.size
            );
            assert!(
                (b.x - (a.x + a.size) - PAIR_GAP).abs() < 0.01,
                "{stage}px 舞台：两张之间的净空应恒为 {PAIR_GAP}，实际 {}",
                b.x - (a.x + a.size)
            );
            assert!(
                (a.size - side).abs() < 4.0 && (b.size - side).abs() < 4.0,
                "{stage}px 舞台：中点附近两张应接近并排基准 {side}，实际 {} / {}",
                a.size,
                b.size
            );
            assert!(
                (a.opacity - b.opacity).abs() < 0.18,
                "{stage}px 舞台：中点的视觉权重应打平，实际 {} vs {}",
                a.opacity,
                b.opacity
            );
            let center = (a.x + a.size / 2.0 + b.x + b.size / 2.0) / 2.0;
            assert!(
                (center - stage / 2.0).abs() <= 2.0,
                "{stage}px 舞台：两张应关于中线对称，中心落在 {center}"
            );
            assert!(layout.capsule > 0.99, "中点胶囊应已完全亮起");
        }
    }

    /// 混音收尾时胶囊沿用编排余辉，不得在单张封面上重新点亮。
    #[test]
    fn 混音收尾不在单张封面上重新点亮胶囊() {
        let end = dual_cover_layout(340.0, 1.0).capsule;
        assert!(end < 0.01, "终点编排值应已淡出");
        assert_eq!(
            capsule_stage(None, false, false, end),
            end,
            "混音结束后的单张帧要沿用收尾值，而不是回到 1"
        );
        assert_eq!(
            capsule_stage(None, false, true, end),
            1.0,
            "真在混音时没有双碟（缺一张封面），胶囊照常亮起"
        );
        assert_eq!(
            capsule_stage(Some(0.4), true, true, 0.0),
            1.0,
            "减动态时两张静置并排，胶囊不从 0 淡入"
        );
        assert_eq!(
            capsule_stage(Some(0.4), false, true, 0.0),
            0.4,
            "双碟期以编排值为准"
        );
    }

    /// 后曲开始放大时胶囊应快速退场，避免遮挡封面。
    #[test]
    fn 后曲放大时胶囊抢先退场() {
        let stage = 340.0;
        let handoff = dual_cover_layout(stage, HANDOFF_BEGIN);
        assert!(handoff.capsule > 0.99, "交接开始前胶囊仍是满亮");

        // 阶段三自己的时钟还没走完四分之一，胶囊就该收干净了。
        for t in [CAPSULE_OUT, 0.35, 0.5, 0.8, 1.0] {
            let p = HANDOFF_BEGIN + (1.0 - HANDOFF_BEGIN) * t;
            let layout = dual_cover_layout(stage, p);
            assert!(
                layout.capsule < 0.01,
                "阶段三走到 {t:.2} 时胶囊仍亮着 {:.3}",
                layout.capsule
            );
        }
        // 退场本身是单调的，不会中途回弹。
        let mut last = 1.0;
        let mut t = 0.0f32;
        while t <= 1.0 {
            let now = dual_cover_layout(stage, HANDOFF_BEGIN + (1.0 - HANDOFF_BEGIN) * t).capsule;
            assert!(
                now <= last + 1e-6,
                "胶囊在阶段三回弹了：{last:.3} → {now:.3}"
            );
            last = now;
            t += 0.01;
        }
    }

    /// 混音终点须与后曲常态单张一致，避免结束帧跳变。
    #[test]
    fn 混音终点严丝合缝交给后曲() {
        for stage in [340.0f32, 270.0] {
            let layout = dual_cover_layout(stage, 1.0);
            assert_eq!(
                layout.next,
                CoverFrame {
                    x: 0.0,
                    y: 0.0,
                    size: stage,
                    opacity: 1.0
                },
                "{stage}px 舞台：终点必须正好是整张后曲"
            );
            assert_eq!(layout.prev.opacity, 0.0, "前曲必须退净，否则会拖一条残影");
            assert!(layout.capsule.abs() < 0.001, "胶囊终点应已淡出");
        }
    }

    /// 密采样下三阶段边界均不应出现跳变。
    #[test]
    fn 三阶段之间没有跳变() {
        let stage = 340.0;
        let mut last = dual_cover_layout(stage, 0.0);
        let mut p = 0.0f32;
        while p < 1.0 {
            p = (p + 0.005).min(1.0);
            let now = dual_cover_layout(stage, p);
            for (name, before, after) in
                [("前曲", last.prev, now.prev), ("后曲", last.next, now.next)]
            {
                assert!(
                    (before.x - after.x).abs() < 24.0
                        && (before.y - after.y).abs() < 24.0
                        && (before.size - after.size).abs() < 24.0
                        && (before.opacity - after.opacity).abs() < 0.15,
                    "p = {p} 时{name}跳变：{before:?} → {after:?}"
                );
            }
            last = now;
        }
    }

    /// 混音进度按估计斜率推进，20 Hz 快照不得形成画面台阶。
    #[test]
    fn 混音进度匀速推进() {
        let mut ramp = MixRamp::default();
        // 混音长 8 秒，快照 20 Hz、量化至千分之一，画面为 60 fps。
        let (mix_secs, frame) = (8.0f32, 1.0 / 60.0);
        let (mut t, mut shown) = (0.0f32, 0.0f32);
        let mut steps: Vec<f32> = Vec::new();
        while t < 3.0 {
            t += frame;
            let raw = (t / 0.05).floor() * 0.05 / mix_secs;
            let next = ramp.step(raw.min(1.0), frame, true);
            assert!(next >= shown - 1e-6, "进度倒退了：{shown} → {next}");
            if t > 0.8 {
                steps.push(next - shown);
            }
            shown = next;
        }
        let mean = steps.iter().sum::<f32>() / steps.len() as f32;
        let (min, max) = steps
            .iter()
            .fold((f32::MAX, 0.0f32), |(lo, hi), &d| (lo.min(d), hi.max(d)));
        assert!(mean > 0.0, "混音期必须一直在前进");
        assert!(
            max / min < 1.25,
            "每帧位移不该忽大忽小：min {min} / mean {mean} / max {max}"
        );
        // 匀速推进仍需贴近快照，3 秒时残差应受控。
        let raw = (t / 0.05).floor() * 0.05 / mix_secs;
        assert!(
            (shown - raw).abs() < 0.01,
            "展示值跑偏了：shown {shown} / raw {raw}"
        );
    }

    /// 混音到一半才打开歌词页：直接落到当前进度，不倒放一遍前情。
    #[test]
    fn 混音中途出现直接落位() {
        let mut ramp = MixRamp::default();
        assert!((ramp.step(0.42, 0.016, true) - 0.42).abs() < 1e-6);
    }

    /// 首档快照可能已延迟几十毫秒，混音起步仍须从整张封面开始以避免跳变。
    #[test]
    fn 混音起步不从半路插入() {
        let mut ramp = MixRamp::default();
        assert_eq!(ramp.step(0.008, 1.0 / 60.0, true), 0.0);
        assert!(ramp.step(0.013, 1.0 / 60.0, true) > 0.0);
    }

    /// 中段几何必须保持不变，仅以亮度完成交接，避免亚像素缩放形成抖动。
    #[test]
    fn 中段几何保持不动() {
        let stage = 340.0;
        let first = dual_cover_layout(stage, SPLIT_END);
        let mut p = SPLIT_END;
        while p < HANDOFF_BEGIN {
            p = (p + 0.02).min(HANDOFF_BEGIN);
            let now = dual_cover_layout(stage, p);
            for (name, a, b) in [
                ("前曲", first.prev, now.prev),
                ("后曲", first.next, now.next),
            ] {
                assert_eq!(
                    (a.x, a.y, a.size),
                    (b.x, b.y, b.size),
                    "p = {p} 时{name}动了"
                );
            }
        }
        // 同时验证中段两端的亮度按设计完成交接。
        let end = dual_cover_layout(stage, HANDOFF_BEGIN);
        assert!((first.prev.opacity - 1.0).abs() < 1e-6);
        assert!((first.next.opacity - 0.68).abs() < 1e-6);
        assert!((end.prev.opacity - 0.50).abs() < 1e-6);
        assert!((end.next.opacity - 1.0).abs() < 1e-6);
    }

    /// 末段位移须保持可见速度，避免整像素画面呈现为逐级抖动而非减速。
    #[test]
    fn 入退场落位不再爬行() {
        let stage = 340.0;
        let rest = ((stage - PAIR_GAP) / 2.0).floor();
        // 按 16 秒混音、60fps 折算：阶段一持续 2.56 秒。
        let per_frame = 1.0 / (16.0 * 60.0);
        let mut p = SPLIT_END - 0.03;
        let mut crawl = 0;
        while p < SPLIT_END {
            p += per_frame;
            let size = dual_cover_layout(stage, p.min(SPLIT_END)).prev.size;
            if size - rest < 2.0 {
                crawl += 1;
            }
        }
        assert!(
            crawl < 20,
            "最后 2px 用了 {crawl} 帧（约 {:.2}s），会读成一格一格地爬",
            crawl as f32 / 60.0
        );
    }

    /// 暂停时保持展示值，避免对齐快照导致封面回跳。
    #[test]
    fn 混音暂停后定格() {
        let mut ramp = MixRamp::default();
        let mut shown = 0.0;
        for i in 0..120 {
            shown = ramp.step(i as f32 * 0.05 / 8.0, 1.0 / 60.0, true);
        }
        let paused = ramp.step(shown + 0.02, 0.5, false);
        assert_eq!(paused, shown);
    }

    /// 快照倒退表明时间轴重置，应丢弃旧状态并对齐当前进度。
    #[test]
    fn 混音快照倒退后重来() {
        let mut ramp = MixRamp::default();
        for i in 0..120 {
            ramp.step(i as f32 * 0.005, 1.0 / 60.0, true);
        }
        assert!((ramp.step(0.3, 1.0 / 60.0, true) - 0.3).abs() < 1e-6);
        assert!((ramp.step(0.35, 1.0 / 60.0, true) - 0.35).abs() < 0.05);
    }
}
