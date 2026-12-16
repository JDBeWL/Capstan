//! CUE 子轨的区间截断。包在任一解码器外面，把它变成「只播这一轨」。
//!
//! 关键约束是**采样级**。起点与终点都按 `Duration` 折算成交错样本数，
//! 末样本必须精确截断，否则同镜像连续轨的无缝衔接会漏掉或多出几个样本。

use std::time::Duration;

use crate::error::Result;

use super::track::TrackDecoder;

/// 子轨在镜像里的播放区间。`end == None` 表示播到文件尾。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrackRange {
    pub start: Duration,
    pub end: Option<Duration>,
}

impl TrackRange {
    #[must_use]
    pub const fn new(start: Duration, end: Option<Duration>) -> Self {
        Self { start, end }
    }

    /// 是否真的需要截断。整轨即 `start == 0 && end == None`。
    #[must_use]
    pub fn is_whole(&self) -> bool {
        self.start.is_zero() && self.end.is_none()
    }
}

/// 绝对时间对应的最近采样帧。CD 帧转 Duration 时可能截去不足 1 ns。
#[must_use]
pub fn samples_in(duration: Duration, sample_rate: u32) -> u64 {
    let nanos = duration.as_nanos();
    let samples = (nanos * u128::from(sample_rate) + 500_000_000) / 1_000_000_000;
    u64::try_from(samples).unwrap_or(u64::MAX)
}

/// 部分解码器按时间向下取整，选用落在目标帧内的第一个纳秒。
fn seek_time(frame: u64, rate: u32) -> Duration {
    let rate = u64::from(rate.max(1));
    let nanos = ((frame % rate) * 1_000_000_000).div_ceil(rate);
    Duration::new(frame / rate, nanos as u32)
}

/// 把任一解码器裁成子轨。`remaining` 是剩余的交错样本数。
pub struct SliceDecoder {
    inner: Box<TrackDecoder>,
    range: TrackRange,
    /// 本轨实际可播时长（夹紧到容器的真实长度之后）。
    duration: Duration,
    remaining: Option<u64>,
    // 为 sinc 插值保留切点前的音频。直接播放或离线分析在首次读取时跳过。
    lead_samples: u64,
}

impl SliceDecoder {
    /// 包一层裁剪。`start` 超出容器时长时退化为整轨静音（返回空）。
    pub fn new(inner: Box<TrackDecoder>, range: TrackRange) -> Result<Self> {
        let total = inner.total_duration();
        let (start, end) = match total {
            Some(total) if range.start >= total => (total, Some(total)),
            Some(total) => {
                let end = range.end.map(|end| end.min(total));
                (range.start, end.or(Some(total)))
            }
            None => (range.start, range.end),
        };
        let duration = match end {
            Some(end) => end.saturating_sub(start),
            None => total.map_or_default(|total| total.saturating_sub(start)),
        };
        let mut slice = Self {
            inner,
            range: TrackRange { start, end },
            duration,
            remaining: None,
            lead_samples: 0,
        };
        slice.position_at(start, false)?;
        Ok(slice)
    }

    pub fn range(&self) -> TrackRange {
        self.range
    }

    pub fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    pub fn channels(&self) -> u16 {
        self.inner.channels()
    }

    pub(super) fn layout(&self) -> super::dsp::ChannelLayout {
        self.inner.layout()
    }

    pub fn source_channels(&self) -> u16 {
        self.inner.source_channels()
    }

    /// 子轨自身时长，而不是整张镜像的总时长。
    pub fn total_duration(&self) -> Option<Duration> {
        Some(self.duration)
    }

    pub fn prefill(&mut self) -> Result<()> {
        self.inner.prefill()
    }

    /// 子轨独立预载时分别建滤波器，切点两侧都读同一镜像的真实采样。
    /// 返回输出采样率下需要保留的帧区间，前后额外读到的内容不会交付播放。
    pub(crate) fn resample_window(&mut self, target: u32) -> Option<std::ops::Range<usize>> {
        let rate = self.sample_rate();
        let channels = u64::from(self.channels().max(1));
        let remaining = self.remaining?;
        if rate == 0 || target == 0 || remaining == 0 {
            return None;
        }
        let convert = |frame: u64| {
            let frames = u128::from(frame) * u128::from(target);
            usize::try_from(frames.div_ceil(u128::from(rate))).ok()
        };
        // 对两个绝对位置使用同一取整规则，避免非整数变比逐轨积累一帧偏差。
        let last = samples_in(self.range.end?, rate);
        let first = last.saturating_sub(remaining / channels);
        let start = convert(self.lead_samples / channels)?;
        let end = start.checked_add(convert(last)? - convert(first)?)?;
        let context = super::resample::SINC_LEN as u64 * channels;
        self.remaining = Some(
            remaining
                .saturating_add(self.lead_samples)
                .saturating_add(context),
        );
        self.lead_samples = 0;
        Some(start..end)
    }

    fn skip_lead(&mut self) -> bool {
        let mut discard = [0.0; 512];
        while self.lead_samples > 0 {
            let want = self.lead_samples.min(discard.len() as u64) as usize;
            let n = self.inner.read_interleaved(&mut discard[..want]);
            if n == 0 {
                return false;
            }
            self.lead_samples -= n as u64;
        }
        true
    }

    pub(super) fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        let limit = self
            .remaining
            .map_or(out.len(), |n| n.min(out.len() as u64) as usize);
        if limit == 0 || (self.lead_samples != 0 && !self.skip_lead()) {
            return 0;
        }
        let n = self.inner.read_interleaved(&mut out[..limit]);
        if let Some(remaining) = &mut self.remaining {
            *remaining -= n as u64;
        }
        n
    }

    /// `rel_time` 是相对子轨起点的位置，夹紧到 `[0, 子轨时长]`。
    pub fn seek(&mut self, rel_time: Duration) -> Result<()> {
        let clamped = rel_time.min(self.duration);
        let absolute = self.range.start.saturating_add(clamped);
        self.position_at(absolute, true)
    }

    fn position_at(&mut self, absolute: Duration, rewind: bool) -> Result<()> {
        let rate = self.inner.sample_rate();
        let first = samples_in(absolute, rate);
        // 整个 CD 帧在 44.1/48 kHz 及其倍频下都对应整数帧，切轨后相位一致。
        let lead = if self.range.end.is_some() {
            first.min(u64::from(rate.div_ceil(75)))
        } else {
            0
        };
        if rewind || first > lead {
            self.inner.seek(seek_time(first - lead, rate))?;
        }
        let channels = u64::from(self.inner.channels().max(1));
        self.lead_samples = lead * channels;
        self.remaining = self.range.end.map(|end| {
            samples_in(end, rate)
                .saturating_sub(first)
                .saturating_mul(channels)
        });
        Ok(())
    }
}

impl Iterator for SliceDecoder {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.remaining.is_some_and(|remaining| remaining == 0) {
            return None;
        }
        if self.lead_samples != 0 && !self.skip_lead() {
            return None;
        }
        let sample = self.inner.next()?;
        if let Some(remaining) = self.remaining.as_mut() {
            *remaining = remaining.saturating_sub(1);
        }
        Some(sample)
    }
}
