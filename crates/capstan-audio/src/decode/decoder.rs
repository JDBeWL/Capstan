//! Symphonia 解码器。逐样本输出交错 f32，不依赖 GPUI，也不依赖输出设备。

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use symphonia::core::audio::{Channels, GenericAudioBufferRef};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Timestamp;

use crate::error::{AudioError, Result};
use crate::net::MediaInput;

use super::dsp::{self, LfeConfig};

/// 填到容量的这个比例就停，留一定余量。
const TARGET_FILL_NUMER: usize = 80;
const TARGET_FILL_DENOM: usize = 100;
/// 单次填充允许最多解码的包数。
const MAX_PACKETS_PER_FILL: u32 = 50;
/// 剩余播放时长低于此值就触发下一次填充。
const REFILL_THRESHOLD_MS: u32 = 100;

#[derive(Debug, PartialEq, Eq, Clone)]
enum DecoderState {
    Uninitialized,
    Ready,
    EndOfStream,
    Error(String),
}

const fn buffer_samples(sample_rate: u32, channels: u16, duration_ms: u32) -> usize {
    let want = (sample_rate as u64 * duration_ms as u64 * channels as u64) / 1000;
    if want < 4096 {
        4096
    } else if want > 4_000_000 {
        4_000_000
    } else {
        want as usize
    }
}

struct AudioBuffer {
    samples: Vec<f32>,
    position: usize,
    capacity: usize,
    sample_rate: u32,
    channels: u16,
    refill_threshold_ms: u32,
}

impl AudioBuffer {
    fn new(capacity: usize, sample_rate: u32, channels: u16) -> Self {
        Self {
            samples: Vec::with_capacity(capacity),
            position: 0,
            capacity,
            sample_rate,
            channels,
            refill_threshold_ms: REFILL_THRESHOLD_MS,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.position >= self.samples.len()
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.samples.len() - self.position
    }

    #[inline]
    fn next(&mut self) -> Option<f32> {
        if self.position < self.samples.len() {
            let sample = self.samples[self.position];
            self.position += 1;
            self.compact_if_needed();
            Some(sample)
        } else {
            None
        }
    }

    fn clear(&mut self) {
        self.samples.clear();
        self.position = 0;
    }

    fn append(&mut self, incoming: &[f32]) {
        self.samples.extend_from_slice(incoming);
    }

    fn needs_refill(&self) -> bool {
        (self.remaining() as u64 * 1000)
            < (u64::from(self.sample_rate)
                * u64::from(self.channels)
                * u64::from(self.refill_threshold_ms))
    }

    /// 及时回收已经消费掉的样本，否则一首长曲下来前端数组会缓慢涨到全曲长度。
    #[inline]
    fn compact_if_needed(&mut self) {
        if self.position >= 4096 && self.position * 2 >= self.samples.len() {
            let remaining = self.samples.len() - self.position;
            self.samples.copy_within(self.position.., 0);
            self.samples.truncate(remaining);
            self.position = 0;
        }
    }
}

/// 不可 seek 流（如直播电台）在探测完魔数后，把已读前缀拼回流头，避免二次建立连接。
struct PrefixedMediaSource {
    prefix: Cursor<Vec<u8>>,
    inner: Box<dyn MediaSource>,
}

impl Read for PrefixedMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let from_prefix = self.prefix.read(buf)?;
        if from_prefix > 0 {
            return Ok(from_prefix);
        }
        self.inner.read(buf)
    }
}

impl Seek for PrefixedMediaSource {
    fn seek(&mut self, _pos: SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "stream is not seekable",
        ))
    }
}

impl MediaSource for PrefixedMediaSource {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        self.inner.byte_len()
    }
}

/// 一个音轨的 symphonia 解码器。实现 [`Iterator`]，逐样本输出交错 f32，声道数与声源一致。
pub struct SymphoniaDecoder {
    sample_rate: u32,
    total_duration: Option<Duration>,
    seekable: bool,
    state: DecoderState,
    buffer: AudioBuffer,
    scratch: Vec<f32>,
    codec_params: Option<AudioCodecParameters>,
    decoder: Option<Box<dyn symphonia::core::codecs::audio::AudioDecoder>>,
    format: Option<Box<dyn FormatReader>>,
    track_id: Option<u32>,
    current_sample: u64,
    /// `SeekMode::Accurate` 落到目标帧所在包头后，需要丢弃的前导样本数（交错后）。
    skip_samples: usize,
    source_channels: u16,
    /// 累计解出的样本数。用于区分「没有任何样本」（文件无法解码，必须报错）与「正常结束」。
    decoded_samples: u64,
}

impl SymphoniaDecoder {
    pub fn new(path: &Path) -> Result<Self> {
        Self::new_with_input(&MediaInput::local(path))
    }

    /// 从本地路径、HTTP 或 HLS 输入建立解码器。整段链路只打开媒体源一次，
    /// 探测得到的 `FormatReader` 直接留待 `initialize` 复用。
    pub fn new_with_input(input: &MediaInput) -> Result<Self> {
        Self::new_with_input_cancel(input, None)
    }

    /// 同 [`Self::new_with_input`]，额外支持在远程下载过程中检查取消。
    pub fn new_with_input_cancel(
        input: &MediaInput,
        cancel: Option<&dyn Fn() -> bool>,
    ) -> Result<Self> {
        let mut source = input.open_with_cancel(cancel)?;
        let seekable = source.is_seekable();

        // 可识别魔数的文件在格式探测前拦截。改名后的 APE、WavPack 与 Ogg-Opus
        // 会被 symphonia 当作可播放文件，实际输出满刻度噪声或全零。
        let mut head = Vec::with_capacity(capstan_core::SIGNATURE_PROBE_LEN);
        (&mut source)
            .take(capstan_core::SIGNATURE_PROBE_LEN as u64)
            .read_to_end(&mut head)
            .map_err(AudioError::FileOpen)?;
        if let Some(signature) = capstan_core::signature_of(&head) {
            return Err(AudioError::Unsupported(signature.label().to_owned()));
        }
        let media_source: Box<dyn MediaSource> = if seekable {
            source.rewind().map_err(AudioError::FileOpen)?;
            source
        } else {
            Box::new(PrefixedMediaSource {
                prefix: Cursor::new(head),
                inner: source,
            })
        };

        let mss = MediaSourceStream::new(media_source, MediaSourceStreamOptions::default());

        let mut hint = Hint::new();
        if let Some(ext) = input.extension() {
            hint.with_extension(ext);
        }

        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|err| AudioError::Probe(err.to_string()))?;

        let track = format
            .default_track(TrackType::Audio)
            .ok_or(AudioError::NoAudioTrack)?;
        let track_id = track.id;

        let params = track
            .codec_params
            .as_ref()
            .and_then(CodecParameters::audio)
            .ok_or(AudioError::MissingCodecParams)?
            .clone();

        // 报 0 的畸形采样率（`Some(0)`）按「没写」同样退默认值。0 让缓冲尺寸算成 0，除法变 inf。
        let stated_rate = params.sample_rate.filter(|rate| *rate > 0);
        let sample_rate = stated_rate.unwrap_or(44_100);
        // 声道数同样取自容器头；写 0 的畸形头退成单声道，因它会同时充当除数与帧长。
        let source_channels = (params.channels.as_ref().map_or(2, Channels::count) as u16).max(1);

        // 时长只按容器声明的采样率算。用 CD 级的 44.1kHz 推断未知采样率的流，
        // 会得到一个看似合理、实际错误的秒数。`try_from_secs_f64` 拦截的是 inf / NaN。
        let total_duration = if seekable {
            match (track.num_frames, stated_rate) {
                (Some(frames), Some(rate)) => {
                    Duration::try_from_secs_f64(frames as f64 / f64::from(rate)).ok()
                }
                _ => None,
            }
        } else {
            None
        };

        // 按声源的原始声道数解码，下混不在这里做。目标声道数由输出设备决定，
        // 是播放链路上 `ChannelConvertSource` 的事。
        let buffer_duration_ms = if sample_rate <= 48_000 { 500 } else { 400 };
        let capacity = buffer_samples(sample_rate, source_channels, buffer_duration_ms);

        Ok(Self {
            sample_rate,
            total_duration,
            seekable,
            state: DecoderState::Uninitialized,
            buffer: AudioBuffer::new(capacity, sample_rate, source_channels),
            scratch: Vec::with_capacity(4096),
            codec_params: Some(params),
            decoder: None,
            format: Some(format),
            track_id: Some(track_id),
            current_sample: 0,
            skip_samples: 0,
            source_channels,
            decoded_samples: 0,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// 解码输出的声道数，与声源一致。
    pub const fn channels(&self) -> u16 {
        self.buffer.channels
    }

    pub fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    /// 源文件的原始声道数。
    pub fn source_channels(&self) -> u16 {
        self.source_channels
    }

    /// 先解出一段数据再返回，避免起播瞬间欠载。短文件本来就装不满缓冲，不该被误判成坏文件。
    pub fn prefill(&mut self) -> Result<()> {
        if self.state == DecoderState::Uninitialized {
            self.initialize()?;
        }

        // 填充目标必须与 `fill()` 一致，否则这里永远等不到目标、只能空转到次数上限。
        let target = self.buffer.capacity * TARGET_FILL_NUMER / TARGET_FILL_DENOM;
        let mut attempts = 0;
        while self.buffer.remaining() < target
            && attempts < 200
            && self.state != DecoderState::EndOfStream
        {
            if let Err(err) = self.fill() {
                if self.state == DecoderState::EndOfStream {
                    break;
                }
                // 前几次失败先容忍，一直填不上才报错。
                if attempts > 10 && self.buffer.remaining() < self.buffer.capacity * 50 / 100 {
                    return Err(AudioError::Prefill(format!(
                        "尝试 {attempts} 次后仍填不满：{err}"
                    )));
                }
            }
            attempts += 1;
        }

        // 一个样本都没解出来说明文件无法解码，必须当错误上报。放在 `EndOfStream` 放行之前：
        // 只有外壳的文件会立即 EOF；若按正常结束处理，该曲会被判为已播完，列表循环时表现为无声快进。

        if self.decoded_samples == 0 {
            return Err(AudioError::NoAudioData);
        }

        if self.state == DecoderState::EndOfStream {
            return Ok(());
        }

        if self.buffer.remaining() < self.buffer.capacity * 50 / 100 {
            return Err(AudioError::Prefill(format!(
                "只填到 {}%",
                self.buffer.remaining() * 100 / self.buffer.capacity
            )));
        }
        Ok(())
    }

    /// 跳到指定位置。解码器还没初始化时只记录目标位置；不可 seek 流直接返回错误。
    pub fn seek(&mut self, time: Duration) -> Result<()> {
        if !self.seekable {
            return Err(AudioError::Seek("直播流不支持跳转".to_owned()));
        }
        let target_ts = (time.as_secs_f64() * f64::from(self.sample_rate)) as u64;

        if let (Some(format), Some(decoder), Some(track_id)) =
            (self.format.as_mut(), self.decoder.as_mut(), self.track_id)
        {
            let seek_to = SeekTo::Timestamp {
                ts: Timestamp::new(timestamp_of(target_ts)),
                track_id,
            };
            match format.seek(SeekMode::Accurate, seek_to) {
                Ok(seeked) => {
                    // 状态只在 symphonia 的 seek 成功后才改；失败时保持原样，调用方还能继续播。
                    self.current_sample = target_ts;
                    let overshoot = seeked
                        .required_ts
                        .get()
                        .saturating_sub(seeked.actual_ts.get());
                    self.skip_samples = overshoot as usize * usize::from(self.buffer.channels);
                    self.buffer.clear();
                    decoder.reset();
                    self.state = DecoderState::Ready;
                    Ok(())
                }
                Err(err) => Err(AudioError::Seek(format!("{err:?}"))),
            }
        } else {
            self.current_sample = target_ts;
            self.buffer.clear();
            self.state = DecoderState::Uninitialized;
            Ok(())
        }
    }

    fn initialize(&mut self) -> Result<()> {
        let (Some(format), Some(track_id), Some(params)) = (
            self.format.as_mut(),
            self.track_id,
            self.codec_params.as_ref(),
        ) else {
            return Err(AudioError::NotInitialized);
        };

        // 让编码器在头尾写入的补静音被切除，连播时曲间无缝。
        let options = AudioDecoderOptions::default().gapless(true);
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &options)
            .map_err(|err| AudioError::DecoderCreate(err.to_string()))?;

        if self.current_sample > 0 && self.seekable {
            let seek_to = SeekTo::Timestamp {
                ts: Timestamp::new(timestamp_of(self.current_sample)),
                track_id,
            };
            if let Ok(seeked) = format.seek(SeekMode::Accurate, seek_to) {
                let overshoot = seeked
                    .required_ts
                    .get()
                    .saturating_sub(seeked.actual_ts.get());
                self.skip_samples = overshoot as usize * usize::from(self.buffer.channels);
                decoder.reset();
            } else {
                self.current_sample = 0;
                self.skip_samples = 0;
            }
        }

        self.decoder = Some(decoder);
        self.state = DecoderState::Ready;
        Ok(())
    }

    fn fill(&mut self) -> Result<()> {
        if self.state == DecoderState::Uninitialized {
            self.initialize()?;
        }
        if matches!(
            self.state,
            DecoderState::Error(_) | DecoderState::EndOfStream
        ) {
            return Ok(());
        }

        // 状态是 `Ready` 却缺件时只报错，不 unwrap。
        let (Some(format), Some(decoder), Some(track_id)) =
            (self.format.as_mut(), self.decoder.as_mut(), self.track_id)
        else {
            return Err(AudioError::NotInitialized);
        };

        let target_fill = self.buffer.capacity * TARGET_FILL_NUMER / TARGET_FILL_DENOM;
        let mut decoded_packets = 0;

        while self.buffer.remaining() < target_fill && decoded_packets < MAX_PACKETS_PER_FILL {
            let packet = match format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    self.state = DecoderState::EndOfStream;
                    break;
                }
                // 码流参数变化时 symphonia 要求重建解码器。`ResetRequired` 不是失败，接着拉包。
                Err(Error::ResetRequired) => {
                    decoder.reset();
                    continue;
                }
                Err(Error::IoError(ref err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                    self.state = DecoderState::EndOfStream;
                    break;
                }
                Err(err) => {
                    let error = AudioError::ReadPacket(err.to_string());
                    self.state = DecoderState::Error(error.to_string());
                    return Err(error);
                }
            };

            if packet.track_id != track_id {
                continue;
            }

            match decoder.decode(&packet) {
                Ok(audio_buf) => {
                    self.scratch.clear();
                    let expected = self.buffer.channels;
                    Self::convert(&audio_buf, &mut self.scratch, expected);
                    self.decoded_samples += self.scratch.len() as u64;
                    if self.skip_samples > 0 {
                        let drop = self.skip_samples.min(self.scratch.len());
                        self.skip_samples -= drop;
                        if drop < self.scratch.len() {
                            self.buffer.append(&self.scratch[drop..]);
                        }
                    } else {
                        self.buffer.append(&self.scratch);
                    }
                    decoded_packets += 1;
                }
                Err(Error::IoError(ref err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                    self.state = DecoderState::EndOfStream;
                    break;
                }
                // 单个坏包跳过。
                Err(Error::DecodeError(_)) => {}
                Err(err) => {
                    let error = AudioError::Decode(err.to_string());
                    self.state = DecoderState::Error(error.to_string());
                    return Err(error);
                }
            }
        }

        Ok(())
    }

    /// 交错成 f32，不做下混，目标声道数由输出设备决定。
    /// 包的实际声道数与容器声明不一致时（中途换声道配置的流）按实际布局对齐，否则后续声道整体错位。
    fn convert(audio_buf: &GenericAudioBufferRef<'_>, out: &mut Vec<f32>, expected: u16) {
        let actual = audio_buf.spec().channels().count();
        out.reserve(audio_buf.frames() * actual);
        audio_buf.copy_to_vec_interleaved(out);

        if actual == 0 || actual == expected as usize {
            return;
        }
        Self::align_channels(out, actual, expected as usize);
    }

    /// 把已经交错好的采样从 `actual` 声道就地重排成 `expected` 声道。
    fn align_channels(samples: &mut Vec<f32>, actual: usize, expected: usize) {
        let frames = samples.len() / actual;
        // 目标声道数可能比实际多（声明 6 声道、包里只有 2 声道），先留足位置再就地重写。
        samples.resize(frames * expected.max(actual), 0.0);

        let mut aligned = vec![0.0f32; expected];
        let mut convert = |samples: &mut Vec<f32>, frame: usize| {
            {
                let source = &samples[frame * actual..(frame + 1) * actual];
                dsp::convert_frame(source, &mut aligned, None, LfeConfig::default());
            }
            let write = frame * expected;
            samples[write..write + expected].copy_from_slice(&aligned);
        };
        // 方向取决于升/降声道：
        // - 升声道（expected > actual）目标区间更长，正序会覆盖尚未读取的下一帧，必须倒序；
        // - 降声道（expected < actual）倒序时后一帧的写入落进前一帧的源区域，必须正序。
        if expected > actual {
            for frame in (0..frames).rev() {
                convert(samples, frame);
            }
        } else {
            for frame in 0..frames {
                convert(samples, frame);
            }
        }
        samples.truncate(frames * expected);
    }
}

impl Iterator for SymphoniaDecoder {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        // 填充失败但缓冲里还有样本，就先把这一批放完。
        if (self.buffer.is_empty() || self.buffer.needs_refill())
            && let Err(err) = self.fill()
            && self.buffer.is_empty()
        {
            log_error_once(&err.to_string());
            return None;
        }

        let sample = self.buffer.next();
        if sample.is_some() {
            self.current_sample += 1;
        }
        sample
    }
}

fn log_error_once(message: &str) {
    log::warn!("[capstan-audio] 解码中止：{message}");
}

/// 采样序号转 `Timestamp` 要的 `i64`。溢出时钳到上限，不 panic。
fn timestamp_of(sample: u64) -> i64 {
    i64::try_from(sample).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::{SymphoniaDecoder, buffer_samples};

    /// 容量必须夹在可用区间里。采样率直接取自文件头，坏数据可以是任意 u32。
    #[test]
    fn buffer_capacity_stays_bounded_for_absurd_header_rates() {
        assert_eq!(buffer_samples(u32::MAX, 2, 500), 4_000_000, "上限挡住 OOM");
        assert_eq!(buffer_samples(48_000, 2, 500), 48_000, "正常值不该被夹到");
        assert_eq!(buffer_samples(1, 1, 1), 4096, "再小也要留得下一格样本");
    }

    /// 声明 6 声道、包里只有 2 声道。目标比实际多，就地重写必须先扩容，
    /// 否则直接越界 panic（跑在解码线程上，会带走整个进程）。
    #[test]
    fn aligning_fewer_channels_than_declared_does_not_run_off_the_end() {
        let mut samples = vec![0.5, -0.5, 0.25, -0.25];
        SymphoniaDecoder::align_channels(&mut samples, 2, 6);

        assert_eq!(samples.len(), 12, "两帧六声道");
        assert_eq!(&samples[..2], &[0.5, -0.5], "前置两路留在原位");
        assert_eq!(&samples[6..8], &[0.25, -0.25], "第二帧不能被第一帧覆盖");
        assert!(samples[2..6].iter().all(|sample| *sample == 0.0));
        assert!(samples[8..].iter().all(|sample| *sample == 0.0));
    }

    /// 反向。声明 2 声道、包里是 6 声道，按 ITU 系数下混。
    #[test]
    fn aligning_more_channels_than_declared_downmixes() {
        let mut samples = Vec::new();
        for _ in 0..2 {
            samples.extend_from_slice(&[0.5, -0.4, 0.2, 0.9, 0.1, 0.2]);
        }
        SymphoniaDecoder::align_channels(&mut samples, 6, 2);

        let expected_left = (0.5 + 0.2 * 0.707 + 0.1 * 0.707) * 0.707;
        let expected_right = (-0.4 + 0.2 * 0.707 + 0.2 * 0.707) * 0.707;
        assert_eq!(samples.len(), 4);
        assert!(
            (samples[0] - expected_left).abs() < 1e-5,
            "L = {}",
            samples[0]
        );
        assert!(
            (samples[1] - expected_right).abs() < 1e-5,
            "R = {}",
            samples[1]
        );
        assert!((samples[2] - samples[0]).abs() < 1e-6);
        assert!((samples[3] - samples[1]).abs() < 1e-6);
    }
}
