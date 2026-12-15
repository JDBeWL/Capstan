//! CUE 歌本解析，涵盖编码嗅探、语法容错、`FILE` 音频路径匹配与子轨区间计算。
//!
//! TLMC 的抓轨流程（EAC、CUERipper）产出的 `.cue` 有几种常见的不规整写法：
//! Shift-JIS 编码、`FILE "Album.wav" WAVE` 而磁盘上是 `.tta`/`.flac`、以及一整份
//! `.cue` 只引用一条 `FILE` 但文件名与目录名无关。这几种情况都必须能认出来，
//! 否则整张专辑会退化成「一首整轨」。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};

use crate::error::{CoreError, Result};
use crate::track::cd_frame_duration;

/// `.cue` 里的一条 `FILE` 及其下属音轨。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CueFile {
    /// 原样保留的 `FILE` 名字（可能含盘符、反斜杠或多余目录）。
    pub name: String,
    /// `WAVE` / `BINARY` / `MP3` 等容器类型。仅用于日志与错误文案。
    pub kind: String,
    pub tracks: Vec<CueTrack>,
}

/// 一条 `TRACK`。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CueTrack {
    /// 1-based 音轨编号（`TRACK 01 AUDIO` -> 1）。
    pub number: u16,
    /// `AUDIO` / `MODE1/2352` 等。数据轨不进曲库。
    pub kind: String,
    pub title: Option<String>,
    pub performer: Option<String>,
    pub songwriter: Option<String>,
    pub isrc: Option<String>,
    /// `INDEX 00`（前间隙起点）；缺失时为 `None`。
    pub index00: Option<Duration>,
    /// `INDEX 01`（实际起播点）。缺失时该轨放弃。
    pub index01: Option<Duration>,
    /// `PREGAP` / `POSTGAP` 声明的附加间隙，仅记录，不参与区间计算。
    pub pregap: Option<Duration>,
    pub postgap: Option<Duration>,
    /// 音轨级 `REM` 键值，如 `REM COMPOSER`。
    pub rem: Vec<(String, String)>,
}

impl CueTrack {
    /// 是否为音频轨。`MODE1/2352` 这类数据轨一律跳过。
    #[must_use]
    pub fn is_audio(&self) -> bool {
        self.kind.eq_ignore_ascii_case("AUDIO")
    }

    /// 起播点优先取 `INDEX 01`，缺失时退回 `INDEX 00`（部分抓轨工具省掉了 01 行）。
    #[must_use]
    pub fn start(&self) -> Option<Duration> {
        self.index01.or(self.index00)
    }

    /// 音轨级 `REM` 值，键名大小写不敏感。
    #[must_use]
    pub fn rem_value(&self, key: &str) -> Option<&str> {
        self.rem
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.trim().is_empty())
    }
}

/// 整份歌本。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CueSheet {
    pub title: Option<String>,
    /// 专辑艺术家，即东方同人社团。
    pub performer: Option<String>,
    pub genre: Option<String>,
    /// `REM DATE`，形如 `2007` 或 `2007-08-17`。原样保留。
    pub date: Option<String>,
    pub catalog: Option<String>,
    /// `REM DISCNUMBER`。
    pub disc_number: Option<u32>,
    /// `REM TOTALDISCS`。
    pub total_discs: Option<u32>,
    pub comment: Option<String>,
    pub files: Vec<CueFile>,
}

impl CueSheet {
    /// 发行年份，从 `REM DATE` 的前四位数字取。取不到则 `None`。
    #[must_use]
    pub fn year(&self) -> Option<u16> {
        let date = self.date.as_deref()?;
        let digits: String = date.chars().take_while(char::is_ascii_digit).collect();
        digits.get(..4)?.parse().ok()
    }
}

/// 一条已解析出音频文件与区间的子轨，供 [`crate::metadata`] 组装成 `Track`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueEntry {
    /// 磁盘上真实存在的音频文件。
    pub audio: PathBuf,
    /// 共用的 `.cue` 文件。
    pub cue: PathBuf,
    /// 1-based 音轨号。
    pub number: u16,
    pub start: Duration,
    /// `None` 表示播至文件尾。
    pub end: Option<Duration>,
    pub pregap_start: Option<Duration>,
    pub title: Option<String>,
    pub performer: Option<String>,
    pub songwriter: Option<String>,
    pub isrc: Option<String>,
}

/// 音频容器扩展名按「无损优先、可播优先」排序，`FILE` 里写 `.wav` 而磁盘上是其他文件时按它命中。
const AUDIO_PREFERENCE: &[&str] = &[
    "flac", "dsf", "dff", "dsdiff", "tta", "wav", "wave", "tak", "wv", "ape", "alac", "aiff",
    "aif", "m4a", "opus", "ogg", "mp3", "aac", "mp2", "mp1", "aifc", "caf", "mka", "webm", "mkv",
    "mpc", "mpp", "mp+", "wma", "asf",
];

/// 读一份 `.cue` 并解码。文件读不到时返回 [`CoreError::Io`]；内容畸形只影响解析结果，
/// 不会报错。半份歌本总比整张专辑消失好。
pub fn read(path: &Path) -> Result<CueSheet> {
    let bytes = std::fs::read(path).map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(parse(&decode_text(&bytes)))
}

/// 把歌本字节转成文本。BOM 优先，其次严格 UTF-8，最后交给 `chardetng` 统计判定。
///
/// TLMC 日文 EAC 抓轨的 `.cue` 绝大多数是 Shift-JIS；国区资源常见 GB18030/BIG5。
/// 只信任编码声明会大面积乱码，只信任 UTF-8 会把它们整份放弃。
#[must_use]
pub fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, false);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }

    // ISO-2022-JP 是邮件里的老编码，歌本几乎不会用；禁用可避免把它误判成日文。
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    // 已排除合法 UTF-8，这里让检测器在 1252 与多字节编码之间选。
    let encoding = detector.guess(None, Utf8Detection::Allow);
    let (text, _, _) = encoding.decode(bytes);
    text.into_owned()
}

/// UTF-16 解码。奇数字节截断，避免 `chunks_exact` 丢尾后越界。
fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

/// 解析歌本文本。语法不合法或认不出的行直接跳过，不中断整份。
#[must_use]
pub fn parse(text: &str) -> CueSheet {
    let mut sheet = CueSheet::default();
    let mut files: Vec<CueFile> = Vec::new();
    let mut current: Option<CueFile> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let Some((command, rest)) = split_command(line) else {
            continue;
        };
        let tokens = tokenize(rest);

        match command.as_str() {
            "REM" => apply_rem(&mut sheet, current.as_mut(), &tokens),
            "TITLE" => {
                let value = joined(&tokens);
                if let Some(track) = current
                    .as_mut()
                    .and_then(|file| file.tracks.last_mut())
                    .filter(|track| track_open_pending(track))
                {
                    track.title = value;
                } else {
                    sheet.title = value;
                }
            }
            "PERFORMER" => {
                let value = joined(&tokens);
                if let Some(track) = current
                    .as_mut()
                    .and_then(|file| file.tracks.last_mut())
                    .filter(|track| track_open_pending(track))
                {
                    track.performer = value;
                } else {
                    sheet.performer = value;
                }
            }
            "SONGWRITER" => {
                if let Some(track) = current
                    .as_mut()
                    .and_then(|file| file.tracks.last_mut())
                    .filter(|track| track_open_pending(track))
                {
                    track.songwriter = joined(&tokens);
                }
            }
            "CATALOG" => sheet.catalog = joined(&tokens),
            // `CDTEXTFILE` / `FLAGS` 等对本程序无意义，跳过。
            "FILE" => {
                if let Some(file) = current.take() {
                    files.push(file);
                }
                let name = tokens.first().cloned().unwrap_or_default();
                let kind = tokens.get(1).cloned().unwrap_or_default();
                current = Some(CueFile {
                    name,
                    kind,
                    tracks: Vec::new(),
                });
            }
            "TRACK" => {
                let Some(number) = tokens
                    .first()
                    .and_then(|raw| raw.trim().parse::<u16>().ok())
                    .filter(|number| *number > 0)
                else {
                    continue;
                };
                let kind = tokens.get(1).cloned().unwrap_or_default();
                let file = current.get_or_insert_with(CueFile::default);
                file.tracks.push(CueTrack {
                    number,
                    kind,
                    ..CueTrack::default()
                });
            }
            "INDEX" => {
                let Some(track) = current.as_mut().and_then(|file| file.tracks.last_mut()) else {
                    continue;
                };
                let Some(index_no) = tokens.first().and_then(|raw| raw.parse::<u8>().ok()) else {
                    continue;
                };
                let Some(time) = tokens.get(1).and_then(|raw| parse_timestamp(raw)) else {
                    continue;
                };
                match index_no {
                    0 => track.index00 = Some(time),
                    1 => track.index01 = Some(time),
                    _ => {}
                }
            }
            "PREGAP" => {
                if let Some(track) = current.as_mut().and_then(|f| f.tracks.last_mut()) {
                    track.pregap = tokens.first().and_then(|raw| parse_timestamp(raw));
                }
            }
            "POSTGAP" => {
                if let Some(track) = current.as_mut().and_then(|f| f.tracks.last_mut()) {
                    track.postgap = tokens.first().and_then(|raw| parse_timestamp(raw));
                }
            }
            "ISRC" => {
                if let Some(track) = current.as_mut().and_then(|f| f.tracks.last_mut()) {
                    track.isrc = joined(&tokens);
                }
            }
            _ => {}
        }
    }

    if let Some(file) = current {
        files.push(file);
    }
    sheet.files = files;
    sheet
}

/// `TRACK` 行之后、`INDEX` 之前的 `TITLE`/`PERFORMER` 属于这一条音轨。
/// 没有更精确的「轨内」标记可用，用「这一轨还没有任何时间戳」作为判据即可：
/// 一旦出现 `INDEX`，后续的 `TITLE` 只可能是下一轨的（如果下一轨的 `TRACK` 行被漏写）。
fn track_open_pending(track: &CueTrack) -> bool {
    track.index00.is_none() && track.index01.is_none()
}

/// 拆出命令与其余部分。命令是大写 ASCII 关键字，遇到空白即结束。
fn split_command(line: &str) -> Option<(String, &str)> {
    let end = line.find(char::is_whitespace).unwrap_or(line.len());
    let command = line.get(..end)?;
    if command.is_empty() || !command.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }
    let rest = line.get(end..).unwrap_or("").trim();
    Some((command.to_ascii_uppercase(), rest))
}

/// 把一段参数拆成词。双引号内的内容整体算一个词，容忍未闭合的引号（截到行尾）。
fn tokenize(rest: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = rest.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut word = String::new();
            for next in chars.by_ref() {
                if next == '"' {
                    break;
                }
                word.push(next);
            }
            tokens.push(word);
        } else {
            let mut word = String::new();
            while let Some(&next) = chars.peek() {
                if next.is_whitespace() {
                    break;
                }
                word.push(next);
                chars.next();
            }
            tokens.push(word);
        }
    }
    tokens
}

/// 把参数重新拼成字符串。文件名与标题里的空格要保留。
fn joined(tokens: &[String]) -> Option<String> {
    let text = tokens.join(" ");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// `REM` 行。`REM DATE 2007` 的键在第一个词，值在其余部分。
fn apply_rem(sheet: &mut CueSheet, file: Option<&mut CueFile>, tokens: &[String]) {
    let Some((key, value)) = tokens.split_first() else {
        return;
    };
    let Some(value) = joined(value) else {
        return;
    };
    // `REM` 出现在 `TRACK` 之后即视为音轨级注解，与专辑级同名键不冲突。
    if let Some(track) = file.and_then(|file| file.tracks.last_mut()) {
        if key.eq_ignore_ascii_case("DATE")
            && track.index00.is_none()
            && track.index01.is_none()
            && sheet.date.is_none()
        {
            sheet.date = Some(value.clone());
        }
        track.rem.push((key.clone(), value));
        return;
    }
    match key.to_ascii_uppercase().as_str() {
        "GENRE" => sheet.genre = Some(value),
        "DATE" => sheet.date = Some(value),
        "DISCNUMBER" => sheet.disc_number = value.trim().parse().ok(),
        "TOTALDISCS" => sheet.total_discs = value.trim().parse().ok(),
        "COMMENT" => sheet.comment = Some(value),
        _ => {}
    }
}

/// `MM:SS:FF`。`MM` 允许超过 99（长镜像），`SS < 60`、`FF < 75` 才是硬性约束。
#[must_use]
pub fn parse_timestamp(raw: &str) -> Option<Duration> {
    let mut parts = raw.trim().split(':');
    let minutes: u64 = parts.next()?.trim().parse().ok()?;
    let seconds: u64 = parts.next()?.trim().parse().ok()?;
    let frames: u64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() || seconds >= 60 || frames >= 75 {
        return None;
    }
    let total_frames = minutes.checked_mul(60 * 75)? + seconds * 75 + frames;
    Some(cd_frame_duration(total_frames))
}

/// 把 `FILE` 里的名字落到磁盘上的真实音频文件。
///
/// 严格限定在 `.cue` 同目录内。先剥盘符与反斜杠前缀再拼接，禁止 `..` 穿越。
/// 四级容错依次是精确匹配、ASCII 大小写不敏感、同 stem 换扩展名、单 `FILE` 改名兜底。
#[must_use]
pub fn resolve_audio(cue_path: &Path, file_name: &str) -> Option<PathBuf> {
    let dir = cue_path.parent().unwrap_or_else(|| Path::new("."));
    let wanted = sanitize_file_name(file_name)?;

    let exact = dir.join(&wanted);
    if exact.is_file() {
        return Some(exact);
    }

    let entries = std::fs::read_dir(dir).ok()?;
    let mut by_name: Vec<PathBuf> = Vec::new();
    for entry in entries.filter_map(std::result::Result::ok) {
        let path = entry.path();
        if path.is_file() {
            by_name.push(path);
        }
    }
    let wanted_key = wanted.to_lowercase();
    if let Some(hit) = by_name.iter().find(|candidate| {
        candidate
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .is_some_and(|name| name == wanted_key)
    }) {
        return Some(hit.clone());
    }

    // 同 stem 换扩展名。EAC 的 `FILE "Album.wav" WAVE` 在 TLMC 里常常对应 `.tta`。
    if let Some(stem) = Path::new(&wanted)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
    {
        for ext in AUDIO_PREFERENCE {
            if let Some(hit) = by_name.iter().find(|candidate| {
                candidate
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().to_lowercase())
                    .is_some_and(|candidate_stem| candidate_stem == stem)
                    && candidate
                        .extension()
                        .and_then(|value| value.to_str())
                        .is_some_and(|value| value.eq_ignore_ascii_case(ext))
            }) {
                return Some(hit.clone());
            }
        }
    }

    None
}

/// 单 `FILE` 改名兜底。整份 `.cue` 只引用一条 `FILE` 却没命中时，按 `.cue` 自身的
/// stem 找同目录音频。TLMC 里 `[社团] Album (2007)/track.cue` 配 `Album.tta` 很常见。
#[must_use]
pub fn resolve_by_cue_stem(cue_path: &Path) -> Option<PathBuf> {
    let dir = cue_path.parent()?;
    let cue_stem = cue_path.file_stem()?.to_string_lossy().to_lowercase();
    for ext in AUDIO_PREFERENCE {
        let candidate = dir.join(format!("{cue_stem}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    // 扩展名大小写不一致时再扫一遍目录。
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.filter_map(std::result::Result::ok) {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let same_stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_lowercase())
            .is_some_and(|stem| stem == cue_stem);
        let audio = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                AUDIO_PREFERENCE
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(ext))
            });
        if same_stem && audio {
            return Some(path);
        }
    }
    None
}

/// 剥掉盘符与目录部分，只留文件名。`..` 一律拒绝。
fn sanitize_file_name(raw: &str) -> Option<String> {
    // 先按键段检查 `..`，再取末段，`../evil.flac` 的末段看起来完全无害。
    if raw
        .split(['\\', '/'])
        .any(|part| part.trim().trim_matches('"') == "..")
    {
        return None;
    }
    let name = raw
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_matches('"')
        .to_owned();
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    Some(name)
}

/// 把歌本展开成子轨条目。区间按 `[track[i].index01, track[i+1].index01)` 切分，
/// 末轨 `end = None`（播到文件尾）。
///
/// 返回空表示这整份歌本不可用，可能是孤儿 `.cue`（没有对应音频）、全是数据轨、
/// 或区间倒挂（`start >= end`）。调用方据此把音频回退成普通单文件。
#[must_use]
pub fn expand(cue_path: &Path, sheet: &CueSheet) -> Vec<CueEntry> {
    let mut out = Vec::new();
    let single_file = sheet.files.len() <= 1;

    for file in &sheet.files {
        let Some(audio) = resolve_audio(cue_path, &file.name).or_else(|| {
            // 只有一条 FILE 时才允许按 `.cue` 的 stem 猜，多条时必须各自对上。
            single_file.then(|| resolve_by_cue_stem(cue_path)).flatten()
        }) else {
            continue;
        };

        let mut tracks: Vec<&CueTrack> = file
            .tracks
            .iter()
            .filter(|track| track.is_audio() && track.start().is_some())
            .collect();
        // 与歌本顺序不一致的镜像（少见）按时间戳排，否则区间会倒挂。
        tracks.sort_by_key(|track| track.start());

        let mut entries: Vec<CueEntry> = Vec::with_capacity(tracks.len());
        for (index, track) in tracks.iter().enumerate() {
            let start = track.start().unwrap_or_default();
            let end = tracks
                .get(index + 1)
                .map(|next| next.start().unwrap_or_default());
            if end.is_some_and(|end| end <= start) {
                return Vec::new();
            }
            entries.push(CueEntry {
                audio: audio.clone(),
                cue: cue_path.to_path_buf(),
                number: track.number,
                start,
                end,
                pregap_start: track.index00,
                title: track.title.clone(),
                performer: track.performer.clone(),
                songwriter: track.songwriter.clone(),
                isrc: track.isrc.clone(),
            });
        }
        out.extend(entries);
    }
    out
}

/// 内嵌 `CUESHEET` 文本（`Vorbis Comment` / `APEv2` 里的 `CUESHEET` 字段）解析后绑定到当前音频。
///
/// 内嵌歌本没有 `FILE` 行时，等价于「单 FILE = 当前音频」。这里补一条虚拟 `FILE`，
/// 让 [`expand`] 的同一套区间逻辑可以直接复用。
#[must_use]
pub fn embedded_entries(audio_path: &Path, text: &str) -> Vec<CueEntry> {
    let mut sheet = parse(text);
    if sheet.files.is_empty() {
        sheet.files.push(CueFile {
            name: audio_path
                .file_name()
                .map_or_default(|name| name.to_string_lossy().into_owned()),
            kind: "WAVE".to_owned(),
            tracks: Vec::new(),
        });
    }
    // 内嵌歌本的所有 `FILE` 都必须指向当前音频，外置 `.cue` 才有多文件语义。
    for file in &mut sheet.files {
        file.name = audio_path.file_name().map_or_else(
            || file.name.clone(),
            |name| name.to_string_lossy().into_owned(),
        );
    }
    let mut out = Vec::new();
    for file in &sheet.files {
        let mut tracks: Vec<&CueTrack> = file
            .tracks
            .iter()
            .filter(|track| track.is_audio() && track.start().is_some())
            .collect();
        tracks.sort_by_key(|track| track.start());
        for (index, track) in tracks.iter().enumerate() {
            let start = track.start().unwrap_or_default();
            let end = tracks
                .get(index + 1)
                .map(|next| next.start().unwrap_or_default());
            if end.is_some_and(|end| end <= start) {
                return Vec::new();
            }
            out.push(CueEntry {
                audio: audio_path.to_path_buf(),
                // 内嵌歌本没有真实 `.cue`；`cue` 字段的「有无外置歌本」语义由
                // `cue_path` 是否为 `None` 表达，这里留音频路径只为日志可读。
                cue: audio_path.to_path_buf(),
                number: track.number,
                start,
                end,
                pregap_start: track.index00,
                title: track.title.clone(),
                performer: track.performer.clone(),
                songwriter: track.songwriter.clone(),
                isrc: track.isrc.clone(),
            });
        }
    }
    out
}

/// 一份歌本里所有音轨级 `REM` 键值汇总，供后续展示作曲家等字段。
#[must_use]
pub fn track_remarks(entry: &CueTrack) -> HashMap<String, String> {
    entry.rem.iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EAC_CUE: &str = r#"
REM GENRE "Trance"
REM DATE 2007
REM DISCID 8C0B4F0A
REM DISCNUMBER 2
REM TOTALDISCS 3
PERFORMER "Alstroemeria Records"
TITLE "EXSERENS"
FILE "Alstroemeria Records - EXSERENS.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Bad Apple"
    PERFORMER "nomico"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Interlude"
    INDEX 00 04:12:10
    INDEX 01 04:14:25
"#;

    #[test]
    fn 解析专辑级与音轨级字段() {
        let sheet = parse(EAC_CUE);
        assert_eq!(sheet.title.as_deref(), Some("EXSERENS"));
        assert_eq!(sheet.performer.as_deref(), Some("Alstroemeria Records"));
        assert_eq!(sheet.year(), Some(2007));
        assert_eq!(sheet.disc_number, Some(2));
        assert_eq!(sheet.total_discs, Some(3));
        assert_eq!(sheet.files.len(), 1);
        let tracks = &sheet.files[0].tracks;
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title.as_deref(), Some("Bad Apple"));
        assert_eq!(tracks[0].performer.as_deref(), Some("nomico"));
        assert_eq!(
            tracks[1].index00,
            Some(cd_frame_duration(4 * 60 * 75 + 12 * 75 + 10))
        );
        assert_eq!(
            tracks[1].start(),
            Some(cd_frame_duration(4 * 60 * 75 + 14 * 75 + 25))
        );
    }

    #[test]
    fn 时间戳校验分秒帧边界并支持超长分钟() {
        assert!(parse_timestamp("99:59:74").is_some());
        assert!(parse_timestamp("123:00:00").is_some(), "MM 不限 99");
        assert!(parse_timestamp("00:60:00").is_none());
        assert!(parse_timestamp("00:00:75").is_none());
        assert!(parse_timestamp("00:00").is_none());
        assert!(parse_timestamp("a:b:c").is_none());
    }

    #[test]
    fn 数据轨被跳过() {
        let text = "FILE \"a.bin\" BINARY\n TRACK 01 MODE1/2352\n  INDEX 01 00:00:00\n TRACK 02 AUDIO\n  INDEX 01 01:00:00\n";
        let sheet = parse(text);
        let tracks: Vec<&CueTrack> = sheet.files[0]
            .tracks
            .iter()
            .filter(|track| track.is_audio())
            .collect();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].number, 2);
    }

    #[test]
    fn 未加引号的文件名与多余空格也能解析() {
        let text = "FILE   Album.TTA   WAVE\nTRACK 1 AUDIO\nINDEX 01 0:0:0\n";
        let sheet = parse(text);
        assert_eq!(sheet.files[0].name, "Album.TTA");
        assert_eq!(sheet.files[0].kind, "WAVE");
        assert_eq!(sheet.files[0].tracks[0].number, 1);
        assert_eq!(sheet.files[0].tracks[0].index01, Some(Duration::ZERO));
    }

    #[test]
    fn 文件名里的目录前缀被剥掉且拒绝穿越() {
        assert_eq!(
            sanitize_file_name(r"C:\Music\Album\a.tta").as_deref(),
            Some("a.tta")
        );
        assert_eq!(sanitize_file_name("../evil.flac"), None);
    }

    #[test]
    fn shift_jis歌本可以解码() {
        // 「テスト」在 Shift-JIS 下的字节。
        let bytes = b"TITLE \"\x83e\x83X\x83g\"\n";
        let text = decode_text(bytes);
        assert!(text.contains("テスト"), "实际：{text}");
    }

    #[test]
    fn utf16与bom被正确识别() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "TITLE \"夜\"\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let text = decode_text(&bytes);
        assert!(text.contains("夜"), "实际：{text}");
        assert_eq!(parse(&text).title.as_deref(), Some("夜"));
    }

    #[test]
    fn 空白与坏行不会打乱状态() {
        let text = "\n\n  \nGARBAGE LINE\nFILE \"x.wav\" WAVE\nTRACK 01 AUDIO\nTITLE \"A\"\nINDEX 01 00:00:00\n";
        let sheet = parse(text);
        assert_eq!(sheet.title, None);
        assert_eq!(sheet.files[0].tracks[0].title.as_deref(), Some("A"));
    }
}
