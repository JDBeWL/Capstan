//! 外部（插件）音频解码器桥接层。
//!
//! 把 `capstan-plugin-host` 的 `PluginHostManager::open_audio_decoder` 封装为
//! `capstan-audio` 认识的 `ExternalAudioSource` 工厂，使 `.tak` 等需要独立 WASM
//! 解码插件的格式透明接入 `SliceDecoder`（CUE 分轨截断、精准跳转、无缝衔接与分析）。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use capstan_audio::{AudioError, ExternalAudioSource, Result};
use capstan_plugin_host::{PluginAudioDecoder, PluginHostManager};

/// 单次向 WASM 解码插件请求的每声道帧数（44.1kHz 下约 93ms）。
const DECODE_BATCH_FRAMES: u32 = 4096;

/// 把 `PluginHostManager` 安装为 `capstan-audio` 的外部解码器工厂。
pub fn install(manager: Arc<PluginHostManager>) {
    capstan_audio::decode::external::install(Arc::new(move |path, signature| {
        let label = signature.map(|sig| sig.label().to_ascii_lowercase());
        let ext = format_key(path, label.as_deref())?;
        match manager.open_audio_decoder(path, &ext) {
            Ok(Some(decoder)) => Some(Ok(Box::new(PluginExternalSource::new(decoder)))),
            Ok(None) => None,
            Err(error) => Some(Err(AudioError::DecoderCreate(error.to_string()))),
        }
    }));
}

fn format_key(path: &Path, signature_label: Option<&str>) -> Option<String> {
    if let Some(label) = signature_label {
        let trimmed = label.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|ext| !ext.is_empty())
}

struct PluginExternalSource {
    decoder: Box<dyn PluginAudioDecoder>,
    kind: &'static str,
    sample_rate: u32,
    channels: u16,
    total_frames: Option<u64>,
    buf: Vec<f32>,
    pos: usize,
    eof: bool,
    failed: bool,
}

impl PluginExternalSource {
    fn new(decoder: Box<dyn PluginAudioDecoder>) -> Self {
        let info = decoder.info();
        let kind = match info.format.to_ascii_lowercase().as_str() {
            "tak" => "tak",
            _ => "plugin",
        };
        Self {
            sample_rate: info.sample_rate,
            channels: info.channels,
            total_frames: info.total_frames,
            kind,
            decoder,
            buf: Vec::new(),
            pos: 0,
            eof: false,
            failed: false,
        }
    }

    fn pull_chunk(&mut self) -> std::result::Result<bool, String> {
        if self.eof || self.failed {
            return Ok(false);
        }
        match self.decoder.decode(DECODE_BATCH_FRAMES) {
            Ok(chunk) => {
                self.buf = chunk.interleaved_f32;
                self.pos = 0;
                self.eof = chunk.is_eof || chunk.frames == 0;
                Ok(!self.buf.is_empty())
            }
            Err(error) => {
                self.failed = true;
                Err(error.to_string())
            }
        }
    }

    fn ready(&mut self) -> bool {
        if self.pos < self.buf.len() {
            return true;
        }
        self.pull_chunk().unwrap_or_else(|error| {
            log::warn!("插件解码器({}) 解码中断：{error}", self.kind);
            false
        })
    }
}

impl Iterator for PluginExternalSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if !self.ready() {
            return None;
        }
        let sample = self.buf[self.pos];
        self.pos += 1;
        Some(sample)
    }
}

impl ExternalAudioSource for PluginExternalSource {
    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        if out.is_empty() || !self.ready() {
            return 0;
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        n
    }

    fn kind(&self) -> &'static str {
        self.kind
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn total_duration(&self) -> Option<Duration> {
        let frames = self.total_frames?;
        if self.sample_rate == 0 {
            return None;
        }
        Some(Duration::from_secs_f64(
            frames as f64 / f64::from(self.sample_rate),
        ))
    }

    fn seek(&mut self, time: Duration) -> Result<()> {
        let mut target = (time.as_secs_f64() * f64::from(self.sample_rate))
            .round()
            .max(0.0) as u64;
        if let Some(total) = self.total_frames {
            target = target.min(total);
        }
        self.decoder
            .seek(target)
            .map_err(|error| AudioError::Seek(error.to_string()))?;
        self.buf.clear();
        self.pos = 0;
        self.eof = false;
        self.failed = false;
        Ok(())
    }

    fn prefill(&mut self) -> Result<()> {
        if self.pos < self.buf.len() {
            return Ok(());
        }
        let has_data = self.pull_chunk().map_err(AudioError::Prefill)?;
        if !has_data {
            return Err(AudioError::NoAudioData);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use capstan_plugin_host::{CallError, PluginAudioStreamInfo, PluginDecodedChunk};

    struct LastChunk(PluginAudioStreamInfo);

    impl PluginAudioDecoder for LastChunk {
        fn info(&self) -> &PluginAudioStreamInfo {
            &self.0
        }
        fn decode(&mut self, _: u32) -> std::result::Result<PluginDecodedChunk, CallError> {
            Ok(PluginDecodedChunk {
                frames: 2,
                interleaved_f32: vec![0.25, -0.25, 0.5, -0.5],
                is_eof: true,
            })
        }
        fn seek(&mut self, frame: u64) -> std::result::Result<u64, CallError> {
            Ok(frame)
        }
        fn close(&mut self) {}
    }

    #[test]
    fn final_pcm_block_is_drained_before_eof_and_reset_on_seek() {
        let mut source = PluginExternalSource::new(Box::new(LastChunk(PluginAudioStreamInfo {
            format: "tak".into(),
            sample_rate: 44100,
            channels: 2,
            bit_depth: Some(16),
            total_frames: Some(2),
        })));
        let mut block = [0.0; 4];
        source.prefill().unwrap();
        assert_eq!(source.next(), Some(0.25));
        assert_eq!(source.read_interleaved(&mut block), 3);
        assert_eq!(block, [-0.25, 0.5, -0.5, 0.0]);
        assert_eq!(source.read_interleaved(&mut block), 0);
        source.seek(Duration::ZERO).unwrap();
        assert_eq!(source.read_interleaved(&mut block), 4);
        assert_eq!(block, [0.25, -0.25, 0.5, -0.5]);
        assert_eq!(source.next(), None);
    }
}
