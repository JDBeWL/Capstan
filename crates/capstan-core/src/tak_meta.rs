//! TAK（`.tak`）元数据块解析。纯 Rust、零插件、零实例化开销。
//!
//! 解码要装 `capstan-plugin-tak` 插件，但扫描不该等插件，`tBaK` 之后的元数据块链里
//! 已经有采样率、声道、位深与总样本数。这里按 `FFmpeg` `tak_parse_streaminfo` 的位序
//! 逐位读出来（55 位信息全部 `LSB-first`），再补上文件尾的 `APEv2` 标签。
//!
//! 这样即使插件尚未安装，`.tak` 专辑也能完整入库、显示分轨与时长，只是暂时置灰。

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use crate::error::{CoreError, Result};
use crate::tag_lite::{self, LiteTag};

/// 魔数。
pub const MAGIC: &[u8; 4] = b"tBaK";

/// 元数据块类型（低 7 位）。高 1 位在部分实现里表示「最后一块」，两者都不影响跳过。
mod meta_type {
    pub const END: u8 = 0;
    pub const STREAMINFO: u8 = 1;
    pub const LAST_FRAME: u8 = 7;
}

/// 采样率下限偏移（FFmpeg `TAK_SAMPLE_RATE_MIN`）。
const SAMPLE_RATE_MIN: u32 = 6000;
/// 位深下限偏移。
const BPS_MIN: u16 = 8;

/// `STREAMINFO` 里的编码参数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TakInfo {
    /// 编码类型。2 表示单声道或立体声，4 表示多声道。
    pub codec: u8,
    /// 数据格式，如整数或浮点，仅记录。
    pub data_type: u8,
    pub sample_rate: u32,
    pub channels: u16,
    pub bit_depth: u16,
    /// 每声道总样本数。
    pub total_samples: u64,
    /// 每帧样本数，来自帧时长档位。
    pub frame_samples: u32,
}

impl TakInfo {
    #[must_use]
    pub fn duration(&self) -> Option<Duration> {
        if self.sample_rate == 0 || self.total_samples == 0 {
            return None;
        }
        Some(Duration::from_secs_f64(
            self.total_samples as f64 / f64::from(self.sample_rate),
        ))
    }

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

/// LSB-first 位读取器。TAK 的 `get_bits` 就是按这个方向读的。
struct BitReader<'a> {
    bytes: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit: 0 }
    }

    fn read(&mut self, count: u32) -> Option<u64> {
        let mut value = 0u64;
        for index in 0..count {
            let bit = self.bit.checked_add(index as usize)?;
            let byte = *self.bytes.get(bit / 8)?;
            let set = (byte >> (bit % 8)) & 1;
            value |= u64::from(set) << index;
        }
        self.bit += count as usize;
        Some(value)
    }

    fn skip(&mut self, count: u32) -> Option<()> {
        self.bit = self.bit.checked_add(count as usize)?;
        (self.bit <= self.bytes.len() * 8).then_some(())
    }
}

/// 解析 `STREAMINFO` 负载（不含末尾 3 字节 CRC）。
#[must_use]
pub fn parse_streaminfo(payload: &[u8]) -> Option<TakInfo> {
    let mut reader = BitReader::new(payload);
    let codec = reader.read(6)?;
    reader.skip(4)?; // profile
    let frame_type = reader.read(4)?;
    let total_samples = reader.read(35)?;
    let data_type = reader.read(3)?;
    let sample_rate = u32::try_from(reader.read(18)?).ok()? + SAMPLE_RATE_MIN;
    let bit_depth = u16::try_from(reader.read(5)?).ok()? + BPS_MIN;
    let channels = u16::try_from(reader.read(4)?).ok()? + 1;

    // 之后的通道布局与校验位对时长没有影响，读到即可忽略。
    let frame_samples = frame_samples(sample_rate, u8::try_from(frame_type).ok()?)?;
    Some(TakInfo {
        codec: u8::try_from(codec).ok()?,
        data_type: u8::try_from(data_type).ok()?,
        sample_rate,
        channels,
        bit_depth,
        total_samples,
        frame_samples,
    })
}

/// 帧时长档位换算，与 `FFmpeg` `tak_get_nb_samples` 一致：
/// 前三档是「采样率 × 3/4/6/8 ÷ 32」，其余是固定样本数。
fn frame_samples(sample_rate: u32, frame_type: u8) -> Option<u32> {
    const QUANTS: [u32; 10] = [3, 4, 6, 8, 4096, 8192, 16384, 512, 1024, 2048];
    let quant = *QUANTS.get(usize::from(frame_type))?;
    if frame_type <= 3 {
        let samples = sample_rate.checked_mul(quant)? >> 5;
        let max = sample_rate.checked_mul(QUANTS[3])? >> 5;
        (samples > 0 && samples <= max).then_some(samples)
    } else {
        let max = sample_rate.checked_mul(QUANTS[3])? >> 5;
        (quant <= max).then_some(quant)
    }
}

/// 一次扫描读到的 TAK 信息。
#[derive(Clone, Debug)]
pub struct TakMeta {
    pub info: TakInfo,
    pub tag: LiteTag,
    pub file_bytes: u64,
    /// 音频数据的结束偏移（来自 `LAST_FRAME` 块），供插件侧定位尾部标签。
    pub data_end: Option<u64>,
}

/// 元数据块读取上限（`STREAMINFO` 与 `LAST_FRAME` 均不足百字节；其他大块直接 `seek` 跳过）。
const MAX_PARSED_BLOCK_BYTES: usize = 64 * 1024;

/// 读一份 `.tak` 的元数据（含尾部 `APEv2` 标签）。读不到 `STREAMINFO` 时返回
/// [`CoreError::Io`]（`InvalidData`）。文件开头的 `ID3v2` 标签会自动跳过。
pub fn read(path: &Path) -> Result<TakMeta> {
    let (info, file_bytes, data_end) = read_head(path)?;
    Ok(TakMeta {
        info,
        tag: tag_lite::read(path),
        file_bytes,
        data_end,
    })
}

/// 只读 `STREAMINFO`（及文件字节数、尾帧结束偏移），不读取标签。
pub fn read_head(path: &Path) -> Result<(TakInfo, u64, Option<u64>)> {
    let mut file = std::fs::File::open(path).map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let file_bytes = file.metadata().map_or(0, |meta| meta.len());

    // 跳过文件开头的 ID3v2 标签，与 `looks_like_tak` 保持一致。
    let mut probe = [0u8; 10];
    let n = file.read(&mut probe).map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let skip = tag_lite::id3v2_len(&probe[..n]).unwrap_or(0);
    file.seek(SeekFrom::Start(skip))
        .map_err(|source| CoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;

    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|source| CoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if &magic != MAGIC {
        return Err(CoreError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, "不是 TAK 文件"),
        });
    }

    let mut info: Option<TakInfo> = None;
    let mut data_end: Option<u64> = None;
    // 元数据块链正常情况下几十字节就结束；留一个上限，损坏文件不会把扫描拖死。
    for _ in 0..64 {
        let mut head = [0u8; 4];
        if file.read_exact(&mut head).is_err() {
            break;
        }
        let kind = head[0] & 0x7f;
        let size_u32 = u32::from_le_bytes([head[1], head[2], head[3], 0]);
        let size = usize::try_from(size_u32).unwrap_or(0);
        // `END` 块本身长度就是 0，必须先于 `size < 3` 判定。
        if kind == meta_type::END {
            break;
        }
        if size < 3 {
            break;
        }
        // 只把 `STREAMINFO` 与 `LAST_FRAME` 读进内存，其余大块（如 `SEEKTABLE` / `PADDING`）直接跳过。
        if matches!(kind, meta_type::STREAMINFO | meta_type::LAST_FRAME)
            && size <= MAX_PARSED_BLOCK_BYTES
        {
            let mut payload = vec![0u8; size];
            if file.read_exact(&mut payload).is_err() {
                break;
            }
            // 每个块末尾 3 字节是 CRC-24；解析只看前面的内容。
            let body = payload.get(..size - 3).unwrap_or(&[]);
            match kind {
                meta_type::STREAMINFO => info = parse_streaminfo(body),
                meta_type::LAST_FRAME => {
                    let mut reader = BitReader::new(body);
                    let pos = reader.read(40);
                    let len = reader.read(24);
                    if let (Some(pos), Some(len)) = (pos, len) {
                        data_end = Some(pos + len);
                    }
                }
                _ => {}
            }
        } else if file.seek(SeekFrom::Current(i64::from(size_u32))).is_err() {
            break;
        }
    }

    let Some(info) = info else {
        return Err(CoreError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "TAK 文件缺少 STREAMINFO 块",
            ),
        });
    };
    Ok((info, file_bytes, data_end))
}

/// 只读 `STREAMINFO`，不读取标签。扫描路径上最常用。
pub fn read_info(path: &Path) -> Result<TakInfo> {
    read_head(path).map(|(info, _, _)| info)
}

/// 文件是否看起来像 TAK，读 4 字节魔数。`ID3v2` 前缀同样跳过。
#[must_use]
pub fn looks_like_tak(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 10];
    let Ok(read) = file.read(&mut head) else {
        return false;
    };
    let skip = tag_lite::id3v2_len(&head[..read]).unwrap_or(0);
    if skip > 0 && file.seek(SeekFrom::Start(skip)).is_err() {
        return false;
    }
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).is_ok() && &magic == MAGIC
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 按 LSB-first 位序打包 `STREAMINFO`，供测试构造真实位流。
    fn pack_streaminfo(
        codec: u64,
        profile: u64,
        frame_type: u64,
        samples: u64,
        data_type: u64,
        rate: u64,
        bps: u64,
        channels: u64,
    ) -> Vec<u8> {
        // 依次 (值, 位宽)。
        let fields = [
            (codec, 6),
            (profile, 4),
            (frame_type, 4),
            (samples, 35),
            (data_type, 3),
            (rate - u64::from(SAMPLE_RATE_MIN), 18),
            (bps - u64::from(BPS_MIN), 5),
            (channels - 1, 4),
        ];
        let total_bits: usize = fields.iter().map(|(_, width)| *width as usize).sum();
        let mut bytes = vec![0u8; total_bits.div_ceil(8)];
        let mut bit = 0usize;
        for (value, width) in fields {
            for index in 0..width as usize {
                if (value >> index) & 1 == 1 {
                    bytes[bit / 8] |= 1 << (bit % 8);
                }
                bit += 1;
            }
        }
        bytes
    }

    #[test]
    fn 按ffmpeg位序解析立体声streaminfo() {
        // 44.1kHz / 16bit / 2ch / 94ms 帧（frame_type 0）。
        let payload = pack_streaminfo(2, 0, 0, 44_100, 0, 44_100, 16, 2);
        let info = parse_streaminfo(&payload).expect("应当解析成功");
        assert_eq!(info.codec, 2);
        assert_eq!(info.sample_rate, 44_100);
        assert_eq!(info.bit_depth, 16);
        assert_eq!(info.channels, 2);
        assert_eq!(info.total_samples, 44_100);
        assert_eq!(info.frame_samples, 44_100 * 3 / 32);
        assert_eq!(info.duration(), Some(Duration::from_secs(1)));
    }

    #[test]
    fn 支持24位与96k() {
        let payload = pack_streaminfo(2, 0, 3, 96_000 * 4, 0, 96_000, 24, 2);
        let info = parse_streaminfo(&payload).expect("应当解析成功");
        assert_eq!(info.bit_depth, 24);
        assert_eq!(info.sample_rate, 96_000);
        assert_eq!(info.total_samples, 384_000);
        assert_eq!(info.duration(), Some(Duration::from_secs(4)));
    }

    fn tak_block(kind: u8, body: &[u8]) -> Vec<u8> {
        let total = if kind == meta_type::END {
            0usize
        } else {
            body.len() + 3
        };
        let mut out = Vec::with_capacity(4 + total);
        out.push(kind);
        out.push((total & 0xff) as u8);
        out.push(((total >> 8) & 0xff) as u8);
        out.push(((total >> 16) & 0xff) as u8);
        if kind != meta_type::END {
            out.extend_from_slice(body);
            out.extend_from_slice(&[0u8; 3]); // CRC-24 占位
        }
        out
    }

    #[test]
    fn 跳过前导id3v2与未知块并正确终止于end块() {
        let path = std::env::temp_dir().join(format!("capstan-tak-id3-{}.tak", std::process::id()));
        let mut bytes = Vec::new();
        // 构造 16 字节 payload 的 ID3v2.3 头（总长 26 字节）
        bytes.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x10");
        bytes.extend_from_slice(&[0u8; 16]);
        // TAK 魔数 + STREAMINFO + 未知块(padding) + END(size=0)
        bytes.extend_from_slice(MAGIC);
        let streaminfo = pack_streaminfo(2, 0, 0, 44_100 * 5, 0, 44_100, 16, 2);
        bytes.extend_from_slice(&tak_block(meta_type::STREAMINFO, &streaminfo));
        bytes.extend_from_slice(&tak_block(4, &[0u8; 128]));
        bytes.extend_from_slice(&tak_block(meta_type::END, &[]));
        std::fs::write(&path, &bytes).unwrap();

        assert!(looks_like_tak(&path));
        let info = read_info(&path).expect("带 ID3v2 前缀的 TAK 应能读出 STREAMINFO");
        assert_eq!(info.sample_rate, 44_100);
        assert_eq!(info.bit_depth, 16);
        assert_eq!(info.channels, 2);
        assert_eq!(info.duration(), Some(Duration::from_secs(5)));

        let meta = read(&path).expect("read() 也应跳过 ID3v2 前缀");
        assert_eq!(meta.info, info);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 载荷过短返回none而不是panic() {
        assert!(parse_streaminfo(&[]).is_none());
        assert!(parse_streaminfo(&[0xFF]).is_none());
    }
}
