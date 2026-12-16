//! True Audio（`.tta`）解码。symphonia 与 lofty 都不认这个容器，改用纯 Rust 的
//! `oxideav-tta`（MIT、零 `unsafe`，与 `oxideav-wavpack` 同源）。
//!
//! TTA 的帧边界由文件头的 seek table 给出，每帧自带 CRC、解码状态在帧首重置，
//! 因此任意一帧都能独立解码。打开时只读「头 + seek table」这一小段前缀，
//! 保留文件句柄，之后按帧偏移随取随读；整轨 PCM 与整份压缩数据都不常驻内存。
//!
//! 每次 `pump` 解一帧（44.1 kHz 约 1.04 秒），同步预填只解首帧，其余帧由后台解码线程补足。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use oxideav_tta::{Decoder, FrameDescriptor, StreamHeader};

use crate::error::{AudioError, Result};

/// 打开时读取前缀的初始长度。绝大多数文件的头 + seek table 远小于此值。
const PREFIX_INITIAL: u64 = 16 * 1024;
/// 前缀上限。帧数 × 4 字节的 seek table 要到这个量级需上百万帧（数百小时）。
const PREFIX_LIMIT: u64 = 8 * 1024 * 1024;

/// seek table 不可信时，兜底全量解码的每次切片时长（秒）。
const FALLBACK_CHUNK_SECONDS: u64 = 4;

/// 按帧解码的 TTA 音源。
pub struct TtaSource {
    /// 保留句柄，帧数据按偏移随取随读。
    file: File,
    header: StreamHeader,
    /// seek table 解析结果，只含帧偏移、字节长度与样本数，不持有帧数据。
    frames: Vec<FrameDescriptor>,
    /// 每帧的每声道样本数，用于把样本位置换算成帧下标。
    regular: u32,
    channels: usize,
    rate: u32,
    /// 样本归一化除数，`2^(bits-1)`。
    scale: f32,
    total: u64,
    /// 下一个要解的帧下标。
    next_frame: usize,
    /// seek 落在帧中间时，首帧要丢掉的每声道样本数。
    pending_skip: u64,
    /// 文件长度，用于校验 seek table 给出的帧边界。
    len: u64,
    /// 复用的帧字节缓冲，避免每帧重新分配。
    frame_bytes: Vec<u8>,
    /// 顺序读游标。帧地址连续时省掉一次 seek。
    read_pos: u64,
    /// 当前帧解出的交错样本。
    buffer: Vec<i32>,
    buf_pos: usize,
    /// seek table CRC 校验失败时的全量兜底。
    unseekable: Option<Unseekable>,
}

/// 无法随机访问时的整轨兜底。整轨一次全量解码，之后按样本位置切片。
struct Unseekable {
    all: Vec<i32>,
    /// 每声道当前样本位置。
    pos: u64,
}

impl TtaSource {
    pub fn new(path: &Path) -> Result<Self> {
        let mut file = File::open(path).map_err(AudioError::FileOpen)?;
        let len = file.metadata().map_err(AudioError::FileOpen)?.len();
        let (header, frames, seekable) = parse_prefix(&mut file, len)?;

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

        let mut source = Self {
            file,
            header,
            frames,
            regular: header.regular_frame_samples(),
            channels,
            rate: header.sample_rate,
            scale,
            total,
            next_frame: 0,
            pending_skip: 0,
            len,
            frame_bytes: Vec::new(),
            read_pos: 0,
            buffer: Vec::new(),
            buf_pos: 0,
            unseekable: None,
        };
        // seek table CRC 不对时偏移不可信，随机访问会解出错位数据。
        // 这类文件极少见，直接整轨解码。
        if !seekable {
            log::warn!("TTA seek table 校验失败，退回整轨解码");
            source.decode_whole_file()?;
        }
        Ok(source)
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
        let offset = super::samples_in(time, self.rate);
        let offset = offset.min(self.total);
        self.buffer.clear();
        self.buf_pos = 0;

        if let Some(unseekable) = self.unseekable.as_mut() {
            unseekable.pos = offset;
            return Ok(());
        }
        if self.frames.is_empty() || self.regular == 0 {
            self.next_frame = 0;
            self.pending_skip = 0;
            return Ok(());
        }

        // 除末帧外每帧都是 `regular` 个每声道样本，帧下标可直接除出来。
        let index = usize::try_from(offset / u64::from(self.regular))
            .unwrap_or(usize::MAX)
            .min(self.frames.len() - 1);
        let frame_start = u64::from(self.regular) * index as u64;
        self.next_frame = index;
        self.pending_skip = offset
            .saturating_sub(frame_start)
            .min(u64::from(self.frames[index].sample_count));
        Ok(())
    }

    pub(super) fn read_chunk(&mut self, out: &mut [f32]) -> Result<usize> {
        if !self.pump()? {
            return Ok(0);
        }
        let n = out.len().min(self.buffer.len() - self.buf_pos);
        capstan_audio_simd::decode::normalize_i32(
            &self.buffer[self.buf_pos..self.buf_pos + n],
            &mut out[..n],
            self.scale.recip(),
        );
        self.buf_pos += n;
        Ok(n)
    }

    /// 解下一帧。`false` 表示整轨已解完。
    fn pump(&mut self) -> Result<bool> {
        if self.buf_pos < self.buffer.len() {
            return Ok(true);
        }
        if self.unseekable.is_some() {
            return Ok(self.pump_unseekable());
        }
        if self.next_frame >= self.frames.len() {
            return Ok(false);
        }

        let descriptor = self.frames[self.next_frame];
        self.next_frame += 1;
        let disk_size = usize::try_from(descriptor.disk_size).unwrap_or(usize::MAX);
        if disk_size < 4 {
            return Err(AudioError::Decode("TTA 帧长度不足".to_owned()));
        }
        self.read_frame(descriptor.file_offset, disk_size)?;
        let pcm = oxideav_tta::decode_frame(&self.header, &descriptor, &self.frame_bytes)
            .map_err(|err| AudioError::Decode(format!("TTA 帧解码失败：{err:?}")))?;

        let channels = self.channels.max(1);
        let skip = usize::try_from(self.pending_skip)
            .unwrap_or(usize::MAX)
            .saturating_mul(channels)
            .min(pcm.len());
        self.pending_skip = 0;
        self.buffer = pcm;
        self.buf_pos = skip;
        Ok(self.buf_pos < self.buffer.len())
    }

    /// 兜底路径。整轨已经在内存里，按样本位置切一段出来。
    fn pump_unseekable(&mut self) -> bool {
        let Some(unseekable) = self.unseekable.as_mut() else {
            return false;
        };
        let channels = self.channels.max(1);
        let start = usize::try_from(unseekable.pos)
            .unwrap_or(usize::MAX)
            .saturating_mul(channels);
        if start >= unseekable.all.len() {
            return false;
        }
        // 兜底路径一次取一整段，避免把整轨再复制一遍。
        let chunk = usize::try_from(u64::from(self.rate) * FALLBACK_CHUNK_SECONDS)
            .unwrap_or(usize::MAX)
            .saturating_mul(channels);
        let end = start.saturating_add(chunk).min(unseekable.all.len());
        self.buffer.clear();
        self.buffer.extend_from_slice(&unseekable.all[start..end]);
        self.buf_pos = 0;
        unseekable.pos = (end / channels) as u64;
        true
    }

    /// 从文件读一帧的原始字节。相邻帧地址连续，顺序播放时不需要额外 seek。
    fn read_frame(&mut self, offset: u64, len: usize) -> Result<()> {
        // 块头来自 seek table，畸形值可能指向文件外。先校验再分配。
        if offset.saturating_add(len as u64) > self.len {
            return Err(AudioError::Decode("TTA 帧越出文件边界".to_owned()));
        }
        self.frame_bytes.resize(len, 0);
        if self.read_pos != offset {
            self.file
                .seek(SeekFrom::Start(offset))
                .map_err(|err| AudioError::ReadPacket(err.to_string()))?;
        }
        self.file
            .read_exact(&mut self.frame_bytes)
            .map_err(|err| AudioError::ReadPacket(err.to_string()))?;
        self.read_pos = offset.saturating_add(len as u64);
        Ok(())
    }

    /// 整轨读入并解码，供 seek table 不可信的文件使用。
    fn decode_whole_file(&mut self) -> Result<()> {
        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|err| AudioError::ReadPacket(err.to_string()))?;
        let mut bytes = Vec::new();
        self.file
            .read_to_end(&mut bytes)
            .map_err(|err| AudioError::ReadPacket(err.to_string()))?;
        if !looks_like_tta(&bytes) {
            return Err(AudioError::Decode("不是 TTA 文件".to_owned()));
        }
        let decoder = Decoder::new(&bytes)
            .map_err(|err| AudioError::Decode(format!("TTA 头解析失败：{err:?}")))?;
        let all = decoder
            .decode_all()
            .map_err(|err| AudioError::Decode(format!("TTA 解码失败：{err:?}")))?;
        self.unseekable = Some(Unseekable { all, pos: 0 });
        self.next_frame = 0;
        self.pending_skip = 0;
        self.read_pos = 0;
        self.buffer.clear();
        self.buf_pos = 0;
        Ok(())
    }
}

/// 只读文件头与 seek table 所需的前缀，解析出帧表。`oxideav-tta` 的 `Decoder` 借整份字节
/// 缓冲，但构造时只用到「头 + seek table」，帧数据留到解码时按 `FrameDescriptor` 的偏移
/// 去取；前缀不够长时按 4 倍扩张重试。
fn parse_prefix(file: &mut File, len: u64) -> Result<(StreamHeader, Vec<FrameDescriptor>, bool)> {
    let mut prefix = Vec::new();
    let mut want = PREFIX_INITIAL.min(len).max(1);
    loop {
        prefix.resize(usize::try_from(want).unwrap_or(usize::MAX), 0);
        file.seek(SeekFrom::Start(0))
            .map_err(|err| AudioError::ReadPacket(err.to_string()))?;
        file.read_exact(&mut prefix)
            .map_err(|err| AudioError::ReadPacket(err.to_string()))?;

        match Decoder::new(&prefix) {
            Ok(decoder) => {
                return Ok((
                    decoder.header,
                    decoder.frames.clone(),
                    decoder.seek_table_crc_ok,
                ));
            }
            Err(oxideav_tta::Error::Truncated) if want < len && want < PREFIX_LIMIT => {
                want = want.saturating_mul(4).min(len);
            }
            Err(err) => {
                return Err(AudioError::Decode(format!("TTA 头解析失败：{err:?}")));
            }
        }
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

    /// 按帧流式解码必须与整轨一次解码逐样本一致，帧边界不能丢或多出样本。
    #[test]
    fn 顺序解码与整轨解码逐样本一致() {
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("tone.tta");
        fixture(&path, 5);

        let bytes = std::fs::read(&path).expect("读回测试文件");
        let (_, expected) = oxideav_tta::decode(&bytes).expect("整轨解码");
        let got: Vec<f32> = TtaSource::new(&path).expect("打开").collect();
        crate::decode::track::assert_block_decode(&path, &got);
        assert_eq!(got.len(), expected.len(), "样本数必须一致");
        for (index, (&got, &want)) in got.iter().zip(expected.iter()).enumerate() {
            let want = want as f32 / 32_768.0;
            assert!(
                (got - want).abs() < 1e-6,
                "第 {index} 个样本不一致：{got} vs {want}"
            );
        }
    }

    /// 跳到帧中间要丢掉帧内前段，接着与整轨解码对上。
    #[test]
    fn 跳转落在帧中间时与整轨解码一致() {
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("tone.tta");
        fixture(&path, 5);

        let bytes = std::fs::read(&path).expect("读回测试文件");
        let (_, expected) = oxideav_tta::decode(&bytes).expect("整轨解码");

        let mut source = TtaSource::new(&path).expect("打开");
        // 帧长是 `floor(rate * 256 / 245)` = 46 080，1 秒处落在帧中间。
        let start = 44_100usize;
        source.seek(Duration::from_secs(1)).expect("seek");
        let got: Vec<f32> = source.by_ref().take(2048).collect();
        assert_eq!(got.len(), 2048);
        for (index, &got) in got.iter().enumerate() {
            let want = expected[start * 2 + index] as f32 / 32_768.0;
            assert!(
                (got - want).abs() < 1e-6,
                "第 {index} 个样本不一致：{got} vs {want}"
            );
        }
    }

    /// 前缀整块读入时 `ID3v2` 标签会让 `TTA1` 后移，帧偏移仍按文件绝对位置算。
    #[test]
    fn 带id3v2前缀的文件照样能按帧读取() {
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("tagged.tta");
        fixture(&path, 2);
        let audio = std::fs::read(&path).expect("读回测试文件");

        // ID3v2 头由 `ID3`、版本、标志与 4 字节同步安全整数长度组成。
        let tag_len = 100usize;
        let mut tagged = Vec::with_capacity(tag_len + audio.len());
        tagged.extend_from_slice(b"ID3\x04\x00\x00");
        let size = tag_len - 10;
        tagged.extend_from_slice(&[
            ((size >> 21) & 0x7f) as u8,
            ((size >> 14) & 0x7f) as u8,
            ((size >> 7) & 0x7f) as u8,
            (size & 0x7f) as u8,
        ]);
        tagged.resize(tag_len, 0);
        tagged.extend_from_slice(&audio);
        std::fs::write(&path, &tagged).expect("写带标签的文件");

        let (_, expected) = oxideav_tta::decode(&tagged).expect("整轨解码");
        let mut source = TtaSource::new(&path).expect("打开带标签的文件");
        assert_eq!(source.sample_rate(), 44_100);
        source.seek(Duration::from_millis(1000)).expect("seek");
        let got: Vec<f32> = source.by_ref().take(64).collect();
        for (index, &got) in got.iter().enumerate() {
            let want = expected[44_100 * 2 + index] as f32 / 32_768.0;
            assert!(
                (got - want).abs() < 1e-6,
                "第 {index} 个样本不一致：{got} vs {want}"
            );
        }
    }
}
