//! Symphonia 解码器。按块或逐样本输出交错 f32，不依赖 GPUI 和输出设备。

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use opus_pure::{MAX_PACKET_SAMPLES, OpusMSDecoder};
use symphonia::core::audio::{Audio, Channels, GenericAudioBufferRef};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Duration as SymphoniaDuration, Time, TimeBase, Timestamp};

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
    // 仅 position..end 可交付。其余空间已经初始化，供下一个包直接写入。
    position: usize,
    end: usize,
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
            end: 0,
            capacity,
            sample_rate,
            channels,
            refill_threshold_ms: REFILL_THRESHOLD_MS,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.position >= self.end
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.end - self.position
    }

    #[inline]
    fn next(&mut self) -> Option<f32> {
        if self.position < self.end {
            let sample = self.samples[self.position];
            self.position += 1;
            Some(sample)
        } else {
            None
        }
    }

    fn clear(&mut self) {
        self.end = 0;
        self.position = 0;
    }

    /// 只有包通过解码和裁剪后，调用方才推进 end。失败或短包不会暴露旧数据。
    fn writable(&mut self, len: usize) -> &mut [f32] {
        let next = self.end + len;
        if next > self.samples.len() {
            self.samples.resize(next, 0.0);
        }
        &mut self.samples[self.end..next]
    }

    /// 正常包直接写入交付区。布局改变时借用缓冲尾部做转换，避免再次分配。
    fn write_frames(
        &mut self,
        frames: usize,
        actual: usize,
        decode: impl FnOnce(&mut [f32]),
    ) -> usize {
        if actual == 0 {
            return 0;
        }
        let channels = usize::from(self.channels);
        let n = frames * channels;
        if actual == channels {
            decode(self.writable(n));
        } else {
            let (dst, src) = self.writable(n + frames * actual).split_at_mut(n);
            decode(src);
            dsp::convert_block(
                src,
                actual,
                dsp::ChannelLayout::from_count(actual),
                dst,
                channels,
                None,
                LfeConfig::default(),
            );
        }
        n
    }

    fn needs_refill(&self) -> bool {
        (self.remaining() as u64 * 1000)
            < (u64::from(self.sample_rate)
                * u64::from(self.channels)
                * u64::from(self.refill_threshold_ms))
    }

    /// 每次补充数据前最多搬移一次，避免在每次取样时反复压缩。
    fn compact(&mut self) {
        if self.position != 0 {
            self.samples.copy_within(self.position..self.end, 0);
            self.end -= self.position;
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

// CAF 和 Matroska 由 Symphonia 拆包，Opus 包沿用已有的纯 Rust 解码器。
enum PacketDecoder {
    Native(Box<dyn symphonia::core::codecs::audio::AudioDecoder>),
    Opus(Box<OpusMSDecoder>),
}

impl PacketDecoder {
    fn new(params: &AudioCodecParameters, channels: u16) -> Result<Self> {
        if params.codec != CODEC_ID_OPUS {
            let options = AudioDecoderOptions::default().gapless(true);
            return symphonia::default::get_codecs()
                .make_audio_decoder(params, &options)
                .map(Self::Native)
                .map_err(|err| AudioError::DecoderCreate(err.to_string()));
        }
        let (family, gain) = match params.extra_data.as_deref() {
            Some(h) if h.starts_with(b"OpusHead") => {
                if h.len() < 19 || u16::from(h[9]) != channels {
                    return Err(AudioError::DecoderCreate("无效的 OpusHead".into()));
                }
                (h[18], i16::from_le_bytes([h[16], h[17]]))
            }
            _ => (0, 0),
        };
        let mut opus = OpusMSDecoder::new(48_000, usize::from(channels), family)
            .map_err(|err| AudioError::DecoderCreate(format!("{err:?}")))?;
        if family != 0
            && let Some(head) = params.extra_data.as_deref()
        {
            let layout = opus.layout();
            if head.get(19).copied().map(usize::from) != Some(layout.nb_streams)
                || head.get(20).copied().map(usize::from) != Some(layout.nb_coupled_streams)
                || head.get(21..21 + usize::from(channels)) != Some(layout.mapping.as_slice())
            {
                return Err(AudioError::Unsupported("非标准 Opus 声道映射".into()));
            }
        }
        for stream in opus.streams_mut() {
            stream.gain_q8 = i32::from(gain);
        }
        Ok(Self::Opus(Box::new(opus)))
    }

    fn reset(&mut self) {
        match self {
            Self::Native(decoder) => decoder.reset(),
            Self::Opus(opus) => {
                let _ = opus.reset_state();
            }
        }
    }

    fn decode(
        &mut self,
        packet: &symphonia::core::packet::Packet,
        buffer: &mut AudioBuffer,
    ) -> std::result::Result<usize, Error> {
        let channels = usize::from(buffer.channels);
        match self {
            Self::Native(decoder) => {
                let audio = decoder.decode(packet)?;
                let actual = audio.spec().channels().count();
                Ok(buffer.write_frames(audio.frames(), actual, |dst| {
                    copy_interleaved(&audio, dst, actual);
                }))
            }
            Self::Opus(opus) => {
                let dst = buffer.writable(MAX_PACKET_SAMPLES * channels);
                let frames = opus
                    .decode(&packet.data, MAX_PACKET_SAMPLES, dst)
                    .map_err(|_| Error::DecodeError("invalid Opus packet"))?;
                let n = frames * channels;
                super::opus::reorder_to_wav_order(&mut dst[..n], channels);
                Ok(n)
            }
        }
    }
}

fn copy_interleaved(audio: &GenericAudioBufferRef<'_>, dst: &mut [f32], channels: usize) {
    use capstan_audio_simd::decode::{stereo_f32, stereo_i16, stereo_i32};
    if channels == 2 {
        match audio {
            GenericAudioBufferRef::S32(a) => {
                if let (Some(l), Some(r)) = (a.plane(0), a.plane(1)) {
                    return stereo_i32(l, r, dst);
                }
            }
            GenericAudioBufferRef::S16(a) => {
                if let (Some(l), Some(r)) = (a.plane(0), a.plane(1)) {
                    return stereo_i16(l, r, dst);
                }
            }
            GenericAudioBufferRef::F32(a) => {
                if let (Some(l), Some(r)) = (a.plane(0), a.plane(1)) {
                    return stereo_f32(l, r, dst);
                }
            }
            _ => {}
        }
    }
    audio.copy_to_slice_interleaved(dst);
}

/// 一个音轨的 symphonia 解码器。实现 [`Iterator`]，逐样本输出交错 f32，声道数与声源一致。
pub struct SymphoniaDecoder {
    sample_rate: u32,
    time_base: Option<TimeBase>,
    total_duration: Option<Duration>,
    seekable: bool,
    state: DecoderState,
    buffer: AudioBuffer,
    codec_params: Option<AudioCodecParameters>,
    decoder: Option<PacketDecoder>,
    format: Option<Box<dyn FormatReader>>,
    track_id: Option<u32>,
    /// 解码器初始化前收到的跳转目标，留待 `initialize` 执行 `SeekTo::Time`。
    pending_seek: Option<Duration>,
    // CAF 变长包和 EBML 读取器在 EOF 后不能直接 seek，需要重开本地文件。
    reopen_at_eof: Option<std::path::PathBuf>,
    // CAF 的有效帧数不含开头的预滚和末包填充。
    opus_end: Option<u64>,
    last_opus_packet: Option<(Box<[u8]>, usize)>,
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
        Self::new_with_input_hooks(input, cancel, None)
    }

    /// 同 [`Self::new_with_input_cancel`]，额外支持上报远程下载缓冲比例。
    pub fn new_with_input_hooks(
        input: &MediaInput,
        cancel: Option<&dyn Fn() -> bool>,
        on_progress: Option<&dyn Fn(f32)>,
    ) -> Result<Self> {
        let source = input.open_with_hooks(cancel, on_progress)?;
        Self::new_with_opened_source(input, source)
    }

    pub(crate) fn new_with_opened_source(
        input: &MediaInput,
        mut source: Box<dyn MediaSource>,
    ) -> Result<Self> {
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
        let caf = head.starts_with(b"caff");
        let reopen_at_eof = match input {
            MediaInput::Local(path) | MediaInput::LocalSlice { path, .. }
                if caf || head.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) =>
            {
                Some(path.clone())
            }
            _ => None,
        };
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
        let opus = params.codec == CODEC_ID_OPUS;
        let stated_rate = if opus {
            Some(48_000)
        } else {
            params.sample_rate.filter(|rate| *rate > 0)
        };
        let delay = if opus {
            params
                .extra_data
                .as_deref()
                .filter(|h| h.starts_with(b"OpusHead") && h.len() >= 19)
                .map_or(track.delay.unwrap_or(0), |h| {
                    u32::from(u16::from_le_bytes([h[10], h[11]]))
                })
        } else {
            0
        };
        let sample_rate = stated_rate.unwrap_or(44_100);
        // 声道数同样取自容器头；写 0 的畸形头退成单声道，因它会同时充当除数与帧长。
        let source_channels = (params.channels.as_ref().map_or(2, Channels::count) as u16).max(1);

        let time_base = track.time_base;
        // 优先用容器声明的帧数与采样率；若容器未提供 `num_frames`（如部分 Matroska / MPEG-TS），
        // 再按 `track.duration` 与轨道 `time_base` 折算真实时长。
        let total_duration = if seekable {
            compute_total_duration(track.num_frames, stated_rate, track.duration, time_base)
                .or_else(|| {
                    let media = format.media_info();
                    compute_total_duration(None, None, media.duration, media.time_base)
                })
        } else {
            None
        };

        // 按声源的原始声道数解码，下混不在这里做。目标声道数由输出设备决定，
        // 是播放链路上 `ChannelConvertSource` 的事。
        let buffer_duration_ms = if sample_rate <= 48_000 { 500 } else { 400 };
        let capacity = buffer_samples(sample_rate, source_channels, buffer_duration_ms);

        Ok(Self {
            sample_rate,
            time_base,
            total_duration,
            seekable,
            state: DecoderState::Uninitialized,
            buffer: AudioBuffer::new(capacity, sample_rate, source_channels),
            codec_params: Some(params),
            decoder: None,

            track_id: Some(track_id),
            pending_seek: None,
            reopen_at_eof,
            last_opus_packet: None,
            opus_end: if caf && opus { track.num_frames } else { None },
            skip_samples: delay as usize * usize::from(source_channels),
            source_channels,
            decoded_samples: 0,
            format: Some(format),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// 解码输出的声道数，与声源一致。
    pub const fn channels(&self) -> u16 {
        self.buffer.channels
    }

    pub(super) fn layout(&self) -> dsp::ChannelLayout {
        use symphonia::core::audio::Position;
        if self.channels() == 3
            && let Some(params) = &self.codec_params
        {
            let center = matches!(
                &params.channels,
                Some(Channels::Positioned(mask)) if mask.contains(Position::FRONT_CENTER)
            );
            if params.codec == CODEC_ID_OPUS || center {
                return dsp::ChannelLayout::Surround30;
            }
        }
        dsp::ChannelLayout::from_count(usize::from(self.channels()))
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

        if self.state == DecoderState::EndOfStream
            && let Some(path) = &self.reopen_at_eof
        {
            let mut fresh = Self::new(path)?;
            fresh.initialize()?;
            if !time.is_zero() {
                fresh.seek(time)?;
            }
            *self = fresh;
            return Ok(());
        }

        if let (Some(format), Some(decoder), Some(track_id)) =
            (self.format.as_mut(), self.decoder.as_mut(), self.track_id)
        {
            // 使用 `SeekTo::Time` 让容器层自行按轨道 `time_base` 换算时间戳，
            // 避免 Matroska（1/1000）或 MPEG-TS（1/90000）把样本帧号误当容器 tick。
            let seek_to = SeekTo::Time {
                time: symphonia_time(time),
                track_id: Some(track_id),
            };
            match format.seek(SeekMode::Accurate, seek_to) {
                Ok(seeked) => {
                    // 状态只在 symphonia 的 seek 成功后才改；失败时保持原样，调用方还能继续播。
                    self.pending_seek = None;
                    self.skip_samples = overshoot_samples(
                        seeked.required_ts,
                        seeked.actual_ts,
                        self.time_base,
                        self.sample_rate,
                        self.buffer.channels,
                    );
                    self.buffer.clear();
                    self.last_opus_packet = None;
                    decoder.reset();
                    self.state = DecoderState::Ready;
                    Ok(())
                }
                Err(err) => Err(AudioError::Seek(format!("{err:?}"))),
            }
        } else {
            self.pending_seek = Some(time);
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

        let mut decoder = PacketDecoder::new(params, self.buffer.channels)?;

        // 失败时保留目标，避免重试 prefill 或 next 时悄悄从头播放。
        if let Some(target) = self.pending_seek
            && !target.is_zero()
            && self.seekable
        {
            let seek_to = SeekTo::Time {
                time: symphonia_time(target),
                track_id: Some(track_id),
            };
            let seeked = format
                .seek(SeekMode::Accurate, seek_to)
                .map_err(|err| AudioError::Seek(format!("{err:?}")))?;
            self.skip_samples = overshoot_samples(
                seeked.required_ts,
                seeked.actual_ts,
                self.time_base,
                self.sample_rate,
                self.buffer.channels,
            );
            decoder.reset();
        }

        self.pending_seek = None;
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
        self.buffer.compact();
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

            match decoder.decode(&packet, &mut self.buffer) {
                Ok(mut n) => {
                    if let Some(end) = self.opus_end {
                        let frames = end.saturating_add_signed(packet.pts.get().saturating_neg());
                        n = n.min(
                            usize::try_from(frames)
                                .unwrap_or(usize::MAX)
                                .saturating_mul(usize::from(self.buffer.channels)),
                        );
                    }
                    self.decoded_samples += n as u64;
                    let skip = self.skip_samples.min(n);
                    self.skip_samples -= skip;
                    // 跳转会清空缓冲，跳过前导样本只需移动读指针。
                    debug_assert!(skip == 0 || self.buffer.is_empty());
                    self.buffer.end += n;
                    self.buffer.position += skip;
                    if self.buffer.is_empty() {
                        self.buffer.clear();
                    }
                    if matches!(decoder, PacketDecoder::Opus(_))
                        && self.opus_end.is_none()
                        && self.reopen_at_eof.is_some()
                    {
                        self.last_opus_packet = Some((packet.data, n - skip));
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

        if self.state == DecoderState::EndOfStream
            && let Some((packet, samples)) = self.last_opus_packet.take()
            && let Some(path) = &self.reopen_at_eof
            && let Some(frames) = super::matroska::opus_padding(path, track_id, &packet)
        {
            let trim = (frames * usize::from(self.buffer.channels))
                .min(samples)
                .min(self.buffer.remaining());
            self.buffer.end -= trim;
        }
        Ok(())
    }

    fn ensure_buffered(&mut self) {
        // 填充失败但缓冲里还有样本，就先把这一批放完。
        if (self.buffer.is_empty()
            || self.buffer.needs_refill()
            || self
                .last_opus_packet
                .as_ref()
                .is_some_and(|(_, n)| self.buffer.remaining() <= *n))
            && let Err(err) = self.fill()
            && self.buffer.is_empty()
        {
            log_error_once(&err.to_string());
        }
    }

    pub(super) fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        self.ensure_buffered();
        let buf = &mut self.buffer;
        // Matroska 只有读到 EOF 才能确定末包填充，块读取不能提前送出末包。
        let keep = if self.state == DecoderState::Ready {
            self.last_opus_packet.as_ref().map_or(0, |(_, n)| *n)
        } else {
            0
        };
        let count = buf.remaining().saturating_sub(keep).min(out.len());
        out[..count].copy_from_slice(&buf.samples[buf.position..buf.position + count]);
        buf.position += count;
        count
    }
}

impl Iterator for SymphoniaDecoder {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        self.ensure_buffered();
        self.buffer.next()
    }
}

fn log_error_once(message: &str) {
    log::warn!("[capstan-audio] 解码中止：{message}");
}

fn compute_total_duration(
    num_frames: Option<u64>,
    stated_rate: Option<u32>,
    track_duration: Option<SymphoniaDuration>,
    time_base: Option<TimeBase>,
) -> Option<Duration> {
    if let (Some(frames), Some(rate)) = (num_frames, stated_rate) {
        return Duration::try_from_secs_f64(frames as f64 / f64::from(rate)).ok();
    }
    let (Some(dur), Some(tb)) = (track_duration, time_base) else {
        return None;
    };
    let time = tb.calc_duration(dur)?;
    let (secs, nanos) = time.parts();
    u64::try_from(secs)
        .ok()
        .map(|secs| Duration::new(secs, nanos))
}

fn symphonia_time(duration: Duration) -> Time {
    let secs = i64::try_from(duration.as_secs()).unwrap_or(i64::MAX);
    Time::try_new(secs, duration.subsec_nanos()).unwrap_or(Time::MAX)
}

/// 将 `SeekedTo` 返回的 `required_ts - actual_ts`（按容器 `time_base` 计）换算成需要跳过的交错样本数。
fn overshoot_samples(
    required_ts: Timestamp,
    actual_ts: Timestamp,
    time_base: Option<TimeBase>,
    sample_rate: u32,
    channels: u16,
) -> usize {
    let delta = required_ts.get().saturating_sub(actual_ts.get());
    if delta <= 0 {
        return 0;
    }
    let ticks = u128::from(delta.cast_unsigned());
    let frames = match time_base {
        Some(tb) => {
            let numer = u128::from(tb.numer.get());
            let denom = u128::from(tb.denom.get());
            let rate = u128::from(sample_rate);
            // 用有理数精确四舍五入，即 `(ticks * numer * rate + denom / 2) / denom`。
            // 当 `time_base == 1/sample_rate` 时恒等于 `ticks`，零精度损失。
            ticks
                .saturating_mul(numer)
                .saturating_mul(rate)
                .saturating_add(denom / 2)
                / denom
        }
        None => ticks,
    };
    usize::try_from(frames)
        .unwrap_or(usize::MAX)
        .saturating_mul(usize::from(channels))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use symphonia::core::units::{Duration as SymphoniaDuration, TimeBase, Timestamp};

    use super::{
        SymphoniaDecoder, buffer_samples, compute_total_duration, overshoot_samples, symphonia_time,
    };

    #[test]
    fn packet_opus_maps_the_center_to_the_same_slot_as_ogg() {
        use opus_pure::{Application, MAX_PACKET_SAMPLES, OpusMSDecoder, OpusMSEncoder};
        use symphonia::core::packet::Packet;
        let mut encoder = OpusMSEncoder::new(48_000, 6, 1, Application::Audio).unwrap();
        let mut decoder =
            super::PacketDecoder::Opus(Box::new(OpusMSDecoder::new(48_000, 6, 1).unwrap()));
        let mut pcm = vec![0.0; 960 * 6];
        for (i, frame) in pcm.as_chunks_mut::<6>().0.iter_mut().enumerate() {
            frame[1] = (i as f32 * 0.1).sin() * 0.4;
        }
        let mut data = vec![0; MAX_PACKET_SAMPLES];
        let len = encoder.encode(&pcm, 960, &mut data).unwrap();
        data.truncate(len);
        let packet = Packet::new(1, Timestamp::new(0), SymphoniaDuration::new(960), data);
        let mut buffer = super::AudioBuffer::new(0, 48_000, 6);
        let n = decoder.decode(&packet, &mut buffer).unwrap();
        let pcm = &buffer.samples[..n];
        assert!(
            pcm.as_chunks::<6>()
                .0
                .iter()
                .any(|frame| frame[2].abs() > 0.1)
        );
        assert!(
            pcm.as_chunks::<6>()
                .0
                .iter()
                .all(|frame| frame[1].abs() < 0.01)
        );
    }

    #[test]
    fn caf_opus_trims_priming_and_padding_and_seeks_after_eof() {
        use opus_pure::{CafOpusWriter, OpusHead};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("silence.caf");
        let head = OpusHead::new(2, 48_000).unwrap();
        let delay = u64::from(head.pre_skip);
        let mut writer = CafOpusWriter::new(std::fs::File::create(&path).unwrap(), head).unwrap();
        // 标准 20 ms Opus 静音包，末包只取 600 帧。
        for _ in 0..60 {
            writer.write_packet(&[0xf8, 0xff, 0xfe]).unwrap();
        }
        writer
            .write_packet_with_duration(&[0xf8, 0xff, 0xfe], 600)
            .unwrap();
        drop(writer.finish().unwrap());
        let mut decoder = SymphoniaDecoder::new(&path).unwrap();
        decoder.prefill().unwrap();
        let frames = 60 * 960 + 600 - delay;
        assert_eq!(decoder.by_ref().count() as u64, frames * 2);
        decoder.seek(Duration::from_secs(1)).unwrap();
        assert_eq!(decoder.count() as u64, (frames - 48_000) * 2);
    }

    /// 容量必须夹在可用区间里。采样率直接取自文件头，坏数据可以是任意 u32。
    #[test]
    fn buffer_capacity_stays_bounded_for_absurd_header_rates() {
        assert_eq!(buffer_samples(u32::MAX, 2, 500), 4_000_000, "上限挡住 OOM");
        assert_eq!(buffer_samples(48_000, 2, 500), 48_000, "正常值不该被夹到");
        assert_eq!(buffer_samples(1, 1, 1), 4096, "再小也要留得下一格样本");
    }

    /// 声明 6 声道，两个实际立体声帧都应完整地保留在前置通道。
    #[test]
    fn aligning_fewer_channels_than_declared_does_not_run_off_the_end() {
        let mut buffer = super::AudioBuffer::new(0, 48_000, 6);
        let n = buffer.write_frames(2, 2, |src| {
            src.copy_from_slice(&[0.5, -0.5, 0.25, -0.25]);
        });
        let samples = &buffer.samples[..n];

        assert_eq!(samples.len(), 12, "两帧六声道");
        assert_eq!(&samples[..2], &[0.5, -0.5], "前置两路留在原位");
        assert_eq!(&samples[6..8], &[0.25, -0.25], "第二帧不能被第一帧覆盖");
        assert!(samples[2..6].iter().all(|sample| *sample == 0.0));
        assert!(samples[8..].iter().all(|sample| *sample == 0.0));
    }

    /// 反向。声明 2 声道、包里是 6 声道，按 ITU 系数下混。
    #[test]
    fn aligning_more_channels_than_declared_downmixes() {
        let mut buffer = super::AudioBuffer::new(0, 48_000, 2);
        let n = buffer.write_frames(2, 6, |src| {
            src.as_chunks_mut::<6>()
                .0
                .fill([0.5, -0.4, 0.2, 0.9, 0.1, 0.2]);
        });
        let samples = &buffer.samples[..n];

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

    #[test]
    fn overshoot_converts_container_timebase_ticks_to_interleaved_samples() {
        // 采样率时基（FLAC 与 WAV）为 1 tick = 1 帧，精确保持原值。
        let sample_tb = TimeBase::try_from_recip(44_100).expect("44.1kHz 时基");
        assert_eq!(
            overshoot_samples(
                Timestamp::new(1_250),
                Timestamp::new(1_000),
                Some(sample_tb),
                44_100,
                2
            ),
            500
        );

        // Matroska 与 WebM（1/1000）中，10 ticks = 10 ms = 480 帧 @48kHz = 960 交错样本。
        let mka_tb = TimeBase::try_from_recip(1_000).expect("1ms 时基");
        assert_eq!(
            overshoot_samples(
                Timestamp::new(10_010),
                Timestamp::new(10_000),
                Some(mka_tb),
                48_000,
                2
            ),
            960
        );

        // MPEG-TS 与 HLS（1/90000）中，900 ticks = 10 ms = 480 帧 @48kHz = 960 交错样本。
        let ts_tb = TimeBase::try_from_recip(90_000).expect("90kHz 时基");
        assert_eq!(
            overshoot_samples(
                Timestamp::new(900_900),
                Timestamp::new(900_000),
                Some(ts_tb),
                48_000,
                2
            ),
            960
        );

        // 实际落点不早于目标时不跳过样本。
        assert_eq!(
            overshoot_samples(
                Timestamp::new(500),
                Timestamp::new(600),
                Some(mka_tb),
                48_000,
                2
            ),
            0
        );
    }

    #[test]
    fn total_duration_falls_back_to_container_duration_and_timebase() {
        let mka_tb = TimeBase::try_from_recip(1_000).expect("1ms 时基");
        assert_eq!(
            compute_total_duration(
                None,
                Some(48_000),
                Some(SymphoniaDuration::new(12_500)),
                Some(mka_tb)
            ),
            Some(Duration::from_millis(12_500))
        );

        let ts_tb = TimeBase::try_from_recip(90_000).expect("90kHz 时基");
        assert_eq!(
            compute_total_duration(
                None,
                Some(48_000),
                Some(SymphoniaDuration::new(900_000)),
                Some(ts_tb)
            ),
            Some(Duration::from_secs(10))
        );

        let t = symphonia_time(Duration::new(12, 345_000_000));
        assert_eq!(t.parts(), (12, 345_000_000));
    }
}
