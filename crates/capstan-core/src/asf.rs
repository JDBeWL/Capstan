//! 只读取 ASF Header Object，扫描曲库时无需启动 Windows 媒体线程。
use crate::tag_lite::LiteTag;
use crate::{AudioInfo, Signature, signature_of};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

// GUID 按文件中的字节序比较。
const FILE: u128 = 0xa1dcab8c47a9cf118ee400c00c205365;
const STREAM: u128 = 0x9107dcb7b7a9cf118ee600c00c205365;
const AUDIO: u128 = 0x409e69f84d5bcf11a8fd00805f5c442b;
const CONTENT: u128 = 0x3326b2758e66cf11a6d900aa0062ce6c;

#[derive(Default)]
pub(crate) struct Asf {
    pub info: AudioInfo,
    pub duration: Option<Duration>,
    pub tag: LiteTag,
}

fn field<const N: usize>(buf: &[u8], start: usize) -> Option<[u8; N]> {
    buf.get(start..start.checked_add(N)?)?.try_into().ok()
}

fn text(data: &[u8]) -> Option<String> {
    let units: Vec<_> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .take_while(|&v| v != 0)
        .collect();
    (!units.is_empty()).then(|| String::from_utf16_lossy(&units))
}

pub(crate) fn read(path: &Path) -> Option<Asf> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut head = [0; 30];
    file.read_exact(&mut head).ok()?;
    if signature_of(&head) != Some(Signature::Wma) {
        return None;
    }
    let end = u64::from_le_bytes(field(&head, 16)?).min(file.metadata().ok()?.len());
    let count = u32::from_le_bytes(field(&head, 24)?);
    let mut offset = 30u64;
    let mut meta = Asf::default();
    for _ in 0..count.min(4096) {
        if end.saturating_sub(offset) < 24 {
            break;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut header = [0; 24];
        file.read_exact(&mut header).ok()?;
        let size = u64::from_le_bytes(field(&header, 16)?);
        if size < 24 || size > end - offset {
            return None;
        }
        offset += size;
        let id = u128::from_be_bytes(field(&header, 0)?);
        let limit = match id {
            FILE | STREAM => 80,
            CONTENT => 131_080,
            _ => continue,
        };
        let mut body = vec![0; (size - 24).min(limit) as usize];
        file.read_exact(&mut body).ok()?;
        match id {
            FILE => {
                let play = u64::from_le_bytes(field(&body, 40)?);
                let preroll = u64::from_le_bytes(field(&body, 56)?);
                let ticks = play.saturating_sub(preroll.saturating_mul(10_000));
                if ticks > 0 {
                    meta.duration = Some(Duration::from_nanos(ticks.saturating_mul(100)));
                }
            }
            STREAM
                if meta.info.sample_rate.is_none()
                    && u128::from_be_bytes(field(&body, 0)?) == AUDIO =>
            {
                // Stream Properties 固定字段后为 WAVEFORMATEX。
                let rate = u32::from_le_bytes(field(&body, 58)?);
                let bytes = u32::from_le_bytes(field(&body, 62)?);
                meta.info.sample_rate = (rate > 0).then_some(rate);
                meta.info.bitrate = (bytes > 0).then_some(bytes / 125);
                if u16::from_le_bytes(field(&body, 54)?) == 0x163 {
                    meta.info.bit_depth = u8::try_from(u16::from_le_bytes(field(&body, 68)?))
                        .ok()
                        .filter(|&b| b > 0);
                }
            }
            CONTENT => {
                let title = usize::from(u16::from_le_bytes(field(&body, 0)?));
                let artist = usize::from(u16::from_le_bytes(field(&body, 2)?));
                meta.tag.title = text(body.get(10..10 + title)?);
                meta.tag.artist = text(body.get(10 + title..10 + title + artist)?);
            }
            _ => {}
        }
    }
    Some(meta)
}
