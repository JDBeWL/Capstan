//! 歌词全屏视图。盖在主区卡片上，当前句居中、逐字点亮、点击跳转。
//! 重绘只有两个来源，即换行与换字各一次，以及正在填的那一格每 `SWEEP_STEP` 一次。
//! 后者只在确有一格字正在被填时推帧，其余时间这一屏静止。

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use capstan_core::{LyricLine, Lyrics, Quality, Track, UNKNOWN_ARTIST, format_duration};

use crate::common::anim::{CoverSwap, MetaHandoff, MixPresence, smoothstep};
use crate::components::SettingsEntity;
use crate::cover::CoverCache;
use crate::entities::{
    AnalysisEntity, LibraryEntity, MIX_TITLE_HANDOFF, PlaybackEntity, PlaybackEvent, Scope,
};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::ShellEntity;
use crate::theme;

pub(crate) const SPLIT_MIN_W: f32 = 820.0;

/// 文字盒高 = 字号 × 这个比例。gpui 默认行高是字号的 1.618 倍，用它会使原文盒高 52 远大于译文盒。
const LINE_BOX_RATIO: f32 = 1.3;
/// 药丸的上下内边距，左右用 `GAP_LG`。
const PILL_PAD_Y: f32 = theme::GAP_XS;
/// 相邻两行的净间距。与字号档位解耦，长短句与是否为当前行都留同样的空隙；
/// 药丸在槽位里居中，上下各半格，相邻两句之间正好是一个 `ROW_GAP`。
const ROW_GAP: f32 = 22.0;
/// 整列的基准字号来自设置（`LyricSize::base`），不再按窗口宽度自动降档：
/// 窄窗口里放不下的长句折行，而不是把整屏的字一起缩小。
/// 邻行相对当前行的字号比例。用比例而非固定 px 差，最小档 26 时邻行还有 18。
const IDLE_RATIO: f32 = 0.7;
/// 邻行字号的可读下限，`26 × 0.7 = 18.2` 高于该值，留作存档被改坏时的兜底。
const IDLE_FLOOR: f32 = 16.0;
/// 译文相对原文的字号差，单位 px。
const TRANSLATION_STEP: f32 = 4.0;
/// 邻行按距离衰减的不透明度。gpui 的元素样式没有 `blur`，用它代替雾化。
const OPACITY_NEAR: f32 = 0.5;
const OPACITY_FAR: f32 = 0.22;
/// 当前行里还没唱到的字的不透明度，必须高于邻行。
const OPACITY_UNSUNG: f32 = 0.6;
const _: () = assert!(OPACITY_UNSUNG > OPACITY_NEAR);
/// 逐字扫过的柔化带宽度，占一格的多少。canvas 逐像素绘制，已唱段实心，
/// 末尾按该宽度由亮渐隐到暗；取约三分之一字身，接近卡拉OK字幕的渐变。
const WIPE_FEATHER: f32 = 0.35;
/// 逐字填充的刷新间隔。这一屏每帧重排一次，帧率直接决定成本，间隔到了才画。
/// 一格的演唱时长在 150–400 ms，60 Hz 已是每格 9–24 档，更密无法分辨，只增加 CPU 开销。
const SWEEP_STEP: Duration = Duration::from_millis(16);

/// 换行滚动的刷新间隔。呈现不等垂直同步，后端为 `Present(0)`，由 DWM 合成上屏，
/// 因此只能多画几帧，保证每次合成都有新画面；滚动是 260 ms 内整列位移，比逐字填充快一个数量级，
/// 帧率接近 60 Hz 时会周期性把同一帧合成两次，表现为丢帧。
const SCROLL_STEP: Duration = Duration::from_millis(12);

/// 换行滚动的时长。缓动起步快、贴近目标时收住，不回弹。
const SCROLL_SECONDS: f32 = 0.26;
/// 缓动结束后多补一帧的额度。`is_animating` 在渲染之前判断，只按 260 ms 判定
/// 会把终点那一帧排除在外，最后一帧停在 99%，直到下一次换行才补齐。
const SCROLL_SETTLE: Duration = Duration::from_millis(24);

/// 空状态的眉标。比正文里的 `// ...` 大一档，否则会被下方 30px 的标题压住。
const NOTICE_EYEBROW: f32 = 15.0;
/// 入场位移的时长，比遮罩自身的淡入晚到位。
const MOTION_IN_MS: u64 = 320;

#[derive(Clone, Debug)]
enum Loaded {
    Idle,
    Loading,
    Ready(Rc<Lyrics>),
    /// 确认没有同名 `.lrc` / `.ass`，或读不出内容。
    Missing,
}

/// 歌词列的滚动位置，按时间缓动。`with_spring` 在动画期间随刷新率持续补帧，
/// 每次换行都会重绘整个窗口；这里由逐字节拍顺带推进。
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
        // ease-out cubic，起步快、贴近目标时收住。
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

    /// 直接落到目标，不播缓动。换曲时用，新歌词从第一句的位置出现，不从旧歌的偏移滑回来。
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
    state: Loaded,
    /// `state` 属于哪首曲目。换曲靠它识别，也用来丢弃过期请求的结果。
    path: Option<PathBuf>,
    /// 当前行与当前字。只在它们变化时 `notify`，把跟随进度的重绘压到每句每字一次。
    active: Option<usize>,
    word: Option<usize>,
    /// 逐字填充的节拍器。见 [`Self::new`] 里的说明。
    _sweep_clock: Task<()>,
    /// 邻行高度表（非当前行的字号与字重），按歌词与正文宽度缓存。见 [`Self::ensure_heights`]。
    /// 每帧重算要对每一行折行，开销随曲长线性增长，100 行 × 60 fps 即每秒六千次折行。
    idle_heights: Vec<f32>,
    /// 实际排布高度：`idle_heights` 的副本，当前行换成当前行高度。
    heights: Vec<f32>,
    /// `idle_heights` 对应的歌词、正文宽度与基准字号。歌词用 `Rc` 地址判定，换曲即换地址。
    heights_key: Option<(usize, f32, u32)>,
    /// `heights` 尚未按当前 `active` 重建。换行、换歌词、改宽都会置位。
    heights_stale: bool,
    /// 列的滚动位置。换行时缓动过去，暂停时仍会走完。
    scroll: Scroll,
    /// 当前句视图。逐字节拍只通知它；它挂在遮罩层上与本视图并列，不是本视图的子树。
    active_row: Entity<ActiveRow>,
    /// 遮罩原点（窗口坐标）。本视图的根与正文列各有一块 canvas 在 prepaint 时写入，
    /// `ActiveRow` 按两者之差把正文列的矩形换算成遮罩内坐标。只有改窗口尺寸时才会变。
    overlay_origin: Rc<Cell<Option<Point<Pixels>>>>,
    /// 正文列矩形（窗口坐标）。
    body_rect: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// 正文列宽预算。`render` 写一次，本视图与当前句读它定折行点。
    budget: f32,
    /// 当前句的基准字号。来自设置的歌词字号，整列共用；窄窗口靠折行，不降字号。
    base: f32,
    /// 当前帧是否采用左右分栏排版，供 `ActiveRow` 同步对齐方式。
    split: bool,
    /// 本帧的滚动偏移。本视图据此平移整列，当前句据此把行定位到同一条锚线上。
    shown_offset: f32,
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
    /// 混音进度的推进器。快照只有 20Hz，直接拿它算三阶段几何会一格一格地走。
    mix_ramp: MixRamp,
    /// 推进器的上一拍时刻，用来按真实间隔累加活动时钟。
    mix_at: Option<Instant>,
    /// 混音胶囊的显隐窗口。
    mix_capsule: MixPresence,
    /// 自己的弱句柄，用来逐帧把自己标脏，见 `render` 里的帧时钟。
    frame_tick: WeakEntity<LyricsView>,
    /// 上一帧是否在跑双碟编排。收尾那一帧要靠它把封面直接落位，不再淡入一次。
    was_dual: bool,
    /// 混音结束后等淡出播完再通知一帧，把胶囊和它的音柱动画摘掉。
    #[allow(dead_code)]
    mix_hide: Option<Task<()>>,
    /// 上一次渲染时屏上的大封面，切歌时留作交叉淡化的底层。
    shown_cover: Option<Arc<RenderImage>>,
    _subs: Vec<Subscription>,
}

/// 混音进度的推进器。
///
/// 音频线程每 50ms 才写一次快照，还量化到千分之一；直接追随它，画面就是一条 20Hz 的台阶。
/// 一阶低通也救不了：每一档快照到达时先冲一大步，再慢下来等下一档，「冲一下、停一下」读起来
/// 就是抖。混音进度在采样数上是线性的，所以这里按锁相环走——用最近几档快照最小二乘出斜率，
/// 按斜率匀速前进，快照值只负责慢慢纠偏。速度因此是连续的，台阶传不到画面上。
#[derive(Clone, Copy, Debug)]
struct MixRamp {
    /// 交给渲染的展示值。
    shown: f32,
    /// 最近一档快照值。
    raw: f32,
    /// 只在出声时累加的活动时钟，样本按它计时。
    clock: f32,
    /// 最近几档 `(时刻, 进度)`。六档约 0.3s，把 0.001 的量化误差摊到千分之三。
    samples: [(f32, f32); 6],
    count: usize,
    /// 距最近一档快照的活动秒数。目标和它一起外推，快照的台阶才不会漏到画面上。
    since_raw: f32,
    /// 估出来的每秒增量。0 表示还没估出来。
    rate: f32,
    /// 是否已经见过第一档快照。混音中途打开歌词页时据此直接落位，不倒放前情。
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
    /// 纠偏的时间常数。目标已经沿斜率外推成连续的，这里只吃掉少量残差；取长一点，
    /// 观测时刻被帧量化的那点噪声才传不到速度上。
    const PULL_SECS: f32 = 0.12;
    /// 斜率还没估出来时的纠偏时间常数。这时目标仍是台阶，太长会明显晚起步，取一半。
    const BOOT_SECS: f32 = 0.06;
    /// 外推上限。两档快照之间最多外推这么久，掉帧后回来也不会冲出去。
    const HORIZON: f32 = 0.12;
    /// 斜率至少要三档快照才敢用：两档之间只有 0.05s，量化误差会把斜率放大两成。
    const MIN_SAMPLES: usize = 3;

    fn reset(&mut self) {
        *self = Self::default();
    }

    /// 推进一帧，返回展示值。`dt` 是距上一拍的真实间隔，`advance` 为假表示没在出声。
    fn step(&mut self, raw: f32, dt: f32, advance: bool) -> f32 {
        // 暂停：画面定格。这里不收拢到 `raw`，否则按下暂停的那一帧会看到封面轻轻回跳。
        if !advance {
            return self.shown;
        }
        let raw = raw.clamp(0.0, 1.0);
        let dt = dt.clamp(0.0, 0.25);
        self.clock += dt;
        self.since_raw += dt;

        if !self.started {
            // 第一次看到进度。两种情形要分开处理：
            // 混音刚起步时，快照可能已经走了几十毫秒（线程 50ms 才写一次），直接落在当前值上
            // 会让封面在首帧平白缩掉十几个像素——那一下就是过渡开头的「抖」；从 0 起，由纠偏
            // 把这点误差抹平，画面才是从整张连续长出来的。
            // 混音过半才打开歌词页时值已经很大，这时反过来要直接落位，不能把前情倒放一遍。
            self.started = true;
            self.shown = if raw < 0.05 { 0.0 } else { raw };
            self.raw = raw;
            self.push(raw);
            return self.shown;
        }
        if raw + 0.02 < self.raw {
            // 快照倒退：拖动进度条或换了一条混音时间轴。重来一遍，不倒放也不追赶。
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
                // 新斜率只占六成：最小二乘的窗口在滑动，权重太满会让速度跟着台阶轻轻起伏。
                self.rate = if self.rate > 0.0 {
                    self.rate * 0.4 + slope * 0.6
                } else {
                    slope
                };
            }
        }

        // 目标沿斜率外推出两档之间存在的那一段，正好在下一档快照到达时接上。
        // 因此目标是连续的，纠偏项不会跟着 50ms 的台阶一起脉动。
        let target = (raw + self.rate * self.since_raw.min(Self::HORIZON)).min(1.0);
        // 匀速前进：这一帧走多少只由斜率决定。
        self.shown += self.rate * dt;
        // 纠偏：把「以为走过的」与「实际走过的」之差慢慢补上。斜率准的时候这一项接近零。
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

    /// 最小二乘斜率。进度在采样数上是线性的，窗口里几个点几乎落成一条直线。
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
        settings: &Entity<SettingsEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        // observe 而不是 subscribe。进度本身不发事件，只会 `notify` 播放实体。
        let observe = cx.observe(&playback, |this, _, cx| this.on_playback(cx));
        // 暂停时播放实体不再通知，遮罩打开那一刻要靠外壳的这次通知补上当前句。
        let watch = cx.observe(&shell, |this, _, cx| this.sync_active(cx));
        // 字号改了整表要按新基准重算。高度表本身按字号缓存，这里只需作废旧键并点亮一帧。
        let size_watch = cx.observe(settings, |this, settings, cx| {
            let base = settings.read(cx).lyric_size().base();
            if (base - this.base).abs() > f32::EPSILON {
                this.base = base;
                this.heights_key = None;
                this.heights_stale = false;
                this.scroll_snap = true;
                cx.notify();
            }
        });
        let base = settings.read(cx).lyric_size().base();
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
        // 混音状态条的 BPM 来自离线分析，结果晚于开屏时也要补上。
        let analysis_sub = cx.observe(&analysis, |this, _, cx| {
            if this.shell.read(cx).shows_lyrics() {
                cx.notify();
            }
        });
        // 混音起止各点燃一帧：开始这一帧之后由 `render` 里的 `on_next_frame` 逐帧接力，
        // 结束这一帧负责把胶囊与其音柱动画从树里摘掉。
        let mix_sub = cx.subscribe(&playback, |this, _, event: &PlaybackEvent, cx| {
            if !matches!(event, PlaybackEvent::MixingChanged) {
                return;
            }
            if this.playback.read(cx).is_mixing() {
                this.mix_hide = None;
            } else {
                // 页面开着时，收尾由渲染那一帧自己落位（见 `split_left_pane` 的双碟判据），
                // 这里只管页面关着的情况：丢掉混音前那张旧底图，下次打开不要又淡入一次上一首。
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
                cx.notify();
            }
        });
        // 逐字填充按播放位置计算，不用 `with_animation`，后者每帧重排整叠裁剪层。
        // 这里按固定相位推帧，间隔以绝对时刻对齐；滚动与填充各用各的间隔，见两个常量。
        let executor = cx.background_executor().clone();
        let sweep_clock = cx.spawn(async move |this, cx| {
            let mut step = SWEEP_STEP;
            loop {
                executor.timer(step).await;
                // 只有滚动的缓动与正在填的那一格需要补帧。字间空隙与整行唱完后的间奏
                // 这条链是静止的，继续重绘整屏只增加 CPU 开销。
                step = match this.update(cx, |this, cx| {
                    let scrolling = this.scroll.is_animating();
                    let sweeping = scrolling || this.sweep_running(cx);
                    if scrolling {
                        // 整列都要随偏移平移，这一档无法省略。
                        cx.notify();
                    }
                    if sweeping {
                        // 当前句与本视图并列，通知它不会把整列标脏。
                        this.active_row.update(cx, |_, cx| cx.notify());
                    }
                    if scrolling { SCROLL_STEP } else { SWEEP_STEP }
                }) {
                    Ok(step) => step,
                    Err(_) => break,
                };
            }
        });
        // 当前句只持本视图的弱句柄，状态只有一份。创建时本实体尚未就位，
        // `upgrade` 在此刻会失败，渲染期不会。
        let weak = cx.weak_entity();
        let active_row = cx.new(|_| ActiveRow::new(weak.clone()));
        Self {
            playback,
            shell,
            covers,
            library,
            analysis,
            state: Loaded::Idle,
            path: None,
            active: None,
            word: None,
            _sweep_clock: sweep_clock,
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
            scroll_snap: false,
            active_visible: false,
            was_open: false,
            swap: CoverSwap::new(),
            meta: MetaHandoff::default(),
            mix_ramp: MixRamp::default(),
            mix_at: None,
            mix_capsule: MixPresence::new(),
            frame_tick: weak,
            was_dual: false,
            mix_hide: None,
            shown_cover: None,
            _subs: vec![
                observe,
                watch,
                size_watch,
                cover_sub,
                lib_sub,
                analysis_sub,
                mix_sub,
            ],
        }
    }

    /// 当前句的逐字时间轴是否仍在推进。只有这一段按帧重绘，开唱前、整行唱完后的间奏与
    /// 无逐字轴的行只有静止的两档亮度。判据是位置落在第一格与最后一格之间，不用 `word`，
    /// 因为后者由 10 Hz 进度泵更新，换字时最多滞后 100 ms，据它门控会误判为已唱完而停帧。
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

    /// 已解析好的歌词。当前句每帧从它读取，取不到即为空状态。
    fn lyrics(&self) -> Option<&Lyrics> {
        match &self.state {
            Loaded::Ready(lyrics) => Some(lyrics),
            Loaded::Idle | Loaded::Loading | Loaded::Missing => None,
        }
    }

    /// 推进混音进度，返回本帧的展示值。混音不在了就归零，下一帧标题与封面立刻回到当前曲。
    ///
    /// 只有 `render` 一个调用点：帧时钟由 `render` 里的 `on_next_frame` 接力，`dt` 因此
    /// 严格等于两帧之间的真实间隔（60Hz 是 16.67ms、120Hz 是 8.33ms），不会被定时器
    /// 和渲染各推一档打断节奏。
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

    /// 重算高度表。整列每帧都要用它，但邻行高度只在歌词更换或正文宽度变化时重算；
    /// 当前行高度随换行变化，只在副本里替换那一行，不整表折行。
    /// 返回真表示高度表按新宽度、新字号或新歌词重建，调用方应把滚动直接吸附到目标位置。
    fn ensure_heights(&mut self, lyrics: &Rc<Lyrics>, budget: f32, base: f32) -> bool {
        // 字号也算进 key：改设置换档位时整表必须重算，否则列的偏移还按旧行高。
        let key = (Rc::as_ptr(lyrics) as usize, budget, base.to_bits());
        let rebuilt = self.heights_key != Some(key);
        if rebuilt {
            self.idle_heights = lyrics
                .lines
                .iter()
                .map(|line| row_height(line, false, budget, base))
                .collect();
            self.heights_key = Some(key);
            self.heights_stale = true;
        }
        if self.heights_stale {
            self.heights.clear();
            self.heights.extend_from_slice(&self.idle_heights);
            if let Some(index) = self.active.filter(|index| *index < self.heights.len()) {
                self.heights[index] = row_height(&lyrics.lines[index], true, budget, base);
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
        self.scroll_snap = true;
        self.refresh_active_row(cx);
    }

    /// 播放实体每次 `notify` 都会走到这里，约 10Hz，但只有换曲、换行、换字才可能重绘。
    fn on_playback(&mut self, cx: &mut Context<Self>) {
        let current = self
            .playback
            .read(cx)
            .current()
            .map(|track| track.path.clone());

        match current {
            Some(path) if self.path.as_deref() != Some(path.as_path()) => {
                // 混音期的双封面由进度直接驱动，普通交叉淡化的旧图状态作废。
                if self.playback.read(cx).is_mixing() {
                    self.swap.clear();
                } else {
                    let dir = self.library.read(cx).switch_dir();
                    self.swap.on_track(dir, self.shown_cover.clone());
                }
                self.request(path, cx);
            }
            Some(path) if matches!(self.state, Loaded::Idle) => {
                self.request(path, cx);
            }
            None if !matches!(self.state, Loaded::Idle) => {
                self.path = None;
                self.state = Loaded::Idle;
                self.shown_cover = None;
                self.swap.clear();
                self.forget_lyrics(cx);
                cx.notify();
            }
            _ => {}
        }

        self.sync_active(cx);
    }

    /// 后台读侧文件。发起时不 `notify`。遮罩要么还没打开，要么显示的仍是上一句。
    fn request(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.path = Some(path.clone());
        self.state = Loaded::Loading;
        self.forget_lyrics(cx);

        // `background_executor()` 返回借用，必须 clone 才能带进 'static 任务。
        let executor = cx.background_executor().clone();
        let loaded_for = path.clone();
        cx.spawn(async move |this, cx| {
            let loaded = executor
                .spawn(async move { capstan_core::lyrics::load_for_audio(&loaded_for) })
                .await;
            this.update(cx, |this, cx| {
                // 期间又换过曲就丢弃这份结果，否则会把上一首的歌词贴到当前这首上。
                if this.path.as_deref() == Some(path.as_path()) {
                    this.state = match loaded {
                        Some(lyrics) => Loaded::Ready(Rc::new(lyrics)),
                        None => Loaded::Missing,
                    };
                    this.forget_lyrics(cx);
                    cx.notify();
                    // 读完后补算当前句。暂停时播放实体不会再通知，缺这一步要等下一次播放。
                    this.sync_active(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// 逐字层。它由遮罩层置于**本视图的兄弟**位置，见 [`ActiveRow`] 的说明。
    pub fn active_row(&self) -> &Entity<ActiveRow> {
        &self.active_row
    }

    /// 让当前句视图重新读取本视图的状态。换行、换词与换歌词都必须调用。
    fn refresh_active_row(&self, cx: &mut Context<Self>) {
        self.active_row.update(cx, |_, cx| cx.notify());
    }

    /// 重算当前行与当前字。遮罩关着就不动，两者都没变也不重绘。
    fn sync_active(&mut self, cx: &mut Context<Self>) {
        let showing = self.shell.read(cx).shows_lyrics();
        if showing != self.active_visible {
            self.active_visible = showing;
            // 当前句是独立缓存的兄弟视图，外层遮罩的淡出带不动它。开关瞬间必须显式刷新，
            // 否则关闭后缓存里的高亮句会继续浮在首页上。
            self.refresh_active_row(cx);
        }
        if showing && !self.was_open {
            // 关着的这段时间歌曲可能已经往前走了十几句，旧偏移作废。打开的第一帧直接吸附，
            // 不能当着用户的面从上次关闭的位置滚过来。
            self.scroll_snap = true;
            self.refresh_active_row(cx);
        }
        self.was_open = showing;
        if !showing {
            return;
        }
        let Loaded::Ready(lyrics) = &self.state else {
            return;
        };
        let position = self.playback.read(cx).position();
        let next = lyrics.active_index(position);
        let next_word = next.and_then(|index| lyrics.lines[index].word_index(position));
        if next != self.active {
            self.active = next;
            self.word = next_word;
            // 当前行换了，实际高度表要换一行重新排；邻行表不动。
            self.heights_stale = true;
            // 换行时整列的邻行字号与浓淡都变，列与当前句都要重画。
            self.refresh_active_row(cx);
            cx.notify();
        } else if next_word != self.word {
            self.word = next_word;
            // 换字时只有当前句的字色变化，静态行不动。
            self.refresh_active_row(cx);
        }
    }
}

fn seek_handler(
    playback: &Entity<PlaybackEntity>,
    start: Duration,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let playback = playback.clone();
    move |_, _, cx| playback.update(cx, |playback, cx| playback.seek(start, cx))
}

/// 单个字符的估计宽度。CJK、假名与全角标点 ≈ 1 em，其余 ASCII ≈ 0.52 em，
/// 空格 0.30 em，粗体 ×1.06。只用来数折行的行数，估大比估小安全。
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

/// 可以断在这些字符之后。文本系统按字符切，会把「越えたら」拆到两行，
/// 第二行只剩半句；先按标点断开，一行才是完整的短语。
fn breaks_after(c: char) -> bool {
    matches!(
        c,
        '、' | '，' | '。' | '！' | '？' | '；' | '：' | '…' | ' '
    )
}

/// 标点断点至少占满这一比例的行宽才采用。太靠前的标点会让上一行只剩几个字，
/// 不如退回按字符切。
const BREAK_MIN_RATIO: f32 = 0.45;

/// 折行后的文本。放得下就原样返回；放不下则贪心断行，断点优先落在标点上。
fn wrap_text(text: &str, size: f32, bold: bool, column: f32) -> String {
    // 有词边界的语言交给文本系统断行，手工按字符切会拆开单词。
    if text_width(text, size, bold) <= column || !text.chars().any(|c| c >= '\u{2E80}') {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut rows: Vec<String> = Vec::new();
    let mut start = 0;
    let mut width = 0.0;
    // 最近一个可用断点，以及断点之前的行宽。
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

/// 正文可用的文字宽度。gpui 渲染期拿不到元素实际宽度，只能从布局状态推：
/// 卡片宽 = 窗口宽 − 两侧 GUTTER − 侧栏宽 − 右面板开着时的缝与面板宽，再扣掉内边距。
fn text_budget(window: f32, sidebar: f32, panel_open: bool) -> f32 {
    let panel = if panel_open {
        theme::GUTTER + theme::RIGHT_PANEL_W
    } else {
        0.0
    };
    (window - 2.0 * theme::GUTTER - sidebar - panel - 2.0 * theme::GAP_XL - 2.0 * theme::GAP_LG)
        .max(0.0)
}

/// 邻行的字号。基准退一档比例，夹在可读下限上。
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

/// 药丸内部的文字列宽。药丸左右各有 `GAP_LG` 内边距，正文不能顶到行边。
fn text_column(budget: f32) -> f32 {
    (budget - 2.0 * theme::GAP_LG).max(1.0)
}

/// 药丸外层（含其左右内边距）可用的列宽上限。列容器按它封顶，药丸再扣自己的
/// 内边距，文字区正好等于折行估算的 [`text_column`]，不会既扣列宽又被药丸重扣一次。
fn inner_max(budget: f32) -> f32 {
    budget
}

/// 一个文字盒的高度，同时用作 `line_height` 和 `h`，所以布局不依赖字体度量：
/// gpui 把墨迹在 `line_height` 里上下均分，盒高按字号等比才能让各行墨迹中心等距。
fn line_box(size: f32) -> f32 {
    (size * LINE_BOX_RATIO).round()
}

/// 译文占用的行数。每行分别绘制各自的译文，故行高不统一。
fn translation_rows(line: &LyricLine) -> Vec<&str> {
    line.translation
        .as_deref()
        .map(|text| text.lines().filter(|row| !row.trim().is_empty()).collect())
        .unwrap_or_default()
}

/// 药丸内容区高度。原文加其每行译文，各自按 `size` 计算所占视觉行数。
/// 译文永远按常规字重画，粗体只影响原文行。
fn pill_height(line: &LyricLine, size: f32, budget: f32, bold: bool) -> f32 {
    let trans = translation_size(size);
    let column = text_column(budget);
    let original: usize = wrap_text(&line.text, size, bold, column)
        .lines()
        .map(|row| visual_rows(row, size, column, bold))
        .sum();
    original as f32 * line_box(size)
        + translation_rows(line)
            .iter()
            .map(|row| visual_rows(row, trans, column, false) as f32 * line_box(trans))
            .sum::<f32>()
}

/// 一行的排布高度。当前行按大字号、粗体折行，邻行按小字号、常规字重折行；
/// 各自只装自己的药丸，再加同一份 `ROW_GAP`。相邻两句的视觉净间距因此恒定，
/// 不随句子长短或是否为当前行变化。
fn row_height(line: &LyricLine, is_active: bool, budget: f32, base: f32) -> f32 {
    let size = if is_active { base } else { idle_size(base) };
    pill_height(line, size, budget, is_active) + 2.0 * PILL_PAD_Y + ROW_GAP
}

/// 当前行的中心到正文列顶部的距离，列由「容器正中」的锚点向上偏移该距离。
/// 不用外层 flex 居中。列比容器高得多，溢出的 flex 子项怎么居中由布局引擎的 overflow 对齐决定。
fn active_center_from_top(heights: &[f32], active: usize) -> f32 {
    let Some(last) = heights.len().checked_sub(1) else {
        return 0.0;
    };
    let active = active.min(last);
    heights[..active].iter().sum::<f32>() + heights[active] / 2.0
}

/// 采样率写成千赫。44100 不能整除 1000，写成 44.1 kHz。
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

/// 三阶段编排的结果：两张封面，加上胶囊与底部连线的亮度。
#[derive(Clone, Copy, Debug, PartialEq)]
struct DualCoverLayout {
    prev: CoverFrame,
    next: CoverFrame,
    /// `AutoMix` 胶囊的不透明度。
    capsule: f32,
    /// 底部能量连线的亮度。
    rail: f32,
}

/// 入场拆分结束、退场接管开始的进度点。想调入退场快慢就改这两个数。
const SPLIT_END: f32 = 0.14;
const HANDOFF_BEGIN: f32 = 0.86;
/// 并排时两张封面之间的净空。
const PAIR_GAP: f32 = 12.0;
/// 中段「次席」那张的不透明度。入场时后曲淡到这里，交接结束时升回 1。
const FOCUS_SECONDARY: f32 = 0.68;

/// 端点落在端点值上，首尾两帧才能与常态单张逐像素重合。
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

/// 在缓动里掺一条匀速底座，专治「落位前爬行」。
///
/// 纯缓动在两端的速度趋近于零：拿 `ease_out_cubic` 收尾，最后 1% 的距离要磨掉将近两成的
/// 时长。画面又是整像素吸附的，那几像素就变成一秒里跳三五次的单像素位移，读起来是抖动，
/// 而不是减速。掺进一小段匀速之后，移动始终有可见速度，落位是一次干脆的到达。
fn travel(t: f32, ease: impl Fn(f32) -> f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    ease(t) * (1.0 - TRAVEL_FLOOR) + t * TRAVEL_FLOOR
}

/// 匀速底座占的比重。太小治不住爬行，太大就成了线性动画、丢掉缓动的手感。
const TRAVEL_FLOOR: f32 = 0.16;

/// 双封面的三段编排：`stage` 是舞台边长，`p` 是混音进度。
///
/// 中段两张封面锁死在整数基准尺寸与整数位置上，一像素都不动：重心交接全部交给不触发
/// 布局重排的 opacity、阴影与底部流光。画面是整像素吸附的，缓慢的几何微动只会被读成
/// 一格一格的抖；把中段钉死，边缘与胶囊才不会跟着抽动。
///
/// 纯函数，不读视图状态也不读主题，首尾两帧可以直接断言：
/// `p = 0` 时前曲就是常态单张、后曲完全透明；`p = 1` 时后曲严丝合缝接管，前曲退净。
fn dual_cover_layout(stage: f32, p: f32) -> DualCoverLayout {
    let s = stage.max(1.0);
    // 并排基准取整：中段两张封面占的是整数像素框，不参与任何亚像素位移。
    let pair = ((s - PAIR_GAP) / 2.0).floor().max(1.0);
    let pair_y = ((s - pair) / 2.0).floor();
    let p = p.clamp(0.0, 1.0);
    // 连线的呼吸：两端熄灭、正中过半时最亮，与重心交接同步。
    let glow = (std::f32::consts::PI * p).sin() * 0.7;

    if p <= SPLIT_END {
        // 阶段一：前曲从整张缩到并排基准，后曲从舞台右缘外浮入右半格。这一段是高速缩放，
        // 每帧位移都在两个像素以上，整像素进位看不出来。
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
            // 后曲站稳之后胶囊再淡入，不跟封面一起抢注意力。
            capsule: smoothstep(((u - 0.4) / 0.6).clamp(0.0, 1.0)),
            rail: glow * u * u,
        }
    } else if p <= HANDOFF_BEGIN {
        // 阶段二：尺寸与位置全部锁死，只让亮度与流光完成重心交接。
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
        // 阶段三：后曲从并排基准放大归位到整张，前曲左退消隐。同样是高速缩放。
        let u = travel(
            (p - HANDOFF_BEGIN) / (1.0 - HANDOFF_BEGIN),
            ease_in_out_cubic,
        );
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
            capsule: 1.0 - u,
            rail: glow * (1.0 - u),
        }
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
        // 逐帧驱动。几何是连续的，必须跟着显示器的帧走：定时器只按固定毫秒推帧，在
        // 120/144Hz 屏上比刷新慢，一部分刷新会重复上一帧，快速缩放时就看得出抖。
        // 请求下一帧是每帧一次，任何刷新率下节奏都对。
        if (mixing && playing) || self.scroll.is_animating() {
            let view = self.frame_tick.clone();
            window.on_next_frame(move |_, cx| {
                view.update(cx, |_, cx| cx.notify()).ok();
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
        if self.scroll_snap {
            self.scroll.jump_to(offset);
            self.scroll_snap = false;
        } else {
            self.scroll.animate_to(offset);
        }
        self.shown_offset = self.scroll.value();

        let reduce = cx.reduce_motion();
        let closing = !self.shell.read(cx).shows_lyrics();
        let body = match (&self.state, track.as_ref()) {
            (Loaded::Ready(lyrics), Some(_)) => {
                self.lyrics_body(lyrics, closing, self.lyrics_preview(mixing))
            }
            (Loaded::Loading, _) => notice(
                "Loading",
                "正在读取歌词",
                Some("读完会在这一屏显示，不用切歌。".to_owned()),
                true,
                reduce,
            )
            .into_any_element(),
            (_, None) | (Loaded::Idle, _) => notice(
                "Idle",
                "没有在播放的歌",
                Some("先播放一首，歌词会跟着进度往上滚。".to_owned()),
                false,
                reduce,
            )
            .into_any_element(),
            (Loaded::Missing, Some(_)) => {
                notice("No Lyrics", "这首歌没有歌词", None, false, reduce).into_any_element()
            }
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
            let close_shell = self.shell.clone();
            let close_btn = crate::common::button::IconButton::new("lyrics-close", Glyph::Cross)
                .label("关闭歌词")
                .box_size(34.)
                .glyph_size(16.)
                .color(theme::text_muted())
                .on_click(move |_, _, cx| close_shell.update(cx, ShellEntity::toggle_lyrics))
                .hover_progress(window, cx)
                .render();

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
                .child(
                    div()
                        .absolute()
                        .top(px(20.))
                        .right(px(24.))
                        .child(close_btn),
                )
                .into_any_element()
        } else {
            let head = header(
                display.as_ref(),
                duration,
                budget >= 640.0,
                self.shell.clone(),
                window,
                cx,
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
    /// 左栏：封面舞台 + 曲目信息。
    ///
    /// `current` 是音频层的当前曲，封面与混音胶囊读它；`display` 是展示曲目，混音前半段仍是
    /// 退场曲。两者只在混音期不同：封面按三阶段编排交接，文字在过半时换题。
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
        // 两张封面都就绪才做并排；缺一张时退回单张。
        let pair_images = match (&prev_cover, &next_image) {
            (Some(prev), Some(next)) if mixing => Some((Arc::clone(prev), Arc::clone(next))),
            _ => None,
        };
        // 上一帧还是双碟、这一帧回到单张：后曲已经被编排放大成整张，收尾直接落位。
        // 若照常走交叉淡化，同一张封面会从透明再淡进来一次，读起来像收尾闪了一下。
        if self.was_dual && pair_images.is_none() {
            self.swap.adopt_shown();
        }
        self.was_dual = pair_images.is_some();
        let cover_el = if mixing {
            // 混音期单张位显示退场曲，双张出现时读作「一张分裂成两张」。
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
        let artist_shown = artist_raw
            .clone()
            .unwrap_or_else(|| UNKNOWN_ARTIST.to_owned());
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

        let artist_el: AnyElement = if let Some(name) = artist_raw.filter(|n| !n.trim().is_empty())
        {
            let nav_lib = self.library.clone();
            let nav_shell = self.shell.clone();
            div()
                .id("lyrics-split-artist")
                .min_w_0()
                .truncate()
                .text_size(px(theme::FONT_SUBTITLE))
                .text_color(theme::text_muted())
                .cursor_pointer()
                .hover(|s| s.text_color(theme::text()))
                .on_click(move |_, _, cx| {
                    nav_shell.update(cx, ShellEntity::close_lyrics);
                    crate::shell::enter_scope_from_here(
                        Scope::Artist(name.clone()),
                        &nav_shell,
                        &nav_lib,
                        cx,
                    );
                })
                .child(artist_shown)
                .into_any_element()
        } else {
            div()
                .min_w_0()
                .truncate()
                .text_size(px(theme::FONT_SUBTITLE))
                .text_color(theme::text_muted())
                .child(artist_shown)
                .into_any_element()
        };

        // 底栏在歌词分栏时收起迷你信息，这里补上专辑名作为可跳转的元信息，补回被播控占掉的位置。
        // 没有专辑的那一首也留一行同高的空位：整栏是垂直居中的，混音过半换题时信息块矮一截，
        // 封面就会跟着上下跳半行——正是过渡里那一下「抖」。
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
                            // 单行截断。长标题折成两行会让信息块长高，居中的整栏把封面顶上去。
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
            .child(meta_compact(display, duration));
        // 换题动效以 `meta` 的序号为键：混音跨过一半时它推进一次，标题就在那一拍翻页。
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

        // 暂停时混音进度停住：封面定格在原地，胶囊收起——音柱还在跳会读作仍在出声。
        let capsule_live = mixing && self.playback.read(cx).is_playing();
        let capsule_visible = self.mix_capsule.visible(capsule_live, 200);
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
        let capsule_bottom = (cover_px - pair_y - pair_side).max(0.0) + 6.0;

        let dual = pair_images.map(|(prev, next)| (prev, next, dual_cover_layout(cover_px, mix_p)));
        match dual {
            // 混音期：大封面拆成两张、重心交接、后曲放大接管，全程由同一个进度驱动。
            Some((prev_image, next_image, frames)) if !reduce => {
                // 圆角随尺寸等比过渡：放大回整张时更圆润，缩成小格时收一点。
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
                // 连线先画，后曲放大时会自然盖住它，不必再算一次透明度。
                if frames.rail > 0.01 {
                    cover_stack = cover_stack.child(mix_rail(cover_px, mix_p, frames.rail));
                }
                // 两张只在入场头半拍与退场尾段相交，其余时间隔着 `PAIR_GAP`。相交时谁压在谁上面
                // 决定观感：入场让后曲从前曲背后浮出，退场让前曲退到后曲背后。切换点正好是两张
                // 不相交的那一帧，换序不会被看见。
                let prev_el = frame_el(prev_image, frames.prev);
                cover_stack = if mix_p > HANDOFF_BEGIN {
                    cover_stack.child(prev_el).child(next_el)
                } else {
                    cover_stack.child(next_el).child(prev_el)
                };
                if capsule_visible {
                    // 胶囊挂在固定的舞台上，锚在右半格右下角的整数位置：整段过渡里它一像素
                    // 都不动，只做淡入淡出。挂进后曲就会跟着封面缩放，字形边缘一直抽。
                    let capsule = crate::common::anim::mix_capsule(
                        "lyrics-mix",
                        mix_info,
                        cover_px < 320.0,
                        reduce,
                        capsule_live,
                    )
                    .absolute()
                    .right(px(6.))
                    .bottom(px(capsule_bottom));
                    // 淡入淡出与阶段透明度必须落在两层上：`with_animation` 每帧会整体重写
                    // 元素的 opacity，写在同一层会把胶囊的阶段值盖掉。
                    cover_stack = cover_stack.child(
                        div().absolute().inset_0().opacity(frames.capsule).child(
                            crate::common::anim::mix_capsule_fade(
                                "lyrics-mix",
                                capsule_live,
                                reduce,
                                capsule,
                            ),
                        ),
                    );
                }
            }
            // 减少动态：不缩放不位移，两张静置并排。标题仍在过半时换题。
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
                let mut next_el = still(next_image, cover_px - side);
                if capsule_visible {
                    let capsule = crate::common::anim::mix_capsule(
                        "lyrics-mix",
                        mix_info,
                        true,
                        reduce,
                        capsule_live,
                    )
                    .absolute()
                    .right(px(6.))
                    .bottom(px(6.));
                    next_el = next_el.child(capsule);
                }
                cover_stack = cover_stack.child(still(prev_image, 0.0)).child(next_el);
            }
            // 未混音，或两张图缺一张：常规单张，胶囊挂在右下角。
            None => {
                cover_stack = cover_stack.child(single);
                if capsule_visible {
                    let capsule = crate::common::anim::mix_capsule(
                        "lyrics-mix",
                        mix_info,
                        false,
                        reduce,
                        capsule_live,
                    )
                    .absolute()
                    .right(px(12.))
                    .bottom(px(12.));
                    cover_stack = cover_stack.child(crate::common::anim::mix_capsule_fade(
                        "lyrics-mix",
                        capsule_live,
                        reduce,
                        capsule,
                    ));
                }
            }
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

/// 封面下方的一行安静规格：无损标签 + `FLAC · 48 kHz · 4:38`。拿不到规格时为空。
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
    /// 歌词正文。每行按自身状态的药丸高度加一个 `ROW_GAP` 排布，见 [`row_height`]；
    /// 由缓动偏移把当前句送到容器垂直中央。当前句由兄弟视图 [`ActiveRow`] 叠在同一个位置，
    /// 这里按它的真实高度给它留空位，其余行按邻行高度留空位。
    /// `closing` 为真时遮罩正在退场、当前句层已自行清空，由这里把当前句静态画回原位，
    /// 整屏一起淡出。
    fn lyrics_body(&self, lyrics: &Rc<Lyrics>, closing: bool, preview: f32) -> AnyElement {
        let anchor = self.active.unwrap_or(0);
        let (first, last) = visible_window(self.active, lyrics.lines.len());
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
            // 位置由 `Scroll` 按时间计算，不交给动画系统：
            // 后者会在动画期间随刷新率补帧并重绘整个窗口。
            .top(px(-self.shown_offset))
            .child(div().flex_none().h(px(above)));

        for (index, line) in lyrics
            .lines
            .iter()
            .enumerate()
            .skip(first)
            .take(last + 1 - first)
        {
            // 当前句由 `ActiveRow` 画在同一个位置，这里留等高空位，后面的行才不会错位。
            // 退场期间当前句层已清空，改为在这里静态画回（逐字层已唱完、不跑 canvas）。
            if self.active == Some(index) {
                let slot = if closing {
                    // 逐字位置用当前句最后一次记录的进度，退场途中不再推进。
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
            ));
        }
        column = column.child(div().flex_none().h(px(below)));

        // 正文列的矩形交给 `ActiveRow`，它要按同一块区域定位与裁切。
        let body_cell = Rc::clone(&self.body_rect);
        let capture_body = move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
            body_cell.set(Some(bounds));
        };

        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .relative()
            .overflow_hidden()
            // 混音前半段后曲歌词只做安静预览，过半随标题换题一起亮起。
            // 必须落在这里：外层的换内容过渡会按动画值整体重写 opacity，写在外面会被盖掉。
            .opacity(preview)
            .child(
                canvas(capture_body, |_bounds, _state, _window, _cx| {})
                    .absolute()
                    .size_full(),
            )
            // 容器正中的 0 高锚点。列由此向上偏移，绕开「居中溢出盒子」的语义。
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

/// 页面顶部。眉标与关闭按钮、歌名、一行真实字段，最后一条细线收尾。
fn header(
    track: Option<&Track>,
    duration: Duration,
    wide: bool,
    shell: Entity<ShellEntity>,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let close = crate::common::button::IconButton::new("lyrics-close", Glyph::Cross)
        .label("关闭歌词")
        .box_size(28.)
        .glyph_size(14.)
        .color(theme::text_muted())
        .on_click(move |_, _, cx| shell.update(cx, ShellEntity::toggle_lyrics))
        .hover_progress(window, cx)
        .render();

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
                .child(close),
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
        .child(
            div()
                .mt(px(theme::GAP_XS))
                .child(meta_row(track, shown_duration, wide)),
        )
        .child(
            div()
                .mt(px(theme::GAP_LG))
                .child(crate::common::section::rule()),
        )
}

/// 歌名下方的一行字段。艺术家与专辑可截断，数字与规格不折行。
fn meta_row(track: Option<&Track>, duration: Duration, wide: bool) -> Div {
    // 没有曲目时不写「未知艺术家」，那会把「没在播放」说成一首曲目。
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

    let artist = track.artist.clone();
    row = push_field(
        row,
        &mut first,
        artist.unwrap_or_else(|| UNKNOWN_ARTIST.to_owned()),
        true,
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

/// 空状态的眉标。与 [`crate::common::section::eyebrow`] 同款，只是字级大一档。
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

/// 居中一块提示，用于加载中、没有歌词与没在播放三种情形。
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
        // 斜线纹只在这里与禁用态出现，空状态不必再画框；尺寸跟着眉标放大，否则只是一条灰线。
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

/// 可见行窗口，当前句上下各 `VISIBLE_ROWS` 行。只渲染这一窗，全量渲染一帧约十几毫秒。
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

/// 第 `index` 行顶边到容器正中锚线的距离，负值在上方。滚动偏移已计入。
/// 列与当前句各排一次，几何只由高度表决定，两边算出的位置必须逐像素一致。
fn row_top(heights: &[f32], offset: f32, index: usize) -> f32 {
    heights[..index].iter().sum::<f32>() - offset
}

/// 一行歌词。`is_active` 为真时按当前句的字号与逐字进度上色，否则整行是一个文本元素。
/// 列与当前句共用它，差别只在传进来的 `is_active` 与 `word`。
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

    let group = SharedString::from(format!("lyric-row-{index}"));
    let mut pill = div()
        .flex_none()
        .flex()
        .flex_col()
        .when(!split, Styled::items_center)
        .when(split, Styled::items_start)
        .px(px(theme::GAP_LG))
        .py(px(PILL_PAD_Y))
        .rounded(px(theme::radius_lg()))
        .group_hover(group.clone(), |style| style.bg(theme::hover()))
        .child(original);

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

    let marker = div()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w(px(if is_active { 3. } else { 2. }))
        .bg(theme::trace())
        .when(!is_active, |bar| {
            bar.opacity(0.0)
                .group_hover(group.clone(), |style| style.opacity(0.45))
        });

    let inner = div()
        .relative()
        .flex()
        .flex_col()
        .when(!split, Styled::items_center)
        .when(split, Styled::items_start)
        // 封顶到整段预算，药丸自己再扣左右内边距；若这里先扣一次 `GAP_LG`，
        // 药丸里的文字就只剩 `budget − 4·GAP_LG`，比折行估算窄，临界句会多折一行。
        .max_w(px(inner_max(budget)))
        .min_w_0()
        .child(pill)
        .when(!theme::is_yesplay(), |el| el.child(marker));

    div()
        .id(SharedString::from(format!("lyric-{index}")))
        .group(group)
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
        .cursor_pointer()
        .on_click(seek_handler(playback, line.start))
        .child(inner)
}

/// 当前句。逐字节拍唯一重绘的视图，一帧的工作量是一行字加一格逐像素亮字。
/// 它位于歌词屏的**兄弟**位置，见根视图的遮罩层。gpui 标脏会向上传播到祖先，而重绘
/// 一个视图时整棵子树参与重排，故它若留在 `LyricsView` 内，每拍都会重排整列 17 行。
pub struct ActiveRow {
    view: WeakEntity<LyricsView>,
    /// 音频快照的值与读取时刻。快照每 60 ms 才写一次，直接据此计算进度会使填充逐格跳变。
    /// 平滑必须留在这个视图内，因为歌词屏不按帧重绘，其位置只停在上次换行那一刻。
    pos_anchor: Option<(Duration, Instant)>,
}

impl ActiveRow {
    fn new(view: WeakEntity<LyricsView>) -> Self {
        Self {
            view,
            pos_anchor: None,
        }
    }

    /// 把 60 ms 一跳的音频快照补成连续时间。两次快照之间按单调时钟外推，
    /// 新快照一到就以它为锚重新对齐，误差不超过一次快照间隔。
    fn smooth_position(&mut self, raw: Duration, playing: bool, duration: Duration) -> Duration {
        let now = Instant::now();
        let anchored_at = match self.pos_anchor {
            Some((value, at)) if playing && value == raw => at,
            _ => {
                self.pos_anchor = Some((raw, now));
                now
            }
        };
        let elapsed = now.saturating_duration_since(anchored_at);
        (raw + elapsed).min(duration)
    }
}

impl Render for ActiveRow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(view) = self.view.upgrade() else {
            return div().into_any_element();
        };
        let view = view.read(cx);
        // 遮罩已关：这一层是独立缓存的兄弟视图，外层淡出带不动它，必须自己立刻退场。
        // 退场那 160ms 由歌词屏把当前句静态画回列内，见 `lyrics_body`。
        if !view.shell.read(cx).shows_lyrics() {
            return div().into_any_element();
        }
        let (Some(lyrics), Some(index)) = (view.lyrics(), view.active) else {
            return div().into_any_element();
        };
        let (Some(line), Some(_)) = (lyrics.lines.get(index), view.idle_heights.get(index)) else {
            return div().into_any_element();
        };
        // 当前行按自己的字号与粗体折行，直接按状态算一次，不依赖排布高度表是否已按本行重建。
        let height = row_height(line, true, view.budget, view.base);
        // 正文列的矩形由歌词屏在 prepaint 时写入。首帧尚未写入，不绘制。
        let (Some(origin), Some(body)) = (view.overlay_origin.get(), view.body_rect.get()) else {
            return div().into_any_element();
        };
        // 进度必须在这里按帧计算。`LyricsView` 只在换行换字时重绘，其所持位置已经过期。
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

        // 与静态行同一条锚线，即容器正中减去滚动偏移，再加上上方各行的高度。
        // 当前行上方的行全是邻行，故只查邻行高度表；静态列把这些行也按邻行高度排。
        let top_in_body = body_h / 2.0 + row_top(&view.idle_heights, view.shown_offset, index);

        div()
            .absolute()
            .left(px(f32::from(body.origin.x - origin.x)))
            .top(px(f32::from(body.origin.y - origin.y)))
            .w(px(width))
            .h(px(body_h))
            .overflow_hidden()
            // 与静态列同一档预览亮度，两边差一档就会看出当前句浮在暗列上。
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
                        // 当前格也按平滑位置计算，因为 `view.word` 以 10 Hz 更新，据它上色
                        // 会使换字滞后，格子交界处表现为卡顿。
                        line.word_index(position),
                        position,
                        height,
                        view.budget,
                        view.base,
                        view.split,
                        index,
                        &view.playback,
                    )),
            )
            .into_any_element()
    }
}

/// 正在唱的那一格的亮字。已唱段实心，交界处按像素逐条绘制，
/// 各带不透明度连续下降，形成渐变而非阶梯。
fn karaoke(text: SharedString, progress: f32, color: Hsla) -> AnyElement {
    canvas(
        move |bounds, window, _cx| {
            let style = window.text_style();
            let font = style.font();
            let size = style.font_size.to_pixels(window.rem_size());
            let width = f32::from(bounds.size.width);
            // 一像素一条，带宽最多也就几十条，逐条 shape 的成本远低于一次全量重排。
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
                // `paint_layer` 只管图层顺序，不裁内容；裁切要显式设内容遮罩，
                // 少了这一步每条带都会画满整格，整字一起变亮。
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

/// 当前行的逐字正文。已唱完的格整格点亮，未唱的格压暗；
/// 正在唱的那格从左往右填亮，填到的地方与没填到的交界是一段渐变，不是一条硬线。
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
            // 已演唱的比例。暂停时停在当前位置，播放时随平滑位置推进。
            // 时间戳倒挂时位置差按 0 计；字时长为 0 时视为已唱完，避免除零。
            let played = if width.is_zero() {
                1.0
            } else {
                (position.saturating_sub(part.start).as_secs_f32() / width.as_secs_f32()).min(1.0)
            };
            // 压暗的那份留在正常流里，决定格宽高；亮的那份由 canvas 叠加。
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

/// 从上方落到位。遮罩自身在淡入，这里只补位移，两段不会叠成一次更慢的淡入。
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
        // 延迟那一段停在起点；最后一段才真正位移。
        let shown = if ix == 0 && delay_ms > 0 { 0.0 } else { t };
        el.relative().top(px(-offset * (1.0 - shown)))
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        CoverFrame, HANDOFF_BEGIN, LINE_BOX_RATIO, MixRamp, PAIR_GAP, PILL_PAD_Y, ROW_GAP,
        SPLIT_END, TRANSLATION_STEP, WIPE_FEATHER, active_center_from_top, dual_cover_layout,
        idle_size, inner_max, line_box, pill_height, row_height, sample_rate_label, text_budget,
        text_column, text_width, translation_rows, translation_size, visual_rows, wrap_text,
    };
    use crate::settings::LyricSize;
    use crate::theme;
    use capstan_core::{LyricLine, LyricWord};

    const H: f32 = 60.0;
    const T: f32 = 24.0;

    fn line(text: &str, translation: Option<&str>, words: usize) -> LyricLine {
        LyricLine {
            start: Duration::ZERO,
            end: Duration::from_secs(4),
            text: text.to_owned(),
            translation: translation.map(str::to_owned),
            words: (0..words)
                .map(|index| LyricWord {
                    start: Duration::from_millis(index as u64 * 200),
                    end: Duration::from_millis(index as u64 * 200 + 200),
                    text: "字".to_owned(),
                })
                .collect(),
        }
    }

    /// 宽到够得着最大档的预算。
    const WIDE: f32 = 1500.0;
    /// 最小窗口时的预算，此时宽 560、侧栏收成图标条。
    const NARROW: f32 = 150.0;
    /// 测试用的基准字号，必须与默认档一致。
    const BASE: f32 = 30.0;

    /// 字号只由设置给，不看预算，也不看句子长短。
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

    /// 窄预算不再缩字，而是折成更多行：同一句话的槽位随预算变高，字号一格不变。
    #[test]
    fn 窄预算靠折行而不是缩字() {
        let text = "最後の最後まで初心に麗らかでありますように";
        let row = line(text, None, 0);
        let wide = row_height(&row, true, WIDE, BASE);
        let narrow = row_height(&row, true, NARROW, BASE);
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
        // 折行只改变行数，行盒高度始终按设置的字号算。
        assert_eq!(line_box(BASE), (BASE * LINE_BOX_RATIO).round());
    }

    /// 放不下的长句折行，所以槽位要按「几个视觉行」留高。只留一行高就会把第二行裁掉。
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
            row_height(&long, true, budget, BASE)
                >= 2.0 * line_box(size) + 2.0 * PILL_PAD_Y + ROW_GAP,
            "两行的句子只留了一行高：{}",
            row_height(&long, true, budget, BASE)
        );
        assert!(row_height(&long, true, budget, BASE) > row_height(&short, true, budget, BASE));
    }

    /// 放不下的句子要折行，且优先断在标点后；按字符切会把一个词拆到两行。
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

    /// 英文有词边界，手工按字符切会把单词拆开，交给文本系统处理。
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

    /// 药丸内边距不能算进正文宽度，否则文字会贴着行边。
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

    /// 相邻两句无论长短、是否当前行，视觉净间距都应恒定，否则列面忽疏忽密。
    #[test]
    fn 邻行净间距不随句子长短变化() {
        let budget = 608.0;
        let short = line("日々", None, 0);
        let long = line("最後の最後まで初心に麗らかでありますように", None, 0);
        let slack = |row: &LyricLine| {
            row_height(row, false, budget, BASE)
                - (pill_height(row, idle_size(BASE), budget, false) + 2.0 * PILL_PAD_Y)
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

    /// 译文常远长于原文，行数需按其自身字号计算，不可仅按原文预留高度。
    #[test]
    fn 译文行按自己的字号数行数() {
        let budget = 608.0;
        let size = BASE;
        let trans = translation_size(size);
        let plain = line("答えは もう", None, 0);
        let bilingual = line("答えは もう", Some(&"我的回答是的".repeat(6)), 0);
        assert!(
            row_height(&bilingual, true, budget, BASE)
                >= row_height(&plain, true, budget, BASE) + line_box(trans),
            "长译文没多占行数：{} vs {}",
            row_height(&bilingual, true, budget, BASE),
            row_height(&plain, true, budget, BASE)
        );
    }

    #[test]
    fn 宽度估算按全角半角分档() {
        assert!(text_width("ああああ", 20.0, false) > text_width("aaaa", 20.0, false));
        assert!(text_width("    ", 20.0, false) < text_width("aaaa", 20.0, false));
        assert!(text_width("同一句", 20.0, true) > text_width("同一句", 20.0, false));
        assert_eq!(text_width("", 32.0, true), 0.0, "空行不该占宽度");
    }

    /// 预算的每一项都对应 root.rs 里的一处真实留白，少扣一处就会把句尾裁掉。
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
        // active 越界时需夹住，如换曲瞬间的旧序号，不得越界读取。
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
        // 上一行更高时，换到下一行要多走它的整高，而不是一个固定行高。
        let mut mixed = vec![H; 8];
        mixed[3] = H + T;
        assert_eq!(
            active_center_from_top(&mixed, 4) - active_center_from_top(&mixed, 3),
            H + T / 2.0
        );
    }

    #[test]
    fn 当前行下方的行不影响它是否居中() {
        // 锚点法只看「列顶到当前行中心」的距离，所以下面的行长成什么样都无所谓。
        let base = vec![H; 7];
        let mut below = base.clone();
        below[5] += 3.0 * T;
        assert_eq!(
            active_center_from_top(&base, 2),
            active_center_from_top(&below, 2)
        );

        // 上方的行变高，当前行就被顶下去它的整高。
        let mut above = base.clone();
        above[1] += T;
        assert_eq!(
            active_center_from_top(&above, 2) - active_center_from_top(&base, 2),
            T
        );

        // 当前行自身增高只计入一半。此处需要中心对齐，而非顶对齐。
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
            row_height(&bilingual, true, WIDE, BASE) > row_height(&plain, true, WIDE, BASE),
            "多一行译文就要多占一行"
        );
        assert_eq!(
            row_height(&bilingual, true, WIDE, BASE) - row_height(&plain, true, WIDE, BASE),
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
            row_height(&three_languages, true, WIDE, BASE)
                - row_height(&line("原文", None, 0), true, WIDE, BASE),
            2.0 * trans_box
        );

        // 当前行与邻行各按自己的字号与字重折行，行高都要装得下自己的药丸。
        for chars in [3usize, 14, 15, 24, 25, 60] {
            let text = "字".repeat(chars);
            for translation in [None, Some("译文译文"), Some(&"译".repeat(50) as &str)] {
                let row = line(&text, translation, 0);
                for budget in [WIDE, NARROW, 320.0, 608.0] {
                    for (is_active, size, bold) in
                        [(true, BASE, true), (false, idle_size(BASE), false)]
                    {
                        let pill = pill_height(&row, size, budget, bold) + 2.0 * PILL_PAD_Y;
                        assert!(
                            pill + ROW_GAP <= row_height(&row, is_active, budget, BASE) + 0.5,
                            "{chars} 字 / 译文 {translation:?} / 预算 {budget} / 字号 {size} 顶出槽位：{pill} > {}",
                            row_height(&row, is_active, budget, BASE) - ROW_GAP
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn 双语行的墨迹中心落在药丸中心() {
        // 墨迹在各自的盒子里居中，联合中心按墨迹高度加权。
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
        // 行尾之后仍停在最后一格，不会翻到下一格。
        assert_eq!(karaoke.word_index(Duration::from_secs(9)), Some(2));
        // 没有逐字信息的行返回 None，界面整行一起点亮。
        assert_eq!(line("甲乙", None, 0).word_index(Duration::ZERO), None);
    }

    #[test]
    fn 采样率写成千赫() {
        assert_eq!(sample_rate_label(48_000), "48 kHz");
        assert_eq!(sample_rate_label(44_100), "44.1 kHz");
        assert_eq!(sample_rate_label(96_000), "96 kHz");
        assert_eq!(sample_rate_label(192_000), "192 kHz");
    }

    /// 起点必须与不混音时的常态单张逐像素一致，否则混音一开始封面会先跳一下再动。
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

    /// 中点是唯一权重打平的进度：两张接近等大、间距恒定、关于中线对称。
    /// 标题就在这一刻换人，几何与文字必须同一个节拍。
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

    /// 终点必须严丝合缝交给后曲：它就是整张常态封面，前曲退净，胶囊熄掉。
    /// 少了这一条，混音结束那一帧会跳一下。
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

    /// 三个阶段首尾相接：密采样下每一小步都不该出现硬切。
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

    /// 混音进度按估出来的斜率匀速走：20Hz 的快照台阶不该变成画面的台阶。
    #[test]
    fn 混音进度匀速推进() {
        let mut ramp = MixRamp::default();
        // 8 秒的混音，快照 20Hz、量化到千分之一；画面 60fps。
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
        // 匀速不等于飘走：追到 3 秒时应该贴住快照。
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

    /// 混音刚起步的那一帧：快照晚到几十毫秒，值已经不是 0 了，画面却必须从整张起步。
    /// 直接落在快照值上，封面会在首帧平白缩掉十几个像素，就是过渡开头那一下「抖」。
    #[test]
    fn 混音起步不从半路插入() {
        let mut ramp = MixRamp::default();
        assert_eq!(ramp.step(0.008, 1.0 / 60.0, true), 0.0);
        assert!(ramp.step(0.013, 1.0 / 60.0, true) > 0.0);
    }

    /// 中段几何一像素都不动：重心交接全靠亮度、阴影与流光。只要中段还在缓慢缩放，
    /// 整像素吸附就会把它变成一格一格的抖。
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
        // 交接确实发生了：亮度在两个端点上按设计落位。
        let end = dual_cover_layout(stage, HANDOFF_BEGIN);
        assert!((first.prev.opacity - 1.0).abs() < 1e-6);
        assert!((first.next.opacity - 0.68).abs() < 1e-6);
        assert!((end.prev.opacity - 0.50).abs() < 1e-6);
        assert!((end.next.opacity - 1.0).abs() < 1e-6);
    }

    /// 落位前不能长时间爬行。画面是整像素吸附的，最后那一两像素要是磨掉几百毫秒，
    /// 看起来就是一格一格地抖，而不是减速。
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

    /// 暂停时画面定格，且不收拢到快照值——否则按下暂停的那一帧会看到封面回跳。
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

    /// 快照倒退（拖动进度条、换了一条混音时间轴）：跟着重来，不追赶也不倒放。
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
