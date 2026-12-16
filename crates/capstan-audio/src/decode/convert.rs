//! 重采样之后的声道布局转换。
//! 放在 `Source` 层而非解码器里。LFE 低通的状态需跨帧保留，在包边界重启滤波器会被听出。

use std::time::Duration;

use crate::stream::{ChannelCount, PcmStream, SampleRate, channel_count};

use super::dsp::{self, LfeConfig, LfeLowPass};

/// 把任意声道数与布局的音源转成输出设备要的声道数。
pub struct ChannelConvertSource<S> {
    inner: S,
    source_channels: usize,
    layout: dsp::ChannelLayout,
    target_channels: usize,
    config: LfeConfig,
    /// 只在「源有独立 LFE，且要下混到不超过两声道」时才需要。
    lfe: Option<LfeLowPass>,
    /// 整块读取，输出缓冲只能放下半帧时把余下的样本存在 out。
    input: Vec<f32>,
    out: Vec<f32>,
    out_pos: usize,
}

impl<S: PcmStream> ChannelConvertSource<S> {
    pub fn new(inner: S, target_channels: ChannelCount, config: LfeConfig) -> Self {
        let layout = dsp::ChannelLayout::from_count(usize::from(inner.channels().get()));
        Self::with_layout(inner, target_channels, config, layout)
    }

    pub(crate) fn with_layout(
        inner: S,
        target_channels: ChannelCount,
        config: LfeConfig,
        layout: dsp::ChannelLayout,
    ) -> Self {
        let source_channels = inner.channels().get() as usize;
        let target_channels = target_channels.get() as usize;

        let lfe = if layout.has_lfe() && target_channels <= 2 {
            Some(LfeLowPass::new(config.cutoff_hz, inner.sample_rate().get()))
        } else {
            None
        };

        // 限制临时空间，异常声道数也只分配至少一帧。
        let frames = if source_channels == target_channels {
            1
        } else {
            (4096 / source_channels).clamp(1, 512)
        };
        Self {
            inner,
            source_channels,
            layout,
            target_channels,
            config,
            lfe,
            input: vec![0.0; frames * source_channels],
            out: vec![0.0; target_channels],
            out_pos: target_channels,
        }
    }

    fn read_frame(&mut self) -> bool {
        let frame = &mut self.input[..self.source_channels];
        if read_up_to(&mut self.inner, frame) != self.source_channels {
            return false;
        }
        dsp::convert_with_layout(
            frame,
            self.layout,
            &mut self.out,
            self.lfe.as_mut(),
            self.config,
        );
        self.out_pos = 0;
        true
    }
}

// 解码器允许在包边界短读，只有 0 才是 EOF。丢弃末尾不完整的帧由调用方负责。
fn read_up_to(src: &mut impl PcmStream, out: &mut [f32]) -> usize {
    let mut got = 0;
    while got < out.len() {
        let n = src.read_interleaved(&mut out[got..]);
        if n == 0 {
            break;
        }
        got += n;
    }
    got
}

impl<S: PcmStream> Iterator for ChannelConvertSource<S> {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        if self.out_pos == self.out.len() && !self.read_frame() {
            return None;
        }
        let sample = self.out[self.out_pos];
        self.out_pos += 1;
        Some(sample)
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
        let width = self.target_channels;
        let mut written = 0;
        while written < out.len() {
            let space = out.len() - written;
            if self.out_pos < width {
                let n = (width - self.out_pos).min(space);
                out[written..written + n]
                    .copy_from_slice(&self.out[self.out_pos..self.out_pos + n]);
                self.out_pos += n;
                written += n;
            } else if space < width {
                if !self.read_frame() {
                    break;
                }
            } else if self.source_channels == width {
                let aligned = space - space % width;
                let got = read_up_to(&mut self.inner, &mut out[written..written + aligned]);
                written += got - got % width;
                if got < aligned {
                    break;
                }
            } else {
                let capacity = self.input.len() / self.source_channels;
                let want = capacity.min(space / width) * self.source_channels;
                let got = read_up_to(&mut self.inner, &mut self.input[..want]);
                let frames = got / self.source_channels;
                let n = frames * width;
                dsp::convert_block(
                    &self.input[..frames * self.source_channels],
                    self.source_channels,
                    self.layout,
                    &mut out[written..written + n],
                    width,
                    self.lfe.as_mut(),
                    self.config,
                );
                written += n;
                if got < want {
                    break;
                }
            }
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
    fn block_conversion_matches_frame_path_with_short_reads_and_mixed_calls() {
        use crate::MemPcmStream;
        struct Short(MemPcmStream);
        impl Iterator for Short {
            type Item = f32;
            fn next(&mut self) -> Option<f32> {
                panic!("不能逐样本向上游拉取")
            }
        }
        impl PcmStream for Short {
            fn channels(&self) -> ChannelCount {
                self.0.channels()
            }
            fn sample_rate(&self) -> SampleRate {
                self.0.sample_rate()
            }
            fn total_duration(&self) -> Option<Duration> {
                None
            }
            fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
                let n = out.len().min(37);
                self.0.read_interleaved(&mut out[..n])
            }
        }
        for (src, dst) in [
            (1, 2),
            (2, 1),
            (2, 2),
            (2, 6),
            (3, 2),
            (4, 2),
            (5, 2),
            (6, 2),
            (7, 2),
            (8, 2),
        ] {
            for include_lfe in [true, false] {
                let n = usize::from(src) * 1541 + usize::from(src) - 1;
                let samples = (0..n).map(|i| (i as f32 * 0.017).cos()).collect::<Vec<_>>();
                let make = || {
                    ChannelConvertSource::new(
                        Short(MemPcmStream::new(
                            channels(src),
                            sample_rate(48000),
                            samples.clone(),
                        )),
                        channels(dst),
                        LfeConfig {
                            include_lfe,
                            ..LfeConfig::default()
                        },
                    )
                };
                let expected: Vec<_> = make().collect();
                let mut source = make();
                let mut actual = Vec::new();
                for size in [1, 17, 4095, 0, 257].into_iter().cycle() {
                    let mut block = vec![0.0; size];
                    let got = source.read_interleaved(&mut block);
                    actual.extend_from_slice(&block[..got]);
                    let Some(one) = source.next() else { break };
                    actual.push(one);
                }
                assert_eq!(actual.len(), 1541 * usize::from(dst));
                assert!(
                    actual
                        .iter()
                        .map(|v| v.to_bits())
                        .eq(expected.iter().map(|v| v.to_bits())),
                    "{src} -> {dst}, include_lfe={include_lfe}"
                );
            }
        }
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
