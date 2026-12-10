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

/// `duration` 对应的每声道样本数。用纳秒整数换算，避免浮点累计误差。
#[must_use]
pub fn samples_in(duration: Duration, sample_rate: u32) -> u64 {
    let nanos = duration.as_nanos();
    let samples = nanos.saturating_mul(u128::from(sample_rate)) / 1_000_000_000u128;
    u64::try_from(samples).unwrap_or(u64::MAX)
}

/// 把任一解码器裁成子轨。`remaining` 是剩余的交错样本数。
pub struct SliceDecoder {
    inner: Box<TrackDecoder>,
    range: TrackRange,
    /// 本轨实际可播时长（夹紧到容器的真实长度之后）。
    duration: Duration,
    remaining: Option<u64>,
}

impl SliceDecoder {
    /// 包一层裁剪。`start` 超出容器时长时退化为整轨静音（返回空）。
    pub fn new(mut inner: Box<TrackDecoder>, range: TrackRange) -> Result<Self> {
        let channels = u64::from(inner.source_channels().max(1));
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
            None => total
                .map(|total| total.saturating_sub(start))
                .unwrap_or_default(),
        };
        if !start.is_zero() {
            inner.seek(start)?;
        }
        let remaining = end.map(|end| {
            samples_in(end.saturating_sub(start), inner.sample_rate()).saturating_mul(channels)
        });
        Ok(Self {
            inner,
            range: TrackRange { start, end },
            duration,
            remaining,
        })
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

    /// `rel_time` 是相对子轨起点的位置，夹紧到 `[0, 子轨时长]`。
    pub fn seek(&mut self, rel_time: Duration) -> Result<()> {
        let clamped = rel_time.min(self.duration);
        let absolute = self.range.start.saturating_add(clamped);
        self.inner.seek(absolute)?;
        let channels = u64::from(self.inner.source_channels().max(1));
        self.remaining = self.range.end.map(|end| {
            let left = end.saturating_sub(absolute);
            samples_in(left, self.inner.sample_rate()).saturating_mul(channels)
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
        let sample = self.inner.next()?;
        if let Some(remaining) = self.remaining.as_mut() {
            *remaining = remaining.saturating_sub(1);
        }
        Some(sample)
    }
}
