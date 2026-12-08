//! `WavPack` 解码。symphonia 0.6 没有它的格式读取器，改用无 unsafe 实现的 `oxideav-wavpack`。
//! 音频块后挂的 `APEv2` 标签要按块链截掉，块迭代器走到标签处报 `InvalidMagic` 而不是当流结束。

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use oxideav_wavpack::{StreamIndex, decode_range};

use crate::error::{AudioError, Result};

/// 块头里 `ck_size` 的位置与长度，`wvpk` 之后紧跟 4 字节小端。
const MAGIC: &[u8; 4] = b"wvpk";
const HEADER_LEN: usize = 8;

/// `oxideav-wavpack` 解出的 `i32` 样本解释方式。
/// 浮点块（`FLOAT_DATA`）在 `i32` 槽里直接存放 IEEE-754 `f32` 位模式；
/// 整数块按容器字节宽度落在对应有符号位宽区间内。
#[derive(Clone, Copy, Debug)]
enum SampleFormat {
    Float,
    Int { scale: f32 },
}

/// 按组解码。`StreamIndex` 只走块头、不解码，播放时按成员组一组一组解。
/// 整首解进内存（24bit 5.1）是每五分钟 500MB；独占后端拿 `open` 做格式协商，全解会额外等待一秒以上。
pub struct WavPackSource {
    /// 整个文件读进来并按块链截掉尾部标签。压缩数据比解出的 PCM 小得多，
    /// 而按组跳转要能随机访问，所以留整份。跨 seek 复用同一份（见 [`load_package`]）。
    audio: Arc<Vec<u8>>,
    /// 只走块头的索引，每组的帧数、声道数、字节范围都在里面。
    index: Arc<StreamIndex>,
    /// 当前这一组解出的交错样本，整数为容器位宽值，浮点为 IEEE-754 位模式。
    frame: Vec<i32>,
    pos: usize,
    /// 下一组要从哪一帧开始解。
    next_frame: u64,
    channels: usize,
    rate: u32,
    /// 样本到 `f32` 的转换方式，由容器位宽与 `FLOAT_DATA` 标志决定。
    sample_format: SampleFormat,
}

/// 解析一次得到的整份压缩数据与索引。seek 会重建解码器，但这两样不必重读。
struct Package {
    audio: Arc<Vec<u8>>,
    index: Arc<StreamIndex>,
    rate: u32,
    channels: usize,
    sample_format: SampleFormat,
}

struct CachedPackage {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    package: Arc<Package>,
}

/// 只留一格。正常播放与拖动都在同一首上，切歌后再回来重读一次是可以接受的。
/// 最后一个音源释放时会清空这一格（见 [`WavPackSource`] 的 `Drop`），
/// 避免切走后整份压缩数据（可达数百 MiB）常驻内存。
static CACHE: OnceLock<Mutex<Option<CachedPackage>>> = OnceLock::new();

fn cache() -> MutexGuard<'static, Option<CachedPackage>> {
    CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// 读整份文件并建索引；同一路径、同一长度与修改时间时直接复用上一次的结果。
fn load_package(path: &Path) -> Result<Arc<Package>> {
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
            return Ok(Arc::clone(&cached.package));
        }
    }

    let mut file = File::open(path).map_err(AudioError::FileOpen)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|err| AudioError::ReadPacket(err.to_string()))?;

    let audio_len = trim_trailing_tag(&bytes).len();
    bytes.truncate(audio_len);
    if !bytes.starts_with(MAGIC) {
        return Err(AudioError::Decode("不是 WavPack 文件".to_owned()));
    }

    // 采样率、位宽与浮点标志在第一个音频块的块头里，只解析这一块，不解码。
    let (rate, bytes_per_sample, is_float) = {
        let block = oxideav_wavpack::first_audio_block(&bytes)
            .map_err(|err| AudioError::Decode(format!("{err:?}")))?
            .ok_or(AudioError::NoAudioData)?;
        let rate = block
            .sample_rate()
            .map_err(|err| AudioError::Decode(format!("{err:?}")))?
            .unwrap_or(44_100);
        (
            rate,
            block.header.flags.bytes_per_sample(),
            block.is_float(),
        )
    };
    if rate == 0 {
        return Err(AudioError::Decode("WavPack 文件头没给采样率".to_owned()));
    }

    let index = StreamIndex::scan(&bytes).map_err(|err| AudioError::Decode(format!("{err:?}")))?;
    let channels = index.channels();
    if channels == 0 || index.set_count() == 0 {
        return Err(AudioError::NoAudioData);
    }

    // `oxideav-wavpack` 的 `decode_range` 保留容器原生位宽：
    // - `FLOAT_DATA` 为真时，`i32` 槽位里直接是 IEEE-754 `f32` 位模式；
    // - 整数流按 `bytes_per_sample` 分别落在 8 / 16 / 24 / 32 位有符号区间内。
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

    let package = Arc::new(Package {
        audio: Arc::new(bytes),
        index: Arc::new(index),
        rate,
        channels,
        sample_format,
    });
    let mut cache = cache();
    *cache = Some(CachedPackage {
        path: path.to_path_buf(),
        len,
        modified,
        package: Arc::clone(&package),
    });
    Ok(package)
}

impl WavPackSource {
    pub fn new(path: &Path) -> Result<Self> {
        let package = load_package(path)?;
        let first_frame = package.index.first_frame();
        Ok(Self {
            audio: Arc::clone(&package.audio),
            index: Arc::clone(&package.index),
            frame: Vec::new(),
            pos: 0,
            // 游标用绝对帧号。流的首帧未必是 0，索引给出的区间端点也是绝对的。
            next_frame: first_frame,
            channels: package.channels,
            rate: package.rate,
            sample_format: package.sample_format,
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
        Arc::ptr_eq(&self.audio, &other.audio) && Arc::ptr_eq(&self.index, &other.index)
    }

    /// 整首的帧数，取自索引里的帧区间。
    fn total_frames(&self) -> u64 {
        self.index
            .end_frame()
            .saturating_sub(self.index.first_frame())
    }

    pub fn total_duration(&self) -> Option<Duration> {
        let frames = self.total_frames();
        if frames == 0 {
            return None;
        }
        Some(Duration::from_secs_f64(
            frames as f64 / f64::from(self.rate),
        ))
    }

    /// 先把第一组解出来，让「文件根本解不开」在建链阶段就暴露，而不是静默放完。
    pub fn prefill(&mut self) -> Result<()> {
        if self.frame.is_empty() && !self.pump()? {
            return Err(AudioError::NoAudioData);
        }
        Ok(())
    }

    /// 只移动游标，真正的解码留到下一次取样本，因此跳转是零成本的。
    #[allow(clippy::unnecessary_wraps)] // 签名对齐其它解码器，由 TrackDecoder 统一派发
    pub fn seek(&mut self, time: Duration) -> Result<()> {
        let offset = (time.as_secs_f64() * f64::from(self.rate)) as u64;
        let last = self.index.end_frame();
        self.next_frame = self.index.first_frame().saturating_add(offset).min(last);
        self.frame.clear();
        self.pos = 0;
        Ok(())
    }

    /// 解下一组。`false` 表示整首已经解完。
    fn pump(&mut self) -> Result<bool> {
        if self.pos < self.frame.len() {
            return Ok(true);
        }
        // 游标落在哪一组里，以及从游标到该组末尾还有多少帧。
        let (start, count) = match self.index.set_for_frame(self.next_frame) {
            Some(set) => {
                let start = self.next_frame.max(u64::from(set.first_frame));
                (start, set.end_frame().saturating_sub(start))
            }
            None => return Ok(false),
        };
        if count == 0 {
            return Ok(false);
        }

        // 多声道拆成组成员块，`decode_range` 按组输出；逐块解再拼会破坏交错顺序。
        let pcm = decode_range(self.audio.as_slice(), &self.index, start, count)
            .map_err(|err| AudioError::Decode(format!("{err:?}")))?;
        let frames = pcm.len() / self.channels;
        if frames == 0 {
            return Ok(false);
        }

        self.next_frame = start + frames as u64;
        self.frame = pcm;
        self.pos = 0;
        Ok(true)
    }
}

impl Drop for WavPackSource {
    fn drop(&mut self) {
        // 缓存只为一首歌内的 seek 复用服务。最后一个音源释放后（`self` 与缓存各持一份
        // `Arc<Vec<u8>>`，计数为 2）立即清空缓存，避免切歌后上一首的整份压缩数据常驻。
        if Arc::strong_count(&self.audio) <= 2 {
            let mut cache = cache();
            if cache
                .as_ref()
                .is_some_and(|cached| Arc::ptr_eq(&cached.package.audio, &self.audio))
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

/// 按 `ck_size` 走块链，返回只含音频块的那一段，块 = `wvpk` + 4 字节长度 + 内容。
/// 魔数不是 `wvpk` 就停。后面是 `APEv2` 标签，解码器遇到会报错而不是当流结束。
fn trim_trailing_tag(bytes: &[u8]) -> &[u8] {
    let mut offset = 0usize;
    while offset + HEADER_LEN <= bytes.len() {
        if bytes[offset..offset + 4] != *MAGIC {
            break;
        }
        let size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let next = offset
            .checked_add(HEADER_LEN)
            .and_then(|v| v.checked_add(size))
            .unwrap_or(bytes.len());
        if next > bytes.len() {
            break;
        }
        offset = next;
    }
    &bytes[..offset]
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use oxideav_wavpack::encode_stream_stereo;

    use super::{WavPackSource, trim_trailing_tag};

    /// 进程级缓存只留一格；并行测试会互相挤掉，串起来跑才能断言缓存命中。
    static CACHE_LOCK: Mutex<()> = Mutex::new(());

    fn cache_lock() -> MutexGuard<'static, ()> {
        CACHE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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

    /// 打开同一文件时复用压缩数据与索引，共享播放后端每次 seek 都会重建音源。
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
            "同一路径、同一文件状态下不该重读整份文件并重扫索引"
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

    /// 性能基准。第二次打开应只剩一次 stat，而不是再读一遍整份文件。
    #[test]
    #[ignore = "性能基准，手动运行"]
    fn a_cached_reopen_is_much_faster_than_the_first() {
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
            "WavPack 首次打开 {first:?}（读整份 {file_bytes} 字节 + 扫索引），\
             缓存命中 {second:?}（只 stat）"
        );
        assert!(
            second < first,
            "缓存命中应当快于首次读取整份文件（{second:?} vs {first:?}）"
        );
    }

    /// 造一个块，`wvpk` + 4 字节 `ck_size` + `ck_size` 字节内容。
    fn block(payload: usize) -> Vec<u8> {
        let mut bytes = b"wvpk".to_vec();
        bytes.extend_from_slice(&(payload as u32).to_le_bytes());
        bytes.extend(std::iter::repeat_n(0x11_u8, payload));
        bytes
    }

    /// 尾部挂 `APEv2` 标签是 `WavPack` 的常态，必须按块链截掉。
    /// 块迭代器走到标签处会报 `InvalidMagic` 而不是当流结束。
    #[test]
    fn a_trailing_apev2_tag_is_trimmed_off() {
        let mut bytes = block(10);
        let audio_len = bytes.len();
        bytes.extend_from_slice(b"APETAGEX");
        bytes.extend(std::iter::repeat_n(0x22_u8, 200));

        assert_eq!(trim_trailing_tag(&bytes), &bytes[..audio_len]);
    }

    #[test]
    fn every_audio_block_is_kept_in_order() {
        let first = block(8);
        let second = block(64);
        let mut bytes = first.clone();
        bytes.extend_from_slice(&second);
        let audio_len = bytes.len();
        bytes.extend_from_slice(b"APETAGEX");

        assert_eq!(trim_trailing_tag(&bytes).len(), audio_len);
    }

    /// 声明了长度却没有后续字节。这一块是残的，连同它一起截掉。
    #[test]
    fn a_truncated_block_is_not_counted() {
        let mut bytes = block(10);
        let audio_len = bytes.len();
        bytes.extend_from_slice(b"wvpk");
        bytes.extend_from_slice(&64u32.to_le_bytes());

        assert_eq!(trim_trailing_tag(&bytes), &bytes[..audio_len]);
    }

    /// 开头就不是 `wvpk`。什么都留不下，交给上层按「不是 WavPack」报错。
    #[test]
    fn a_non_wavpack_head_leaves_nothing() {
        assert!(trim_trailing_tag(b"RIFF....WAVEfmt ").is_empty());
        assert!(trim_trailing_tag(b"").is_empty());
        assert!(trim_trailing_tag(b"wvpk").is_empty(), "只有魔数、没有头");
    }

    /// `ck_size` 为 0 也是合法块，走完它应当继续处理下一块，而不是反复读取同一块。
    #[test]
    fn a_zero_length_block_does_not_loop_forever() {
        let mut bytes = block(0);
        bytes.extend_from_slice(&block(4));
        let audio_len = bytes.len();
        bytes.extend_from_slice(b"APETAGEX");

        assert_eq!(trim_trailing_tag(&bytes).len(), audio_len);
    }

    /// 8 / 16 / 24 / 32 位整数流按各自容器位宽归一化，不得把 8/24 位衰减 48 dB。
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
