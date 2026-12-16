//! Windows Media Foundation 的 ASF 流式解码。
#![cfg(windows)]

use super::ExternalAudioSource;
use crate::error::{AudioError, Result};
use std::path::Path;
use std::time::Duration;

pub(super) struct Wma {
    reader: capstan_wma::Reader,
    samples: std::vec::IntoIter<f32>,
    done: bool,
}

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

impl Iterator for Wma {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if let Err(err) = self.fill() {
            log::warn!("WMA: {err}");
        }
        self.samples.next()
    }
}

impl ExternalAudioSource for Wma {
    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        if out.is_empty() {
            return 0;
        }
        if let Err(err) = self.fill() {
            log::warn!("WMA: {err}");
            return 0;
        }
        let n = out.len().min(self.samples.len());
        out[..n].copy_from_slice(&self.samples.as_slice()[..n]);
        if n > 0 {
            self.samples.nth(n - 1);
        }
        n
    }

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
