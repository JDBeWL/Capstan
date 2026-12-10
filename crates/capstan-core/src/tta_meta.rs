//! True Audio（`.tta`）容器头解析。零插件、纯 Rust，只读 22 字节固定头。
//!
//! `TTA1` 头可能被一整块 `ID3v2` 标签顶在前面（TLMC 的抓轨工具会把封面写进去），
//! 因此定位 `TTA1` 之前必须先按 `ID3v2` 头长度跳过。解码在 `capstan-audio` 里，
//! 这里只回答「多长、几声道、多少位、多快」。

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use crate::error::{CoreError, Result};
use crate::tag_lite::{LiteTag, id3v2_len};

/// 固定头长度：`TTA1`(4) + format(2) + channels(2) + bps(2) + rate(4) + samples(4) + crc(4)。
pub const HEADER_LEN: usize = 22;

/// TTA1 流头。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TtaInfo {
    pub format: u16,
    pub channels: u16,
    pub bit_depth: u16,
    pub sample_rate: u32,
    /// 每声道总样本数。
    pub total_samples: u32,
}

impl TtaInfo {
    /// 精确时长。采样率缺失时返回 `None`，不用 44.1kHz 占位。
    #[must_use]
    pub fn duration(&self) -> Option<Duration> {
        if self.sample_rate == 0 || self.total_samples == 0 {
            return None;
        }
        Some(Duration::from_secs_f64(
            f64::from(self.total_samples) / f64::from(self.sample_rate),
        ))
    }

    /// 平均码率（kbps）。需要文件总字节数，含 `ID3v2` 与尾部标签，略高于纯音频码率。
    #[must_use]
    pub fn bitrate(&self, file_bytes: u64) -> Option<u32> {
        let seconds = self.duration()?.as_secs_f64();
        if seconds <= 0.0 {
            return None;
        }
        let kbps = (file_bytes as f64 * 8.0 / seconds / 1000.0).round();
        (kbps > 0.0 && kbps < 100_000.0).then_some(kbps as u32)
    }
}

/// 从字节解析 TTA1 固定头。`bytes` 应从 `TTA1` 魔数开始（ID3v2 已跳过）。
#[must_use]
pub fn parse_header(bytes: &[u8]) -> Option<TtaInfo> {
    if bytes.len() < HEADER_LEN || !bytes.starts_with(b"TTA1") {
        return None;
    }
    let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    let u32_at =
        |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    Some(TtaInfo {
        format: u16_at(4),
        channels: u16_at(6),
        bit_depth: u16_at(8),
        sample_rate: u32_at(10),
        total_samples: u32_at(14),
    })
}

/// 读一份 `.tta` 的流头。文件读不到时返回 [`CoreError::Io`]。
pub fn read(path: &Path) -> Result<TtaInfo> {
    let mut file = std::fs::File::open(path).map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut head = [0u8; 10];
    let read = file.read(&mut head).map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let skip = id3v2_len(&head[..read]).unwrap_or(0);
    file.seek(SeekFrom::Start(skip))
        .map_err(|source| CoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    let mut header = [0u8; HEADER_LEN];
    file.read_exact(&mut header)
        .map_err(|source| CoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    parse_header(&header).ok_or_else(|| CoreError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, "不是 TTA1 流头"),
    })
}

/// 流头 + 标签，扫描阶段一次读完。
#[derive(Clone, Debug)]
pub struct TtaMeta {
    pub info: TtaInfo,
    pub tag: LiteTag,
    pub file_bytes: u64,
    /// `TTA1` 在文件里的字节偏移（ID3v2 之后）。
    pub audio_offset: u64,
}

/// 读 `.tta` 的流头与标签，并把文件字节数带上供计算码率。
pub fn read_meta(path: &Path) -> Result<TtaMeta> {
    let info = read(path)?;
    let file_bytes = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let audio_offset = id3v2_offset(path);
    Ok(TtaMeta {
        info,
        tag: crate::tag_lite::read(path),
        file_bytes,
        audio_offset,
    })
}

/// `TTA1` 在文件中的偏移。读不到时按 0 处理。
#[must_use]
pub fn id3v2_offset(path: &Path) -> u64 {
    let Ok(mut file) = std::fs::File::open(path) else {
        return 0;
    };
    let mut head = [0u8; 10];
    let Ok(read) = file.read(&mut head) else {
        return 0;
    };
    id3v2_len(&head[..read]).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(rate: u32, samples: u32, channels: u16, bits: u16) -> Vec<u8> {
        let mut bytes = b"TTA1".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&samples.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes
    }

    #[test]
    fn 解析标准头并算出时长() {
        let info = parse_header(&header(44_100, 44_100 * 3, 2, 16)).expect("应当认出");
        assert_eq!(info.channels, 2);
        assert_eq!(info.bit_depth, 16);
        assert_eq!(info.duration(), Some(Duration::from_secs(3)));
    }

    #[test]
    fn 二十四位与高采样率() {
        let info = parse_header(&header(96_000, 96_000, 2, 24)).expect("应当认出");
        assert_eq!(info.bit_depth, 24);
        // 1 秒 192 000 字节 = 1536 kbps。
        assert_eq!(info.bitrate(192_000), Some(1536));
    }

    #[test]
    fn 非tta与短头都不认() {
        assert!(parse_header(b"TTA1").is_none());
        assert!(parse_header(b"fLaC\x00\x00\x00\x22").is_none());
    }
}
