//! DSF / DSDIFF → 可选 DST 解压 → FIR 抽取 → 交错 PCM。
use super::ExternalAudioSource;
use crate::error::{AudioError, Result};
use dsd_file::{DsdReader, Sound};
use dsd_pcm::Decimator;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) struct Dsd {
    path: PathBuf,
    reader: DsdReader<BufReader<File>>,
    dst: Option<dsd_dst::Decoder>,
    unpacked: Vec<u8>,
    filter: Decimator,
    pcm: Vec<f64>,
    pos: usize,
    skip: u64,
    done: bool,
}

fn error(e: impl std::fmt::Display) -> AudioError {
    AudioError::Decode(format!("DSD: {e}"))
}

impl Dsd {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_pcm(path, dsd_pcm::DEFAULT_MAX_OUTPUT_RATE)
    }
    pub(super) fn open_pcm(path: &Path, max_rate: u32) -> Result<Self> {
        let file = File::open(path).map_err(AudioError::FileOpen)?;
        let reader = DsdReader::new(BufReader::new(file)).map_err(error)?;
        let rate = reader.sample_rate();
        let channels = reader.channels();
        let filter = Decimator::with_max_output_rate(rate, channels, max_rate).map_err(error)?;
        let dst = if reader.is_dst() {
            Some(dsd_dst::Decoder::new(rate, channels).map_err(error)?)
        } else {
            None
        };
        let unpacked = vec![0; dst.as_ref().map_or(0, dsd_dst::Decoder::frame_bytes)];
        Ok(Self {
            path: path.to_owned(),
            reader,
            dst,
            unpacked,
            filter,
            pcm: Vec::new(),
            pos: 0,
            skip: 0,
            done: false,
        })
    }

    fn fill(&mut self) -> Result<()> {
        while self.pos >= self.pcm.len() && !self.done {
            self.pos = 0;
            self.pcm.clear();
            let Some(sound) = self.reader.next_sound().map_err(error)? else {
                self.done = true;
                self.filter.finish(&mut self.pcm);
                self.discard();
                continue;
            };
            // 跳过目标前的整块，保留两倍滤波器延迟用于预热。只在抽取相位对齐时跳块。
            let bytes = match sound {
                Sound::Dsd(b) => b.len(),
                Sound::Dst(_) => self.unpacked.len(),
            };
            let bits = (bytes / self.filter.channels()) as u64 * 8;
            let factor = u64::from(self.filter.factor());
            let frames = bits / factor;
            if bits.is_multiple_of(factor) && self.skip > frames + 2 * self.filter.latency() as u64
            {
                self.skip -= frames;
                continue;
            }
            let input = match sound {
                Sound::Dsd(bytes) => bytes,
                Sound::Dst(frame) => {
                    self.dst
                        .as_mut()
                        .ok_or(AudioError::MissingCodecParams)?
                        .decode(frame, &mut self.unpacked)
                        .map_err(error)?;
                    &self.unpacked
                }
            };
            self.filter
                .process_interleaved(input, &mut self.pcm)
                .map_err(error)?;
            self.discard();
        }
        Ok(())
    }

    fn discard(&mut self) {
        let channels = self.filter.channels();
        let frames = self.skip.min((self.pcm.len() / channels) as u64);
        self.skip -= frames;
        self.pos = frames as usize * channels;
    }
}

impl Iterator for Dsd {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.pos >= self.pcm.len()
            && let Err(err) = self.fill()
        {
            self.done = true;
            log::warn!("{err}");
            return None;
        }
        let sample = *self.pcm.get(self.pos)?;
        self.pos += 1;
        Some(sample as f32)
    }
}

impl ExternalAudioSource for Dsd {
    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        if out.is_empty() {
            return 0;
        }
        if let Err(err) = self.fill() {
            self.done = true;
            log::warn!("{err}");
            return 0;
        }
        let count = out.len().min(self.pcm.len() - self.pos);
        for (sample, &value) in out[..count].iter_mut().zip(&self.pcm[self.pos..]) {
            *sample = value as f32;
        }
        self.pos += count;
        count
    }

    fn dsd_rate(&self) -> Option<u32> {
        Some(self.filter.dsd_rate())
    }
    fn kind(&self) -> &'static str {
        if self.dst.is_some() { "dsd-dst" } else { "dsd" }
    }
    fn sample_rate(&self) -> u32 {
        self.filter.output_rate()
    }
    fn channels(&self) -> u16 {
        self.filter.channels() as u16
    }
    fn total_duration(&self) -> Option<Duration> {
        Duration::try_from_secs_f64(
            self.reader.sample_count() as f64 / f64::from(self.reader.sample_rate()),
        )
        .ok()
    }
    fn seek(&mut self, time: Duration) -> Result<()> {
        let mut fresh = Self::open_pcm(&self.path, self.filter.output_rate())?;
        fresh.skip = (time.as_secs_f64() * f64::from(fresh.sample_rate())).round() as u64;
        *self = fresh;
        Ok(())
    }
    fn prefill(&mut self) -> Result<()> {
        self.fill()?;
        if self.pos >= self.pcm.len() {
            return Err(AudioError::NoAudioData);
        }
        Ok(())
    }
}

/// Stereo `DoP` payloads only. The renderer owns the marker phase, including silence.
/// Each u16 is exactly representable in the existing f32 ring. Never route through DSP.
pub struct DopSource {
    reader: DsdReader<BufReader<File>>,
    dst: Option<dsd_dst::Decoder>,
    unpacked: Vec<u8>,
    words: std::vec::IntoIter<u16>,
    carry: Option<[u8; 2]>,
    skip: u64,
    done: bool,
}

impl DopSource {
    pub fn open(path: &Path, start: Duration) -> Result<Self> {
        let reader = DsdReader::new(BufReader::new(
            File::open(path).map_err(AudioError::FileOpen)?,
        ))
        .map_err(error)?;
        let rate = reader.sample_rate();
        if reader.channels() != 2 || !rate.is_multiple_of(16) || rate == 0 {
            return Err(error("DoP requires stereo DSD"));
        }
        let dst = reader
            .is_dst()
            .then(|| dsd_dst::Decoder::new(rate, 2))
            .transpose()
            .map_err(error)?;
        let unpacked = vec![0; dst.as_ref().map_or(0, dsd_dst::Decoder::frame_bytes)];
        let skip = (start.as_secs_f64() * f64::from(rate / 16)).round() as u64;
        Ok(Self {
            reader,
            dst,
            unpacked,
            words: Vec::new().into_iter(),
            carry: None,
            skip,
            done: false,
        })
    }

    pub fn rate(&self) -> u32 {
        self.reader.sample_rate() / 16
    }
    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(
            self.reader.sample_count() as f64 / f64::from(self.reader.sample_rate()),
        )
    }

    fn refill(&mut self) -> Result<()> {
        let mut words = std::mem::take(&mut self.words).collect::<Vec<_>>();
        while words.is_empty() && !self.done {
            let Some(sound) = self.reader.next_sound().map_err(error)? else {
                self.done = true;
                if let Some([l, r]) = self.carry.take()
                    && self.skip == 0
                {
                    words.extend([l, r].map(|v| u16::from_be_bytes([v, 0x69])));
                }
                break;
            };
            let len = match sound {
                Sound::Dsd(b) => b.len(),
                Sound::Dst(_) => self.unpacked.len(),
            };
            if self.carry.is_none() && len.is_multiple_of(4) && self.skip >= (len / 4) as u64 {
                self.skip -= (len / 4) as u64;
                continue;
            }
            let input = match sound {
                Sound::Dsd(b) => b,
                Sound::Dst(frame) => {
                    self.dst
                        .as_mut()
                        .ok_or(AudioError::MissingCodecParams)?
                        .decode(frame, &mut self.unpacked)
                        .map_err(error)?;
                    &self.unpacked
                }
            };
            for &[l, r] in input.as_chunks::<2>().0 {
                if let Some([a, b]) = self.carry.take() {
                    if self.skip > 0 {
                        self.skip -= 1;
                    } else {
                        words.extend([u16::from_be_bytes([a, l]), u16::from_be_bytes([b, r])]);
                    }
                } else {
                    self.carry = Some([l, r]);
                }
            }
        }
        self.words = words.into_iter();
        Ok(())
    }
}

impl Iterator for DopSource {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.words.len() == 0
            && !self.done
            && let Err(e) = self.refill()
        {
            self.done = true;
            log::warn!("DoP: {e}");
        }
        self.words.next().map(f32::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TrackDecoder;
    use dsd_file::{dff, dsf};
    use dsd_pcm::DSD64_RATE;

    #[test]
    fn dsf_dff_and_dst_agree_after_seeking() {
        let dir = tempfile::tempdir().expect("创建测试目录");
        // DSD64 每声道每秒 352800 字节。使用非恒定输入检测位序、声道及滤波预热。
        let left: Vec<u8> = (0..352800)
            .map(|i| if i % 17 == 0 { 0x6b } else { 0x69 })
            .collect();
        let right: Vec<u8> = left.iter().map(|b| !b).collect();
        let dsf_data = [&left, &right].map(|c| c.iter().map(|b| b.reverse_bits()).collect());
        let frames: Vec<_> = left
            .as_chunks::<4704>()
            .0
            .iter()
            .zip(right.as_chunks::<4704>().0)
            .map(|(l, r)| {
                std::iter::once(0)
                    .chain(l.iter().zip(r).flat_map(|(&l, &r)| [l, r]))
                    .collect()
            })
            .collect();
        let files = [
            ("test.dsf", dsf::build_dsf(DSD64_RATE, &dsf_data, None)),
            ("test.dff", dff::build_dff(DSD64_RATE, &[left, right], None)),
            (
                "test.dsdiff",
                dff::build_dst_dff(DSD64_RATE, 2, &frames, None),
            ),
        ];
        let mut reference = Vec::new();
        for (name, data) in files {
            let path = dir.path().join(name);
            std::fs::write(&path, data).expect("写入 DSD");
            let mut raw = DopSource::open(&path, Duration::ZERO).expect("DoP");
            assert_eq!(raw.rate(), 176400);
            assert_eq!(raw.next(), Some(f32::from(0x6b69_u16)));
            assert_eq!(raw.next(), Some(f32::from(0x9496_u16)));
            let rest: Vec<_> = raw.collect();
            assert_eq!(rest.len(), 352798);
            assert!(
                DopSource::open(&path, Duration::from_millis(500))
                    .expect("seek")
                    .eq(rest[176398..].iter().copied())
            );
            let mut d = TrackDecoder::open(&path).expect("打开 DSD");
            assert_eq!(d.channels(), 2);
            assert_eq!(d.sample_rate(), 88200);
            assert_eq!(d.total_duration(), Some(Duration::from_secs(1)));
            d.prefill().expect("预填");
            let pcm: Vec<_> = d.by_ref().collect();
            crate::decode::track::assert_block_decode(&path, &pcm);
            assert_eq!(pcm.len(), 176400);
            assert!(pcm.iter().all(|x| x.is_finite()));
            assert!(pcm.iter().any(|x| x.abs() > 0.001));
            if reference.is_empty() {
                reference = pcm;
            } else {
                assert!(reference == pcm, "{name}");
            }
            d.seek(Duration::from_millis(500)).expect("跳转");
            assert!(
                d.by_ref().eq(reference[88200..].iter().copied()),
                "{name} seek"
            );
            d.seek(Duration::from_secs(2)).expect("越过结尾");
            assert_eq!(d.next(), None);
        }
    }
}
