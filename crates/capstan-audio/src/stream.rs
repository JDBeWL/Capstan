//! 内部块级 PCM 音频流抽象，替代 `rodio::Source`。
//! 所有解码器、重采样器、声道转换器与混音源共享这一套类型，支持块级 `read_interleaved`
//! 以降低热路径上的逐样本虚分发开销，同时保留 `Iterator<Item = f32>` 便于测试与组合。

use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

/// 非零采样率（Hz）。
pub type SampleRate = NonZeroU32;

/// 非零声道数。
pub type ChannelCount = NonZeroU16;

/// 构造非零采样率，0 退回 `SampleRate::MIN`。
#[inline]
pub const fn sample_rate(value: u32) -> SampleRate {
    match NonZeroU32::new(value) {
        Some(rate) => rate,
        None => SampleRate::MIN,
    }
}

/// 构造非零声道数，0 退回 `ChannelCount::MIN`。
#[inline]
pub const fn channel_count(value: u16) -> ChannelCount {
    match NonZeroU16::new(value) {
        Some(channels) => channels,
        None => ChannelCount::MIN,
    }
}

/// 交错 f32 PCM 音频流。
/// 实现者既支持按样本迭代，也支持块级 `read_interleaved` 批量拉取；
/// 推流线程与重采样器优先走块级接口以摊薄动态分发开销。
pub trait PcmStream: Iterator<Item = f32> + Send {
    fn channels(&self) -> ChannelCount;

    fn sample_rate(&self) -> SampleRate;

    fn total_duration(&self) -> Option<Duration>;

    /// 批量拉取最多 `out.len()` 个交错 f32 样本，返回实际写入个数；返回 `0` 表示流已耗尽。
    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        let mut written = 0;
        for slot in out.iter_mut() {
            let Some(sample) = self.next() else {
                break;
            };
            *slot = sample;
            written += 1;
        }
        written
    }
}

impl<S: PcmStream + ?Sized> PcmStream for Box<S> {
    fn channels(&self) -> ChannelCount {
        (**self).channels()
    }

    fn sample_rate(&self) -> SampleRate {
        (**self).sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        (**self).total_duration()
    }

    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        (**self).read_interleaved(out)
    }
}

/// 内存交错 PCM 缓冲流，供测试与合成音源使用（替代 `rodio::buffer::SamplesBuffer`）。
#[derive(Clone, Debug)]
pub struct MemPcmStream {
    channels: ChannelCount,
    sample_rate: SampleRate,
    samples: Vec<f32>,
    pos: usize,
}

impl MemPcmStream {
    pub fn new(channels: ChannelCount, sample_rate: SampleRate, samples: Vec<f32>) -> Self {
        Self {
            channels,
            sample_rate,
            samples,
            pos: 0,
        }
    }
}

impl Iterator for MemPcmStream {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        let sample = self.samples.get(self.pos).copied()?;
        self.pos += 1;
        Some(sample)
    }
}

impl PcmStream for MemPcmStream {
    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        let per_sec = u64::from(self.sample_rate.get()) * u64::from(self.channels.get());
        if per_sec == 0 {
            return None;
        }
        Some(Duration::from_secs_f64(
            self.samples.len() as f64 / per_sec as f64,
        ))
    }

    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        let remaining = self.samples.len().saturating_sub(self.pos);
        let take = remaining.min(out.len());
        if take == 0 {
            return 0;
        }
        out[..take].copy_from_slice(&self.samples[self.pos..self.pos + take]);
        self.pos += take;
        take
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_pcm_stream_reads_in_blocks_and_matches_iterator() {
        let data: Vec<f32> = (0..100).map(|i| i as f32 * 0.01).collect();
        let mut stream = MemPcmStream::new(channel_count(2), sample_rate(48_000), data.clone());
        let mut out = Vec::new();
        let mut buf = [0.0f32; 17];
        loop {
            let n = stream.read_interleaved(&mut buf);
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, data);
    }
}
