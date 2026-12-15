//! Musepack 整轨解码和 Windows ASF 流式解码。共用播放器的交错 PCM 接口。
use super::ExternalAudioSource;
use crate::error::{AudioError, Result};
use std::path::Path;
use std::time::Duration;

pub(super) struct Musepack {
    pcm: Vec<f32>,
    pos: usize,
    rate: u32,
    channels: u16,
}

impl Musepack {
    pub fn open(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(AudioError::FileOpen)?;
        let decoded = oxideav_musepack::mpc_decode::decode_mpc_stream_tagged(&bytes)
            .map_err(|e| AudioError::Decode(format!("Musepack: {e:?}")))?;
        drop(bytes);
        let rate = decoded
            .sample_rate_hz()
            .ok_or(AudioError::MissingCodecParams)?;
        let channels = u16::from(decoded.channels());
        if decoded.pcm().is_empty() || !(1..=2).contains(&channels) {
            return Err(AudioError::NoAudioData);
        }
        // 库返回以 16 位整数满幅为单位的浮点值，保留低于一个量化阶的细节。
        let pcm = decoded.pcm().iter().map(|v| (v / 32768.0) as f32).collect();
        Ok(Self {
            pcm,
            pos: 0,
            rate,
            channels,
        })
    }
}

impl Iterator for Musepack {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        let out = *self.pcm.get(self.pos)?;
        self.pos += 1;
        Some(out)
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
        Some(Duration::from_secs_f64(
            self.pcm.len() as f64 / f64::from(self.channels) / f64::from(self.rate),
        ))
    }
    fn seek(&mut self, time: Duration) -> Result<()> {
        let frames = (time.as_secs_f64() * f64::from(self.rate)).round() as usize;
        self.pos = frames
            .saturating_mul(usize::from(self.channels))
            .min(self.pcm.len());
        Ok(())
    }
    fn prefill(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
pub(super) struct Wma {
    reader: capstan_wma::Reader,
    samples: std::vec::IntoIter<f32>,
    done: bool,
}

#[cfg(windows)]
impl Wma {
    pub fn open(path: &Path) -> Result<Self> {
        let reader = capstan_wma::Reader::open(path)
            .map_err(|e| AudioError::DecoderCreate(format!("Windows Media Foundation: {e}")))?;
        Ok(Self {
            reader,
            samples: Vec::new().into_iter(),
            done: false,
        })
    }

    fn fill(&mut self) -> Result<()> {
        if self.samples.len() == 0 && !self.done {
            self.done = true;
            self.samples = self.reader.read().map_err(AudioError::Decode)?.into_iter();
            self.done = self.samples.len() == 0;
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Iterator for Wma {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if let Err(err) = self.fill() {
            log::warn!("WMA: {err}");
        }
        self.samples.next()
    }
}

#[cfg(windows)]
impl ExternalAudioSource for Wma {
    fn kind(&self) -> &'static str {
        "wma"
    }
    fn sample_rate(&self) -> u32 {
        self.reader.format.rate
    }
    fn channels(&self) -> u16 {
        self.reader.format.channels
    }
    fn total_duration(&self) -> Option<Duration> {
        self.reader.format.duration
    }
    fn seek(&mut self, time: Duration) -> Result<()> {
        self.reader.seek(time).map_err(AudioError::Seek)?;
        self.samples = Vec::new().into_iter();
        self.done = false;
        Ok(())
    }
    fn prefill(&mut self) -> Result<()> {
        self.fill()?;
        if self.done {
            return Err(AudioError::NoAudioData);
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
    fn musepack_versions_decode_and_seek_by_frame() {
        let dir = tempfile::tempdir().expect("临时目录");
        let pcm: Vec<_> = (0..22050)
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
            std::fs::write(&path, bytes).expect("写入 Musepack");
            let mut source = TrackDecoder::open(&path).expect("打开音轨");
            assert_eq!(source.channels(), 2);
            assert_eq!(source.sample_rate(), 44100);
            let samples: Vec<_> = source.by_ref().collect();
            assert!(samples.iter().all(|s| s.is_finite() && s.abs() < 1.0));
            assert!(samples.iter().any(|s| s.abs() > 0.01));
            source.seek(Duration::from_millis(100)).expect("跳转");
            assert!(source.eq(samples[8820..].iter().copied()));
        }
    }
}
