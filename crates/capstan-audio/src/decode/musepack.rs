//! Musepack 逐帧解码。只保留当前压缩帧（SV7）或 AP 包（SV8）和一帧 PCM。
//! 两种格式都需要跨帧保留合成滤波器和噪声发生器状态。
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use mpc::framing::{PacketKey, StreamKind};
use mpc::huffman::Sv7BitReader;
use mpc::sv7_file_encode::{SV7_FRAME_LENGTH_PREFIX_BITS, SV7_LAST_FRAME_TRAILER_BITS};
use mpc::sv7_header::Sv7HeaderFields;
use mpc::sv7_stream::Sv7StreamDecoder;
use mpc::synthesis::{MultiChannelSynthesis, SYNTHESIS_PRIME_SAMPLES};
use oxideav_musepack as mpc;

use super::ExternalAudioSource;
use crate::error::{AudioError, Result};

fn error(e: impl std::fmt::Debug) -> AudioError {
    AudioError::Decode(format!("Musepack: {e:?}"))
}

pub(super) struct Musepack {
    path: std::path::PathBuf,
    input: BufReader<File>,
    stream: Stream,
    rate: u32,
    channels: u16,
    total: u64,
    // skip 按每声道帧数计，remaining 按交错采样计。
    skip: u64,
    remaining: u64,
    pcm: Vec<f64>,
    pos: usize,
}

enum Stream {
    Sv7(Box<Sv7>),
    Sv8(Box<Sv8>),
}

impl Musepack {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let mut input = BufReader::new(File::open(path).map_err(AudioError::FileOpen)?);
        let mut head = [0; 10];
        input.read_exact(&mut head).map_err(error)?;
        let offset = capstan_core::tag_lite::id3v2_len(&head).unwrap_or(0);
        input.seek(SeekFrom::Start(offset)).map_err(error)?;
        input.read_exact(&mut head[..4]).map_err(error)?;
        let (stream, rate, channels, total, silence) =
            match mpc::framing::identify_stream(&head).map_err(error)? {
                StreamKind::Sv7 => {
                    let mut raw = [0; 28];
                    raw[..4].copy_from_slice(&head[..4]);
                    input.read_exact(&mut raw[4..]).map_err(error)?;
                    let h = Sv7HeaderFields::parse(&raw).map_err(error)?;
                    if h.true_gapless
                        && usize::from(h.last_frame_samples) > mpc::SAMPLES_PER_FRAME_PER_CHANNEL
                    {
                        return Err(error("SV7 末帧长度无效"));
                    }
                    let sv7 = Sv7 {
                        decoder: Sv7StreamDecoder::from_header(&h).map_err(error)?,
                        window: mpc::sv7_word_swap::word_swap_sv7_body(&raw[24..]),
                        bit: (mpc::sv7_header_encode::SV7_HEADER_BITS % 32) as usize,
                        left: h.frame_count,
                        trailer: h.true_gapless.then_some(h.last_frame_samples),
                    };
                    (
                        Stream::Sv7(Box::new(sv7)),
                        h.sample_rate_hz(),
                        h.channels(),
                        h.effective_total_samples(),
                        0,
                    )
                }
                StreamKind::Sv8 => {
                    let mut packet = Vec::new();
                    read_packet(&mut input, PacketKey::StreamHeader, &mut packet)?;
                    let h = mpc::sh_header::StreamHeaderFields::parse(&packet).map_err(error)?;
                    if !(1..=2).contains(&h.channels) {
                        return Err(error("SV8 声道数无效"));
                    }
                    let total = h.sample_count.saturating_sub(h.beginning_silence);
                    let info = (h.sample_rate_hz(), h.channels, h.beginning_silence);
                    let sv8 = Sv8::new(h)?;
                    (Stream::Sv8(Box::new(sv8)), info.0, info.1, total, info.2)
                }
            };
        if total == 0 {
            return Err(AudioError::NoAudioData);
        }
        Ok(Self {
            path: path.to_owned(),
            input,
            stream,
            rate: rate.ok_or(AudioError::MissingCodecParams)?,
            channels: u16::from(channels),
            total,
            skip: silence + SYNTHESIS_PRIME_SAMPLES as u64,
            remaining: total * u64::from(channels),
            pcm: Vec::new(),
            pos: 0,
        })
    }

    fn fill(&mut self) -> Result<bool> {
        if self.remaining == 0 {
            return Ok(false);
        }
        let channels = usize::from(self.channels);
        while self.pos >= self.pcm.len() {
            match &mut self.stream {
                Stream::Sv7(s) => self.pcm = s.frame(&mut self.input)?,
                Stream::Sv8(s) => s.frame(&mut self.input, &mut self.pcm)?,
            }
            let drop = self.skip.min((self.pcm.len() / channels) as u64);
            self.skip -= drop;
            self.pos = drop as usize * channels;
        }
        Ok(true)
    }
}

impl Iterator for Musepack {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        let mut out = [0.0];
        (self.read_interleaved(&mut out) == 1).then_some(out[0])
    }
}

impl ExternalAudioSource for Musepack {
    fn kind(&self) -> &'static str {
        "musepack"
    }
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> u16 {
        self.channels
    }
    fn total_duration(&self) -> Option<Duration> {
        Duration::try_from_secs_f64(self.total as f64 / f64::from(self.rate)).ok()
    }

    fn seek(&mut self, time: Duration) -> Result<()> {
        let target = super::samples_in(time, self.rate).min(self.total);
        let remaining = (self.total - target) * u64::from(self.channels);
        if remaining > self.remaining {
            // 回退时从文件头重建滤波器状态，不保留整轨 PCM。
            *self = Self::open(&self.path)?;
            return self.seek(time);
        }
        let delta = self.remaining - remaining;
        let buffered = delta.min((self.pcm.len() - self.pos) as u64);
        self.pos += buffered as usize;
        self.skip += (delta - buffered) / u64::from(self.channels);
        self.remaining = remaining;
        Ok(())
    }

    fn prefill(&mut self) -> Result<()> {
        if !self.fill()? {
            return Err(AudioError::NoAudioData);
        }
        Ok(())
    }

    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        match self.fill() {
            Ok(true) => {}
            Ok(false) => return 0,
            Err(err) => {
                log::warn!("Musepack 解码中断：{err}");
                self.remaining = 0;
                return 0;
            }
        }
        let n = out.len().min(self.pcm.len() - self.pos);
        let n = self.remaining.min(n as u64) as usize;
        for (dst, &value) in out[..n].iter_mut().zip(&self.pcm[self.pos..]) {
            *dst = (value / 32768.0) as f32;
        }
        self.pos += n;
        self.remaining -= n as u64;
        n
    }
}

struct Sv7 {
    decoder: Sv7StreamDecoder,
    window: Vec<u8>,
    bit: usize,
    left: u32,
    trailer: Option<u16>,
}

impl Sv7 {
    // 码流按 32 位小端字排列，帧可从任意位起始。跨帧只留下最后一个不完整的字。
    fn ensure(&mut self, input: &mut BufReader<File>, bits: usize) -> Result<()> {
        let want = (self.bit + bits).div_ceil(32) * 4;
        let old = self.window.len();
        if old < want {
            self.window.resize(want, 0);
            input.read_exact(&mut self.window[old..]).map_err(error)?;
            mpc::sv7_word_swap::word_swap_sv7_body_in_place(&mut self.window[old..]);
        }
        Ok(())
    }

    fn coded_frame(&mut self, input: &mut BufReader<File>) -> Result<Vec<f64>> {
        let prefix = usize::from(SV7_FRAME_LENGTH_PREFIX_BITS);
        self.ensure(input, prefix)?;
        let mut bits = Sv7BitReader::new(&self.window);
        bits.consume_bits(self.bit as u8).map_err(error)?;
        let length = (usize::from(bits.read_bits(16).map_err(error)?) << 4)
            | usize::from(bits.read_bits(4).map_err(error)?);
        let trailer = if self.left == 1 {
            SV7_LAST_FRAME_TRAILER_BITS
        } else {
            0
        };
        let used = prefix + length + usize::from(trailer);
        self.ensure(input, used)?;
        // 熵解码器需要额外的 16 位前瞻空间，不属于帧体。
        self.window.extend_from_slice(&[0, 0]);
        let mut bits = Sv7BitReader::new(&self.window);
        bits.consume_bits(self.bit as u8).map_err(error)?;
        bits.consume_bits(SV7_FRAME_LENGTH_PREFIX_BITS)
            .map_err(error)?;
        let before = bits.bits_remaining();
        let pcm = self.decoder.decode_frame(&mut bits).map_err(error)?;
        if before - bits.bits_remaining() != length as u64 {
            return Err(error("SV7 帧长度不匹配"));
        }
        if trailer != 0 {
            let count = bits.read_bits(trailer).map_err(error)?;
            if self.trailer.is_some_and(|expected| expected != count) {
                return Err(error("SV7 末帧长度与文件头不匹配"));
            }
        }
        self.bit += used;
        self.window.truncate(self.window.len() - 2);
        self.window.drain(..self.bit / 32 * 4);
        self.bit %= 32;
        Ok(pcm)
    }

    fn frame(&mut self, input: &mut BufReader<File>) -> Result<Vec<f64>> {
        if self.left > 0 {
            let pcm = self.coded_frame(input)?;
            self.left -= 1;
            return Ok(pcm);
        }
        // 编码器可在末帧标记之后再写一个冲洗帧，否则从合成滤波器排空尾音。
        self.coded_frame(input)
            .or_else(|_| self.decoder.drain_frame().map_err(error))
    }
}

// 只读取指定包的负载，跳过封面等元数据。长度含包头，不能直接用于分配。
fn read_packet(input: &mut BufReader<File>, wanted: PacketKey, data: &mut Vec<u8>) -> Result<()> {
    loop {
        let mut head = [0; 11];
        input.read_exact(&mut head[..2]).map_err(error)?;
        for byte in &mut head[2..] {
            input
                .read_exact(std::slice::from_mut(byte))
                .map_err(error)?;
            if *byte < 128 {
                break;
            }
        }
        let header = mpc::framing::parse_packet_header(&head).map_err(error)?;
        let len = header
            .payload_len_inclusive()
            .ok_or_else(|| error("SV8 包长度无效"))?;
        if header.key == wanted {
            // 最高 block_power 对应 16384 帧，按每帧最多预留 8 KiB 限制单包读入量。
            let max = if wanted == PacketKey::StreamHeader {
                4096
            } else {
                128 * 1024 * 1024
            };
            if len == 0 || len > max {
                return Err(error("SV8 包大小超出范围"));
            }
            data.clear();
            let read = input.take(len).read_to_end(data).map_err(error)?;
            if read as u64 != len {
                return Err(error("SV8 包不完整"));
            }
            return Ok(());
        }
        if matches!(
            header.key,
            PacketKey::StreamEnd | PacketKey::StreamHeader | PacketKey::AudioPacket
        ) {
            return Err(error("SV8 音频包与文件头不匹配"));
        }
        input
            .seek_relative(i64::try_from(len).map_err(error)?)
            .map_err(error)?;
    }
}

struct Sv8 {
    header: mpc::sh_header::StreamHeaderFields,
    synthesis: MultiChannelSynthesis,
    state: mpc::sv8_stereo_frame::Sv8FrameState,
    cns: mpc::cns::CnsPrng,
    packet: Vec<u8>,
    bit: usize,
    left: u64,
    in_packet: u64,
}

impl Sv8 {
    fn new(header: mpc::sh_header::StreamHeaderFields) -> Result<Self> {
        Ok(Self {
            left: header
                .sample_count
                .div_ceil(mpc::SAMPLES_PER_FRAME_PER_CHANNEL as u64),
            header,
            synthesis: MultiChannelSynthesis::new(2).map_err(error)?,
            state: mpc::sv8_stereo_frame::Sv8FrameState::new(),
            cns: mpc::cns::CnsPrng::new(),
            packet: Vec::new(),
            bit: 0,
            in_packet: 0,
        })
    }

    // 一个 AP 可包含数千帧，不能一次展开成 PCM。每次只解出 1152 帧采样。
    fn frame(&mut self, input: &mut BufReader<File>, pcm: &mut Vec<f64>) -> Result<()> {
        let first = self.in_packet == 0 && self.left > 0;
        if first {
            read_packet(input, PacketKey::AudioPacket, &mut self.packet)?;
            self.packet.extend_from_slice(&[0, 0]); // Huffman 前瞻
            self.bit = 0;
            self.in_packet = self.left.min(self.header.frames_per_audio_packet());
            self.state.reset();
        }
        let end = (self.packet.len() - 2) * 8;
        let stereo = if self.left == 0 && end.saturating_sub(self.bit) < 8 {
            None
        } else {
            // 最后一个包中还可能包含编码器的冲洗帧。
            let mut bits = Sv7BitReader::new(&self.packet[self.bit / 8..]);
            bits.consume_bits((self.bit % 8) as u8).map_err(error)?;
            let frame = mpc::sv8_stereo_frame::decode_sv8_stereo_frame(
                &mut bits,
                self.header.max_band,
                first,
                self.header.mid_side,
                &mut self.state,
                &mut self.cns,
            )
            .map_err(error)?;
            let next = self.packet.len() * 8 - bits.bits_remaining() as usize;
            if next > end || next <= self.bit {
                return Err(error("SV8 音频帧不完整"));
            }
            self.bit = next;
            self.left = self.left.saturating_sub(1);
            self.in_packet = self.in_packet.saturating_sub(1);
            let mut stereo =
                mpc::sv8_stereo_frame::reconstruct_sv8_stereo_frame(&frame).map_err(error)?;
            mpc::ms_stereo::undo_ms_stereo_pinned(&mut stereo, &frame.ms_flags).map_err(error)?;
            Some(stereo)
        };
        let channels = usize::from(self.header.channels);
        pcm.resize(channels * mpc::SAMPLES_PER_FRAME_PER_CHANNEL, 0.0);
        let silence = mpc::frame_reconstruct::zero_subband_matrix();
        for ch in 0..channels {
            let matrix = stereo.as_ref().map_or(&silence, |frame| &frame[ch]);
            let samples = self
                .synthesis
                .synthesize_channel_frame(ch, matrix)
                .map_err(error)?;
            for (dst, value) in pcm[ch..].iter_mut().step_by(channels).zip(samples) {
                *dst = value;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::TrackDecoder;
    use oxideav_musepack::sv7_pcm_encode::encode_sv7_from_pcm_s16;
    use oxideav_musepack::sv8_file_encode::encode_sv8_from_pcm_s16;
    use std::time::Duration;

    #[test]
    fn sv8_mono_keeps_the_partial_final_frame_and_reports_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mono.mpc");
        let pcm: Vec<_> = (0..22_050).map(|i| (i % 8000 - 4000) as i16).collect();
        let encoded = encode_sv8_from_pcm_s16(
            &pcm,
            1,
            0,
            &oxideav_musepack::sv8_file_encode::Sv8EncoderSettings::default(),
        )
        .unwrap()
        .bytes;
        let reference = oxideav_musepack::mpc_decode::decode_mpc_stream(&encoded).unwrap();
        std::fs::write(&path, &encoded).unwrap();
        let mut source = TrackDecoder::open(&path).unwrap();
        assert_eq!(source.channels(), 1);
        source.prefill().unwrap();
        assert!(source.eq(reference.pcm().iter().map(|v| (v / 32768.0) as f32)));

        std::fs::write(&path, &encoded[..encoded.len() / 2]).unwrap();
        let mut truncated = TrackDecoder::open(&path).unwrap();
        assert!(truncated.prefill().is_err());
    }

    #[test]
    fn musepack_versions_decode_and_seek_by_frame() {
        let dir = tempfile::tempdir().expect("临时目录");
        let pcm: Vec<_> = (0..(70 * 1152))
            .flat_map(|i| {
                let x = ((f64::from(i) * 0.062_689).sin() * 4000.0) as i16;
                [x, -x]
            })
            .collect();
        let sv7 = encode_sv7_from_pcm_s16(
            &pcm,
            2,
            0,
            &oxideav_musepack::sv7_pcm_encode::Sv7EncoderSettings::default(),
        )
        .expect("编码 SV7");
        let sv8 = encode_sv8_from_pcm_s16(
            &pcm,
            2,
            0,
            &oxideav_musepack::sv8_file_encode::Sv8EncoderSettings::default(),
        )
        .expect("编码 SV8");
        for bytes in [sv7.bytes, sv8.bytes] {
            let path = dir.path().join("track.mpc");
            let reference = oxideav_musepack::mpc_decode::decode_mpc_stream(&bytes).unwrap();
            let mut tagged = b"ID3\x03\0\0\0\0\0\x03abc".to_vec();
            tagged.extend_from_slice(&bytes);
            std::fs::write(&path, tagged).expect("写入 Musepack");
            let mut source = TrackDecoder::open(&path).expect("打开音轨");
            assert_eq!(source.channels(), 2);
            assert_eq!(source.sample_rate(), 44100);
            source.prefill().unwrap();
            let mut samples = Vec::new();
            let mut block = [0.0; 257];
            loop {
                let n = source.read_interleaved(&mut block);
                if n == 0 {
                    break;
                }
                samples.extend_from_slice(&block[..n]);
            }
            assert_eq!(samples.len(), reference.pcm().len());
            assert!(
                samples
                    .iter()
                    .copied()
                    .eq(reference.pcm().iter().map(|v| (v / 32768.0) as f32))
            );
            assert!(samples.iter().all(|s| s.is_finite() && s.abs() < 1.0));
            assert!(samples.iter().any(|s| s.abs() > 0.01));
            source.seek(Duration::from_millis(100)).expect("跳转");
            assert!(
                source
                    .by_ref()
                    .take(257)
                    .eq(samples[8820..9077].iter().copied())
            );
            source.seek(Duration::from_millis(300)).unwrap();
            assert!(source.eq(samples[26460..].iter().copied()));
        }
    }
}
