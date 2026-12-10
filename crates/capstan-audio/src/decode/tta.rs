//! True Audio（`.tta`）解码。symphonia 与 lofty 都不认这个容器，改用纯 Rust 的
//! `oxideav-tta`（MIT、零 `unsafe`，与已引入的 `oxideav-wavpack` 同源）。
//!
//! 该 crate 的解码入口借整份字节缓冲（`Decoder<'a>`），因此这里把文件整体读进内存。
//! TTA 的压缩数据比解出的 PCM 小一个数量级，整轨 700 MB 的极端情形与 `WavPack`
//! 现有实现同量级；换来的是按样本区间精确解码，不必自己维护帧内游标。
//!
//! 每次 `pump` 解约 4 秒的样本：一次头 + seek table 解析摊到 4 张帧上，
//! 60 分钟整轨也只是一千次左右的轻量解析。

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::error::{AudioError, Result};

/// 一次 `pump` 解码的时长（秒）。
const CHUNK_SECONDS: u64 = 4;

/// 按区间解码的 TTA 音源。
pub struct TtaSource {
    bytes: Arc<Vec<u8>>,
    channels: usize,
    rate: u32,
    /// 样本归一化除数：`2^(bits-1)`。
    scale: f32,
    total: u64,
    /// 每声道当前样本位置。
    pos: u64,
    buffer: Vec<i32>,
    buf_pos: usize,
    /// seek table 不可信时的一次性全量兜底。
    unseekable_all: Option<Vec<i32>>,
}

impl TtaSource {
    pub fn new(path: &Path) -> Result<Self> {
        let mut file = File::open(path).map_err(AudioError::FileOpen)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|err| AudioError::ReadPacket(err.to_string()))?;
        if !looks_like_tta(&bytes) {
            return Err(AudioError::Decode("不是 TTA 文件".to_owned()));
        }
        let decoder = oxideav_tta::Decoder::new(&bytes)
            .map_err(|err| AudioError::Decode(format!("TTA 头解析失败：{err:?}")))?;
        let header = decoder.header;
        let channels = usize::from(header.channels);
        if channels == 0 || header.sample_rate == 0 {
            return Err(AudioError::NoAudioData);
        }
        let total = u64::from(header.total_samples);
        let scale = match header.bits_per_sample {
            8 => 128.0,
            16 => 32_768.0,
            24 => 8_388_608.0,
            32 => 2_147_483_648.0,
            other => {
                return Err(AudioError::Decode(format!("TTA 位深 {other} 不受支持")));
            }
        };
        Ok(Self {
            bytes: Arc::new(bytes),
            channels,
            rate: header.sample_rate,
            scale,
            total,
            pos: 0,
            buffer: Vec::new(),
            buf_pos: 0,
            unseekable_all: None,
        })
    }

    pub const fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> u16 {
        u16::try_from(self.channels).unwrap_or(u16::MAX)
    }

    pub fn source_channels(&self) -> u16 {
        self.channels()
    }

    pub fn total_duration(&self) -> Option<Duration> {
        if self.total == 0 {
            return None;
        }
        Some(Duration::from_secs_f64(
            self.total as f64 / f64::from(self.rate),
        ))
    }

    pub fn prefill(&mut self) -> Result<()> {
        if self.buffer.is_empty() && !self.pump()? {
            return Err(AudioError::NoAudioData);
        }
        Ok(())
    }

    pub fn seek(&mut self, time: Duration) -> Result<()> {
        let offset = (time.as_secs_f64() * f64::from(self.rate)) as u64;
        self.pos = offset.min(self.total);
        self.buffer.clear();
        self.buf_pos = 0;
        Ok(())
    }

    /// 解下一段。`false` 表示整轨已解完。
    fn pump(&mut self) -> Result<bool> {
        if self.buf_pos < self.buffer.len() {
            return Ok(true);
        }
        if let Some(all) = self.unseekable_all.as_ref() {
            let channels = self.channels.max(1);
            let start = usize::try_from(self.pos)
                .unwrap_or(usize::MAX)
                .saturating_mul(channels);
            if start >= all.len() {
                return Ok(false);
            }
            // 兜底路径一次只取一整段，避免把整轨再复制一遍。
            let chunk = usize::try_from(self.chunk_samples()).unwrap_or(usize::MAX);
            let end = start
                .saturating_add(chunk.saturating_mul(channels))
                .min(all.len());
            self.buffer.clear();
            self.buffer.extend_from_slice(&all[start..end]);
            self.buf_pos = 0;
            self.pos = (end / channels) as u64;
            return Ok(true);
        }
        if self.pos >= self.total {
            return Ok(false);
        }
        let end = (self.pos + self.chunk_samples()).min(self.total);
        let decoder = match oxideav_tta::Decoder::new(&self.bytes) {
            Ok(decoder) => decoder,
            Err(err) => return Err(AudioError::Decode(format!("TTA 头解析失败：{err:?}"))),
        };
        match decoder.decode_sample_range(self.pos, end) {
            Ok(pcm) => {
                self.pos = end;
                self.buffer = pcm;
                self.buf_pos = 0;
                Ok(!self.buffer.is_empty())
            }
            Err(err) => {
                // seek table CRC 损坏时随机访问不可信。仅此一种情况退到全量解码，
                // 因为再重试也只会得到同一个错误。
                log::warn!("TTA 区间解码失败，退回整轨解码：{err:?}");
                let all = decoder
                    .decode_all()
                    .map_err(|err| AudioError::Decode(format!("TTA 解码失败：{err:?}")))?;
                self.pos = 0;
                self.buffer.clear();
                self.buf_pos = 0;
                self.unseekable_all = Some(all);
                self.pump()
            }
        }
    }

    /// 每次 pump 的每声道样本数。
    fn chunk_samples(&self) -> u64 {
        u64::from(self.rate) * CHUNK_SECONDS
    }
}

impl Iterator for TtaSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        while self.buf_pos >= self.buffer.len() {
            match self.pump() {
                Ok(true) => {}
                Ok(false) => return None,
                Err(err) => {
                    log::warn!("TTA 解码中断：{err}");
                    return None;
                }
            }
        }
        let sample = self.buffer[self.buf_pos];
        self.buf_pos += 1;
        Some(sample as f32 / self.scale)
    }
}

/// 魔数判断，容忍前导 `ID3v2`。
fn looks_like_tta(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"TTA1") {
        return true;
    }
    let Some(skip) = capstan_core::tag_lite::id3v2_len(bytes.get(..10).unwrap_or(bytes)) else {
        return false;
    };
    let skip = usize::try_from(skip).unwrap_or(usize::MAX);
    bytes
        .get(skip..skip + 4)
        .is_some_and(|magic| magic == b"TTA1")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use oxideav_tta::encode;

    use super::TtaSource;

    /// 造一个 16bit 立体声 TTA1 文件。
    fn fixture(path: &std::path::Path, seconds: u32) {
        let rate = 44_100u32;
        let frames = usize::try_from(rate * seconds).expect("帧数");
        let pcm: Vec<i32> = (0..frames * 2)
            .map(|i| i32::try_from(i % 20_000).unwrap_or_default() - 10_000)
            .collect();
        let bytes = encode(&pcm, 2, 16, rate).expect("编码 TTA");
        std::fs::write(path, bytes).expect("写测试文件");
    }

    #[test]
    fn 解码出差值并为样本归一化() {
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("tone.tta");
        fixture(&path, 2);
        let mut source = TtaSource::new(&path).expect("打开");
        assert_eq!(source.sample_rate(), 44_100);
        assert_eq!(source.channels(), 2);
        assert_eq!(source.total_duration(), Some(Duration::from_secs(2)));
        let first: Vec<f32> = source.by_ref().take(2).collect();
        assert!(
            (first[0] - (-10_000.0 / 32_768.0)).abs() < 1e-6,
            "{first:?}"
        );
        // 2 秒 44.1kHz 立体声 = 176 400 个交错样本，已取走 2 个。
        assert_eq!(source.by_ref().count(), 2 * 44_100 * 2 - 2);
    }

    #[test]
    fn 跳转后从新位置继续() {
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("tone.tta");
        fixture(&path, 3);
        let mut source = TtaSource::new(&path).expect("打开");
        source.seek(Duration::from_millis(1500)).expect("seek");
        let sample = source.next().expect("跳转后应当有样本");
        // 1500ms = 每声道第 66 150 个样本，交错下标 132 300；
        // 夹具的波形是 `(i % 20000) - 10000`，132 300 % 20 000 = 12 300。
        let expected = (12_300.0 - 10_000.0) / 32_768.0;
        assert!((sample - expected).abs() < 1e-4, "实际 {sample}");
    }

    #[test]
    fn 非tta文件被拒绝() {
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("x.tta");
        std::fs::write(&path, b"fLaC\x00\x00\x00\x22").expect("写测试文件");
        assert!(TtaSource::new(&path).is_err());
    }
}
