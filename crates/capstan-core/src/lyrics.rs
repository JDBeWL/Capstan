//! 歌词侧文件，负责 `.lrc`、`.ass`、`.ssa` 的解析与同目录查找。不读音频、不依赖 UI。
//! 双语是同一时间戳上的两行，第一条是原文。ASS 的角色依据 Style 名称识别，LDDC 把 `ts` 整块写在 `orig` 之前。

use std::path::{Path, PathBuf};
use std::time::Duration;

/// 一个逐字区间。ASS 的 `{\kf}` 给的就是这个粒度；普通 LRC 行没有，`words` 留空。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricWord {
    pub start: Duration,
    pub end: Duration,
    pub text: String,
}

/// 一行歌词。`end` 取下一行的开始，末行取文件里的结束时刻；该值只用于夹住逐字区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricLine {
    pub start: Duration,
    pub end: Duration,
    pub text: String,
    /// 译文。同刻多行时除原文与罗马音外都并进这里，用 `\n` 连接。
    pub translation: Option<String>,
    /// 罗马音。独立于译文，界面可单独显示或隐藏。
    pub romaji: Option<String>,
    /// 逐字时间戳。空表示这一行没有逐字信息，界面整行一起点亮。
    pub words: Vec<LyricWord>,
}

impl LyricLine {
    /// 已唱到第几个字，含该字。无逐字信息时返回 `None`，界面据此退化为整行高亮。
    pub fn word_index(&self, position: Duration) -> Option<usize> {
        if self.words.is_empty() {
            return None;
        }
        match self
            .words
            .binary_search_by(|word| word.start.cmp(&position))
        {
            Ok(index) => Some(index),
            Err(0) => Some(0),
            Err(index) => Some(index - 1),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lyrics {
    pub lines: Vec<LyricLine>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

impl Lyrics {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// 此刻该唱哪一行；首行之前返回 `None`。
    /// 依赖 `lines` 按 `start` 严格升序，该性质由 [`parse`] / [`parse_ass`] 保证。
    pub fn active_index(&self, position: Duration) -> Option<usize> {
        match self
            .lines
            .binary_search_by(|line| line.start.cmp(&position))
        {
            Ok(index) => Some(index),
            Err(0) => None,
            Err(index) => Some(index - 1),
        }
    }
}

/// 一行在双语里的角色。声明顺序就是组内排序顺序，原文在前、译文在后。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Original,
    /// LRC 没有角色信息，按文件里的先后定。
    Unspecified,
    Translation,
    Romaji,
}

struct Draft {
    start: Duration,
    /// 文件自身给出的结束时刻，仅 ASS 提供，LRC 没有。
    end_hint: Option<Duration>,
    role: Role,
    text: String,
    /// 同一行内用 `\N` 分出来的第二段起就是译文。
    inline_translation: Option<String>,
    words: Vec<LyricWord>,
}

/// 嗅探格式。认内容而不是只认扩展名，有人把 ASS 存成 `.lrc`。
pub fn parse_document(text: &str) -> Lyrics {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // 不能直接 `get(..4096)`，中文或 emoji 落在字节 4096 中间时 `get` 返回 `None`，
    // 回退成对整个文件做小写克隆会让大文件瞬间分配两份。
    let mut end = 4096.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let head = text[..end].to_ascii_lowercase();
    if head.contains("[script info]")
        || head.contains("[v4+ styles]")
        || head.contains("[v4 styles]")
    {
        return parse_ass(text);
    }
    parse(text)
}

/// 解析 LRC。支持一行多个时间标签、文件级 `[offset:]` 平移与 `[ti:]/[ar:]/[al:]` 元信息。
pub fn parse(text: &str) -> Lyrics {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lyrics = Lyrics::default();
    // 正数使歌词提前出现。按社区通行约定，时间戳减去偏移量。
    let mut offset_ms: i64 = 0;
    let mut drafts: Vec<Draft> = Vec::new();

    for line in text.lines() {
        let mut body = line.trim_start();
        let mut starts: Vec<Duration> = Vec::new();

        // 只处理行首连续的标签；遇到段名这类非时间戳的方括号就停止，但保留已收集的时间戳。
        while let Some(tag) = leading_tag(body) {
            if let Some(start) = parse_time(tag.content) {
                starts.push(start);
            } else if let Some((key, value)) = parse_meta(tag.content) {
                match key.as_str() {
                    "ti" => lyrics.title = Some(value.to_owned()),
                    "ar" => lyrics.artist = Some(value.to_owned()),
                    "al" => lyrics.album = Some(value.to_owned()),
                    "offset" => offset_ms = value.parse::<i64>().unwrap_or_default(),
                    _ => {}
                }
            } else {
                break;
            }
            body = tag.rest;
        }

        let text = body.trim();
        if text.is_empty() {
            continue;
        }
        for start in starts {
            drafts.push(Draft {
                start,
                end_hint: None,
                role: Role::Unspecified,
                text: text.to_owned(),
                inline_translation: None,
                words: Vec::new(),
            });
        }
    }

    // `[offset:]` 对整篇生效，哪怕它写在某行歌词之后。
    if offset_ms != 0 {
        for draft in &mut drafts {
            let shifted = i64::try_from(draft.start.as_millis())
                .unwrap_or(i64::MAX)
                .saturating_sub(offset_ms);
            draft.start = Duration::from_millis(u64::try_from(shifted.max(0)).unwrap_or(u64::MAX));
        }
    }

    lyrics.lines = group(drafts);
    lyrics
}

/// 解析 ASS / SSA 歌词。取 `[Events]` 的 Dialogue 行，字段顺序由 `Format:` 声明决定。
pub fn parse_ass(text: &str) -> Lyrics {
    let mut lyrics = Lyrics::default();
    let mut section = Section::Other;
    let mut fields: Vec<String> = Vec::new();
    let mut drafts: Vec<Draft> = Vec::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            section = match name.to_ascii_lowercase().as_str() {
                "script info" => Section::ScriptInfo,
                "v4 styles" | "v4+ styles" => Section::Styles,
                "events" => Section::Events,
                _ => Section::Other,
            };
            continue;
        }
        // 只在第一个冒号处切，正文中包含大量冒号。
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();

        match section {
            Section::ScriptInfo if key.eq_ignore_ascii_case("title") => {
                lyrics.title = Some(value.to_owned());
            }
            Section::Events if key.eq_ignore_ascii_case("format") => {
                fields = value
                    .split(',')
                    .map(|field| field.trim().to_owned())
                    .collect();
            }
            Section::Events if key.eq_ignore_ascii_case("dialogue") => {
                drafts.extend(dialogue(&fields, value));
            }
            // 其余一律不留。Style 表的角色是在 Dialogue 的 Style 名上认的，
            // ScriptInfo 的非 title 键与 Events 的非 format/dialogue 键同样丢弃。
            Section::ScriptInfo | Section::Styles | Section::Other | Section::Events => {}
        }
    }

    lyrics.lines = group(drafts);
    lyrics
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    ScriptInfo,
    Styles,
    Events,
    Other,
}

/// 一条 `Dialogue:` 的值。Text 恒为最后一个字段，所以按 `Format:` 的字段数限制切分次数。
fn dialogue(fields: &[String], value: &str) -> Option<Draft> {
    let names: Vec<&str> = if fields.is_empty() {
        vec![
            "Layer", "Start", "End", "Style", "Name", "MarginL", "MarginR", "MarginV", "Effect",
            "Text",
        ]
    } else {
        fields.iter().map(String::as_str).collect()
    };
    let values: Vec<&str> = value.splitn(names.len(), ',').collect();
    let field = |name: &str| {
        names
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name))
            .and_then(|index| values.get(index))
            .map(|value| value.trim())
    };

    let start = ass_time(field("Start")?)?;
    let end = field("End").and_then(ass_time);
    let body = field("Text")?;
    if body.is_empty() {
        return None;
    }

    let (text, translation, words) = ass_text(body, start);
    if text.is_empty() && words.is_empty() {
        return None;
    }
    let text = if text.is_empty() {
        words.iter().map(|word| word.text.as_str()).collect()
    } else {
        text
    };

    Some(Draft {
        start,
        end_hint: end,
        role: style_role(field("Style").unwrap_or_default()),
        text,
        inline_translation: translation,
        words,
    })
}

/// Style 名 → 双语角色。短 ASCII 名只认全等，因为 `contains` 会把 `Scripts` 误判成 `ts`；
/// 中文键才用包含，因为常见写法是带前缀的名字。
fn style_role(style: &str) -> Role {
    const ORIGINAL: &[&str] = &["orig", "original", "main", "source", "karaoke"];
    const TRANSLATION: &[&str] = &["ts", "trans", "translation", "lyricstrans"];
    const ROMAJI: &[&str] = &["roma", "romaji"];
    const TRANSLATION_CJK: &[&str] = &["译", "翻"];
    const ROMAJI_CJK: &[&str] = &["罗马"];
    const ORIGINAL_CJK: &[&str] = &["原文", "主"];

    let style = style.trim();
    let lowered = style.to_ascii_lowercase();
    if ROMAJI.contains(&lowered.as_str()) || ROMAJI_CJK.iter().any(|key| style.contains(key)) {
        return Role::Romaji;
    }
    if TRANSLATION.contains(&lowered.as_str())
        || TRANSLATION_CJK.iter().any(|key| style.contains(key))
    {
        return Role::Translation;
    }
    if ORIGINAL.contains(&lowered.as_str()) || ORIGINAL_CJK.iter().any(|key| style.contains(key)) {
        return Role::Original;
    }
    Role::Unspecified
}

fn push_romaji(row: &mut LyricLine, part: &str) {
    let part = part.trim();
    if part.is_empty() {
        return;
    }
    match &mut row.romaji {
        Some(existing) => {
            existing.push('\n');
            existing.push_str(part);
        }
        None => row.romaji = Some(part.to_owned()),
    }
}

/// `h:mm:ss.cc` → 时长；也容忍 `h:mm:ss:cc` 与省略小数部分的写法。
fn ass_time(value: &str) -> Option<Duration> {
    let mut parts = value.trim().split(':');
    let hours: u64 = parts.next()?.parse().ok()?;
    let minutes: u64 = parts.next()?.parse().ok()?;
    let seconds_field = parts.next()?;
    // 规范用 `.` 接厘秒，也有文件再挂一个 `:`。
    let (seconds, fraction) = match seconds_field.split_once('.') {
        Some((seconds, fraction)) => (seconds.parse::<u64>().ok()?, Some(fraction)),
        None => match parts.next() {
            Some(fraction) => (seconds_field.parse::<u64>().ok()?, Some(fraction)),
            None => (seconds_field.parse::<u64>().ok()?, None),
        },
    };
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    let millis = match fraction {
        Some(digits) => ass_fraction_millis(digits)?,
        None => 0,
    };
    Some(Duration::from_millis(
        hours
            .checked_mul(3_600_000)?
            .checked_add(minutes * 60_000 + seconds * 1000)?
            .checked_add(millis)?,
    ))
}

/// 小数秒 → 毫秒。规范是两位厘秒（`.5` 实为 `.50`），但实际文件里 1 位、3 位都见过，
/// 按小数位权换算，不能一律乘 10。
fn ass_fraction_millis(digits: &str) -> Option<u64> {
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: u64 = digits.parse().ok()?;
    let scale = 10u64.checked_pow(u32::try_from(digits.len()).ok()?)?;
    Some(value.checked_mul(1000)? / scale)
}

/// 解析 ASS 正文，返回原文、译文与逐字区间。`\N` 之后的段落算译文；`{\k}` `{\kf}` `{\ko}`
/// 的值为时长，单位为厘秒，按出现顺序累加成字区间。
fn ass_text(text: &str, start: Duration) -> (String, Option<String>, Vec<LyricWord>) {
    let mut cursor = start;
    let mut segments = Vec::new();
    for segment in split_line_breaks(text) {
        segments.push(karaoke_words(segment, &mut cursor));
    }
    let mut segments = segments
        .into_iter()
        .filter(|(plain, words)| !plain.is_empty() || !words.is_empty());

    let Some((body, words)) = segments.next() else {
        return (String::new(), None, Vec::new());
    };
    let translation = segments
        .map(|(plain, words)| {
            if plain.is_empty() {
                words
                    .iter()
                    .map(|word| word.text.as_str())
                    .collect::<String>()
            } else {
                plain
            }
        })
        .filter(|part: &String| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");

    // 逐字区间留给 `group` 统一夹取。行尾要等下一行出现才知道。
    (
        body,
        (!translation.is_empty()).then_some(translation),
        words,
    )
}

/// 按 ASS 的换行标记切段。`\N` 为硬换行，`\n` 为软换行。大括号内的反斜杠不计。
fn split_line_breaks(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut begin = 0;
    let mut index = 0;
    let mut in_tag = false;
    while index < bytes.len() {
        match bytes[index] {
            b'{' => in_tag = true,
            b'}' => in_tag = false,
            b'\\' if !in_tag => match bytes.get(index + 1) {
                Some(b'N' | b'n') => {
                    out.push(&text[begin..index]);
                    begin = index + 2;
                    index += 1;
                }
                // Escaped backslashes, braces and backslashes are literal text, not syntax.
                Some(b'\\' | b'{' | b'}') => index += 1,
                _ => {}
            },
            _ => {}
        }
        index += 1;
    }
    out.push(&text[begin..]);
    out
}

/// 解析一段文本，返回去掉覆写标签的纯文本与逐字区间。`cursor` 为行内时间游标，跨段延续。
fn karaoke_words(segment: &str, cursor: &mut Duration) -> (String, Vec<LyricWord>) {
    let mut plain = String::new();
    let mut words: Vec<LyricWord> = Vec::new();
    let mut buf = String::new();
    let mut word_start = *cursor;
    let mut pending = Vec::new();
    let mut chars = segment.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(literal @ ('\\' | '{' | '}')) = chars.peek() {
                if let Some(last) = pending.last() {
                    word_start = cursor.saturating_sub(Duration::from_millis(*last));
                    pending.clear();
                }
                plain.push(*literal);
                buf.push(*literal);
                chars.next();
            } else {
                plain.push(c);
                buf.push(c);
            }
            continue;
        }
        if c == '{' {
            let mut tag = String::new();
            for inner in chars.by_ref() {
                if inner == '}' {
                    break;
                }
                tag.push(inner);
            }
            for part in tag.split('\\') {
                let Some(millis) = karaoke_duration(part) else {
                    continue;
                };
                if !buf.is_empty() {
                    words.push(LyricWord {
                        start: word_start,
                        end: *cursor,
                        text: std::mem::take(&mut buf),
                    });
                    word_start = *cursor;
                }
                pending.push(millis);
                *cursor = cursor.saturating_add(Duration::from_millis(millis));
            }
            continue;
        }
        if let Some(last) = pending.last() {
            word_start = cursor.saturating_sub(Duration::from_millis(*last));
            pending.clear();
        }
        plain.push(c);
        buf.push(c);
    }

    if !buf.is_empty() {
        words.push(LyricWord {
            start: word_start,
            end: *cursor,
            text: buf,
        });
    }
    (plain, words)
}

/// `\kf30` / `\k30` / `\ko+30` / `\k-30` → 毫秒。
/// 负值是 ASS 里表示「瞬时」逐字的写法，不推进时间轴，按 0 处理。
fn karaoke_duration(tag: &str) -> Option<u64> {
    let tag = tag.trim_start();
    let rest = tag.strip_prefix(['k', 'K'])?;
    let rest = rest.strip_prefix(['f', 'F']).unwrap_or(rest);
    let rest = rest.strip_prefix(['o', 'O']).unwrap_or(rest);
    let (negative, digits) = match rest.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, rest.strip_prefix('+').unwrap_or(rest)),
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if negative {
        return Some(0);
    }
    digits.parse::<u64>().ok()?.checked_mul(10)
}

/// 逐字区间夹进本行 `[start, end)`，丢掉永远唱不到的尾格；剩下不足两格就退化成整行点亮。
fn fit_words(words: Vec<LyricWord>, start: Duration, end: Duration) -> Vec<LyricWord> {
    let mut last = start;
    let fitted: Vec<LyricWord> = words
        .into_iter()
        .filter(|word| !word.text.is_empty())
        .map(|word| {
            let begin = word.start.max(start).max(last);
            let finish = word.end.max(begin).min(end);
            last = finish;
            LyricWord {
                start: begin,
                end: finish,
                text: word.text,
            }
        })
        .take_while(|word| word.start < end)
        .collect();
    // 只有一格不算逐字，逐字的意义就在于行内有先后。
    if fitted.len() > 1 {
        fitted
    } else {
        Vec::default()
    }
}

/// 把散行配成「原文 + 译文」。先按 `(开始时刻, 角色)` 排序，同一时刻的原文顶到第一位，
/// 其余并进译文。末行留 5 秒尾巴，其余行的行尾就是下一行的行首。
fn group(mut drafts: Vec<Draft>) -> Vec<LyricLine> {
    drafts.sort_by_key(|draft| (draft.start, draft.role));

    let mut rows: Vec<LyricLine> = Vec::new();
    for draft in drafts {
        let same_row = rows
            .last()
            .is_some_and(|last: &LyricLine| last.start == draft.start);

        if !same_row {
            rows.push(LyricLine {
                start: draft.start,
                end: draft.end_hint.unwrap_or(draft.start),
                text: draft.text,
                translation: draft.inline_translation,
                romaji: None,
                words: draft.words,
            });
            continue;
        }

        // 上面那个分支已经保证 `rows` 非空。要么它刚 push 过一行，要么此前就非空。
        let Some(row) = rows.last_mut() else {
            continue;
        };
        if draft.role == Role::Romaji {
            push_romaji(row, &draft.text);
        } else {
            push_translation(row, &draft.text);
            if let Some(part) = &draft.inline_translation {
                push_translation(row, part);
            }
        }
        row.end = row.end.max(draft.end_hint.unwrap_or(draft.start));
    }

    for index in 0..rows.len() {
        let start = rows[index].start;
        let hinted = rows[index].end.max(start);
        let end = match rows.get(index + 1) {
            Some(next) => next.start.max(start),
            // 末行。文件给出 End 即以它为准，仅 ASS 提供；未给出则留 5 秒余量，属纯 LRC 情形。
            None if hinted > start => hinted,
            None => start + Duration::from_secs(5),
        };
        rows[index].end = end;
        let words = std::mem::take(&mut rows[index].words);
        rows[index].words = fit_words(words, start, end);
    }
    rows
}

fn push_translation(row: &mut LyricLine, part: &str) {
    let part = part.trim();
    if part.is_empty() {
        return;
    }
    match &mut row.translation {
        Some(existing) => {
            existing.push('\n');
            existing.push_str(part);
        }
        None => row.translation = Some(part.to_owned()),
    }
}

/// 时间戳 → 播放位置。`[mm:ss]`、`[mm:ss.x]`、`[mm:ss.xx]`、`[mm:ss.xxx]`；
/// 小数分隔符允许 `.` `,` `:`；最后一种来自老 CD-G 文件的习惯。
fn parse_time(tag: &str) -> Option<Duration> {
    let (minutes, rest) = tag.split_once(':')?;
    let minutes: u64 = digits(minutes)?.parse().ok()?;
    let (seconds, fraction) = match rest.split_once(['.', ',', ':']) {
        Some((seconds, fraction)) => (seconds, fraction),
        None => (rest, ""),
    };
    let seconds: u64 = digits(seconds)?.parse().ok()?;
    if seconds > 59 {
        return None;
    }

    // 一位小数是十分之一秒、两位是百分之一秒、三位是毫秒；再多就截断。
    let fraction_ms: u64 = match fraction.len() {
        0 => 0,
        1 => digits(fraction)?.parse::<u64>().ok()? * 100,
        2 => digits(fraction)?.parse::<u64>().ok()? * 10,
        _ => digits(fraction.get(..3).unwrap_or(fraction))?
            .parse::<u64>()
            .ok()?,
    };

    Some(Duration::from_millis(
        minutes
            .checked_mul(60_000)?
            .checked_add(seconds * 1000 + fraction_ms)?,
    ))
}

/// `[key:value]` 元信息。键限 2–6 个 ASCII 字母，否则 `[00:01.00]` 会被当成键 `00` 误吞。
/// 键统一转小写返回，好让 `[TI:]` 这类写法也认。
fn parse_meta(tag: &str) -> Option<(String, &str)> {
    let (key, value) = tag.split_once(':')?;
    let key = key.trim();
    if !(2..=6).contains(&key.len()) || !key.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some((key.to_ascii_lowercase(), value.trim()))
}

struct Tag<'a> {
    content: &'a str,
    rest: &'a str,
}

fn leading_tag(line: &str) -> Option<Tag<'_>> {
    // 必须先确认行首确实是 `[`；否则普通文本里的任意 `]` 都会被当成标签内容。
    let rest = line.strip_prefix('[')?;
    let close = rest.find(']')?;
    Some(Tag {
        content: rest.get(..close)?,
        rest: rest.get(close + 1..)?,
    })
}

/// 只接受纯 ASCII 数字。`6a`、`--` 这类非数字判为非法，而非静默取 0。
fn digits(value: &str) -> Option<&str> {
    (!value.is_empty() && value.chars().all(|c| c.is_ascii_digit())).then_some(value)
}

/// 侧文件后缀，按优先级排，已有 `.lrc` 的人不该因为旁边多了份 ASS 就换了显示。
const SIDECAR_SUFFIXES: &[&str] = &[".lrc", ".LRC", ".ass", ".ASS", ".ssa", ".SSA"];

/// 候选名。`song.lrc` 与 `song.mp3.lrc`，两种命名都在用；每种后缀各再试一次大写扩展名，
/// 因 Windows 不区分大小写而其它平台区分。
pub fn sidecar_candidates(audio: &Path) -> Vec<PathBuf> {
    let directory = audio.parent().unwrap_or(Path::new("."));
    let (stem, file_name) = match (audio.file_stem(), audio.file_name()) {
        (Some(stem), Some(name)) => (stem.to_owned(), name.to_owned()),
        _ => return Vec::new(),
    };

    let mut out = Vec::new();
    for base in [stem, file_name] {
        for suffix in SIDECAR_SUFFIXES {
            let mut name = base.clone();
            name.push(suffix);
            out.push(directory.join(name));
        }
    }
    out
}

/// 第一个真实存在的候选路径。
pub fn sidecar_path(audio: &Path) -> Option<PathBuf> {
    sidecar_candidates(audio)
        .into_iter()
        .find(|path| path.is_file())
}

/// 歌曲的侧文件候选，CUE 子轨优先按 `.<轨号>` 命名。
///
/// 同一份镜像的十几轨共用一个音频文件，若都退回 `Album.lrc`，每首歌会互相覆盖、
/// 显示同一份歌词。因此子轨先找：
/// 1. `<歌本 stem>.<NN>.*`（内嵌歌本为 `<音频 stem>.<NN>.*`）
/// 2. `<NN> - <标题>.*`
/// 3. `<NN>. <标题>.*`
/// 4. `<标题>.*`
///
/// 最后才退回 [`sidecar_candidates`] 的整轨命名，保证老库里的 `Album.lrc` 仍能被读到。
#[must_use]
pub fn sidecar_candidates_for_track(track: &crate::track::Track) -> Vec<PathBuf> {
    let Some(track_no) = track.track_no else {
        return sidecar_candidates(&track.path);
    };
    let directory = track.path.parent().unwrap_or(Path::new("."));
    let anchor = track.cue_path().unwrap_or(&track.path);
    let Some(stem) = anchor
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
    else {
        return sidecar_candidates(&track.path);
    };

    let mut bases: Vec<String> = Vec::with_capacity(6);
    bases.push(format!("{stem}.{track_no:02}"));
    if !track.title.trim().is_empty() {
        let safe = sanitize_stem(&track.title);
        if !safe.is_empty() {
            bases.push(format!("{track_no:02} - {safe}"));
            bases.push(format!("{track_no:02}. {safe}"));
            bases.push(safe);
        }
    }

    let mut out: Vec<PathBuf> = Vec::with_capacity(bases.len() * SIDECAR_SUFFIXES.len() + 12);
    for base in bases {
        for suffix in SIDECAR_SUFFIXES {
            out.push(directory.join(format!("{base}{suffix}")));
        }
    }
    // 去重后再接整轨命名，避免同一路径出现两次。
    for candidate in sidecar_candidates(&track.path) {
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

/// 子轨侧文件的实际路径。
#[must_use]
pub fn sidecar_path_for_track(track: &crate::track::Track) -> Option<PathBuf> {
    sidecar_candidates_for_track(track)
        .into_iter()
        .find(|path| path.is_file())
}

/// 标题里不能出现在文件名中的字符换成下划线，并压掉首尾空白与结尾的点。
fn sanitize_stem(title: &str) -> String {
    const ILLEGAL: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
    title
        .chars()
        .map(|ch| {
            if ILLEGAL.contains(&ch) || ch.is_control() {
                '_'
            } else {
                ch
            }
        })
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .to_owned()
}

/// 侧文件及其真实路径。来源标签与替换确认需要路径，不能从网络元数据反推。
#[derive(Clone, Debug)]
pub struct LoadedSidecar {
    pub path: PathBuf,
    pub lyrics: Lyrics,
}

/// 读侧文件并解析，供后台线程直接调用。
/// 没有侧文件、读不动、或一行歌词都没有时返回 `None`，由界面走「没有歌词」那一档。
pub fn load_for_audio(audio: &Path) -> Option<Lyrics> {
    load_for_audio_with_path(audio).map(|loaded| loaded.lyrics)
}

/// 侧文件是纯文本歌词，正常远小于此值；超限视为损坏，避免误读到超大文件占满内存。
const MAX_SIDECAR_BYTES: u64 = 8 * 1024 * 1024;

/// 与 [`load_for_audio`] 相同，但保留实际读取的侧文件路径。
pub fn load_for_audio_with_path(audio: &Path) -> Option<LoadedSidecar> {
    load_sidecar_at(&sidecar_path(audio)?)
}

/// 读某首曲目的侧文件。CUE 子轨按 `.<轨号>` 命名查找，见 [`sidecar_candidates_for_track`]。
pub fn load_for_track(track: &crate::track::Track) -> Option<LoadedSidecar> {
    load_sidecar_at(&sidecar_path_for_track(track)?)
}

fn load_sidecar_at(path: &Path) -> Option<LoadedSidecar> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_SIDECAR_BYTES {
        return None;
    }
    let text = decode_text(&std::fs::read(path).ok()?);
    let lyrics = parse_document(&text);
    (!lyrics.is_empty()).then(|| LoadedSidecar {
        path: path.to_path_buf(),
        lyrics,
    })
}

/// 侧文件没有强制编码，中文发行里 GBK 与 GB18030 仍常见。UTF-8 解码失败时
/// 整体回退到 GB18030，不逐行试；逐行会让一首曲目里混进两种编码。
fn decode_text(bytes: &[u8]) -> String {
    // Windows 记事本导出的 `.lrc` / `.ass` 常带 UTF-16 BOM。必须在 UTF-8 判断之前
    // UTF-16LE 的 ASCII 字符带 0x00 字节，但整段仍能通过 `from_utf8` 校验，
    // 结果是每个字符之间夹一个 NUL，解析出来全是乱码。
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, u16::from_be_bytes);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let (text, _, _) = encoding_rs::GB18030.decode(bytes);
    text.into_owned()
}

/// 按 UTF-16 解码。末尾落单的奇数字节直接丢弃，损坏文件不该拖累其余内容。
fn decode_utf16(bytes: &[u8], from_bytes: fn([u8; 2]) -> u16) -> String {
    let (pairs, _remainder) = bytes.as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().map(|pair| from_bytes(*pair)).collect();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests;
