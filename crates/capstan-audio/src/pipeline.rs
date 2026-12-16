//! 共享输出与独占输出共用的非实时混音推流管线。
//! 统一维护当前曲目、预载槽位、在途段元信息、混音进度窗口、重采样与声道转换，
//! 输出端（共享 `cpal` 回调或独占 WASAPI 渲染线程）只需从无锁 [`SampleRing`] 消费样本。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::backend::BackendNotice;
use crate::decode::{
    ChannelConvertSource, GainControl, GainRamp, GaplessSource, GaplessState, LfeConfig,
    LockFreeSource, NextSlot, RubatoResampleSource, Segment, SoftClip, TrackDecoder, WhenEmpty,
    new_slot,
};
use crate::error::Result;
use crate::mix::{CompiledMix, MixKind, MixPlan, NextTrack};
use crate::progressive::{ProgressiveAbort, ProgressiveDownload};
use crate::push::{self, PushThread};
use crate::ring::{RingReader, SampleRing};
use crate::stream::{PcmStream, channel_count, sample_rate};

/// 混音链起播淡入时长，抹平接缝爆音。
pub const MIX_FADE: Duration = Duration::from_millis(60);

/// 输出流格式（采样率与声道数）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl OutputFormat {
    pub const fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            sample_rate,
            channels,
        }
    }

    pub const fn samples_per_second(self) -> u64 {
        self.sample_rate as u64
            * (if self.channels == 0 {
                1
            } else {
                self.channels as u64
            })
    }
}

/// 推流世代同步原语，在 [`MixPipeline`] 与实时输出端之间共享。
/// 完工标志携带世代号，换曲时上一代迟到的完工写入不会误标新一代。
#[derive(Clone, Debug)]
pub struct ProducerSync {
    epoch: Arc<AtomicU64>,
    done_epoch: Arc<AtomicU64>,
}

impl ProducerSync {
    pub fn new() -> Self {
        Self {
            epoch: Arc::new(AtomicU64::new(1)),
            done_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    /// 起一代新的推送线程，返回该代世代号。
    pub fn begin_producer(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// 交给推送线程的完工标志。
    pub fn done_flag(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.done_epoch)
    }

    /// 当前这一代推送线程是否已把整首（含已无缝与混音衔接的后续段）写完。
    pub fn is_producer_done(&self) -> bool {
        self.done_epoch.load(Ordering::Acquire) == self.epoch.load(Ordering::Acquire)
    }
}

impl Default for ProducerSync {
    fn default() -> Self {
        Self::new()
    }
}

/// 已由异步加载器在后台线程打开、定位并预填的曲目。
pub struct PreparedTrack {
    pub path: PathBuf,
    /// 曲目身份。本地或远程整轨入口为 `None`，CUE 子轨带上它以便上层区分同一镜像的各轨。
    pub track_id: Option<capstan_core::TrackId>,
    pub decoder: TrackDecoder,
    pub duration: Duration,
    pub start: Duration,
}

/// 已由异步加载器准备好的下一首预载载荷。
pub struct PreparedNext {
    pub(crate) next: NextTrack,
    pub(crate) decoder: TrackDecoder,
    pub(crate) in_start: Duration,
    /// 预载远程流时由加载线程建立的渐进下载；无缝接管后继续上报缓冲进度并在换曲时取消。
    pub(crate) download: Option<Arc<ProgressiveDownload>>,
    /// 预载远程流的读端中止句柄；无缝接管后用于唤醒阻塞读，避免换曲时卡住推送线程。
    pub(crate) reader_abort: Option<ProgressiveAbort>,
}

impl PreparedNext {
    /// 拆出下一首元信息与可复用的预载段，供后端交给 [`MixPipeline::set_next`]。
    pub fn split(self) -> (NextTrack, PreparedSegment) {
        let PreparedNext {
            next,
            decoder,
            in_start,
            download,
            reader_abort,
            ..
        } = self;
        (
            next,
            PreparedSegment {
                decoder,
                start: in_start,
                handles: PreparedHandles {
                    download,
                    reader_abort,
                },
            },
        )
    }

    /// 丢弃这份预载，中止读端并取消后台渐进下载，避免废弃曲目继续下载。
    pub(crate) fn cancel_handles(&self) {
        cancel_progressive(self.download.as_ref(), self.reader_abort.as_ref());
    }
}

/// 交给 [`MixPipeline::set_next`] 的异步预载段。未被接管时析构会自动取消下载，
/// 覆盖过期请求、入点不匹配、预载被覆盖或停止等所有放弃路径。
pub struct PreparedSegment {
    decoder: TrackDecoder,
    start: Duration,
    handles: PreparedHandles,
}

impl PreparedSegment {
    fn matches(&self, start: Duration) -> bool {
        self.start == start
    }
}

/// 预载段的渐进下载与读端句柄。析构（未被接管）时自动取消下载并唤醒读端。
struct PreparedHandles {
    download: Option<Arc<ProgressiveDownload>>,
    reader_abort: Option<ProgressiveAbort>,
}

impl PreparedHandles {
    /// 取出生命周期句柄；取出后析构不再取消下载。
    fn take(&mut self) -> (Option<Arc<ProgressiveDownload>>, Option<ProgressiveAbort>) {
        (self.download.take(), self.reader_abort.take())
    }
}

impl Drop for PreparedHandles {
    fn drop(&mut self) {
        cancel_progressive(self.download.as_ref(), self.reader_abort.as_ref());
    }
}

fn cancel_progressive(
    download: Option<&Arc<ProgressiveDownload>>,
    abort: Option<&ProgressiveAbort>,
) {
    if let Some(download) = download {
        download.cancel();
    }
    if let Some(abort) = abort {
        abort.abort();
    }
}

/// 当前或排队中的曲目元信息。
#[derive(Clone, Debug)]
pub struct LoadedTrack {
    pub path: PathBuf,
    /// 曲目身份。同一镜像的 CUE 子轨共用一个 `path`，只能靠它区分。
    pub track_id: Option<capstan_core::TrackId>,
    pub duration: Duration,
    /// 当前段的起始媒体位置（加载为 0，seek 或入点混音为目标秒数）。
    pub base: Duration,
    pub playing: bool,
    /// 无缝接管后仍需上报进度与可取消的渐进下载。
    pub(crate) download: Option<Arc<ProgressiveDownload>>,
    /// 无缝接管后用于唤醒阻塞读的读端中止句柄。
    pub(crate) reader_abort: Option<ProgressiveAbort>,
}

impl LoadedTrack {
    fn cancel_handles(&self) {
        cancel_progressive(self.download.as_ref(), self.reader_abort.as_ref());
    }
}

#[derive(Clone)]
struct Chain {
    state: Arc<GaplessState>,
    next: NextSlot,
}

struct QueuedNext {
    loaded: LoadedTrack,
    /// `(曲目身份, 路径, 混音指纹)`。CUE 子轨的路径相同，必须靠身份去重。
    key: (Option<capstan_core::TrackId>, PathBuf, Option<u64>),
}

/// 共享与独占共用的非实时音频混音推流控制器。
pub struct MixPipeline {
    ring: Arc<SampleRing>,
    sync: ProducerSync,
    push: Option<PushThread>,
    current: Option<LoadedTrack>,
    auto_mix: bool,
    /// 共享模式恒为 `true`（关闭自动混音时仍支持无缝预载）；
    /// 独占模式为 `false`（关闭自动混音时保持纯净单段位完美直出）。
    always_use_chain: bool,
    watermark_seconds: usize,
    min_lead: Duration,
    chain: Option<Chain>,
    queued_next: Option<QueuedNext>,
    in_flight: VecDeque<LoadedTrack>,
    consumed_seq: u64,
    segment_start_written: u64,
    active_mix_window: Option<(u64, u64)>,
    stopped: bool,
}

impl MixPipeline {
    /// 创建一条新管线，同时返回交给实时输出端的 [`RingReader`] 与 [`ProducerSync`]。
    pub fn new(
        always_use_chain: bool,
        watermark_seconds: usize,
        min_lead: Duration,
    ) -> (Self, RingReader, ProducerSync) {
        let (ring, _writer, reader) = SampleRing::new();
        let sync = ProducerSync::new();
        let pipeline = Self {
            ring,
            sync: sync.clone(),
            push: None,
            current: None,
            auto_mix: false,
            always_use_chain,
            watermark_seconds,
            min_lead,
            chain: None,
            queued_next: None,
            in_flight: VecDeque::new(),
            consumed_seq: 0,
            segment_start_written: 0,
            active_mix_window: None,
            stopped: false,
        };
        (pipeline, reader, sync)
    }

    /// 替换底层采样环与世代同步（用于共享模式平滑切设备时挂载新流）。
    /// 返回旧的推送线程，便于调用方随旧输出流一起淡出回收。
    pub fn replace_ring(
        &mut self,
        ring: Arc<SampleRing>,
        sync: ProducerSync,
    ) -> Option<PushThread> {
        self.ring = ring;
        self.sync = sync;
        self.push.take()
    }

    pub fn ring(&self) -> &Arc<SampleRing> {
        &self.ring
    }

    pub fn sync(&self) -> &ProducerSync {
        &self.sync
    }

    pub fn current(&self) -> Option<&LoadedTrack> {
        self.current.as_ref()
    }

    pub fn current_mut(&mut self) -> Option<&mut LoadedTrack> {
        self.current.as_mut()
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub fn set_stopped(&mut self, stopped: bool) {
        self.stopped = stopped;
    }

    pub fn auto_mix(&self) -> bool {
        self.auto_mix
    }

    pub fn set_auto_mix_flag(&mut self, enabled: bool) {
        self.auto_mix = enabled;
    }

    pub fn has_chain(&self) -> bool {
        self.chain.is_some()
    }

    pub fn has_queued_next(&self) -> bool {
        self.queued_next.is_some()
    }

    pub fn has_push(&self) -> bool {
        self.push.is_some()
    }

    pub fn min_lead(&self) -> Duration {
        self.min_lead
    }

    pub fn set_active_mix_window(&mut self, window: Option<(u64, u64)>) {
        self.active_mix_window = window;
    }

    /// 按目标格式构建单段音源（解码 → 按需 rubato sinc 重采样 → 声道对齐）。
    /// `prefilled` 为真表示解码器已完成 `seek` 与 `prefill`。
    pub fn build_segment(
        format: OutputFormat,
        mut decoder: TrackDecoder,
        start: Duration,
        prefilled: bool,
    ) -> Result<(Box<dyn PcmStream>, Duration)> {
        let duration = decoder.total_duration().unwrap_or(Duration::ZERO);
        if !prefilled && !start.is_zero() {
            decoder.seek(start)?;
        }
        let source_rate = decoder.sample_rate();
        let layout = decoder.layout();
        let window = match &mut decoder {
            TrackDecoder::Sliced(slice) if source_rate != format.sample_rate => {
                slice.resample_window(format.sample_rate)
            }
            _ => None,
        };

        let source = if prefilled {
            LockFreeSource::from_prefilled(decoder, WhenEmpty::Wait)?
        } else {
            LockFreeSource::new(decoder, WhenEmpty::Wait)?
        };

        let resampled: Box<dyn PcmStream> = if source_rate == format.sample_rate {
            Box::new(source)
        } else {
            Box::new(
                RubatoResampleSource::new(source, sample_rate(format.sample_rate))?
                    .with_window(window),
            )
        };

        let converted = ChannelConvertSource::with_layout(
            resampled,
            channel_count(format.channels),
            LfeConfig::default(),
            layout,
        );
        Ok((Box::new(converted), duration))
    }

    /// 决定是否在推送链末端施加 60ms 增益斜坡与软削波。
    /// 独占模式单段直出（`use_chain == false`）保持样本完全未修改（位完美）。
    pub fn shape_output(
        source: Box<dyn PcmStream>,
        format: OutputFormat,
        use_chain: bool,
    ) -> Box<dyn PcmStream> {
        if use_chain {
            Box::new(SoftClip::new(GainRamp::new(
                source,
                MIX_FADE,
                format.sample_rate,
                format.channels,
                Arc::new(GainControl::new()),
            )))
        } else {
            source
        }
    }

    /// Send unmodified stereo DSD words directly to an exclusive `DoP` renderer.
    pub fn rebuild_dop(
        &mut self,
        source: crate::decode::DopSource,
        path: &Path,
        start: Duration,
        autoplay: bool,
        before_push: impl FnOnce(),
    ) -> Result<Duration> {
        let duration = source.duration();
        let rate = source.rate();
        self.reset_after_stop();
        self.chain = None;
        self.ring.invalidate();
        let generation = self.sync.begin_producer();
        before_push();
        self.push = Some(push::spawn(
            source,
            SampleRing::writer(&self.ring),
            rate,
            2,
            self.sync.done_flag(),
            generation,
        )?);
        self.segment_start_written = 0;
        self.consumed_seq = 0;
        self.current = Some(LoadedTrack {
            path: path.to_owned(),
            track_id: None,
            duration,
            base: start,
            playing: autoplay,
            download: None,
            reader_abort: None,
        });
        self.stopped = false;
        Ok(duration)
    }

    /// 准备并切换到一条新链路。先在旧推送继续运行时建完解码、重采样与混音链，
    /// 全部就绪后一次性停止旧推送、作废环、调用 `before_push` 通知输出端归零并启动新推送。
    pub fn rebuild_with_next<F>(
        &mut self,
        format: OutputFormat,
        decoder: TrackDecoder,
        prefilled: bool,
        path: &Path,
        track_id: Option<capstan_core::TrackId>,
        start: Duration,
        autoplay: bool,
        preinstalled: Option<(Segment, LoadedTrack)>,
        before_push: F,
    ) -> Result<Duration>
    where
        F: FnOnce(),
    {
        let (segment, duration) = Self::build_segment(format, decoder, start, prefilled)?;
        let use_chain = self.always_use_chain || self.auto_mix || preinstalled.is_some();

        let (chain, queued_next, chained_source): (
            Option<Chain>,
            Option<QueuedNext>,
            Box<dyn PcmStream>,
        ) = if use_chain {
            let slot = new_slot();
            let state = Arc::new(GaplessState::default());
            let queued = if let Some((seg, next_loaded)) = preinstalled {
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(seg);
                }
                let key = (next_loaded.track_id, next_loaded.path.clone(), None);
                Some(QueuedNext {
                    loaded: next_loaded,
                    key,
                })
            } else {
                None
            };
            let source = GaplessSource::new(
                segment,
                Arc::clone(&slot),
                Arc::clone(&state),
                sample_rate(format.sample_rate),
                channel_count(format.channels),
            );
            (Some(Chain { state, next: slot }), queued, Box::new(source))
        } else {
            (None, None, segment)
        };

        let source = Self::shape_output(chained_source, format, use_chain);

        self.stop_push();
        self.ring.invalidate();
        let generation = self.sync.begin_producer();
        before_push();

        self.push = Some(push::spawn_stream(
            source,
            SampleRing::writer(&self.ring),
            format.sample_rate,
            format.channels,
            self.watermark_seconds,
            self.sync.done_flag(),
            generation,
        )?);

        self.chain = chain;
        // 旧链路上的预载段与在途段不会再被消费，取消它们的后台下载。
        if let Some(old) = self.queued_next.take() {
            old.loaded.cancel_handles();
        }
        self.cancel_in_flight();
        self.queued_next = queued_next;
        self.consumed_seq = 0;
        self.segment_start_written = 0;
        self.active_mix_window = None;
        self.current = Some(LoadedTrack {
            path: path.to_path_buf(),
            track_id,
            duration,
            base: start,
            playing: autoplay,
            download: None,
            reader_abort: None,
        });
        self.stopped = false;
        Ok(duration)
    }

    /// 构建试听过渡所需的 `to` 预载段与元信息。
    pub fn build_preview_next(
        format: OutputFormat,
        from_start: Duration,
        to_path: &Path,
        to_decoder: TrackDecoder,
        to_prefilled: bool,
        plan: &MixPlan,
        to_track_id: Option<capstan_core::TrackId>,
    ) -> Result<(Segment, LoadedTrack)> {
        let (to_source, to_duration) =
            Self::build_segment(format, to_decoder, plan.in_start, to_prefilled)?;
        let compiled = CompiledMix::compile(plan, from_start, format.sample_rate);
        let segment = match compiled {
            Some(mix) => Segment::with_mix(to_source, mix),
            None => Segment::new(to_source),
        };
        let next_loaded = LoadedTrack {
            path: to_path.to_path_buf(),
            track_id: to_track_id,
            duration: to_duration,
            base: plan.in_start,
            playing: true,
            download: None,
            reader_abort: None,
        };
        Ok((segment, next_loaded))
    }

    /// 预载下一段。允许传入已由异步加载器打开的预载段，缺省则就地打开。
    pub fn set_next(
        &mut self,
        format: OutputFormat,
        after: &Path,
        next: Option<&NextTrack>,
        prepared: Option<PreparedSegment>,
        written: u64,
        finished: bool,
        notices: &mut VecDeque<BackendNotice>,
    ) -> Result<()> {
        if !self.always_use_chain && !self.auto_mix {
            return Ok(());
        }
        self.advance_if_needed(written, notices);

        let after_current = self
            .current
            .as_ref()
            .is_some_and(|current| current.path == after);
        if !after_current || self.stopped || finished {
            return Ok(());
        }
        // 旧槽位里的 B 可能已被推送线程取走；先把它的元数据归档，再安装 C，
        // 否则下一次 capture 会把 C 的元数据配到 B 的边界上。
        self.capture_consumed_next();
        let Some(chain) = self.chain.as_ref() else {
            return Ok(());
        };

        let Some(next_track) = next else {
            self.clear_next();
            return Ok(());
        };

        let key = (
            next_track.track_id,
            next_track.path.clone(),
            next_track.mix.as_ref().map(MixPlan::fingerprint),
        );
        if self.queued_next.as_ref().is_some_and(|q| q.key == key) {
            return Ok(());
        }

        let current_base = self.current.as_ref().map_or(Duration::ZERO, |c| c.base);
        let current_pos = self.position(Some(format), written);
        let slot = Arc::clone(&chain.next);

        // 先清旧槽位再构建下一段，防止推送线程在构建期间消费过期曲目。
        // 锁内必须先看旧槽位是否仍为 Some。若推送线程已取走 B，B 的元数据已由
        // 上面的 capture 转入 `in_flight`，不能再抹掉，否则 C 的元数据会错配到 B 的边界。
        match slot.lock() {
            Ok(mut guard) => {
                if guard.is_some() {
                    *guard = None;
                    if let Some(old) = self.queued_next.take() {
                        old.loaded.cancel_handles();
                    }
                }
            }
            Err(_) => {
                if let Some(old) = self.queued_next.take() {
                    old.loaded.cancel_handles();
                }
            }
        }

        let effective =
            resolve_effective_plan(next_track.mix.as_ref(), current_pos, Some(self.min_lead));
        let in_start = effective.map_or(Duration::ZERO, |plan| plan.in_start);

        let (decoder, prefilled, download, reader_abort) = match prepared {
            // 仅当异步预备的入点与当前有效入点一致时复用，避免混音降级为无缝后入点错位。
            Some(segment) if segment.matches(in_start) => {
                let (decoder, mut handles) = (segment.decoder, segment.handles);
                let (download, reader_abort) = handles.take();
                (decoder, true, download, reader_abort)
            }
            // 入点不匹配时放弃复用；其句柄析构会取消后台下载并唤醒读端。
            _ => {
                let decoder = match &next_track.input {
                    Some(input) => TrackDecoder::open_input(input)?,
                    None => TrackDecoder::open(&next_track.path)?,
                };
                (decoder, false, None, None)
            }
        };
        let (source, duration) = match Self::build_segment(format, decoder, in_start, prefilled) {
            Ok(value) => value,
            Err(err) => {
                cancel_progressive(download.as_ref(), reader_abort.as_ref());
                return Err(err);
            }
        };
        let compiled =
            effective.and_then(|plan| CompiledMix::compile(plan, current_base, format.sample_rate));
        let segment = match compiled {
            Some(mix) => Segment::with_mix(source, mix),
            None => Segment::new(source),
        };

        let queued = QueuedNext {
            loaded: LoadedTrack {
                path: next_track.path.clone(),
                track_id: next_track.track_id,
                duration,
                base: in_start,
                playing: true,
                download,
                reader_abort,
            },
            key,
        };
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(segment);
            self.queued_next = Some(queued);
        } else {
            queued.loaded.cancel_handles();
        }
        Ok(())
    }

    pub fn clear_next(&mut self) {
        // 先把已经被消费、但尚未上报的段元数据落进 `in_flight`。否则槽位已空时
        // 直接清 `queued_next`，边界到来时会找不到对应曲目，`Advanced` 永久丢失。
        self.capture_consumed_next();
        let Some(chain) = self.chain.as_ref() else {
            if let Some(old) = self.queued_next.take() {
                old.loaded.cancel_handles();
            }
            return;
        };
        if let Ok(mut guard) = chain.next.lock() {
            if guard.is_some() {
                // 仍未被消费，取消这次预载。
                *guard = None;
                if let Some(old) = self.queued_next.take() {
                    old.loaded.cancel_handles();
                }
            }
            // `None` 表示推送线程已取走，元数据已由上面的 capture 接管，不能再抹掉。
        } else if let Some(old) = self.queued_next.take() {
            old.loaded.cancel_handles();
        }
    }

    pub fn stop_push(&mut self) {
        if let Some(push) = self.push.take() {
            push.join();
        }
    }

    /// 停止播放后重置在途段与混音窗口，保留 `current` 以便重播。
    pub fn reset_after_stop(&mut self) {
        self.clear_next();
        self.stop_push();
        self.cancel_in_flight();
        self.active_mix_window = None;
        if let Some(current) = self.current.as_mut() {
            current.base = Duration::ZERO;
            current.playing = false;
        }
        self.stopped = true;
    }

    /// 丢弃尚未推进到边界的段，并取消它们仍在后台运行的渐进下载。
    fn cancel_in_flight(&mut self) {
        for loaded in self.in_flight.drain(..) {
            loaded.cancel_handles();
        }
    }

    /// 扣除环缓冲延迟，只有输出端实际消费到边界样本落点，才推进 `current` 并上报 `Advanced`。
    pub fn advance_if_needed(&mut self, written: u64, notices: &mut VecDeque<BackendNotice>) {
        self.capture_consumed_next();
        let Some(chain) = self.chain.as_ref() else {
            return;
        };
        while let Some(boundary) = chain.state.pop_boundary_at(written) {
            let Some(next) = self.in_flight.pop_front() else {
                continue;
            };
            let LoadedTrack {
                path,
                track_id,
                duration,
                base,
                download,
                reader_abort,
                ..
            } = next;
            self.segment_start_written = boundary.start_sample;
            self.active_mix_window = (boundary.mix_end_sample > boundary.start_sample)
                .then_some((boundary.start_sample, boundary.mix_end_sample));
            self.current = Some(LoadedTrack {
                path: path.clone(),
                track_id,
                duration,
                base,
                playing: true,
                download: download.clone(),
                reader_abort: reader_abort.clone(),
            });
            notices.push_back(BackendNotice::Advanced {
                path,
                track_id,
                duration,
                start: base,
                download,
                reader_abort,
            });
        }
    }

    fn capture_consumed_next(&mut self) {
        let Some(chain) = self.chain.as_ref() else {
            return;
        };
        let seq = chain.state.segment_seq();
        if seq > self.consumed_seq {
            self.consumed_seq = seq;
            if let Some(queued) = self.queued_next.take() {
                self.in_flight.push_back(queued.loaded);
            }
        }
    }

    pub fn position(&self, format: Option<OutputFormat>, written: u64) -> Duration {
        let Some(current) = self.current.as_ref() else {
            return Duration::ZERO;
        };
        let Some(format) = format else {
            return current.base;
        };
        let per_second = format.samples_per_second();
        if per_second == 0 {
            return current.base;
        }
        let segment_written = written.saturating_sub(self.segment_start_written);
        let seconds = segment_written as f64 / per_second as f64;
        let position = current.base + Duration::from_secs_f64(seconds);
        if current.duration > Duration::ZERO {
            position.min(current.duration)
        } else {
            position
        }
    }

    pub fn is_mixing(&self, written: u64) -> bool {
        let Some((start, end)) = self.active_mix_window else {
            return false;
        };
        written >= start && written < end
    }

    pub fn mix_progress(&self, written: u64) -> f32 {
        let Some((start, end)) = self.active_mix_window else {
            return 0.0;
        };
        if end <= start {
            return 0.0;
        }
        let ratio = written.saturating_sub(start) as f64 / (end - start) as f64;
        ratio.clamp(0.0, 1.0) as f32
    }
}

/// 校验混音计划是否满足提前量要求。已过窗口或为纯无缝计划时返回 `None`，退回普通无缝衔接。
pub fn resolve_effective_plan(
    plan: Option<&MixPlan>,
    current_position: Duration,
    min_lead: Option<Duration>,
) -> Option<&MixPlan> {
    let plan = plan?;
    if plan.kind == MixKind::Gapless {
        return None;
    }
    if let Some(lead) = min_lead
        && plan.out_start < current_position.saturating_add(lead)
    {
        log::info!(
            "混音出点余量不足（{:?} / {:?} < {:?}），退回无缝衔接",
            plan.out_start,
            current_position,
            lead
        );
        return None;
    }
    Some(plan)
}

#[cfg(test)]
mod tests;
