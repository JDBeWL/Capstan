//! `WavPack` 解码。symphonia 0.6 没有它的格式读取器，改用无 unsafe 实现的 `oxideav-wavpack`。
//! 音频块后挂的 `APEv2` 标签要按块链截掉，块迭代器走到标签处报 `InvalidMagic` 而不是当流结束。
//!
//! `WavPack` 没有独立的 seek table，帧位置只能从块头链里扫出来。整份压缩数据不读进内存，
//! 打开时只读第一个块组，采样率、声道数与位宽都在块头里；播放时按块组顺序读，
//! 跳转时才扫描块头建一份「块组 → 字节区间」的索引，缓存里也只留这份索引。
//! 任何时刻只持有当前块组的原始字节与解出的 PCM。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use oxideav_wavpack::{
    WavPackBlockHeader, decode_multichannel_stream,
    decode_multichannel_stream_with_correction_muted_bounded, parse_block, parse_block_header,
};

use crate::error::{AudioError, Result};

/// 块头魔数。
const MAGIC: &[u8; 4] = b"wvpk";
/// 固定块头长度。`wvpk` 与 `ck_size` 之后是 24 字节定长字段。
const HEADER_LEN: usize = 32;

/// `oxideav-wavpack` 解出的 `i32` 样本解释方式。
/// 浮点块（`FLOAT_DATA`）在 `i32` 槽里直接存放 IEEE-754 `f32` 位模式；
/// 整数块按容器字节宽度落在对应有符号位宽区间内。
#[derive(Clone, Copy, Debug)]
enum SampleFormat {
    Float,
    Int { scale: f32 },
}

/// 一个可独立解码的块组。普通单声道与立体声每块自成一组，
/// 多声道则把同一帧区间的成员块合为一组，只有整组合起来才能还原交错顺序。
#[derive(Clone, Copy, Debug)]
struct BlockSet {
    /// 组的首帧号（绝对帧号，取自块头）。
    first_frame: u64,
    /// 组覆盖的帧数。
    frames: u64,
    /// 组的声道数（成员块声道数之和）。
    channels: usize,
    /// 组在文件里的字节起点。
    byte_start: u64,
    /// 组占用的字节长度（成员块首尾相接）。
    byte_len: u64,
}

impl BlockSet {
    /// 帧号落在本组内。
    fn contains(&self, frame: u64) -> bool {
        frame >= self.first_frame && frame < self.first_frame + self.frames
    }
}

/// 在块组索引里定位某帧所在的那一组。
fn set_for_frame(sets: &[BlockSet], frame: u64) -> Option<&BlockSet> {
    let index = sets.partition_point(|set| set.first_frame <= frame);
    let set = sets.get(index.checked_sub(1)?)?;
    set.contains(frame).then_some(set)
}

/// 解析一次得到的流参数与块组索引。seek 会重建音源，但这些不必重读。
struct Package {
    hybrid: bool,
    path: PathBuf,
    rate: u32,
    channels: usize,
    sample_format: SampleFormat,
    first_frame: u64,
    total_frames: u64,
    /// 首个块组的布局。缓存命中时不必再读一遍文件。
    first_set: BlockSet,
    /// 首次需要随机访问时扫描块头链建立；顺序播放不需要它。
    sets: OnceLock<Vec<BlockSet>>,
}

impl Package {
    /// 块组索引。首次调用会扫描整条块头链，只读 32 字节块头，不碰音频负载。
    fn sets(&self) -> Result<&[BlockSet]> {
        if let Some(sets) = self.sets.get() {
            return Ok(sets);
        }
        let scanned = scan_sets(&self.path)?;
        // 并发建立时后到者写入失败即可，两者内容一致。
        let _ = self.sets.set(scanned);
        Ok(self.sets.get().map_or(&[], Vec::as_slice))
    }
}

struct CachedPackage {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    package: Arc<Package>,
}

/// 只留一格。正常播放与拖动都在同一首上，换曲后再回来重扫一次块头链是可以接受的。
/// 最后一个音源释放时清空这一格，见 [`WavPackSource`] 的 `Drop`。
static CACHE: OnceLock<Mutex<Option<CachedPackage>>> = OnceLock::new();

fn cache() -> MutexGuard<'static, Option<CachedPackage>> {
    CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn decode_error(err: &oxideav_wavpack::Error) -> AudioError {
    AudioError::Decode(format!("{err:?}"))
}

/// 顺序读取器。地址连续时省掉每次的 seek。
struct Reader {
    file: File,
    pos: u64,
}

impl Reader {
    fn new(file: File) -> Self {
        Self { file, pos: 0 }
    }

    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if self.pos != offset {
            self.file
                .seek(SeekFrom::Start(offset))
                .map_err(|err| AudioError::ReadPacket(err.to_string()))?;
        }
        self.file
            .read_exact(buf)
            .map_err(|err| AudioError::ReadPacket(err.to_string()))?;
        self.pos = offset.saturating_add(buf.len() as u64);
        Ok(())
    }
}

/// 只读一个块头。魔数不对（尾部标签）或文件不够长时返回 `None`。
fn header_at(file: &mut File, offset: u64, len: u64) -> Result<Option<(WavPackBlockHeader, u64)>> {
    if offset.saturating_add(HEADER_LEN as u64) > len {
        return Ok(None);
    }
    let mut head = [0u8; HEADER_LEN];
    file.seek(SeekFrom::Start(offset))
        .map_err(|err| AudioError::ReadPacket(err.to_string()))?;
    if file.read_exact(&mut head).is_err() {
        return Ok(None);
    }
    if &head[..4] != MAGIC {
        return Ok(None);
    }
    let (header, _) = parse_block_header(&head).map_err(|err| decode_error(&err))?;
    let byte_len = 8 + u64::from(header.ck_size);
    if offset.saturating_add(byte_len) > len {
        return Ok(None);
    }
    Ok(Some((header, byte_len)))
}

/// 走一遍块头链，把每个可解码的块组记成「帧区间 → 字节区间」。
/// 只读 32 字节块头，不读音频负载。
fn scan_sets(path: &Path) -> Result<Vec<BlockSet>> {
    let mut file = File::open(path).map_err(AudioError::FileOpen)?;
    let len = file.metadata().map_err(AudioError::FileOpen)?.len();
    let mut sets = Vec::new();
    let mut offset = 0u64;
    // 尚未闭合的块组，依次为字节起点、首帧、帧数与声道数。
    let mut open: Option<(u64, u64, u64, usize)> = None;

    while let Some((header, byte_len)) = header_at(&mut file, offset, len)? {
        if header.block_samples == 0 {
            offset = offset.saturating_add(byte_len);
            continue;
        }
        let member_channels = if header.flags.mono { 1 } else { 2 };
        if header.flags.is_first_block() {
            open = Some((
                offset,
                u64::from(header.block_index),
                u64::from(header.block_samples),
                member_channels,
            ));
        } else if let Some((_, _, _, channels)) = open.as_mut() {
            *channels += member_channels;
        } else {
            // 缺起始标记的续块按新块组的开头处理，与顺序路径一致，避免跳转整体失效。
            open = Some((
                offset,
                u64::from(header.block_index),
                u64::from(header.block_samples),
                member_channels,
            ));
        }
        if header.flags.is_final_block()
            && let Some((byte_start, first_frame, frames, channels)) = open.take()
        {
            sets.push(BlockSet {
                first_frame,
                frames,
                channels,
                byte_start,
                byte_len: offset.saturating_add(byte_len).saturating_sub(byte_start),
            });
        }
        offset = offset.saturating_add(byte_len);
    }
    Ok(sets)
}

/// 从 `offset` 起读一个完整块组（跳过元数据块），把原始字节追加进 `bytes`。
/// 走到尾部标签或文件尾时返回 `None`。
fn read_set(
    reader: &mut Reader,
    len: u64,
    mut offset: u64,
    bytes: &mut Vec<u8>,
) -> Result<Option<BlockSet>> {
    bytes.clear();
    let mut set: Option<BlockSet> = None;
    loop {
        if offset.saturating_add(HEADER_LEN as u64) > len {
            break;
        }
        let mut head = [0u8; HEADER_LEN];
        if reader.read_exact_at(offset, &mut head).is_err() {
            break;
        }
        if &head[..4] != MAGIC {
            break;
        }
        let (header, _) = parse_block_header(&head).map_err(|err| decode_error(&err))?;
        let byte_len = 8 + u64::from(header.ck_size);
        if offset.saturating_add(byte_len) > len {
            break;
        }
        if header.block_samples == 0 {
            offset = offset.saturating_add(byte_len);
            continue;
        }

        let slot = set.get_or_insert(BlockSet {
            first_frame: u64::from(header.block_index),
            frames: u64::from(header.block_samples),
            channels: 0,
            byte_start: offset,
            byte_len: 0,
        });
        slot.channels += if header.flags.mono { 1 } else { 2 };
        slot.byte_len = offset
            .saturating_add(byte_len)
            .saturating_sub(slot.byte_start);

        // 块头已经读过，负载紧接着读，顺序访问不额外 seek。
        let start = bytes.len();
        let total = start.saturating_add(usize::try_from(byte_len).unwrap_or(usize::MAX));
        bytes.resize(total, 0);
        bytes[start..start + HEADER_LEN].copy_from_slice(&head);
        reader.read_exact_at(
            offset.saturating_add(HEADER_LEN as u64),
            &mut bytes[start + HEADER_LEN..],
        )?;

        offset = offset.saturating_add(byte_len);
        if header.flags.is_final_block() {
            break;
        }
    }
    Ok(set)
}

/// 读第一个块组并解析出流参数；同一路径、同一长度与修改时间时复用上一次的结果。
fn load_package(path: &Path) -> Result<(Arc<Package>, BlockSet)> {
    let meta = std::fs::metadata(path).map_err(AudioError::FileOpen)?;
    let len = meta.len();
    let modified = meta.modified().ok();

    {
        let cache = cache();
        if let Some(cached) = cache.as_ref()
            && cached.path == path
            && cached.len == len
            && cached.modified == modified
        {
            return Ok((Arc::clone(&cached.package), cached.package.first_set));
        }
    }

    let file = File::open(path).map_err(AudioError::FileOpen)?;
    let mut reader = Reader::new(
        file.try_clone()
            .map_err(|err| AudioError::ReadPacket(err.to_string()))?,
    );
    let mut first_bytes = Vec::new();
    let first = read_set(&mut reader, len, 0, &mut first_bytes)?.ok_or(AudioError::NoAudioData)?;

    // 采样率、位宽与浮点标志在第一个音频块的块头里；自定义采样率须读 0x27 子块。
    let (rate, is_float, bytes_per_sample, total_samples, first_frame, hybrid) = {
        let (block, _) = parse_block(&first_bytes).map_err(|err| decode_error(&err))?;
        let rate = block
            .sample_rate()
            .map_err(|err| decode_error(&err))?
            .unwrap_or(44_100);
        (
            rate,
            block.is_float(),
            block.header.flags.bytes_per_sample(),
            block.header.total_samples,
            u64::from(block.header.block_index),
            block.header.flags.hybrid,
        )
    };
    if rate == 0 {
        return Err(AudioError::Decode("WavPack 文件头没给采样率".to_owned()));
    }
    let sample_format = if is_float {
        SampleFormat::Float
    } else {
        let scale = match bytes_per_sample {
            1 => 128.0,
            2 => 32_768.0,
            3 => 8_388_608.0,
            _ => 2_147_483_648.0,
        };
        SampleFormat::Int { scale }
    };

    // 总帧数取自首个块头的 `total_samples`；编码时未知的流只能扫一遍索引。
    let total_frames = if total_samples == oxideav_wavpack::TOTAL_SAMPLES_UNKNOWN {
        scan_sets(path)?
            .last()
            .map_or(0, |set| set.first_frame + set.frames)
            .saturating_sub(first_frame)
    } else {
        u64::from(total_samples).saturating_sub(first_frame)
    };

    let package = Arc::new(Package {
        hybrid,
        path: path.to_path_buf(),
        rate,
        channels: first.channels,
        sample_format,
        first_frame,
        total_frames,
        first_set: first,
        sets: OnceLock::new(),
    });
    let mut cache = cache();
    *cache = Some(CachedPackage {
        path: path.to_path_buf(),
        len,
        modified,
        package: Arc::clone(&package),
    });
    Ok((package, first))
}

/// 校正文件有独立的字节偏移。顺播只读取当前组，跳转时才建立块头索引。
struct Correction {
    path: PathBuf,
    reader: Reader,
    len: u64,
    bytes: Vec<u8>,
    cursor: u64,
    next_frame: u64,
    sets: Option<Vec<BlockSet>>,
}

impl Correction {
    fn open(path: &Path, first_frame: u64) -> Option<Self> {
        if !path.extension()?.eq_ignore_ascii_case("wv") {
            return None;
        }
        let (path, file) = ["wvc", "WVC"].into_iter().find_map(|ext| {
            let path = path.with_extension(ext);
            let file = File::open(&path).ok()?;
            Some((path, file))
        })?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        let len = meta.len();
        Some(Self {
            path,
            reader: Reader::new(file),
            len,
            bytes: Vec::new(),
            cursor: 0,
            next_frame: first_frame,
            sets: None,
        })
    }

    fn matching_bytes(&mut self, main: &BlockSet) -> Option<&[u8]> {
        let offset = if main.first_frame == self.next_frame {
            self.cursor
        } else {
            if self.sets.is_none() {
                self.sets = Some(scan_sets(&self.path).ok()?);
            }
            set_for_frame(self.sets.as_ref()?, main.first_frame)?.byte_start
        };
        let set = read_set(&mut self.reader, self.len, offset, &mut self.bytes).ok()??;
        if set.first_frame != main.first_frame
            || set.frames != main.frames
            || set.channels != main.channels
        {
            return None;
        }
        self.cursor = set.byte_start + set.byte_len;
        self.next_frame = set.first_frame + set.frames;
        Some(&self.bytes)
    }
}

/// 按块组流式解码的 `WavPack` 音源。
pub struct WavPackSource {
    package: Arc<Package>,
    correction: Option<Correction>,
    reader: Reader,
    len: u64,
    /// 当前块组的原始字节，复用。
    bytes: Vec<u8>,
    /// 当前块组解出的交错样本，整数为容器位宽值，浮点为 IEEE-754 位模式。
    frame: Vec<i32>,
    pos: usize,
    /// 下一个要输出的绝对帧号。
    next_frame: u64,
    /// 顺序游标，指向下一块组的字节起点。
    cursor: u64,
    /// 游标对应的帧号；与 `next_frame` 不等时改走索引定位。
    cursor_frame: u64,
    /// 首个块组的字节起点。
    start_offset: u64,
    channels: usize,
    rate: u32,
    sample_format: SampleFormat,
    total_frames: u64,
    first_frame: u64,
}

impl WavPackSource {
    pub fn new(path: &Path) -> Result<Self> {
        let (package, first) = load_package(path)?;
        let len = std::fs::metadata(path).map_err(AudioError::FileOpen)?.len();
        let file = File::open(path).map_err(AudioError::FileOpen)?;
        Ok(Self {
            rate: package.rate,
            channels: package.channels,
            sample_format: package.sample_format,
            total_frames: package.total_frames,
            first_frame: package.first_frame,
            correction: if package.hybrid {
                Correction::open(path, first.first_frame)
            } else {
                None
            },
            package,
            reader: Reader::new(file),
            len,
            bytes: Vec::new(),
            frame: Vec::new(),
            pos: 0,
            // 游标用绝对帧号。流的首帧未必是 0，索引给出的区间端点也是绝对的。
            next_frame: first.first_frame,
            cursor: first.byte_start,
            cursor_frame: first.first_frame,
            start_offset: first.byte_start,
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

    #[cfg(test)]
    fn shares_package_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.package, &other.package)
    }

    pub fn total_duration(&self) -> Option<Duration> {
        if self.total_frames == 0 {
            return None;
        }
        Some(Duration::from_secs_f64(
            self.total_frames as f64 / f64::from(self.rate),
        ))
    }

    /// 先解第一个块组，让文件本身不可解的情况在建链阶段暴露，而不是静默播完。
    pub fn prefill(&mut self) -> Result<()> {
        if self.frame.is_empty() && !self.pump()? {
            return Err(AudioError::NoAudioData);
        }
        Ok(())
    }

    /// 只移动游标，真正的解码留到下一次取样本。只有跳到非当前位置时才需要
    /// 扫描块头链建索引，因此顺序播放从不付这份开销。
    #[allow(clippy::unnecessary_wraps)] // 签名对齐其它解码器，由 TrackDecoder 统一派发
    pub fn seek(&mut self, time: Duration) -> Result<()> {
        let offset = super::samples_in(time, self.rate);
        let target = self
            .first_frame
            .saturating_add(offset.min(self.total_frames));
        self.frame.clear();
        self.pos = 0;
        self.next_frame = target;
        if target == self.first_frame {
            // 回到开头不必建索引。
            self.cursor = self.start_offset;
            self.cursor_frame = self.first_frame;
        } else {
            // 让下一次 pump 走索引定位。
            self.cursor_frame = u64::MAX;
        }
        Ok(())
    }

    /// 解下一个块组。`false` 表示整首已经解完。
    pub(super) fn read_chunk(&mut self, out: &mut [f32]) -> Result<usize> {
        if !self.pump()? {
            return Ok(0);
        }
        let n = out.len().min(self.frame.len() - self.pos);
        let input = &self.frame[self.pos..self.pos + n];
        match self.sample_format {
            SampleFormat::Float => {
                for (dst, &sample) in out[..n].iter_mut().zip(input) {
                    *dst = f32::from_bits(sample.cast_unsigned());
                }
            }
            SampleFormat::Int { scale } => {
                capstan_audio_simd::decode::normalize_i32(input, &mut out[..n], scale.recip());
            }
        }
        self.pos += n;
        Ok(n)
    }

    fn pump(&mut self) -> Result<bool> {
        if self.pos < self.frame.len() {
            return Ok(true);
        }
        let start = self.next_frame;
        if start >= self.first_frame.saturating_add(self.total_frames) {
            return Ok(false);
        }

        let offset = if start == self.cursor_frame {
            self.cursor
        } else {
            let located = {
                let sets = self.package.sets()?;
                set_for_frame(sets, start).map(|set| set.byte_start)
            };
            match located {
                Some(offset) => offset,
                None => return Ok(false),
            }
        };

        let Some(set) = read_set(&mut self.reader, self.len, offset, &mut self.bytes)? else {
            return Ok(false);
        };
        // 缓冲区里只有一个块组，整组解出来后按帧偏移起播，省掉一次切片拷贝。
        // 同名文件可能属于另一份录音。只有帧区间匹配且所有声道 CRC 通过才采用校正结果。
        let corrected = self.correction.as_mut().and_then(|correction| {
            let bytes = correction.matching_bytes(&set)?;
            let budget = set.frames.saturating_mul(self.channels as u64);
            let (decoded, valid) = decode_multichannel_stream_with_correction_muted_bounded(
                &self.bytes,
                bytes,
                budget,
            )
            .ok()?;
            (valid && decoded.channels == self.channels && decoded.samples.len() as u64 == budget)
                .then_some(decoded)
        });
        let decoded = match corrected {
            Some(decoded) => decoded,
            None => decode_multichannel_stream(&self.bytes).map_err(|err| decode_error(&err))?,
        };
        let channels = decoded.channels.max(1);
        let skip = usize::try_from(start.saturating_sub(set.first_frame))
            .unwrap_or(usize::MAX)
            .min(set.frames as usize);
        let pos = skip.saturating_mul(channels);
        if pos >= decoded.samples.len() {
            return Ok(false);
        }

        self.cursor = set.byte_start.saturating_add(set.byte_len);
        self.cursor_frame = set.first_frame.saturating_add(set.frames);
        self.next_frame = self.cursor_frame;
        self.frame = decoded.samples;
        self.pos = pos;
        Ok(true)
    }
}

impl Drop for WavPackSource {
    fn drop(&mut self) {
        // 缓存只用于同一曲目内的 seek 复用。最后一个音源释放后（`self` 与缓存各持一份
        // `Arc<Package>`，计数为 2）立即清空缓存，避免换曲后上一首的索引常驻。
        if Arc::strong_count(&self.package) <= 2 {
            let mut cache = cache();
            if cache
                .as_ref()
                .is_some_and(|cached| Arc::ptr_eq(&cached.package, &self.package))
            {
                *cache = None;
            }
        }
    }
}

impl Iterator for WavPackSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        while self.pos >= self.frame.len() {
            match self.pump() {
                Ok(true) => {}
                // 整首解完会得到 `false`。
                Ok(false) => return None,
                Err(err) => {
                    log::warn!("WavPack 解码中断：{err}");
                    return None;
                }
            }
        }
        let sample = self.frame[self.pos];
        self.pos += 1;
        Some(match self.sample_format {
            SampleFormat::Float => f32::from_bits(sample.cast_unsigned()),
            SampleFormat::Int { scale } => sample as f32 / scale,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use oxideav_wavpack::encode_stream_stereo;

    use super::{BlockSet, WavPackSource, set_for_frame};

    /// 进程级缓存只留一格；并行测试会互相挤掉，串起来跑才能断言缓存命中。
    static CACHE_LOCK: Mutex<()> = Mutex::new(());

    fn cache_lock() -> MutexGuard<'static, ()> {
        CACHE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn hybrid_correction_restores_pcm_and_falls_back_on_bad_crc() {
        use oxideav_wavpack::{HybridOptions, encode_stream_stereo_hybrid};
        let _guard = cache_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hybrid.wv");
        let sidecar = path.with_extension("wvc");
        let pcm: Vec<i32> = (0..88_200)
            .map(|i| ((i * 7919) % 60_001) - 30_000)
            .collect();
        let pair = encode_stream_stereo_hybrid(&pcm, 4096, 2, &HybridOptions::default()).unwrap();
        std::fs::write(&path, pair.wv).unwrap();
        let mut correction = pair.wvc.unwrap();
        let expected: Vec<_> = pcm.iter().map(|&v| v as f32 / 32768.0).collect();
        let lossy: Vec<_> = WavPackSource::new(&path).unwrap().collect();
        assert_ne!(lossy, expected);
        std::fs::write(&sidecar, &correction).unwrap();
        let mut source = WavPackSource::new(&path).unwrap();
        assert!(source.by_ref().eq(expected.iter().copied()));
        source.seek(Duration::from_millis(500)).unwrap();
        // 立体声的 0.5 秒对应一倍采样率的交错样本数。
        let start = source.sample_rate() as usize;
        assert!(
            source.by_ref().eq(expected[start..].iter().copied()),
            "seek, rate {start}"
        );
        source.seek(Duration::ZERO).unwrap();
        assert!(source.eq(expected.iter().copied()));
        correction[28] ^= 1;
        std::fs::write(&sidecar, &correction).unwrap();
        let actual: Vec<_> = WavPackSource::new(&path).unwrap().collect();
        assert_eq!(actual[..8192], lossy[..8192]);
        assert_eq!(actual[8192..], expected[8192..]);
        std::fs::write(&sidecar, b"wvpk").unwrap();
        assert!(WavPackSource::new(&path).unwrap().eq(lossy));
    }

    /// 写一个真实的 `WavPack` 文件。3 秒 44.1kHz 立体声，值域在 16 位内。
    fn fixture(path: &std::path::Path, seconds: u32) {
        let frames = 44_100 * seconds as usize;
        let pcm: Vec<i32> = (0..frames * 2)
            .map(|i| i32::try_from(i % 30_000).unwrap_or_default() - 15_000)
            .collect();
        let bytes = encode_stream_stereo(&pcm, 4096, 2).expect("编码测试 WavPack");
        std::fs::write(path, &bytes).expect("写测试文件");
    }

    /// 打开同一文件时复用流参数与索引，共享播放后端每次 seek 都会重建音源。
    #[test]
    fn reopening_the_same_file_reuses_the_scanned_package() {
        let _guard = cache_lock();
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("tone.wv");
        fixture(&path, 3);

        let first = WavPackSource::new(&path).expect("第一次打开");
        let second = WavPackSource::new(&path).expect("第二次打开");
        assert!(
            first.shares_package_with(&second),
            "同一路径、同一文件状态下不该重扫块头链"
        );
        assert_eq!(second.sample_rate(), first.sample_rate());
        assert!(second.sample_rate() > 0);
        assert_eq!(second.channels(), 2);
        assert!(second.total_duration().is_some());
    }

    /// 缓存命中后的 seek 仍要落到与新建音源完全相同的样本上。
    #[test]
    fn a_cached_source_seeks_to_the_same_sample() {
        let _guard = cache_lock();
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("tone.wv");
        fixture(&path, 3);

        let mut first = WavPackSource::new(&path).expect("第一次打开");
        let mut second = WavPackSource::new(&path).expect("第二次命中缓存");
        let target = Duration::from_millis(1500);
        first.seek(target).expect("第一次 seek");
        second.seek(target).expect("第二次 seek");

        let a: Vec<f32> = first.by_ref().take(400).collect();
        let b: Vec<f32> = second.by_ref().take(400).collect();
        assert_eq!(a, b, "缓存不能改变 seek 后的解码结果");
    }

    /// 文件变了（长度不同）就必须重读，不能拿旧索引去解新数据。
    #[test]
    fn changing_the_file_invalidates_the_cached_package() {
        let _guard = cache_lock();
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("tone.wv");
        fixture(&path, 3);
        let old = WavPackSource::new(&path).expect("第一次打开");

        fixture(&path, 2);
        let new = WavPackSource::new(&path).expect("重写后再打开");
        assert!(!old.shares_package_with(&new), "文件状态变了就不能复用");
    }

    /// 按块组流式解码必须与整轨一次解码逐样本一致。
    #[test]
    fn sequential_decode_matches_a_whole_file_decode() {
        let _guard = cache_lock();
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("tone.wv");
        fixture(&path, 3);

        let bytes = std::fs::read(&path).expect("读回测试文件");
        let expected = oxideav_wavpack::decode_stream(&bytes).expect("整轨解码");
        let got: Vec<f32> = WavPackSource::new(&path).expect("打开").collect();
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

    /// 跳到帧中间也要解出与整轨一致的样本。
    #[test]
    fn seeking_into_a_frame_matches_the_whole_file_decode() {
        let _guard = cache_lock();
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("tone.wv");
        fixture(&path, 3);

        let bytes = std::fs::read(&path).expect("读回测试文件");
        let expected = oxideav_wavpack::decode_stream(&bytes).expect("整轨解码");

        let mut source = WavPackSource::new(&path).expect("打开");
        // 跳到整轨中点，落在一个 4096 帧块的中间，必须只丢掉块内前半段。
        let rate = source.sample_rate();
        let start = expected.len() / 2 / 2;
        source
            .seek(Duration::from_secs_f64(start as f64 / f64::from(rate)))
            .expect("seek");
        let got: Vec<f32> = source.by_ref().take(1000).collect();
        for (index, &got) in got.iter().enumerate() {
            let want = expected[start * 2 + index] as f32 / 32_768.0;
            assert!(
                (got - want).abs() < 1e-6,
                "第 {index} 个样本不一致：{got} vs {want}"
            );
        }
    }

    #[test]
    fn set_lookup_finds_the_block_covering_a_frame() {
        let sets = vec![
            BlockSet {
                first_frame: 0,
                frames: 4096,
                channels: 2,
                byte_start: 0,
                byte_len: 100,
            },
            BlockSet {
                first_frame: 4096,
                frames: 4096,
                channels: 2,
                byte_start: 100,
                byte_len: 100,
            },
        ];
        assert_eq!(set_for_frame(&sets, 0).map(|set| set.byte_start), Some(0));
        assert_eq!(
            set_for_frame(&sets, 4095).map(|set| set.byte_start),
            Some(0)
        );
        assert_eq!(
            set_for_frame(&sets, 4096).map(|set| set.byte_start),
            Some(100)
        );
        assert!(set_for_frame(&sets, 8192).is_none(), "越界不该落到最后一组");
    }

    /// 性能基准。首次打开应只读第一个块组，而不是整份压缩数据。
    #[test]
    #[ignore = "性能基准，手动运行"]
    fn opening_only_reads_the_first_block_set() {
        let _guard = cache_lock();
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("long.wv");
        fixture(&path, 120);

        let file_bytes = std::fs::metadata(&path).expect("文件元数据").len();
        let first = Instant::now();
        let a = WavPackSource::new(&path).expect("第一次打开");
        let first = first.elapsed();
        let second = Instant::now();
        let b = WavPackSource::new(&path).expect("第二次打开");
        let second = second.elapsed();

        assert!(a.shares_package_with(&b));
        println!(
            "WavPack 首次打开 {first:?}（只读首块组，文件 {file_bytes} 字节），\
             缓存命中 {second:?}（只 stat）"
        );
        assert!(
            second < first,
            "缓存命中应当快于首次打开（{second:?} vs {first:?}）"
        );
    }

    /// 8、16、24、32 位整数流按各自容器位宽归一化，不得把 8 位或 24 位衰减 48 dB。
    #[test]
    fn normalizes_integer_bit_depths_to_full_scale() {
        let _guard = cache_lock();
        let dir = tempfile::tempdir().expect("建临时目录");

        let cases: &[(&str, Vec<u8>, f32)] = &[
            (
                "8bit.wv",
                encode_stream_stereo(&[64, -64, 64, -64], 64, 1).expect("编码 8-bit"),
                0.5,
            ),
            (
                "16bit.wv",
                encode_stream_stereo(&[16_384, -16_384, 16_384, -16_384], 64, 2)
                    .expect("编码 16-bit"),
                0.5,
            ),
            (
                "24bit.wv",
                encode_stream_stereo(&[4_194_304, -4_194_304, 4_194_304, -4_194_304], 64, 3)
                    .expect("编码 24-bit"),
                0.5,
            ),
            (
                "32bit.wv",
                oxideav_wavpack::encode_stream_stereo_int32(
                    &[1_073_741_824, -1_073_741_824, 1_073_741_824, -1_073_741_824],
                    64,
                    oxideav_wavpack::DecorrProfile::Normal,
                )
                .expect("编码 32-bit int"),
                0.5,
            ),
        ];

        for (name, bytes, expected) in cases {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).expect("写测试文件");
            let samples: Vec<f32> = WavPackSource::new(&path).expect("打开").collect();
            assert_eq!(samples.len(), 4, "{name} 样本数不对");
            assert!(
                (samples[0] - expected).abs() < 1e-5,
                "{name} 左声道应接近 +{expected}，实际 {}",
                samples[0]
            );
            assert!(
                (samples[1] + expected).abs() < 1e-5,
                "{name} 右声道应接近 -{expected}，实际 {}",
                samples[1]
            );
        }
    }

    /// 32-bit IEEE 浮点 `WavPack` 必须按位模式还原为 `f32`，不得当作 32 位整数除以 2^31。
    #[test]
    fn decodes_32_bit_float_streams_without_corrupting_bits() {
        let _guard = cache_lock();
        let dir = tempfile::tempdir().expect("建临时目录");
        let path = dir.path().join("float32.wv");

        let input = [0.0_f32, 0.5, -0.5, 0.25, -0.75, 1.0];
        let bytes = oxideav_wavpack::encode_stream_stereo_float(
            &input,
            64,
            oxideav_wavpack::DecorrProfile::Normal,
        )
        .expect("编码 32-bit float");
        std::fs::write(&path, &bytes).expect("写测试文件");

        let decoded: Vec<f32> = WavPackSource::new(&path).expect("打开浮点流").collect();
        assert_eq!(decoded.len(), input.len());
        for (idx, (&got, &want)) in decoded.iter().zip(input.iter()).enumerate() {
            assert!(
                (got - want).abs() < 1e-6,
                "第 {idx} 个浮点样本失真：期望 {want}，实际 {got}"
            );
        }
    }
}
