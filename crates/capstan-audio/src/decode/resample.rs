//! 高质量 sinc 重采样（基于 `rubato` BlackmanHarris2），供共享与独占输出共用。
//! 仅在声源采样率与目标采样率不一致时介入；一致时整段跳过，独占路径保持位完美直出。
//!
//! 构造 sinc 重采样器要现算一整组滤波核，44.1k → 48k 约 1.1 ms，而首批输出只要 0.08 ms。
//! 跳转与换曲都会重建整条解码链，因此按「源采样率 + 目标采样率 + 声道数」留一格
//! 已建好的重采样器，重建时 `reset()` 即可。

use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};

use crate::error::{AudioError, Result};
use crate::stream::{ChannelCount, PcmStream, SampleRate};

/// 滤波器长度，256 是 rubato 建议的起点。
pub(super) const SINC_LEN: usize = 256;
/// 保留到奈奎斯特的 92.5%，给抗镜像留一点过渡带。
const CUTOFF: f32 = 0.925;
/// 插值中间点数量，128 是常用档。
const OVERSAMPLING: usize = 128;

/// 每次递交的输入块长度（帧），约 21ms @48k。
const fn chunk_frames(sample_rate: u32) -> usize {
    match sample_rate {
        0..=32_000 => 512,
        32_001..=64_000 => 1024,
        64_001..=128_000 => 2048,
        _ => 4096,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Feed {
    Data,
    /// 源已耗尽，尚余 n 块静音待供给。
    Drain(usize),
    /// 已全部产出。
    Done,
}

/// 重采样器的构造参数。参数一致时内部状态与滤波核完全等价，只差一份解码进度。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResamplerKey {
    target_rate: u32,
    source_rate: u32,
    channels: usize,
}

/// 缓存槽的内容，即构造参数与已建好的重采样器。
type Slot = Option<(ResamplerKey, Async<f32>)>;

/// 只留一格。跳转与换曲都在同一个采样率组合上反复重建，命中率很高；
/// 换到别的组合时丢掉旧的，避免按曲目累积。
static POOL: OnceLock<Mutex<Slot>> = OnceLock::new();

fn pool() -> MutexGuard<'static, Slot> {
    POOL.get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// 取走缓存里参数一致的重采样器并清空其内部状态。
fn take_resampler(key: ResamplerKey) -> Option<Async<f32>> {
    let (cached_key, mut resampler) = pool().take()?;
    if cached_key != key {
        return None;
    }
    resampler.reset();
    Some(resampler)
}

/// 归还重采样器。槽位已被别的参数占住时直接丢弃。
fn return_resampler(key: ResamplerKey, resampler: Async<f32>) {
    let mut slot = pool();
    if slot.is_none() {
        *slot = Some((key, resampler));
    }
}

/// 把源重采样到 `target_rate`，声道数保持不变。
pub struct RubatoResampleSource<S> {
    inner: S,
    target_rate: SampleRate,
    channels: usize,
    frames_per_chunk: usize,
    /// 参数标识，释放时按它把重采样器还回缓存。
    key: ResamplerKey,
    /// 释放时会被取走归还缓存，因此用 `Option` 包一层。
    resampler: Option<Async<f32>>,
    feed: Feed,
    /// 尚未丢弃的滤波器起始延迟，按输出帧计，不计入 `out_frames`。
    trim_left: usize,
    input: Vec<f32>,
    output: Vec<f32>,
    position: usize,
    produced: usize,
    /// 已经从源里读出来的真实帧数（不含补的静音）。
    fed_frames: usize,
    /// 源读完后按比例算出的目标总帧数；达到即截止，补齐的静音不计入时长。
    total_frames: Option<usize>,
    first_frame: usize,
    out_frames: usize,
    /// 源读完后仍需供给的静音块数，由重采样器的延迟算出。
    flush_chunks: usize,
}

impl<S: PcmStream> RubatoResampleSource<S> {
    pub fn new(inner: S, target_rate: SampleRate) -> Result<Self> {
        let channels = inner.channels().get() as usize;
        let source_rate = inner.sample_rate().get();
        let frames_per_chunk = chunk_frames(source_rate);

        let ratio = f64::from(target_rate.get()) / f64::from(source_rate);
        let key = ResamplerKey {
            target_rate: target_rate.get(),
            source_rate,
            channels,
        };
        let resampler = if let Some(resampler) = take_resampler(key) {
            resampler
        } else {
            let parameters =
                SincInterpolationParameters::new(SINC_LEN, WindowFunction::BlackmanHarris2)
                    .f_cutoff(CUTOFF)
                    .interpolation(SincInterpolationType::Linear)
                    .oversampling_factor(OVERSAMPLING);
            Async::<f32>::new_sinc(
                ratio,
                2.0,
                &parameters,
                frames_per_chunk,
                channels,
                FixedAsync::Input,
            )
            .map_err(|err| AudioError::Resampler(err.to_string()))?
        };

        let output_frames = resampler.output_frames_max();
        // rubato 5 的固定输入 sinc 在计算第一个点之前先推进一次相位。
        // 用最近的输出帧对齐滤波核中心，避免整数倍降采样时切掉第一帧。
        let trim_left = ((SINC_LEN as f64 * 0.5 * ratio).round() as usize).saturating_sub(1);
        let flush_chunks = {
            let latency_frames = (resampler.output_delay() as f64 / ratio).ceil() as usize;
            latency_frames.div_ceil(frames_per_chunk) + 1
        };

        Ok(Self {
            inner,
            target_rate,
            channels,
            frames_per_chunk,
            key,
            resampler: Some(resampler),
            feed: Feed::Data,
            trim_left,
            input: vec![0.0; frames_per_chunk * channels],
            output: vec![0.0; output_frames * channels],
            position: 0,
            produced: 0,
            fed_frames: 0,
            total_frames: None,
            first_frame: 0,
            out_frames: 0,
            flush_chunks,
        })
    }

    pub(crate) fn with_window(mut self, window: Option<std::ops::Range<usize>>) -> Self {
        if let Some(frames) = window {
            self.first_frame = frames.start;
            self.total_frames = Some(frames.end);
        }
        self
    }

    fn samples_per_chunk(&self) -> usize {
        self.frames_per_chunk * self.channels
    }

    /// 写入一块。position..produced 只包含去掉首延迟和尾填充后的有效样本。
    fn pump(&mut self) -> Option<()> {
        let want = self.samples_per_chunk();
        self.input.resize(want, 0.0);

        match self.feed {
            Feed::Done => return None,
            Feed::Data => {
                let mut filled = 0;
                let mut short = false;
                while filled < want {
                    let got = self.inner.read_interleaved(&mut self.input[filled..want]);
                    if got == 0 {
                        short = true;
                        break;
                    }
                    filled += got;
                }

                self.fed_frames += filled / self.channels;

                if short {
                    let total = (self.fed_frames as u128 * u128::from(self.key.target_rate))
                        .div_ceil(u128::from(self.key.source_rate));
                    let total = usize::try_from(total).unwrap_or(usize::MAX);
                    self.total_frames =
                        Some(self.total_frames.map_or(total, |limit| limit.min(total)));
                    self.input[filled..want].fill(0.0);
                    self.feed = Feed::Drain(self.flush_chunks);
                }
            }
            Feed::Drain(left) => {
                self.input.fill(0.0);
                self.feed = if left <= 1 {
                    Feed::Done
                } else {
                    Feed::Drain(left - 1)
                };
            }
        }

        let input =
            InterleavedSlice::new(&self.input, self.channels, self.frames_per_chunk).ok()?;
        let frames_out = self.output.len() / self.channels;
        let mut output =
            InterleavedSlice::new_mut(&mut self.output, self.channels, frames_out).ok()?;

        let resampler = self.resampler.as_mut()?;
        let (_, written) = resampler
            .process_into_buffer(&input, &mut output, None)
            .ok()?;

        let skip = self.trim_left.min(written);
        self.trim_left -= skip;
        let available = written - skip;
        let produced = self.total_frames.map_or(available, |total| {
            total.saturating_sub(self.out_frames).min(available)
        });
        let lead = self
            .first_frame
            .saturating_sub(self.out_frames)
            .min(produced);
        self.out_frames += produced;
        self.position = (skip + lead) * self.channels;
        self.produced = (skip + produced) * self.channels;
        if self.total_frames == Some(self.out_frames) {
            self.feed = Feed::Done;
        }
        Some(())
    }
}

impl<S> Drop for RubatoResampleSource<S> {
    fn drop(&mut self) {
        if let Some(resampler) = self.resampler.take() {
            return_resampler(self.key, resampler);
        }
    }
}

impl<S: PcmStream> Iterator for RubatoResampleSource<S> {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        loop {
            if self.position < self.produced {
                let sample = self.output[self.position];
                self.position += 1;
                return Some(sample);
            }

            self.pump()?;
        }
    }
}

impl<S: PcmStream> PcmStream for RubatoResampleSource<S> {
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> SampleRate {
        self.target_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }

    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        let mut written = 0;
        while written < out.len() {
            if self.position < self.produced {
                let take = (self.produced - self.position).min(out.len() - written);
                out[written..written + take]
                    .copy_from_slice(&self.output[self.position..self.position + take]);
                self.position += take;
                written += take;
                continue;
            }
            if self.pump().is_none() {
                break;
            }
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{channel_count, sample_rate};
    use std::f32::consts::TAU;

    struct Tone {
        left: usize,
        channels: usize,
        rate: u32,
        phase: f32,
        step: f32,
    }

    impl Tone {
        fn new(frames: usize, channels: usize, rate: u32, hz: f32) -> Self {
            Self {
                left: frames * channels,
                channels,
                rate,
                phase: 0.0,
                step: TAU * hz / rate as f32,
            }
        }
    }

    impl Iterator for Tone {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            if self.left == 0 {
                return None;
            }
            let value = self.phase.sin() * 0.5;
            self.left -= 1;
            if self.left.is_multiple_of(self.channels) {
                self.phase = (self.phase + self.step) % TAU;
            }
            Some(value)
        }
    }

    impl PcmStream for Tone {
        fn channels(&self) -> ChannelCount {
            channel_count(self.channels as u16)
        }

        fn sample_rate(&self) -> SampleRate {
            sample_rate(self.rate)
        }

        fn total_duration(&self) -> Option<Duration> {
            None
        }
    }

    #[test]
    fn resampling_preserves_both_ends_and_the_exact_frame_count() {
        use crate::MemPcmStream;
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (96_000, 48_000)] {
            for len in [64, 1024, from as usize] {
                let mut pcm = vec![0.0; len * 2];
                pcm[16 * 2] = 1.0;
                pcm[(len - 16) * 2 + 1] = 1.0;
                let source = MemPcmStream::new(channel_count(2), sample_rate(from), pcm);
                let mut stream = RubatoResampleSource::new(source, sample_rate(to)).unwrap();
                let mut out = vec![0.0; len * 4];
                let n = stream.read_interleaved(&mut out);
                assert_eq!(n, 2 * (len * to as usize).div_ceil(from as usize));
                assert_eq!(stream.next(), None);
                for (channel, pos) in [16, len - 16].into_iter().enumerate() {
                    let at = pos * to as usize / from as usize;
                    assert!(
                        (at - 1..=at + 1).any(|i| out[i * 2 + channel].abs() > 0.25),
                        "{from} -> {to}, {len} frames, impulse {pos}"
                    );
                }
            }
        }
    }

    #[test]
    fn integer_downsampling_keeps_the_first_impulse() {
        let mut pcm = vec![0.0; 4096];
        pcm[0] = 1.0;
        let input = crate::MemPcmStream::new(channel_count(1), sample_rate(96_000), pcm);
        let mut stream = RubatoResampleSource::new(input, sample_rate(48_000)).unwrap();
        assert!(stream.next().unwrap() > 0.4);
        assert_eq!(stream.count(), 2047);
    }

    #[test]
    fn upsampling_produces_about_the_right_number_of_samples() {
        const FRAMES: usize = 4_000;
        let source = Tone::new(FRAMES, 2, 8_000, 440.0);
        let resampled =
            RubatoResampleSource::new(source, sample_rate(48_000)).expect("重采样器应当能建起来");

        assert_eq!(resampled.channels().get(), 2, "声道数不该被改动");
        assert_eq!(resampled.sample_rate().get(), 48_000);

        let out: Vec<f32> = resampled.collect();
        let expected = FRAMES * 2 * 6;
        assert_eq!(out.len(), expected, "6 倍上采样的样本数不对");

        let peak = out.iter().fold(0.0_f32, |acc, s| acc.max(s.abs()));
        assert!((0.4..0.55).contains(&peak), "峰值 {peak} 偏离了原始的 0.5");
        assert!(out.iter().all(|s| s.is_finite()), "不该出现 NaN / 无穷");
    }

    #[test]
    fn downsampling_also_keeps_the_amplitude() {
        let source = Tone::new(16_000, 2, 48_000, 440.0);
        let resampled =
            RubatoResampleSource::new(source, sample_rate(44_100)).expect("重采样器应当能建起来");

        let out: Vec<f32> = resampled.collect();
        let expected = 16_000 * 2 * 44_100 / 48_000;
        assert_eq!(out.len(), expected, "44.1k 降采样的样本数不对");

        let peak = out.iter().fold(0.0_f32, |acc, s| acc.max(s.abs()));
        assert!((0.4..0.55).contains(&peak), "峰值 {peak} 偏离了原始的 0.5");
    }

    #[test]
    fn a_source_shorter_than_one_chunk_still_yields_samples() {
        let source = Tone::new(64, 1, 44_100, 1_000.0);
        let resampled =
            RubatoResampleSource::new(source, sample_rate(48_000)).expect("重采样器应当能建起来");

        let out: Vec<f32> = resampled.collect();
        assert_eq!(out.len(), 70, "短素材的长度同样要按比例算");
        assert!(out.iter().all(|s| s.is_finite()), "不该出现 NaN / 无穷");
    }

    /// 复用缓存里的重采样器必须与新建的逐样本一致，即 `reset()` 确实清空了内部状态。
    #[test]
    fn reusing_a_cached_resampler_matches_a_fresh_one() {
        let key = ResamplerKey {
            target_rate: 48_000,
            source_rate: 8_000,
            channels: 2,
        };
        let _ = take_resampler(key);

        let mut first =
            RubatoResampleSource::new(Tone::new(4_000, 2, 8_000, 440.0), sample_rate(48_000))
                .expect("第一次建起来");
        let a: Vec<f32> = first.by_ref().take(2_000).collect();
        // 中途丢弃，归还的一定是带残留状态的那一个。
        drop(first);
        assert!(pool().is_some(), "释放后应当把重采样器还回缓存");

        let mut second =
            RubatoResampleSource::new(Tone::new(4_000, 2, 8_000, 440.0), sample_rate(48_000))
                .expect("复用后再建起来");
        let b: Vec<f32> = second.by_ref().take(2_000).collect();
        assert_eq!(a, b, "复用不能改变输出");
    }

    #[test]
    fn mono_stays_mono() {
        let source = Tone::new(2_000, 1, 22_050, 300.0);
        let resampled =
            RubatoResampleSource::new(source, sample_rate(44_100)).expect("重采样器应当能建起来");
        assert_eq!(resampled.channels().get(), 1);
        let out: Vec<f32> = resampled.collect();
        assert_eq!(out.len(), 4_000, "2000 帧 2 倍上采样应当给 4000 帧");
    }
}
