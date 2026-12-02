//! 播放链内的无缝换轨与双轨自动化混音。
//! 下一段未携带混音计划时做零修改无缝直连；携带 [`CompiledMix`] 时在目标帧处
//! 进入双轨叠加，按块执行音量与低搁架自动化并在过渡结束时裁剪旧段与释放响度补偿。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::mix::{
    CompiledMix, EchoOutBank, SoftLimiter, SweepFilterBank, TempoAdapter, TempoMode,
    ThreeBandEqBank, TrimRamp,
};
use crate::stream::{ChannelCount, PcmStream, SampleRate};

/// 累计样本数每 256 个同步一次原子量，约 3 ms @44.1 kHz 立体声。
/// 逐样本回写代价过高，段边界强制同步一次，故误差只影响进度条。
const POSITION_STORE_INTERVAL: u64 = 256;

/// 自动化控制块长度，单位帧。块内对增益逐帧线性插值以消除拉链噪声，滤波系数按块刷新。
const CONTROL_BLOCK_FRAMES: u64 = 64;

/// 单段模式下轮询下一段槽位的最大帧间隔，约 1.3 ms @48 kHz。
const SLOT_POLL_FRAMES: u64 = 64;

/// 预载的一段音源。已按输出设备的采样率与声道数对齐；
/// 携带非零长度混音计划时，在构造阶段（控制/加载线程）即预构建全部双轨 DSP 与缓冲，
/// 避免到达触发帧时在播放链路上临时分配。
pub struct Segment {
    kind: SegmentKind,
}

enum SegmentKind {
    Gapless(Box<dyn PcmStream>),
    HardCut {
        source: Box<dyn PcmStream>,
        mix: Box<CompiledMix>,
    },
    Overlap(Box<OverlapState>),
}

impl Segment {
    /// 纯无缝直连段，不附加混音计划。
    pub fn new(source: Box<dyn PcmStream>) -> Self {
        Self {
            kind: SegmentKind::Gapless(source),
        }
    }

    /// 携带已编译混音计划的预载段。非零重叠窗提前构建 DSP 银行与缓冲。
    pub fn with_mix(source: Box<dyn PcmStream>, mix: CompiledMix) -> Self {
        if mix.length_frames == 0 {
            return Self {
                kind: SegmentKind::HardCut {
                    source,
                    mix: Box::new(mix),
                },
            };
        }
        let sample_rate = source.sample_rate().get();
        let channels = usize::from(source.channels().get()).max(1);
        let overlap = OverlapState::new(source, mix, sample_rate, channels);
        Self {
            kind: SegmentKind::Overlap(Box::new(overlap)),
        }
    }

    fn mix_start_frame(&self) -> Option<u64> {
        match &self.kind {
            SegmentKind::Gapless(_) => None,
            SegmentKind::HardCut { mix, .. } => Some(mix.start_frame),
            SegmentKind::Overlap(ov) => Some(ov.mix.start_frame),
        }
    }
}

/// 下一段的可替换槽位。控制线程写入，音频回调在触发帧或段边界取出。
pub type NextSlot = Arc<Mutex<Option<Segment>>>;

pub fn new_slot() -> NextSlot {
    Arc::new(Mutex::new(None))
}

/// 一次换段边界记录，单位为输出格式的交错样本数。供存在环缓冲延迟的后端按已消费位置推进。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentBoundary {
    pub seq: u64,
    pub start_sample: u64,
    pub mix_end_sample: u64,
}

/// 段边界、位置计数与混音标志，单位是交错后的 f32 样本。控制线程据此计算进度并判断换段。
#[derive(Debug, Default)]
pub struct GaplessState {
    segment_seq: AtomicU64,
    segment_start: AtomicU64,
    samples: AtomicU64,
    mixing: AtomicBool,
    /// 当前双轨叠加段的起止累计样本数，用来算混音进度。未混音时两者相等。
    mix_start: AtomicU64,
    mix_end: AtomicU64,
    boundaries: Mutex<VecDeque<SegmentBoundary>>,
}

impl GaplessState {
    /// 已跨过的段边界数。0 表示仍在第一段，每跨一次加一。
    pub fn segment_seq(&self) -> u64 {
        self.segment_seq.load(Ordering::Acquire)
    }

    /// 当前段起点对应的累计样本数。
    pub fn segment_start(&self) -> u64 {
        self.segment_start.load(Ordering::Acquire)
    }

    /// 是否正处于双轨叠加过渡期间。
    pub fn is_mixing(&self) -> bool {
        self.mixing.load(Ordering::Acquire)
    }

    /// 双轨混音已走比例，`0.0..=1.0`；未混音或长度未知时为 0。
    pub fn mix_progress(&self) -> f32 {
        if !self.is_mixing() {
            return 0.0;
        }
        let start = self.mix_start.load(Ordering::Acquire);
        let end = self.mix_end.load(Ordering::Acquire);
        if end <= start {
            return 0.0;
        }
        let played = self.samples.load(Ordering::Relaxed);
        let ratio = (played.saturating_sub(start)) as f64 / (end - start) as f64;
        ratio.clamp(0.0, 1.0) as f32
    }

    /// 当前段已经输出的时长。
    pub fn segment_position(&self, sample_rate: u32, channels: u16) -> Duration {
        let per_second = u64::from(sample_rate) * u64::from(channels.max(1));
        if per_second == 0 {
            return Duration::ZERO;
        }
        let played = self
            .samples
            .load(Ordering::Relaxed)
            .saturating_sub(self.segment_start.load(Ordering::Acquire));
        Duration::from_secs_f64(played as f64 / per_second as f64)
    }

    /// 取出首个 `start_sample <= played_samples` 的边界记录；尚未到达时返回 `None`。
    pub fn pop_boundary_at(&self, played_samples: u64) -> Option<SegmentBoundary> {
        let mut queue = self.boundaries.lock().ok()?;
        let ready = queue
            .front()
            .is_some_and(|b| b.start_sample <= played_samples);
        if ready { queue.pop_front() } else { None }
    }

    fn record_boundary(&self, boundary: SegmentBoundary) {
        if let Ok(mut queue) = self.boundaries.lock() {
            queue.push_back(boundary);
        }
    }
}

/// 音源封装。常规播放走无额外开销的直出分支，过渡期变速对拍与回速期临时包一层 [`TempoAdapter`]。
enum TrackSource {
    Direct(Box<dyn PcmStream>),
    Stretched(Box<TempoAdapter>),
    Empty,
}

impl TrackSource {
    fn next_frame(&mut self, dst: &mut [f32]) -> bool {
        match self {
            Self::Direct(src) => {
                let Some(first) = src.next() else {
                    return false;
                };
                dst[0] = first;
                for slot in &mut dst[1..] {
                    *slot = src.next().unwrap_or(0.0);
                }
                true
            }
            Self::Stretched(adapter) => adapter.next_frame(dst),
            Self::Empty => false,
        }
    }
}

struct OverlapState {
    next: TrackSource,
    mix: CompiledMix,
    frame: u64,
    a_exhausted: bool,
    block_left: u64,
    a_gain: f32,
    a_step: f32,
    b_gain: f32,
    b_step: f32,
    a_echo_send: f32,
    a_echo_step: f32,
    echo_tail_fade_frames: u64,
    a_eq: Option<ThreeBandEqBank>,
    b_eq: Option<ThreeBandEqBank>,
    a_filter: Option<SweepFilterBank>,
    b_filter: Option<SweepFilterBank>,
    a_echo: Option<EchoOutBank>,
    limiter: SoftLimiter,
    a_frame_buf: Vec<f32>,
    b_frame_buf: Vec<f32>,
    /// 当前帧交错声道缓冲，用于零延迟立体声联动限幅。
    frame_buf: Vec<f32>,
}

impl OverlapState {
    fn new(
        next_raw: Box<dyn PcmStream>,
        mix: CompiledMix,
        sample_rate: u32,
        channels: usize,
    ) -> Self {
        let ch = channels.max(1);
        let next = if mix.tempo_mode == TempoMode::Off {
            TrackSource::Direct(next_raw)
        } else {
            TrackSource::Stretched(Box::new(TempoAdapter::new(
                next_raw,
                sample_rate,
                ch,
                mix.tempo_mode,
                mix.b_tempo_ratio,
                mix.b_tempo_release_frames,
            )))
        };

        let a_eq = (mix.a_low_db.is_some() || mix.a_mid_db.is_some() || mix.a_high_db.is_some())
            .then(|| {
                ThreeBandEqBank::new(
                    sample_rate,
                    ch,
                    mix.a_low_db.is_some(),
                    mix.a_mid_db.is_some(),
                    mix.a_high_db.is_some(),
                )
            });
        let b_eq = (mix.b_low_db.is_some() || mix.b_mid_db.is_some() || mix.b_high_db.is_some())
            .then(|| {
                ThreeBandEqBank::new(
                    sample_rate,
                    ch,
                    mix.b_low_db.is_some(),
                    mix.b_mid_db.is_some(),
                    mix.b_high_db.is_some(),
                )
            });
        let a_filter = mix
            .a_filter
            .as_ref()
            .map(|_| SweepFilterBank::new(sample_rate, ch));
        let b_filter = mix
            .b_filter
            .as_ref()
            .map(|_| SweepFilterBank::new(sample_rate, ch));
        let a_echo = mix
            .a_echo_send
            .as_ref()
            .map(|_| EchoOutBank::new(sample_rate, ch, mix.echo_delay_secs, mix.echo_feedback));
        let echo_tail_fade_frames = ((0.030 * f64::from(sample_rate)).round() as u64)
            .min(mix.length_frames / 4)
            .max(1);

        Self {
            next,
            mix,
            frame: 0,
            a_exhausted: false,
            block_left: 0,
            a_gain: 1.0,
            a_step: 0.0,
            b_gain: 0.0,
            b_step: 0.0,
            a_echo_send: 0.0,
            a_echo_step: 0.0,
            echo_tail_fade_frames,
            a_eq,
            b_eq,
            a_filter,
            b_filter,
            a_echo,
            limiter: SoftLimiter::new(sample_rate),
            a_frame_buf: vec![0.0; ch],
            b_frame_buf: vec![0.0; ch],
            frame_buf: vec![0.0; ch],
        }
    }

    fn prepare_block(&mut self) {
        let remaining = self.mix.length_frames.saturating_sub(self.frame);
        let block = CONTROL_BLOCK_FRAMES.min(remaining).max(1);
        let total = self.mix.length_frames.max(1) as f32;
        let t0 = (self.frame as f32 / total).clamp(0.0, 1.0);
        let t1 = ((self.frame + block) as f32 / total).clamp(0.0, 1.0);
        let t_mid = f32::midpoint(t0, t1);

        let ga0 = self.mix.a_gain.eval(t0).clamp(0.0, 2.0);
        let ga1 = self.mix.a_gain.eval(t1).clamp(0.0, 2.0);
        let gb0 = self.mix.b_gain.eval(t0).clamp(0.0, 2.0);
        let gb1 = self.mix.b_gain.eval(t1).clamp(0.0, 2.0);

        self.a_gain = ga0;
        self.a_step = (ga1 - ga0) / block as f32;
        self.b_gain = gb0;
        self.b_step = (gb1 - gb0) / block as f32;

        if let Some(auto) = self.mix.a_echo_send.as_ref() {
            let s0 = auto.eval(t0).clamp(0.0, 1.0);
            let s1 = auto.eval(t1).clamp(0.0, 1.0);
            self.a_echo_send = s0;
            self.a_echo_step = (s1 - s0) / block as f32;
        } else {
            self.a_echo_send = 0.0;
            self.a_echo_step = 0.0;
        }

        if let Some(eq) = self.a_eq.as_mut() {
            if let Some(auto) = self.mix.a_low_db.as_ref() {
                eq.set_low_db(auto.eval(t_mid));
            }
            if let Some(auto) = self.mix.a_mid_db.as_ref() {
                eq.set_mid_db(auto.eval(t_mid));
            }
            if let Some(auto) = self.mix.a_high_db.as_ref() {
                eq.set_high_db(auto.eval(t_mid));
            }
        }
        if let Some(eq) = self.b_eq.as_mut() {
            if let Some(auto) = self.mix.b_low_db.as_ref() {
                eq.set_low_db(auto.eval(t_mid));
            }
            if let Some(auto) = self.mix.b_mid_db.as_ref() {
                eq.set_mid_db(auto.eval(t_mid));
            }
            if let Some(auto) = self.mix.b_high_db.as_ref() {
                eq.set_high_db(auto.eval(t_mid));
            }
        }
        if let (Some(flt), Some(auto)) = (self.a_filter.as_mut(), self.mix.a_filter.as_ref()) {
            flt.set_amount(auto.eval(t_mid));
        }
        if let (Some(flt), Some(auto)) = (self.b_filter.as_mut(), self.mix.b_filter.as_ref()) {
            flt.set_amount(auto.eval(t_mid));
        }

        self.block_left = block;
    }

    /// 计算一整帧的双轨 EQ、扫频滤镜、回声散尾、叠加与软限幅；若 B 轨提前耗尽返回 `false`。
    fn render_frame(&mut self, current: &mut TrackSource) -> bool {
        if self.block_left == 0 {
            self.prepare_block();
        }
        if !self.next.next_frame(&mut self.b_frame_buf) {
            return false;
        }
        if self.a_exhausted || !current.next_frame(&mut self.a_frame_buf) {
            self.a_exhausted = true;
            self.a_frame_buf.fill(0.0);
        }

        let rem = self.mix.length_frames.saturating_sub(self.frame);
        let tail_fade = if rem < self.echo_tail_fade_frames {
            rem as f32 / self.echo_tail_fade_frames as f32
        } else {
            1.0
        };
        let b_trim = self.mix.b_trim.hold_gain();
        let channels = self.frame_buf.len();

        for ch in 0..channels {
            let a_raw = self.a_frame_buf[ch];
            let b_raw = self.b_frame_buf[ch];

            let a_eq = match self.a_eq.as_mut() {
                Some(eq) => eq.process_channel(ch, a_raw),
                None => a_raw,
            };
            let a_flt = match self.a_filter.as_mut() {
                Some(flt) => flt.process_channel(ch, a_eq),
                None => a_eq,
            };
            let echo_wet = match self.a_echo.as_mut() {
                Some(echo) => echo.process_channel(ch, a_flt, self.a_echo_send, tail_fade),
                None => 0.0,
            };

            let b_eq = match self.b_eq.as_mut() {
                Some(eq) => eq.process_channel(ch, b_raw),
                None => b_raw,
            };
            let b_flt = match self.b_filter.as_mut() {
                Some(flt) => flt.process_channel(ch, b_eq),
                None => b_eq,
            };

            self.frame_buf[ch] = a_flt * self.a_gain + echo_wet + b_flt * self.b_gain * b_trim;
        }

        self.limiter.process_frame(&mut self.frame_buf);
        self.a_gain += self.a_step;
        self.b_gain += self.b_step;
        self.a_echo_send += self.a_echo_step;
        self.block_left = self.block_left.saturating_sub(1);
        true
    }
}

/// 当前段与预载下一段串联或叠加成一条连续音源。
pub struct GaplessSource {
    current: TrackSource,
    next: NextSlot,
    state: Arc<GaplessState>,
    sample_rate: SampleRate,
    channels: ChannelCount,
    channel_count: usize,
    channel_index: usize,
    /// 当前段起点以来已消费的原始媒体帧数，用于精确命中 `CompiledMix::start_frame`。
    segment_frames: u64,
    /// 下一次检查 `next` 槽位是否到达触发帧的帧号。
    next_poll_frame: u64,
    /// 双轨叠加态；非重叠期间为 `None`。
    overlap: Option<OverlapState>,
    /// 过渡结束后仍需平滑释放的响度补偿；`None` 时零开销直通。
    active_trim: Option<TrimRamp>,
    current_trim_gain: f32,
    /// 单段回速期使用的单帧缓冲。
    single_frame_buf: Vec<f32>,
    /// 尚未同步进 `state.samples` 的样本数。
    pending: u64,
}

impl GaplessSource {
    pub fn new(
        current: Box<dyn PcmStream>,
        next: NextSlot,
        state: Arc<GaplessState>,
        sample_rate: SampleRate,
        channels: ChannelCount,
    ) -> Self {
        let channel_count = usize::from(channels.get()).max(1);
        Self {
            current: TrackSource::Direct(current),
            next,
            state,
            sample_rate,
            channels,
            channel_count,
            channel_index: 0,
            segment_frames: 0,
            next_poll_frame: 0,
            overlap: None,
            active_trim: None,
            current_trim_gain: 1.0,
            single_frame_buf: vec![0.0; channel_count],
            pending: 0,
        }
    }

    fn flush_counts(&mut self) {
        if self.pending > 0 {
            self.state
                .samples
                .fetch_add(self.pending, Ordering::Relaxed);
            self.pending = 0;
        }
    }

    /// 当回速适配器排空完毕时立即解包回原始直出流，同步已拉取的精确媒体帧数。
    fn unwrap_current_if_ready(&mut self) {
        let ready = matches!(
            &self.current,
            TrackSource::Stretched(adapter) if adapter.is_ready_to_unwrap()
        );
        if !ready {
            return;
        }
        if let TrackSource::Stretched(adapter) =
            std::mem::replace(&mut self.current, TrackSource::Empty)
        {
            self.segment_frames = adapter.source_frames_pulled();
            self.current = TrackSource::Direct(adapter.into_inner());
        }
    }

    /// 在帧边界轮询槽位；若存在带混音计划的预载段且已到达 `start_frame`，进入双轨叠加态。
    fn maybe_enter_overlap(&mut self) {
        if self.segment_frames < self.next_poll_frame {
            return;
        }
        let Ok(mut guard) = self.next.try_lock() else {
            self.next_poll_frame = self.segment_frames + SLOT_POLL_FRAMES;
            return;
        };
        let Some(segment) = guard.as_ref() else {
            self.next_poll_frame = self.segment_frames + SLOT_POLL_FRAMES;
            return;
        };
        let Some(start_frame) = segment.mix_start_frame() else {
            self.next_poll_frame = self.segment_frames + SLOT_POLL_FRAMES;
            return;
        };

        if self.segment_frames < start_frame {
            self.next_poll_frame = start_frame.min(self.segment_frames + SLOT_POLL_FRAMES);
            return;
        }

        let Some(segment) = guard.take() else {
            return;
        };
        drop(guard);

        self.start_overlap(segment);
    }

    fn start_overlap(&mut self, segment: Segment) {
        self.flush_counts();
        let start = self.state.samples.load(Ordering::Relaxed);

        match segment.kind {
            SegmentKind::Gapless(source) => {
                self.state.segment_start.store(start, Ordering::Release);
                let seq = self.state.segment_seq.fetch_add(1, Ordering::AcqRel) + 1;
                self.state.record_boundary(SegmentBoundary {
                    seq,
                    start_sample: start,
                    mix_end_sample: start,
                });
                self.current = TrackSource::Direct(source);
                self.state.mixing.store(false, Ordering::Release);
                self.state.mix_start.store(start, Ordering::Release);
                self.state.mix_end.store(start, Ordering::Release);
                self.segment_frames = 0;
                self.active_trim = None;
                self.current_trim_gain = 1.0;
                self.next_poll_frame = 0;
            }
            SegmentKind::HardCut { source, mix } => {
                // 零长度硬切，立即丢弃旧段并切到新段。
                self.state.segment_start.store(start, Ordering::Release);
                let seq = self.state.segment_seq.fetch_add(1, Ordering::AcqRel) + 1;
                self.state.record_boundary(SegmentBoundary {
                    seq,
                    start_sample: start,
                    mix_end_sample: start,
                });
                self.current = TrackSource::Direct(source);
                self.state.mixing.store(false, Ordering::Release);
                self.state.mix_start.store(start, Ordering::Release);
                self.state.mix_end.store(start, Ordering::Release);
                self.segment_frames = 0;
                self.active_trim = mix.b_trim.is_active().then_some(mix.b_trim);
                self.current_trim_gain = 1.0;
                self.next_poll_frame = 0;
            }
            SegmentKind::Overlap(overlap) => {
                let mix_samples = overlap.mix.length_frames * self.channel_count as u64;
                self.state.segment_start.store(start, Ordering::Release);
                let seq = self.state.segment_seq.fetch_add(1, Ordering::AcqRel) + 1;
                self.state.record_boundary(SegmentBoundary {
                    seq,
                    start_sample: start,
                    mix_end_sample: start + mix_samples,
                });
                self.state.mix_start.store(start, Ordering::Release);
                self.state
                    .mix_end
                    .store(start + mix_samples, Ordering::Release);
                self.segment_frames = 0;
                self.active_trim = None;
                self.current_trim_gain = 1.0;
                self.state.mixing.store(true, Ordering::Release);
                self.overlap = Some(*overlap);
            }
        }
    }

    /// 当前段读完，尝试接上预载段。没有下一段时返回 `None`，整条链结束。
    fn advance_segment(&mut self) -> Option<()> {
        let segment = self.next.lock().ok()?.take()?;
        self.flush_counts();
        let start = self.state.samples.load(Ordering::Relaxed);
        self.state.segment_start.store(start, Ordering::Release);
        let seq = self.state.segment_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.state.record_boundary(SegmentBoundary {
            seq,
            start_sample: start,
            mix_end_sample: start,
        });
        self.state.mixing.store(false, Ordering::Release);
        self.state.mix_end.store(start, Ordering::Release);

        let (next_track, trim) = match segment.kind {
            SegmentKind::Gapless(source) => (TrackSource::Direct(source), None),
            SegmentKind::HardCut { source, mix } => (
                TrackSource::Direct(source),
                mix.b_trim.is_active().then_some(mix.b_trim),
            ),
            SegmentKind::Overlap(mut overlap) => {
                // A 轨在到达触发帧之前已耗尽：直接进入 B 轨并立即释放变速适配器。
                if let TrackSource::Stretched(ref mut adapter) = overlap.next {
                    adapter.begin_release();
                }
                let trim = overlap.mix.b_trim.is_active().then_some(overlap.mix.b_trim);
                (overlap.next, trim)
            }
        };

        self.current = next_track;
        self.unwrap_current_if_ready();
        self.segment_frames = 0;
        self.channel_index = 0;
        self.next_poll_frame = 0;
        self.active_trim = trim;
        self.current_trim_gain = 1.0;
        Some(())
    }

    fn finish_overlap(&mut self) {
        if let Some(mut overlap) = self.overlap.take() {
            if let TrackSource::Stretched(ref mut adapter) = overlap.next {
                adapter.begin_release();
                self.segment_frames = adapter.media_frames();
            }
            self.current = overlap.next;
            self.unwrap_current_if_ready();
            self.state.mixing.store(false, Ordering::Release);
            let end = self.state.samples.load(Ordering::Relaxed);
            self.state.mix_start.store(end, Ordering::Release);
            self.state.mix_end.store(end, Ordering::Release);
            self.active_trim = overlap.mix.b_trim.is_active().then_some(overlap.mix.b_trim);
            self.current_trim_gain = 1.0;
            self.next_poll_frame = self.segment_frames;
        }
    }

    fn next_overlap_sample(&mut self) -> Option<f32> {
        let ch = self.channel_index;
        if ch == 0 {
            let ok = self
                .overlap
                .as_mut()
                .is_some_and(|ov| ov.render_frame(&mut self.current));
            if !ok {
                self.finish_overlap();
                return None;
            }
        }

        let overlap = self.overlap.as_mut()?;
        let sample = overlap.frame_buf.get(ch).copied().unwrap_or(0.0);

        self.channel_index += 1;
        let mut ended = false;
        if self.channel_index >= self.channel_count {
            self.channel_index = 0;
            if let TrackSource::Stretched(ref adapter) = overlap.next {
                self.segment_frames = adapter.media_frames();
            } else {
                self.segment_frames += 1;
            }
            overlap.frame += 1;
            if overlap.frame >= overlap.mix.length_frames {
                ended = true;
            }
        }
        if ended {
            self.finish_overlap();
        }

        self.pending += 1;
        if self.pending >= POSITION_STORE_INTERVAL {
            self.flush_counts();
        }
        Some(sample)
    }
}

impl Iterator for GaplessSource {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        loop {
            if self.overlap.is_some() {
                if let Some(sample) = self.next_overlap_sample() {
                    return Some(sample);
                }
                continue;
            }

            if self.channel_index == 0 {
                self.maybe_enter_overlap();
                if self.overlap.is_some() {
                    continue;
                }
                if let Some(trim) = self.active_trim.as_mut() {
                    self.current_trim_gain = trim.next_release_gain();
                    if !trim.is_active() {
                        self.active_trim = None;
                    }
                } else {
                    self.current_trim_gain = 1.0;
                }
            }

            match &mut self.current {
                TrackSource::Direct(src) => {
                    if let Some(raw) = src.next() {
                        let sample = if (self.current_trim_gain - 1.0).abs() < 1e-6 {
                            raw
                        } else {
                            raw * self.current_trim_gain
                        };
                        self.channel_index += 1;
                        if self.channel_index >= self.channel_count {
                            self.channel_index = 0;
                            self.segment_frames += 1;
                        }
                        self.pending += 1;
                        if self.pending >= POSITION_STORE_INTERVAL {
                            self.flush_counts();
                        }
                        return Some(sample);
                    }
                }
                TrackSource::Stretched(adapter) => {
                    let ch = self.channel_index;
                    if ch == 0 {
                        if !adapter.next_frame(&mut self.single_frame_buf) {
                            self.unwrap_current_if_ready();
                            // 解包后可能切回直出流，进入下一轮继续读取；若已耗尽则换段。
                            if matches!(self.current, TrackSource::Direct(_)) {
                                continue;
                            }
                            self.advance_segment()?;
                            continue;
                        }
                        self.segment_frames = adapter.media_frames();
                    }
                    let raw = self.single_frame_buf.get(ch).copied().unwrap_or(0.0);
                    let sample = if (self.current_trim_gain - 1.0).abs() < 1e-6 {
                        raw
                    } else {
                        raw * self.current_trim_gain
                    };
                    self.channel_index += 1;
                    if self.channel_index >= self.channel_count {
                        self.channel_index = 0;
                        self.unwrap_current_if_ready();
                    }
                    self.pending += 1;
                    if self.pending >= POSITION_STORE_INTERVAL {
                        self.flush_counts();
                    }
                    return Some(sample);
                }
                TrackSource::Empty => {}
            }

            // 当前段结束；接不上下一段时整条链结束。
            self.advance_segment()?;
        }
    }
}

impl PcmStream for GaplessSource {
    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }

    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        let mut written = 0;
        while written < out.len() {
            // 单轨直通快路径：无重叠、无响度补偿、对齐帧边界时按块拉取，减少每样本分支与虚分发。
            if self.overlap.is_none()
                && self.active_trim.is_none()
                && self.channel_index == 0
                && matches!(self.current, TrackSource::Direct(_))
            {
                self.maybe_enter_overlap();
                if self.overlap.is_some() {
                    continue;
                }
                let frames_until_poll = self
                    .next_poll_frame
                    .saturating_sub(self.segment_frames)
                    .max(1);
                let remaining_frames = (out.len() - written) / self.channel_count;
                let batch_frames = (frames_until_poll as usize)
                    .min(remaining_frames)
                    .min(SLOT_POLL_FRAMES as usize);
                if batch_frames > 0
                    && let TrackSource::Direct(src) = &mut self.current
                {
                    let want = batch_frames * self.channel_count;
                    let got = src.read_interleaved(&mut out[written..written + want]);
                    if got > 0 {
                        let full_frames = got / self.channel_count;
                        let rem = got % self.channel_count;
                        self.segment_frames += full_frames as u64;
                        self.channel_index = rem;
                        self.pending += got as u64;
                        if self.pending >= POSITION_STORE_INTERVAL {
                            self.flush_counts();
                        }
                        written += got;
                        continue;
                    }
                    if self.advance_segment().is_some() {
                        continue;
                    }
                    break;
                }
            }

            let Some(sample) = self.next() else {
                break;
            };
            out[written] = sample;
            written += 1;
        }
        self.flush_counts();
        written
    }
}

#[cfg(test)]
mod tests;
