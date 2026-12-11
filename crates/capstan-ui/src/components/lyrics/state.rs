use super::*;

#[derive(Clone, Debug)]
pub(super) enum Loaded {
    Idle,
    Loading,
    Ready(Rc<Lyrics>),
    /// 确认没有同名 `.lrc` / `.ass`，或读不出内容。
    Missing,
    Failed(String),
}

/// 相同 `Arc` 的重复通知复用已排布的 `Rc<Lyrics>`，避免重复克隆。
pub(super) fn map_lyrics_state(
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

pub(super) fn same_document(
    previous: Option<&Arc<capstan_lyrics::LyricDocument>>,
    next: Option<&Arc<capstan_lyrics::LyricDocument>>,
) -> bool {
    match (previous, next) {
        (Some(previous), Some(next)) => Arc::ptr_eq(previous, next),
        (None, None) => true,
        _ => false,
    }
}

pub(super) fn map_initial_entity_state(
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
pub(super) struct Scroll {
    pub(super) from: f32,
    pub(super) to: f32,
    pub(super) started: Option<Instant>,
}

impl Scroll {
    pub(super) fn value(&self) -> f32 {
        let Some(started) = self.started else {
            return self.to;
        };
        let t = (started.elapsed().as_secs_f32() / SCROLL_SECONDS).min(1.0);
        // 三次缓出，起步快、接近目标时减速。
        let eased = 1.0 - (1.0 - t).powi(3);
        self.from + (self.to - self.from) * eased
    }

    /// 目标变了才重开一段缓动。半像素以内视为没变，避免高度取整带来的抖动。
    pub(super) fn animate_to(&mut self, to: f32) {
        if (to - self.to).abs() < 0.5 {
            return;
        }
        self.from = self.value();
        self.to = to;
        self.started = Some(Instant::now());
    }

    /// 换曲时直接定位，避免新歌词沿用上一首的滚动偏移。
    pub(super) fn jump_to(&mut self, to: f32) {
        self.from = to;
        self.to = to;
        self.started = None;
    }

    pub(super) fn is_animating(&self) -> bool {
        let Some(started) = self.started else {
            return false;
        };
        started.elapsed().as_secs_f32() < SCROLL_SECONDS + SCROLL_SETTLE.as_secs_f32()
    }
}

#[derive(PartialEq)]
struct LyricsLayoutKey {
    document: usize,
    budget: f32,
    base: f32,
    show_romaji: bool,
    theme: u64,
    theme_fonts: u64,
}

pub struct LyricsView {
    pub(super) playback: Entity<PlaybackEntity>,
    pub(super) shell: Entity<ShellEntity>,
    pub(super) covers: Entity<CoverCache>,
    pub(super) library: Entity<LibraryEntity>,
    /// 读 BPM 用。混音状态条要显示前后曲的速度。
    pub(super) analysis: Entity<AnalysisEntity>,
    pub(super) lyrics_entity: Entity<LyricsEntity>,
    pub(super) lyric_picker: Entity<LyricPicker>,
    pub(super) settings: Entity<SettingsEntity>,
    pub(super) toast: Entity<ToastEntity>,
    pub(super) plugin_host: Option<Arc<PluginHostManager>>,
    pub(super) state: Loaded,
    /// 上一份实体文档；仅用于相同 `Arc` 的重复通知复用 `Rc<Lyrics>`。
    pub(super) document: Option<Arc<capstan_lyrics::LyricDocument>>,
    /// 只用于既有封面交叉淡化识别换曲，不参与歌词加载（按 `TrackId` 识别以兼容远程流空路径）。
    pub(super) playback_id: Option<capstan_core::TrackId>,
    pub(super) origin: Option<LyricOrigin>,
    pub(super) show_romaji: bool,
    /// 当前行与当前字。只在它们变化时 `notify`，把跟随进度的重绘压到每句每字一次。
    pub(super) active: Option<usize>,
    pub(super) word: Option<usize>,
    /// 逐字填充节拍器。只在需要连续刷新时运行，条件消失即退出，见 [`Self::ensure_sweep_clock`]。
    pub(super) sweep_clock: Option<Task<()>>,
    /// 节拍器任务是否仍在跑。任务退出时自行置假，下次需要时重新拉起。
    pub(super) sweep_live: bool,
    /// 邻行的断行与高度，绘制正文时复用。
    pub(super) idle_layouts: Vec<LyricRowLayout>,
    /// 当前句的大字号布局，正文占位与逐字绘制共用。
    active_layout: Option<(usize, LyricRowLayout)>,
    pub(super) idle_heights: Vec<f32>,
    /// 实际排布高度，在 `idle_heights` 副本中替换当前行的高度。
    pub(super) heights: Vec<f32>,
    layout_key: Option<LyricsLayoutKey>,
    /// `heights` 尚未按当前 `active` 重建。换行、换歌词、改宽都会置位。
    pub(super) heights_stale: bool,
    /// 列的滚动位置。换行时缓动过去，暂停时仍会走完。
    pub(super) scroll: Scroll,
    /// 当前句视图。逐字节拍只通知它；它挂在遮罩层上与本视图并列，不是本视图的子树。
    pub(super) active_row: Entity<ActiveRow>,
    /// 遮罩原点，以窗口坐标表示。结合正文列矩形可换算当前句的绘制坐标。
    pub(super) overlay_origin: Rc<Cell<Option<Point<Pixels>>>>,
    /// 正文列矩形，以窗口坐标表示。
    pub(super) body_rect: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// 当前句的基准字号。来自设置的歌词字号，整列共用；窄窗口靠折行，不降字号。
    pub(super) base: f32,
    /// 当前帧是否采用左右分栏排版，供 `ActiveRow` 同步对齐方式。
    pub(super) split: bool,
    /// 本帧的滚动偏移。本视图据此平移整列，当前句据此把行定位到同一条锚线上。
    pub(super) shown_offset: f32,
    /// 用户手动滚过之后的偏移。`Some` 表示暂停跟随播放，画面停在用户正在看的位置；
    /// 换曲、点歌词跳转或点「回到当前」时归零，重新跟着唱到的那句走。
    pub(super) manual_offset: Option<f32>,
    /// 最后一次手动滚动或点击「回到当前」的时刻，用于 [`MANUAL_HOLD`] 的计时。
    /// 与 `manual_offset` 同生同灭。
    pub(super) manual_at: Option<Instant>,
    /// 下一帧把滚动直接落到目标而不是缓动。换曲时置位，见 [`Scroll::jump_to`]。
    pub(super) scroll_snap: bool,
    /// 歌词屏开着还是关着。关闭瞬间要显式刷新当前句层，见 [`Self::sync_active`]。
    pub(super) active_visible: bool,
    /// 上一帧遮罩是否展开。重新打开的那一帧要把滚动直接吸附到当前句，见 [`Self::sync_active`]。
    pub(super) was_open: bool,
    /// 换曲过渡，封面交叉淡化与信息滑入共用同一份序号与方向。
    pub(super) swap: CoverSwap,
    /// 展示曲目的换题序号。混音跨过 `MIX_TITLE_HANDOFF` 时推进一次，点标题的换题动效。
    pub(super) meta: MetaHandoff,
    /// 混音进度推进器，将 20 Hz 快照转换为连续时间轴。
    pub(super) mix_ramp: MixRamp,
    /// 推进器的上一拍时刻，用来按真实间隔累加活动时钟。
    pub(super) mix_at: Option<Instant>,
    /// 混音胶囊的显隐窗口。
    pub(super) mix_capsule: MixPresence,
    /// 上一帧胶囊的阶段值。双碟合并为单张后，余辉沿该值继续衰减。
    pub(super) capsule_stage: f32,
    /// 自身弱句柄，供 `render` 的帧时钟请求下一帧。
    pub(super) frame_tick: WeakEntity<LyricsView>,
    /// 上一帧是否采用双碟编排，用于在收尾帧直接定位封面。
    pub(super) was_dual: bool,
    /// 混音结束后等淡出播完再通知一帧，把胶囊和它的音柱动画摘掉。
    #[allow(dead_code)]
    pub(super) mix_hide: Option<Task<()>>,
    /// 上一次渲染时屏上的大封面，换曲时留作交叉淡化的底层。
    pub(super) shown_cover: Option<Arc<RenderImage>>,
    pub(super) _subs: Vec<Subscription>,
}

/// 混音进度推进器。音频快照为 20 Hz 且量化到千分之一，低通仍会产生周期性速度波动。
/// 进度在采样数上线性增长，因此对最近快照作最小二乘估计斜率，按斜率匀速推进，
/// 快照仅用于缓慢纠偏，使展示速度保持连续。
#[derive(Clone, Copy, Debug)]
pub(super) struct MixRamp {
    /// 交给渲染的展示值。
    pub(super) shown: f32,
    /// 最近一档快照值。
    pub(super) raw: f32,
    /// 只在出声时累加的活动时钟，样本按它计时。
    pub(super) clock: f32,
    /// 最近六档快照，每档包含时刻与进度，约覆盖 0.3 s，摊薄量化误差。
    pub(super) samples: [(f32, f32); 6],
    pub(super) count: usize,
    /// 距最近一档快照的活动秒数。目标和它一起外推，快照的台阶才不会漏到画面上。
    pub(super) since_raw: f32,
    /// 估出来的每秒增量。0 表示还没估出来。
    pub(super) rate: f32,
    /// 是否已收到首档快照，用于区分混音起步与中途打开歌词页。
    pub(super) started: bool,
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

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// 推进一帧，返回展示值。`dt` 是距上一拍的真实间隔，`advance` 为假表示没在出声。
    pub(super) fn step(&mut self, raw: f32, dt: f32, advance: bool) -> f32 {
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

    pub(super) fn push(&mut self, value: f32) {
        if self.count == self.samples.len() {
            self.samples.copy_within(1.., 0);
            self.count -= 1;
        }
        self.samples[self.count] = (self.clock, value);
        self.count += 1;
    }

    /// 以最小二乘估计窗口内的进度斜率，窗口不足时返回 `None`。
    pub(super) fn slope(&self) -> Option<f32> {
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
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        playback: Entity<PlaybackEntity>,
        shell: Entity<ShellEntity>,
        covers: Entity<CoverCache>,
        library: Entity<LibraryEntity>,
        analysis: Entity<AnalysisEntity>,
        lyrics_entity: Entity<LyricsEntity>,
        lyric_picker: Entity<LyricPicker>,
        settings: &Entity<SettingsEntity>,
        toast: Entity<ToastEntity>,
        plugin_host: Option<Arc<PluginHostManager>>,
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
                this.layout_key = None;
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
        // `LibraryEntity` 不再 `notify`，目录、队列、浏览变化改由子实体转发。
        // 红心状态走 `UserDataEntity`，全屏歌词的红心按钮依赖它刷新。
        let lib_subs = LibraryEntity::change_subscriptions(&library, cx);
        let user_sub = library.read(cx).user_data().map(|signal| {
            cx.subscribe(&signal, |this, _, _: &UserDataEvent, cx| {
                if this.shell.read(cx).shows_lyrics() {
                    cx.notify();
                }
            })
        });
        // 离线分析可能晚于开屏完成，结果到达时需刷新 BPM 显示。
        let analysis_sub = cx.observe(&analysis, |this, _, cx| {
            if this.shell.read(cx).shows_lyrics() {
                cx.notify();
            }
        });
        // 混音起止各点燃一帧，开始这一帧之后由 `render` 里的 `on_next_frame` 逐帧接力，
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
            toast,
            plugin_host,
            state,
            document,
            playback_id: None,
            origin,
            show_romaji,
            active: None,
            word: None,
            sweep_clock: None,
            sweep_live: false,
            heights: Vec::new(),
            idle_heights: Vec::new(),
            idle_layouts: Vec::new(),
            active_layout: None,
            layout_key: None,
            heights_stale: false,
            scroll: Scroll {
                from: 0.0,
                to: 0.0,
                started: None,
            },
            active_row,
            overlay_origin: Rc::new(Cell::new(None)),
            body_rect: Rc::new(Cell::new(None)),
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
            _subs: {
                let mut subs = vec![
                    observe,
                    watch,
                    size_watch,
                    entity_watch,
                    cover_sub,
                    analysis_sub,
                    mix_sub,
                ];
                subs.extend(lib_subs);
                subs.extend(user_sub);
                subs
            },
        }
    }

    /// 当前句是否处于逐字演唱区间。仅该区间需要连续刷新。
    /// 不采用 10 Hz 更新的 `word` 作为判据，避免换字滞后导致提前停帧。
    pub(super) fn sweep_running(&self, cx: &App) -> bool {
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

    /// 当前是否需要连续刷新，滚动缓动未走完，或当前句正在逐字演唱。
    pub(super) fn needs_clock(&self, cx: &App) -> bool {
        self.scroll.is_animating() || self.sweep_running(cx)
    }

    /// 按需拉起逐字节拍器。每次唤醒先自检，条件不再满足就退出；
    /// 因此歌词页关闭、暂停或停在句间时，主线程不会被 16ms 定时器空转。
    pub(super) fn ensure_sweep_clock(&mut self, cx: &mut Context<Self>) {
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
    pub(super) fn lyrics(&self) -> Option<&Lyrics> {
        match &self.state {
            Loaded::Ready(lyrics) => Some(lyrics),
            Loaded::Idle | Loaded::Loading | Loaded::Missing | Loaded::Failed(_) => None,
        }
    }

    /// 当前偏移下真正落在正文框里的行范围，供手动浏览时扩大绘制窗口。
    /// 首帧还没有正文矩形，返回空范围（`first > last`），由当前句附近那一段兜底。
    pub(super) fn rows_in_view(&self) -> (usize, usize) {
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
    pub(super) fn advance_mix(&mut self, mixing: bool, raw: f32, playing: bool) -> f32 {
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
    pub(super) fn lyrics_preview(&self, mixing: bool) -> f32 {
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

    /// 布局条件变化时重建邻行缓存，播放换句时只排版新的当前句。
    /// 返回 `true` 表示缓存已重建，调用方应直接吸附滚动位置。
    pub(super) fn ensure_heights(
        &mut self,
        lyrics: &Rc<Lyrics>,
        budget: f32,
        system: &WindowTextSystem,
    ) -> bool {
        let key = LyricsLayoutKey {
            document: Rc::as_ptr(lyrics) as usize,
            budget,
            base: self.base,
            show_romaji: self.show_romaji,
            theme: theme::runtime::generation(),
            theme_fonts: theme_fonts_generation(),
        };
        let rebuilt = self.layout_key.as_ref() != Some(&key);
        if rebuilt {
            self.idle_layouts = lyrics
                .lines
                .iter()
                .map(|line| {
                    LyricRowLayout::new(line, false, budget, self.base, self.show_romaji, system)
                })
                .collect();
            self.idle_heights.clear();
            self.idle_heights
                .extend(self.idle_layouts.iter().map(|layout| layout.height));
            self.layout_key = Some(key);
            self.heights_stale = true;
        }
        if self.heights_stale {
            self.heights.clear();
            self.heights.extend_from_slice(&self.idle_heights);
            self.active_layout = self.active.and_then(|index| {
                let line = lyrics.lines.get(index)?;
                let layout =
                    LyricRowLayout::new(line, true, budget, self.base, self.show_romaji, system);
                self.heights[index] = layout.height;
                Some((index, layout))
            });
            self.heights_stale = false;
        }
        rebuilt
    }

    pub(super) fn active_layout(&self, index: usize) -> Option<&LyricRowLayout> {
        let (cached_index, layout) = self.active_layout.as_ref()?;
        (*cached_index == index).then_some(layout)
    }

    /// 作废与当前这份歌词绑定的派生数据。换曲与换歌词都必须调用，
    /// 否则高度表会用上一首的行高排这一首。
    pub(super) fn forget_lyrics(&mut self, cx: &mut Context<Self>) {
        self.active = None;
        self.word = None;
        self.idle_heights.clear();
        self.heights.clear();
        self.idle_layouts.clear();
        self.active_layout = None;
        self.layout_key = None;
        self.heights_stale = false;
        // 丢弃旧曲目的滚动进度，新歌词出现时按自身高度表直接定位。
        self.scroll.jump_to(0.0);
        self.shown_offset = 0.0;
        self.manual_offset = None;
        self.manual_at = None;
        self.scroll_snap = true;
        self.refresh_active_row(cx);
    }

    /// 播放实体每次 `notify` 都会走到这里，约 10Hz；歌词内容只由实体通知更新。
    pub(super) fn on_playback(&mut self, cx: &mut Context<Self>) {
        let current = self.playback.read(cx).current().map(|track| track.id);
        match current {
            Some(id) if self.playback_id != Some(id) => {
                self.playback_id = Some(id);
                // 混音期的双封面由进度直接驱动，普通交叉淡化的旧图状态作废。
                if self.playback.read(cx).is_mixing() {
                    self.swap.clear();
                } else {
                    let dir = self.library.read(cx).switch_dir();
                    self.swap.on_track(dir, self.shown_cover.clone());
                }
            }
            None => {
                self.playback_id = None;
                self.shown_cover = None;
                self.swap.clear();
            }
            Some(_) => {}
        }
        self.sync_active(cx);
    }

    pub(super) fn sync_entity_state(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn invalidate_romaji_heights(&mut self, cx: &mut Context<Self>) {
        self.layout_key = None;
        self.heights_stale = true;
        self.scroll_snap = true;
        self.refresh_active_row(cx);
        cx.notify();
    }

    /// 当前句逐字层，作为兄弟视图挂载，见 `ActiveRow`。
    pub fn active_row(&self) -> &Entity<ActiveRow> {
        &self.active_row
    }

    /// 换行、换词或换歌词后刷新当前句。
    pub(super) fn refresh_active_row(&self, cx: &mut Context<Self>) {
        self.active_row.update(cx, |_, cx| cx.notify());
    }

    /// 结束手动浏览，画面重新跟着唱到的那一句走。偏移与计时必须同进同退。
    pub(super) fn resume_follow(&mut self) {
        self.manual_offset = None;
        self.manual_at = None;
    }

    /// 重算当前行与当前字。遮罩关着就不动，两者都没变也不重绘。
    pub(super) fn sync_active(&mut self, cx: &mut Context<Self>) {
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
            // 手动浏览有保质期，停够 `MANUAL_HOLD` 之后播放翻到下一句，视线就该交还。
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
