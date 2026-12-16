//! 按实际内容而非扩展名挑解码器，如 `MAC ` → `ape-decoder`、`wvpk` → `oxideav-wavpack`、
//! `OggS` + `OpusHead` → `opus-pure`、`TTA1` → `oxideav-tta`，ASF 交给 Windows Media Foundation，
//! `tBaK` 交给插件解码器，其余交给 symphonia。
//! 判扩展名不够。改了名的 APE 会被 symphonia 的 MPEG 探测当成 MP3 帧同步，放出满刻度噪声。

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use capstan_core::{Signature, probe_file_signature};

use crate::error::{AudioError, Result};

use super::ape::ApeSource;
use super::decoder::SymphoniaDecoder;
use super::external::{self, ExternalAudioSource};
use super::opus::OpusSource;
use super::slice::{SliceDecoder, TrackRange};
use super::tta::TtaSource;
use super::wavpack::WavPackSource;

/// 各解码器的大小差一个数量级（Opus 带解码状态缓冲）；每首只建一次，生命周期内只移动一次。
#[allow(clippy::large_enum_variant)]
pub enum TrackDecoder {
    Symphonia(SymphoniaDecoder),
    Ape(ApeSource),
    Opus(OpusSource),
    WavPack(WavPackSource),
    Tta(TtaSource),
    /// 插件提供的解码器（如 `.tak`）。宿主侧零 `unsafe`，解码在 Wasmtime 沙箱里。
    External(Box<dyn ExternalAudioSource>),
    /// 子轨区间截断。包在任一解码器外，见 [`SliceDecoder`]。
    Sliced(Box<SliceDecoder>),
}

impl TrackDecoder {
    pub(crate) fn layout(&self) -> super::dsp::ChannelLayout {
        use super::dsp::ChannelLayout;
        match self {
            Self::Symphonia(d) => d.layout(),
            Self::Sliced(d) => d.layout(),
            Self::Opus(d) if d.channels() == 3 => ChannelLayout::Surround30,
            _ => ChannelLayout::from_count(usize::from(self.channels())),
        }
    }

    pub fn dsd_rate(&self) -> Option<u32> {
        match self {
            Self::External(source) => source.dsd_rate(),
            _ => None,
        }
    }

    pub fn open_dsd_pcm(path: &Path, max_rate: u32) -> Result<Self> {
        Ok(Self::External(Box::new(super::dsd::Dsd::open_pcm(
            path, max_rate,
        )?)))
    }
    pub fn open(path: &Path) -> Result<Self> {
        // 跳过 ID3v2 再读魔数，TLMC 的 `.tta` 常在 `TTA1` 前挂一整块封面标签。
        let signature =
            probe_file_signature(path).map_err(|err| AudioError::ReadPacket(err.to_string()))?;
        match signature {
            Some(Signature::Ape) => Ok(Self::Ape(ApeSource::new(path)?)),
            Some(Signature::WavPack) => Ok(Self::WavPack(WavPackSource::new(path)?)),
            Some(Signature::Opus) => Ok(Self::Opus(OpusSource::new(path)?)),
            Some(Signature::Tta) => Ok(Self::Tta(TtaSource::new(path)?)),
            Some(Signature::Dsd) => Ok(Self::External(Box::new(super::dsd::Dsd::open(path)?))),
            Some(Signature::Musepack) => Ok(Self::External(Box::new(
                super::musepack::Musepack::open(path)?,
            ))),
            #[cfg(windows)]
            Some(Signature::Wma) => Ok(Self::External(Box::new(super::legacy::Wma::open(path)?))),
            #[cfg(not(windows))]
            Some(Signature::Wma) => Self::open_external(path, Some(Signature::Wma)),
            Some(Signature::Tak) => Self::open_external(path, Some(Signature::Tak)),
            None => {
                // Symphonia 探测失败的扩展格式（如插件新支持的格式）也给它一次机会。
                if let Some(result) = external::open(path, None) {
                    return result.map(Self::External);
                }
                Ok(Self::Symphonia(SymphoniaDecoder::new(path)?))
            }
        }
    }

    /// 打开带区间截断的子轨。整轨区间直接返回原解码器，不额外套层。
    pub fn open_slice(path: &Path, range: TrackRange) -> Result<Self> {
        let decoder = Self::open(path)?;
        Self::wrap_slice(decoder, range)
    }

    /// 给已有解码器套上区间。`range.is_whole()` 时原样返回。
    pub fn wrap_slice(decoder: Self, range: TrackRange) -> Result<Self> {
        if range.is_whole() {
            return Ok(decoder);
        }
        let sliced = SliceDecoder::new(Box::new(decoder), range)?;
        Ok(Self::Sliced(Box::new(sliced)))
    }

    /// 交给插件解码器。未装配工厂时按「格式不支持」报错，文案点名需要什么插件。
    fn open_external(path: &Path, signature: Option<Signature>) -> Result<Self> {
        match external::open(path, signature) {
            Some(result) => result.map(Self::External),
            None => Err(AudioError::Unsupported(signature.map_or_else(
                || "外部解码器".to_owned(),
                |signature| format!("{}（需要安装对应解码插件）", signature.label()),
            ))),
        }
    }

    /// 从统一媒体入口打开。APE/WavPack/Opus/TTA 专用解码器仍只支持本地文件；
    /// HTTP/HLS 交给 Symphonia，网络内容不猜容器。
    pub fn open_input(input: &crate::net::MediaInput) -> Result<Self> {
        Self::open_input_cancel(input, None)
    }

    /// 同 [`Self::open_input`]，远程下载过程中周期性检查 `cancel`。
    pub fn open_input_cancel(
        input: &crate::net::MediaInput,
        cancel: Option<&dyn Fn() -> bool>,
    ) -> Result<Self> {
        Self::open_input_hooks(input, cancel, None)
    }

    /// 同 [`Self::open_input_cancel`]，远程下载过程中同步上报缓冲比例。
    pub fn open_input_hooks(
        input: &crate::net::MediaInput,
        cancel: Option<&dyn Fn() -> bool>,
        on_progress: Option<&dyn Fn(f32)>,
    ) -> Result<Self> {
        let (decoder, _, _) = Self::open_input_progressive(input, cancel, on_progress, None)?;
        Ok(decoder)
    }

    /// 打开媒体输入并返回可选的在途渐进下载与读端中止句柄，供音频控制线程跟踪缓冲进度与快速取消。
    pub(crate) fn open_input_progressive(
        input: &crate::net::MediaInput,
        cancel: Option<&dyn Fn() -> bool>,
        on_progress: Option<&dyn Fn(f32)>,
        prepare_token: Option<crate::progressive::PrepareToken>,
    ) -> Result<(
        Self,
        Option<std::sync::Arc<crate::progressive::ProgressiveDownload>>,
        Option<crate::progressive::ProgressiveAbort>,
    )> {
        match input {
            crate::net::MediaInput::Local(path) => return Ok((Self::open(path)?, None, None)),
            crate::net::MediaInput::LocalSlice {
                path, start, end, ..
            } => {
                let range = TrackRange::new(*start, *end);
                return Ok((Self::open_slice(path, range)?, None, None));
            }
            crate::net::MediaInput::Http { .. }
            | crate::net::MediaInput::Hls { .. }
            | crate::net::MediaInput::Custom { .. } => {}
        }
        let opened = input.open_progressive_hooks(cancel, on_progress, prepare_token)?;
        let decoder = match SymphoniaDecoder::new_with_opened_source(input, opened.source) {
            Ok(decoder) => decoder,
            Err(err) => {
                // 探测失败通常意味着 CDN 返回了 HTML 错误页等脏响应。必须立刻取消后台下载，
                // 否则整个错误页面会被下完并原子转正成 `.media`，污染缓存。
                if let Some(download) = &opened.download {
                    download.cancel();
                }
                if let Some(abort) = &opened.reader_abort {
                    abort.abort();
                }
                return Err(err);
            }
        };
        Ok((
            Self::Symphonia(decoder),
            opened.download,
            opened.reader_abort,
        ))
    }

    /// 解码器名，只用于日志。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Symphonia(_) => "symphonia",
            Self::Ape(_) => "ape",
            Self::Opus(_) => "opus",
            Self::WavPack(_) => "wavpack",
            Self::Tta(_) => "tta",
            Self::External(source) => source.kind(),
            Self::Sliced(_) => "slice",
        }
    }

    pub fn sample_rate(&self) -> u32 {
        match self {
            Self::Symphonia(d) => d.sample_rate(),
            Self::Ape(d) => d.sample_rate(),
            Self::Opus(d) => d.sample_rate(),
            Self::WavPack(d) => d.sample_rate(),
            Self::Tta(d) => d.sample_rate(),
            Self::External(d) => d.sample_rate(),
            Self::Sliced(d) => d.sample_rate(),
        }
    }

    /// 输出声道数（不做下混，等于声源声道数）。
    pub fn channels(&self) -> u16 {
        match self {
            Self::Symphonia(d) => d.channels(),
            Self::Ape(d) => d.channels(),
            Self::Opus(d) => d.channels(),
            Self::WavPack(d) => d.channels(),
            Self::Tta(d) => d.channels(),
            Self::External(d) => d.channels(),
            Self::Sliced(d) => d.channels(),
        }
    }

    pub fn source_channels(&self) -> u16 {
        match self {
            Self::Symphonia(d) => d.source_channels(),
            Self::Ape(d) => d.source_channels(),
            Self::Opus(d) => d.source_channels(),
            Self::WavPack(d) => d.source_channels(),
            Self::Tta(d) => d.source_channels(),
            Self::External(d) => d.source_channels(),
            Self::Sliced(d) => d.source_channels(),
        }
    }

    pub fn total_duration(&self) -> Option<Duration> {
        match self {
            Self::Symphonia(d) => d.total_duration(),
            Self::Ape(d) => d.total_duration(),
            Self::Opus(d) => d.total_duration(),
            Self::WavPack(d) => d.total_duration(),
            Self::Tta(d) => d.total_duration(),
            Self::External(d) => d.total_duration(),
            Self::Sliced(d) => d.total_duration(),
        }
    }

    pub fn seek(&mut self, time: Duration) -> Result<()> {
        match self {
            Self::Symphonia(d) => d.seek(time),
            Self::Ape(d) => d.seek(time),
            Self::Opus(d) => d.seek(time),
            Self::WavPack(d) => d.seek(time),
            Self::Tta(d) => d.seek(time),
            Self::External(d) => d.seek(time),
            Self::Sliced(d) => d.seek(time),
        }
    }

    /// 起解码线程之前先解出头一批样本。
    /// 解不开必须在这里报错；若忽略该错误，该曲会被判为已播完，列表循环时表现为无声快进。
    pub fn prefill(&mut self) -> Result<()> {
        match self {
            Self::Symphonia(d) => d.prefill(),
            Self::Ape(d) => d.prefill(),
            Self::Opus(d) => d.prefill(),
            Self::WavPack(d) => d.prefill(),
            Self::Tta(d) => d.prefill(),
            Self::External(d) => d.prefill(),
            Self::Sliced(d) => d.prefill(),
        }
    }

    /// 读取一批交错采样。包边界可以短读，非空请求返回 0 表示结束。
    pub fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let result = match self {
            Self::Symphonia(d) => return d.read_interleaved(out),
            Self::Sliced(d) => return d.read_interleaved(out),
            Self::Ape(d) => d.read_chunk(out),
            Self::Opus(d) => d.read_chunk(out),
            Self::WavPack(d) => d.read_chunk(out),
            Self::Tta(d) => d.read_chunk(out),
            Self::External(d) => return d.read_interleaved(out),
        };
        result.unwrap_or_else(|err| {
            log::warn!("{} 解码中断：{err}", self.kind());
            0
        })
    }
}

impl Iterator for TrackDecoder {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        match self {
            Self::Symphonia(d) => d.next(),
            Self::Ape(d) => d.next(),
            Self::Opus(d) => d.next(),
            Self::WavPack(d) => d.next(),
            Self::Tta(d) => d.next(),
            Self::External(d) => d.next(),
            Self::Sliced(d) => d.next(),
        }
    }
}

/// 读文件头的魔数，跳过可能的 `ID3v2` 前缀。文件比探测长度短也能判。
#[allow(dead_code)]
fn probe_head(path: &Path) -> Result<Vec<u8>> {
    let mut file = File::open(path).map_err(AudioError::FileOpen)?;
    let mut head = vec![0u8; capstan_core::SIGNATURE_PROBE_LEN];
    let read = file
        .read(&mut head)
        .map_err(|err| AudioError::ReadPacket(err.to_string()))?;
    head.truncate(read);
    Ok(head)
}

#[cfg(test)]
pub(super) fn assert_block_decode(path: &Path, reference: &[f32]) {
    let mut decoder = TrackDecoder::open(path).unwrap();
    decoder.prefill().unwrap();
    assert_eq!(decoder.read_interleaved(&mut []), 0);
    let mut offset = 0;
    let mut block = [0.0; 257];
    loop {
        let n = decoder.read_interleaved(&mut block);
        if n == 0 {
            break;
        }
        assert_eq!(&block[..n], &reference[offset..offset + n]);
        offset += n;
    }
    assert_eq!(offset, reference.len());
    assert_eq!(decoder.next(), None);
}
