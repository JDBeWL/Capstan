//! TTA / TAK 这类 lofty 不认识的容器所需的最小标签读取：ID3v2（头部）与 APEv2（尾部）。
//!
//! 这两个容器在 TLMC 曲库里普遍挂着 `ID3v2` 封面或 `APEv2` 文本标签，而 lofty 0.25
//! 既没有 True Audio 也没有 TAK 的文件类型。与其为了读几个字段把整份文件塞进通用解析器，
//! 不如按规范各写一个只读实现，顺带把 `CUESHEET` 字段拿出来供内嵌歌本使用。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 从容器里能读到的全部字段。缺省即读不到。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiteTag {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub year: Option<u16>,
    /// 内嵌 `CUESHEET` 文本（`Vorbis Comment` / `APEv2` 的文本项）。
    pub cuesheet: Option<String>,
    /// 内嵌封面：原始字节与 MIME。
    pub cover: Option<(Vec<u8>, Option<String>)>,
}

impl LiteTag {
    /// 只保留非空值，供上层逐字段覆盖。
    fn absorb(&mut self, other: Self) {
        macro_rules! fill {
            ($($field:ident),* $(,)?) => {
                $(if self.$field.is_none() { self.$field = other.$field; })*
            };
        }
        fill!(
            title,
            artist,
            album,
            album_artist,
            track_no,
            disc_no,
            year,
            cuesheet,
            cover
        );
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// 读一份文件的标签。ID3v2 先读、APEv2 补空缺，最后再看 ID3v1（年/标题这类老字段）。
#[must_use]
pub fn read(path: &Path) -> LiteTag {
    let mut tag = read_id3v2(path);
    tag.absorb(read_apev2(path));
    tag.absorb(read_id3v1(path));
    tag
}

/// `ID3v2` 头的总长度（含 10 字节头与可选 footer）。不是 `ID3` 开头返回 `None`。
#[must_use]
pub fn id3v2_len(head: &[u8]) -> Option<u64> {
    if head.len() < 10 || !head.starts_with(b"ID3") {
        return None;
    }
    let size = syncsafe(head.get(6..10)?)?;
    let footer = if head[5] & 0x10 != 0 { 10 } else { 0 };
    Some(10 + u64::from(size) + footer)
}

fn syncsafe(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 4 || bytes.iter().any(|byte| byte & 0x80 != 0) {
        return None;
    }
    Some(
        bytes[..4]
            .iter()
            .fold(0u32, |acc, byte| (acc << 7) | u32::from(*byte)),
    )
}

fn read_id3v2(path: &Path) -> LiteTag {
    let Ok(bytes) = std::fs::read(path) else {
        return LiteTag::default();
    };
    let Some(len) = id3v2_len(&bytes) else {
        return LiteTag::default();
    };
    let len = usize::try_from(len).unwrap_or(bytes.len()).min(bytes.len());
    if len < 10 {
        return LiteTag::default();
    }
    let version = bytes[3];
    let body = &bytes[10..len];
    parse_id3v2_frames(version, body)
}

/// 按 ID3v2.2 / 2.3 / 2.4 的帧结构逐帧解析。遇到填充或非法帧就停。
fn parse_id3v2_frames(version: u8, body: &[u8]) -> LiteTag {
    let mut tag = LiteTag::default();
    let header_len = if version <= 2 { 6 } else { 10 };
    let mut offset = 0usize;
    while offset + header_len <= body.len() {
        let (id, size) = if version <= 2 {
            let id = &body[offset..offset + 3];
            let size = body.get(offset + 3..offset + 6).map(|raw| {
                raw.iter()
                    .fold(0usize, |acc, byte| (acc << 8) | usize::from(*byte))
            });
            (id.to_vec(), size)
        } else {
            let id = &body[offset..offset + 4];
            let size = body.get(offset + 4..offset + 8).and_then(|raw| {
                // v2.4 用 syncsafe，v2.3 用普通 u32。
                if version >= 4 {
                    syncsafe(raw).map(|value| value as usize)
                } else {
                    Some(u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize)
                }
            });
            (id.to_vec(), size)
        };
        let Some(size) = size else { break };
        // 帧 id 是 A-Z 与 0-9（`TIT2` / `APIC` / `TT2`）。
        if !id
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        {
            break;
        }
        let start = offset + header_len;
        let Some(frame) = body.get(start..start.saturating_add(size)) else {
            break;
        };
        apply_frame(&mut tag, &String::from_utf8_lossy(&id), frame);
        offset = start + size;
    }
    tag
}

fn apply_frame(tag: &mut LiteTag, id: &str, frame: &[u8]) {
    match id {
        "TIT2" | "TT2" => tag.title = text_frame(frame),
        "TPE1" | "TP1" => tag.artist = text_frame(frame),
        "TALB" | "TAL" => tag.album = text_frame(frame),
        "TPE2" | "TP2" => tag.album_artist = text_frame(frame),
        "TRCK" | "TRK" => tag.track_no = text_frame(frame).and_then(|v| number(&v)),
        "TPOS" | "TPA" => tag.disc_no = text_frame(frame).and_then(|v| number(&v)),
        "TYER" | "TDRC" | "TYE" => tag.year = text_frame(frame).and_then(|v| year(&v)),
        // APIC（v2.3/2.4）与 PIC（v2.2）都是内嵌封面；已有封面时不覆盖。
        "APIC" | "PIC" if tag.cover.is_none() => {
            tag.cover = parse_apic(frame, id == "PIC");
        }
        _ => {}
    }
}

/// 文本帧：首字节是编码，剩余是内容。多值用 `\0` 分隔，只取第一段。
fn text_frame(frame: &[u8]) -> Option<String> {
    let (&encoding, body) = frame.split_first()?;
    let text = decode_text(encoding, body)?;
    let first = text.split('\0').next().unwrap_or("").trim().to_owned();
    (!first.is_empty()).then_some(first)
}

fn decode_text(encoding: u8, body: &[u8]) -> Option<String> {
    match encoding {
        0 => Some(body.iter().map(|byte| char::from(*byte)).collect()),
        1 => Some(decode_utf16(body, true)),
        2 => Some(decode_utf16(body, false)),
        3 => String::from_utf8(body.to_vec()).ok(),
        _ => Some(String::from_utf8_lossy(body).into_owned()),
    }
}

fn decode_utf16(body: &[u8], bom_allowed: bool) -> String {
    let (body, little) = if bom_allowed && body.starts_with(&[0xFF, 0xFE]) {
        (&body[2..], true)
    } else if bom_allowed && body.starts_with(&[0xFE, 0xFF]) {
        (&body[2..], false)
    } else {
        (body, true)
    };
    let units: Vec<u16> = body
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            if little {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

/// `APIC`：编码(1) MIME\0 图片类型(1) 描述\0 数据。v2.2 的 `PIC` 用 3 字节格式码代替 MIME。
fn parse_apic(frame: &[u8], legacy: bool) -> Option<(Vec<u8>, Option<String>)> {
    let (&encoding, rest) = frame.split_first()?;
    let (mime, rest) = if legacy {
        let format = rest.get(..3)?;
        let mime = match format {
            b"JPG" => "image/jpeg".to_owned(),
            b"PNG" => "image/png".to_owned(),
            other => String::from_utf8_lossy(other).into_owned(),
        };
        (mime, rest.get(3..)?)
    } else {
        let end = rest.iter().position(|byte| *byte == 0)?;
        (
            String::from_utf8_lossy(rest.get(..end)?).into_owned(),
            rest.get(end + 1..)?,
        )
    };
    let rest = rest.get(1..)?; // 图片类型
    let data = match encoding {
        // UTF-16 描述用双字节 0 结尾。
        1 | 2 => {
            let mut offset = 0usize;
            while offset + 1 < rest.len() {
                if rest[offset] == 0 && rest[offset + 1] == 0 {
                    offset += 2;
                    break;
                }
                offset += 2;
            }
            rest.get(offset..)?
        }
        _ => rest.get(
            rest.iter()
                .position(|byte| *byte == 0)
                .map_or(0, |at| at + 1)..,
        )?,
    };
    let mime = (!mime.is_empty()).then_some(mime);
    (!data.is_empty()).then(|| (data.to_vec(), mime))
}

fn number(raw: &str) -> Option<u32> {
    let digits: String = raw
        .chars()
        .skip_while(|ch| !ch.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok().filter(|value| *value > 0)
}

fn year(raw: &str) -> Option<u16> {
    let digits: String = raw.chars().take_while(char::is_ascii_digit).collect();
    digits.get(..4)?.parse().ok()
}

/// `APEv2` 尾部标签。`APETAGEX` 在文件末尾 32 字节处；标签总长（含 footer、不含 header）在 footer 内。
fn read_apev2(path: &Path) -> LiteTag {
    let Ok(bytes) = std::fs::read(path) else {
        return LiteTag::default();
    };
    let Some((items, _)) = apev2_items(&bytes) else {
        return LiteTag::default();
    };
    let mut tag = LiteTag::default();
    for (key, value) in &items {
        let key_lower = key.to_ascii_lowercase();
        match key_lower.as_str() {
            "title" => tag.title = utf8(value),
            "artist" => tag.artist = utf8(value),
            "album" => tag.album = utf8(value),
            "album artist" | "albumartist" => tag.album_artist = utf8(value),
            "track" => tag.track_no = utf8(value).as_deref().and_then(number),
            "disc" | "discnumber" => tag.disc_no = utf8(value).as_deref().and_then(number),
            "year" | "date" => tag.year = utf8(value).as_deref().and_then(year),
            "cuesheet" => tag.cuesheet = utf8(value),
            // 二进制项的值以「文件名\0」开头，其后才是图片数据。
            "cover art (front)" | "cover art (back)" if tag.cover.is_none() => {
                if let Some(split) = value.iter().position(|byte| *byte == 0) {
                    let data = value.get(split + 1..).unwrap_or(&[]).to_vec();
                    let name = String::from_utf8_lossy(value.get(..split).unwrap_or(&[]));
                    let mime = mime_for_name(&name);
                    if !data.is_empty() {
                        tag.cover = Some((data, mime));
                    }
                }
            }
            _ => {}
        }
    }
    tag
}

fn utf8(value: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(value).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn mime_for_name(name: &str) -> Option<String> {
    let extension = name.rsplit('.').next()?;
    let mime = if extension.eq_ignore_ascii_case("png") {
        "image/png"
    } else if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") {
        "image/jpeg"
    } else if extension.eq_ignore_ascii_case("webp") {
        "image/webp"
    } else if extension.eq_ignore_ascii_case("bmp") {
        "image/bmp"
    } else {
        return None;
    };
    Some(mime.to_owned())
}

/// `APEv2` 项列表：键值对，以及标签在文件中的起始偏移。
pub type ApeV2Items = (Vec<(String, Vec<u8>)>, usize);

/// 解析 `APEv2` 项列表。返回 `(键值对, 标签起始偏移)`。
#[must_use]
pub fn apev2_items(bytes: &[u8]) -> Option<ApeV2Items> {
    if bytes.len() < 32 {
        return None;
    }
    let footer_at = bytes.len() - 32;
    if &bytes[footer_at..footer_at + 8] != b"APETAGEX" {
        return None;
    }
    let footer = &bytes[footer_at..];
    let size = u32::from_le_bytes([footer[12], footer[13], footer[14], footer[15]]) as usize;
    let count = u32::from_le_bytes([footer[16], footer[17], footer[18], footer[19]]) as usize;
    let flags = u32::from_le_bytes([footer[20], footer[21], footer[22], footer[23]]);
    let has_header = flags & 0x8000_0000 != 0;
    // 标签总长含 footer、不含 header。
    let start = bytes.len().checked_sub(size)?;
    let mut offset = start + if has_header { 32 } else { 0 };
    let mut items = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        let head = bytes.get(offset..offset + 8)?;
        let item_size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        offset += 8;
        let end = offset.checked_add(item_size)?.min(bytes.len());
        let payload = bytes.get(offset..end)?;
        let split = payload.iter().position(|byte| *byte == 0)?;
        let key = String::from_utf8_lossy(payload.get(..split)?).into_owned();
        let value = payload.get(split + 1..).unwrap_or(&[]).to_vec();
        items.push((key, value));
        offset = end;
    }
    Some((items, start))
}

/// `ID3v1` 尾标签（128 字节）。只有老资源会写，留作最后的标题/年份兜底。
fn read_id3v1(path: &Path) -> LiteTag {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(mut file) = std::fs::File::open(path) else {
        return LiteTag::default();
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return LiteTag::default();
    };
    if len < 128 || file.seek(SeekFrom::Start(len - 128)).is_err() {
        return LiteTag::default();
    }
    let mut tag_bytes = [0u8; 128];
    if file.read_exact(&mut tag_bytes).is_err() || &tag_bytes[..3] != b"TAG" {
        return LiteTag::default();
    }
    let field = |range: std::ops::Range<usize>| {
        let text = crate::cue::decode_text(&tag_bytes[range]);
        let trimmed = text.trim_end_matches(['\0', ' ']).trim().to_owned();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    LiteTag {
        title: field(3..33),
        artist: field(33..63),
        album: field(63..93),
        year: field(93..97).and_then(|raw| raw.parse::<u16>().ok().filter(|y| *y > 1000)),
        ..LiteTag::default()
    }
}

/// 路径的便捷包装，供调用方在日志里点名是哪份文件读不到标签。
#[must_use]
pub fn read_with_path(path: &Path) -> (PathBuf, LiteTag) {
    (path.to_path_buf(), read(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_frame(encoding: u8, text: &str) -> Vec<u8> {
        let mut frame = vec![encoding];
        match encoding {
            0 | 3 => frame.extend_from_slice(text.as_bytes()),
            _ => unreachable!(),
        }
        frame
    }

    fn id3v2_with_body(body: &[u8]) -> Vec<u8> {
        let mut out = b"ID3\x04\x00\x00".to_vec();
        let size = body.len();
        out.extend_from_slice(&[
            ((size >> 21) & 0x7f) as u8,
            ((size >> 14) & 0x7f) as u8,
            ((size >> 7) & 0x7f) as u8,
            (size & 0x7f) as u8,
        ]);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn id3v2文本帧映射到字段() {
        // v2.3/2.4 的帧头是 id(4) + size(4) + flags(2)，flags 不能省。
        let mut body = Vec::new();
        let title = text_frame(3, "夜航西飞");
        body.extend_from_slice(b"TIT2");
        body.extend_from_slice(&(title.len() as u32).to_be_bytes());
        body.extend_from_slice(&[0u8; 2]);
        body.extend_from_slice(&title);
        let album = text_frame(0, "Alstroemeria");
        body.extend_from_slice(b"TALB");
        body.extend_from_slice(&(album.len() as u32).to_be_bytes());
        body.extend_from_slice(&[0u8; 2]);
        body.extend_from_slice(&album);

        let bytes = id3v2_with_body(&body);
        let tag = parse_id3v2_frames(4, &bytes[10..]);
        assert_eq!(tag.title.as_deref(), Some("夜航西飞"));
        assert_eq!(tag.album.as_deref(), Some("Alstroemeria"));
    }

    #[test]
    fn id3v2长度按syncsafe计算() {
        let bytes = b"ID3\x04\x00\x00\x00\x00\x02\x00";
        assert_eq!(id3v2_len(bytes), Some(10 + 256));
        assert_eq!(id3v2_len(b"TTA1"), None);
    }

    #[test]
    fn apev2项按尾部footer剥出() {
        let mut items = Vec::new();
        // 项目长度 = key("Title") + NUL + 值("TTA")。
        items.extend_from_slice(&(9u32).to_le_bytes());
        items.extend_from_slice(&0u32.to_le_bytes());
        items.extend_from_slice(b"Title\0TTA");
        let tag_size = items.len() + 32;
        let mut bytes = items.clone();
        bytes.extend_from_slice(b"APETAGEX");
        bytes.extend_from_slice(&2000u32.to_le_bytes());
        bytes.extend_from_slice(&(tag_size as u32).to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 8]);

        let (parsed, start) = apev2_items(&bytes).expect("应当认出 APEv2");
        assert_eq!(start, 0);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, "Title");
        assert_eq!(parsed[0].1, b"TTA");
    }
}
