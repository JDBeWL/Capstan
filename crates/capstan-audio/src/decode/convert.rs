//! 重采样之后的声道布局转换。
//! 放在 `Source` 层而非解码器里。LFE 低通的状态需跨帧保留，在包边界重启滤波器会被听出。

use std::time::Duration;

use crate::stream::{ChannelCount, PcmStream, SampleRate, channel_count};

use super::dsp::{self, LfeConfig, LfeLowPass};

/// 把任意声道数与布局的音源转成输出设备要的声道数。
pub struct ChannelConvertSource<S> {
    inner: S,
    source_channels: usize,
    target_channels: usize,
    config: LfeConfig,
    /// 只在「源有独立 LFE，且要下混到不超过两声道」时才需要。
    lfe: Option<LfeLowPass>,
    /// 复用的输入帧与输出帧，逐帧处理，避免重复分配。
    frame: Vec<f32>,
    out: Vec<f32>,
    out_pos: usize,
}

impl<S: PcmStream> ChannelConvertSource<S> {
    pub fn new(inner: S, target_channels: ChannelCount, config: LfeConfig) -> Self {
        let source_channels = inner.channels().get() as usize;
        let target_channels = target_channels.get() as usize;
        let layout = dsp::ChannelLayout::from_count(source_channels);

        let lfe = if layout.has_lfe() && target_channels <= 2 {
            Some(LfeLowPass::new(config.cutoff_hz, inner.sample_rate().get()))
        } else {
            None
        };

        Self {
            inner,
            source_channels,
            target_channels,
            config,
            lfe,
            frame: Vec::with_capacity(source_channels),
            // 空着起手。`out_pos < out.len()` 因此为假，第一次 `next` 会去填一帧。
            out: Vec::new(),
            out_pos: 0,
        }
    }
}

impl<S: PcmStream> Iterator for ChannelConvertSource<S> {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        if self.out_pos < self.out.len() {
            let sample = self.out[self.out_pos];
            self.out_pos += 1;
            return Some(sample);
        }

        // 源在一帧中途结束即丢弃该半帧。宁可少一帧，也不使后续声道错位。
        self.frame.clear();
        for _ in 0..self.source_channels {
            self.frame.push(self.inner.next()?);
        }

        self.out.resize(self.target_channels, 0.0);
        dsp::convert_frame(&self.frame, &mut self.out, self.lfe.as_mut(), self.config);
        self.out_pos = 1;
        self.out.first().copied()
    }
}

impl<S: PcmStream> PcmStream for ChannelConvertSource<S> {
    fn channels(&self) -> ChannelCount {
        channel_count(self.target_channels as u16)
    }

    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        // 声道数一致且无残余单帧缓冲时直接透传，走零拷贝块读取。
        // 缓冲区小于一整帧时退回逐样本路径：这里返回 0 会被上层理解成流已耗尽，
        // 而实际只是调用方给的块不够一个声道帧。
        if self.source_channels == self.target_channels
            && self.out_pos >= self.out.len()
            && out.len() >= self.source_channels
        {
            let aligned = out.len() - (out.len() % self.source_channels);
            let mut got = 0;
            while got < aligned {
                let n = self.inner.read_interleaved(&mut out[got..aligned]);
                if n == 0 {
                    break;
                }
                got += n;
            }
            return got - (got % self.source_channels);
        }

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::sample_rate;

    struct Frame {
        samples: Vec<f32>,
        channels: u16,
    }

    impl Iterator for Frame {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            if self.samples.is_empty() {
                None
            } else {
                Some(self.samples.remove(0))
            }
        }
    }

    impl PcmStream for Frame {
        fn channels(&self) -> ChannelCount {
            channel_count(self.channels)
        }

        fn sample_rate(&self) -> SampleRate {
            sample_rate(48_000)
        }

        fn total_duration(&self) -> Option<Duration> {
            None
        }
    }

    fn source(samples: Vec<f32>, channels: u16) -> Frame {
        Frame { samples, channels }
    }

    fn channels(count: u16) -> ChannelCount {
        channel_count(count)
    }

    #[test]
    fn reports_the_target_channel_count() {
        let converted = ChannelConvertSource::new(
            source(vec![0.5, -0.4], 2),
            channels(6),
            LfeConfig::default(),
        );
        assert_eq!(converted.channels(), channels(6));
        assert_eq!(converted.sample_rate().get(), 48_000);
    }

    #[test]
    fn two_frames_of_surround_come_out_as_two_frames_of_stereo() {
        let mut samples = Vec::new();
        for frame in 0..2 {
            let base = frame as f32 * 0.1;
            samples.extend_from_slice(&[0.5 + base, -0.4 - base, 0.2, 0.9, 0.0, 0.0]);
        }
        let converted =
            ChannelConvertSource::new(source(samples, 6), channels(2), LfeConfig::default());

        let out: Vec<f32> = converted.collect();
        assert_eq!(out.len(), 4);
        let expected = (0.5 + 0.2 * 0.707) * 0.707;
        assert!((out[0] - expected).abs() < 1e-5, "第一帧 L = {}", out[0]);
    }

    #[test]
    fn a_partial_trailing_frame_is_dropped_rather_than_misaligned() {
        let converted = ChannelConvertSource::new(
            source(vec![0.5, -0.4, 0.2, 0.0, 0.0, 0.0, 0.9], 6),
            channels(2),
            LfeConfig::default(),
        );
        assert_eq!(converted.count(), 2);
    }

    #[test]
    fn a_buffer_shorter_than_one_frame_still_returns_samples() {
        let mut converted = ChannelConvertSource::new(
            source(vec![0.1, 0.2, 0.3, 0.4], 2),
            channels(2),
            LfeConfig::default(),
        );
        let mut out = [0.0f32; 1];
        assert_eq!(converted.read_interleaved(&mut out), 1, "不足一帧不是 EOF");
        assert_eq!(out[0], 0.1);
    }

    #[test]
    fn identical_layouts_do_not_touch_the_samples() {
        let converted = ChannelConvertSource::new(
            source(vec![0.5, -0.4, 0.2, 0.9, 0.1, 0.2], 6),
            channels(6),
            LfeConfig::default(),
        );
        let out: Vec<f32> = converted.collect();
        assert_eq!(out, vec![0.5, -0.4, 0.2, 0.9, 0.1, 0.2]);
    }
}
