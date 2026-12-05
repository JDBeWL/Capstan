use crate::LyricsError;
use capstan_core::lyrics::{LyricLine, LyricWord, Lyrics};
use lyrics_helper::LineInfo;
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

pub(crate) fn parse_helper(
    text: &str,
    format: lyrics_helper::LyricsRawTypes,
) -> Result<Lyrics, LyricsError> {
    let data = lyrics_helper::parse(text, format)
        .ok_or_else(|| LyricsError::InvalidPayload(format!("cannot parse {format:?}")))?;
    Ok(from_helper(&data))
}

/// 将 `lyrics-helper` 文档转换为 Capstan 的领域模型。
/// 平台时间戳为绝对毫秒；丢弃起止倒置的行与无效逐字区间。
/// 逐字缺少有效时间戳时仍保留所属行的完整原文。
pub fn from_helper(data: &lyrics_helper::LyricsData) -> Lyrics {
    let mut pending: Vec<(Duration, Option<Duration>, LyricLine)> = data
        .lines
        .iter()
        .flatten()
        .filter_map(normalize_line)
        .collect();
    pending.sort_by_key(|(start, _, _)| *start);

    let mut lines: Vec<LyricLine> = pending
        .into_iter()
        .map(|(start, end, mut line)| {
            line.start = start;
            line.end = end.unwrap_or(start);
            line
        })
        .collect();

    for index in 0..lines.len() {
        let start = lines[index].start;
        let next = lines.get(index + 1).map(|line| line.start);
        let inferred = lines[index]
            .words
            .iter()
            .map(|word| word.end)
            .max()
            .filter(|end| *end > start);
        let end = next
            .filter(|end| *end > start)
            .or(inferred)
            .unwrap_or_else(|| start.saturating_add(Duration::from_secs(5)));
        lines[index].end = end;
        let words = std::mem::take(&mut lines[index].words);
        lines[index].words = fit_words(words, start, end);
    }

    let mut lyrics = Lyrics {
        lines,
        ..Lyrics::default()
    };
    if let Some(metadata) = &data.track_metadata {
        lyrics.title.clone_from(&metadata.title);
        lyrics.artist.clone_from(&metadata.artist);
        lyrics.album.clone_from(&metadata.album);
    }
    lyrics
}

fn normalize_line(line: &LineInfo) -> Option<(Duration, Option<Duration>, LyricLine)> {
    let start_ms = line.start_time().filter(|value| *value >= 0)?;
    let start = Duration::from_millis(u64::try_from(start_ms).ok()?);
    let text = line.text_from_any();
    if text.trim().is_empty() {
        return None;
    }

    let explicit_end = match line.end_time() {
        Some(value) if value < start_ms => return None,
        value => value.map(|value| Duration::from_millis(u64::try_from(value).unwrap_or(u64::MAX))),
    };

    let mut words = Vec::new();
    if let Some(syllables) = line.syllables() {
        for syllable in syllables {
            for part in syllable.parts() {
                // 零时长音节是真实文本的一部分。
                if part.start_time < 0 || part.end_time < part.start_time || part.text.is_empty() {
                    continue;
                }
                let word_start = Duration::from_millis(u64::try_from(part.start_time).ok()?);
                let word_end = Duration::from_millis(u64::try_from(part.end_time).ok()?);
                // 整段落在行外的丢掉；零时长音节按起点判，正好压在行首也算行内。
                if let Some(end) = explicit_end
                    && (word_start >= end || (word_end <= start && word_start < start))
                {
                    continue;
                }
                words.push(LyricWord {
                    start: word_start.max(start),
                    end: word_end.min(explicit_end.unwrap_or(word_end)).max(start),
                    text: part.text.clone(),
                });
            }
        }
    }
    words.sort_by_key(|word| word.start);
    words.dedup_by(|a, b| a.start == b.start && a.text == b.text);

    let inferred_end = words
        .iter()
        .map(|word| word.end)
        .max()
        .filter(|end| *end > start);
    let end = explicit_end.or(inferred_end);
    Some((
        start,
        end,
        LyricLine {
            start,
            end: end.unwrap_or(start),
            text,
            translation: line
                .chinese_translation()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            romaji: line
                .pronunciation()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            words,
        },
    ))
}

fn fit_words(mut words: Vec<LyricWord>, start: Duration, end: Duration) -> Vec<LyricWord> {
    // 零时长音节（`(`、`”` 等标点）起点在行内就保留，否则逐字渲染会吞掉它。
    words.retain(|word| {
        !word.text.is_empty() && word.start < end && (word.end > start || word.start >= start)
    });
    for word in &mut words {
        word.start = word.start.max(start);
        word.end = word.end.max(word.start).min(end);
    }
    // A single interval cannot convey word-by-word highlighting.
    if words.len() > 1 { words } else { Vec::new() }
}

/// 判断歌词文档是否包含至少一行实质正文，拦截纯音乐提示、仅含制作人员或艺术家信息的伪歌词。
#[must_use]
pub fn has_substantive_lyrics(lyrics: &Lyrics, title: Option<&str>, artists: &[String]) -> bool {
    let norm_title = title.map(normalize_plain).filter(|s| !s.is_empty());
    let norm_artists: Vec<String> = artists
        .iter()
        .flat_map(|artist| capstan_core::artist_keys_str(Some(artist)))
        .map(normalize_plain)
        .filter(|artist| !artist.is_empty() && artist != capstan_core::UNKNOWN_ARTIST)
        .collect();
    lyrics
        .lines
        .iter()
        .any(|line| !is_non_lyric_line(&line.text, norm_title.as_deref(), &norm_artists))
}

fn is_non_lyric_line(text: &str, norm_title: Option<&str>, norm_artists: &[String]) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().all(|ch| {
        ch.is_whitespace()
            || ch.is_ascii_punctuation()
            || matches!(ch, '／' | '＼' | '—' | '·' | '•' | '～')
    }) {
        return true;
    }
    // 网易云部分曲目会内嵌未展开的 JSON 元信息行。
    if trimmed.starts_with('{') && trimmed.ends_with('}') && trimmed.contains("\"tx\"") {
        return true;
    }

    let plain = normalize_plain(trimmed);
    if is_instrumental_notice(&plain) {
        return true;
    }
    if is_credit_line(trimmed) {
        return true;
    }
    if is_track_header_line(&plain, norm_title, norm_artists) {
        return true;
    }
    false
}

fn is_instrumental_notice(plain: &str) -> bool {
    let compact: String = plain
        .chars()
        .filter(|ch| {
            !ch.is_whitespace()
                && !matches!(
                    ch,
                    ',' | '，' | '。' | '.' | '!' | '！' | '~' | '～' | '-' | '—'
                )
        })
        .collect();
    matches!(
        compact.as_str(),
        "纯音乐请欣赏"
            | "纯音乐"
            | "此歌曲为没有填词的纯音乐请您欣赏"
            | "此歌曲为没有填词的纯音乐"
            | "没有填词的纯音乐"
            | "暂无歌词"
            | "无歌词"
            | "instrumental"
            | "puremusic"
            | "nolyrics"
    ) || compact.contains("没有填词的纯音乐")
        || compact.contains("纯音乐请欣赏")
        || compact.contains("纯音乐请您欣赏")
}

fn is_credit_line(trimmed: &str) -> bool {
    let Some((raw_key, _value)) = split_credit_pair(trimmed) else {
        return false;
    };
    let key = normalize_credit_key(raw_key);
    if key.is_empty() {
        return false;
    }
    if is_known_credit_label(&key) {
        return true;
    }
    let parts: Vec<&str> = key
        .split(['/', '、', '&', '+', '·'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    !parts.is_empty() && parts.iter().all(|part| is_known_credit_label(part))
}

fn split_credit_pair(text: &str) -> Option<(&str, &str)> {
    let colon_idx = text.find([':', '：'])?;
    let key = text[..colon_idx].trim();
    let sep_len = text[colon_idx..].chars().next()?.len_utf8();
    let value = text[colon_idx + sep_len..].trim();
    // 过长的前缀通常是普通歌词句中的冒号，不是演职员标签。
    if key.is_empty() || key.chars().count() > 24 {
        return None;
    }
    Some((key, value))
}

fn normalize_credit_key(raw: &str) -> String {
    raw.nfkc()
        .flat_map(char::to_lowercase)
        .filter(|ch| {
            !ch.is_whitespace() && !matches!(ch, '【' | '】' | '[' | ']' | '(' | ')' | '（' | '）')
        })
        .collect()
}

fn is_known_credit_label(key: &str) -> bool {
    matches!(
        key,
        "作词"
            | "词"
            | "填词"
            | "作曲"
            | "曲"
            | "谱曲"
            | "编曲"
            | "编"
            | "词曲"
            | "作词作曲"
            | "作词作曲编曲"
            | "演唱"
            | "唱"
            | "歌手"
            | "原唱"
            | "翻唱"
            | "人声"
            | "艺人"
            | "艺术家"
            | "制作人"
            | "制作"
            | "联合制作人"
            | "执行制作人"
            | "监制"
            | "出品"
            | "出品人"
            | "发行"
            | "企划"
            | "策划"
            | "统筹"
            | "混音"
            | "混音师"
            | "母带"
            | "母带工程"
            | "母带后期"
            | "录音"
            | "录音师"
            | "录音室"
            | "和声"
            | "和声编写"
            | "配唱"
            | "吉他"
            | "贝斯"
            | "鼓"
            | "键盘"
            | "钢琴"
            | "弦乐"
            | "弦乐编写"
            | "合声"
            | "乐器"
            | "曲名"
            | "歌名"
            | "专辑"
            | "op"
            | "sp"
            | "by"
            | "ti"
            | "ar"
            | "al"
            | "lyric"
            | "lyrics"
            | "lyricist"
            | "words"
            | "writtenby"
            | "composer"
            | "composedby"
            | "compose"
            | "music"
            | "arranger"
            | "arrangedby"
            | "arrangement"
            | "vocal"
            | "vocals"
            | "singer"
            | "artist"
            | "artists"
            | "performer"
            | "producer"
            | "producedby"
            | "mixing"
            | "mixedby"
            | "mastering"
            | "masteredby"
            | "recording"
            | "recordedby"
            | "guitar"
            | "bass"
            | "drums"
            | "piano"
            | "keyboard"
            | "strings"
            | "chorus"
    )
}

fn is_track_header_line(plain: &str, norm_title: Option<&str>, norm_artists: &[String]) -> bool {
    if let Some(title) = norm_title
        && plain == title
    {
        return true;
    }
    if norm_artists.iter().any(|artist| plain == artist) {
        return true;
    }
    if let Some((left, right)) = split_dash_pair(plain) {
        let left_is_title = norm_title.is_some_and(|t| left == t);
        let right_is_title = norm_title.is_some_and(|t| right == t);
        let left_is_artist = matches_artist_text(left, norm_artists);
        let right_is_artist = matches_artist_text(right, norm_artists);
        if (left_is_title && right_is_artist) || (left_is_artist && right_is_title) {
            return true;
        }
    }
    false
}

fn split_dash_pair(plain: &str) -> Option<(&str, &str)> {
    for sep in [" - ", " — ", " – ", "-", "—", "–"] {
        if let Some((left, right)) = plain.split_once(sep) {
            let left = left.trim();
            let right = right.trim();
            if !left.is_empty() && !right.is_empty() {
                return Some((left, right));
            }
        }
    }
    None
}

fn matches_artist_text(text: &str, norm_artists: &[String]) -> bool {
    if norm_artists.is_empty() {
        return false;
    }
    if norm_artists.iter().any(|artist| text == artist) {
        return true;
    }
    let parts: Vec<String> = capstan_core::artist_keys_str(Some(text))
        .into_iter()
        .map(normalize_plain)
        .filter(|part| !part.is_empty() && part != capstan_core::UNKNOWN_ARTIST)
        .collect();
    !parts.is_empty() && parts.iter().all(|part| norm_artists.contains(part))
}

fn normalize_plain(text: &str) -> String {
    text.nfkc()
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lyrics_helper::LyricsRawTypes;

    const QRC_SAMPLE: &str = "61EA2D770702AE2B2B52DA9EDDEC07BB35F01431C529E8AE46B70CD635C127867\
                              E1AB832ABFF18CF7AABF1313EF7EF537021F03A5E957206";

    #[test]
    fn yrc_absolute_times_become_core_words() {
        let text = "{\"t\":0,\"c\":[]}\n[1000,2000](1000,500,0)Hello(1500,500,0) world";
        let parsed = lyrics_helper::parse(text, LyricsRawTypes::Yrc).unwrap();
        let lyrics = super::from_helper(&parsed);
        assert_eq!(lyrics.lines[0].text, "Hello world");
        assert_eq!(lyrics.lines[0].words[1].start, Duration::from_millis(1500));
    }

    #[test]
    fn qrc_sample_decrypts_to_word_timing() {
        let text = lyrics_helper::decrypt_qrc(QRC_SAMPLE).unwrap();
        let parsed = lyrics_helper::parse(&text, LyricsRawTypes::Qrc)
            .unwrap_or_else(|| panic!("plaintext: {text}"));
        let lyrics = super::from_helper(&parsed);
        assert!(!lyrics.lines.is_empty(), "plaintext: {text}");
        assert!(
            lyrics.lines.iter().any(|line| line.words.len() > 1),
            "plaintext: {text}"
        );
    }

    #[test]
    fn zero_duration_punctuation_survives_into_words() {
        let text = "[98142,1915]気(98142,337)の(98479,303)せ(98782,172)い(98954,172)\
                    だ(99126,224)ね(99350,199)((99549,0)笑(99549,217))(99766,291)";
        let parsed = lyrics_helper::parse(text, LyricsRawTypes::Qrc).unwrap();
        let lyrics = super::from_helper(&parsed);
        let line = &lyrics.lines[0];

        assert_eq!(line.text, "気のせいだね(笑)");
        let spelled: String = line.words.iter().map(|word| word.text.as_str()).collect();
        assert_eq!(spelled, line.text, "逐字拼起来必须等于整行");
        let paren = line
            .words
            .iter()
            .find(|word| word.text == "(")
            .expect("零时长的 `(` 不该被丢掉");
        assert_eq!(paren.start, paren.end, "它本来就该是零时长");
    }

    #[test]
    fn invalid_and_reversed_times_are_filtered() {
        let parsed = lyrics_helper::parse(
            "[-10,100]bad(-10,100)x\n[2000,-1000]reversed(2000,1000)x\n[0,1000]good(0,500)ok(500,500)",
            LyricsRawTypes::Qrc,
        ).unwrap();
        let lyrics = super::from_helper(&parsed);
        assert_eq!(
            lyrics.lines.len(),
            1,
            "{:?}",
            lyrics
                .lines
                .iter()
                .map(|line| (&line.text, line.start, line.end))
                .collect::<Vec<_>>()
        );
        assert_eq!(lyrics.lines[0].text, "goodok");
        assert_eq!(lyrics.lines[0].words.len(), 2);
    }

    #[test]
    fn credit_only_and_instrumental_lyrics_are_rejected_as_empty() {
        let only_credits = capstan_core::lyrics::Lyrics {
            lines: vec![
                capstan_core::lyrics::LyricLine {
                    start: Duration::from_secs(0),
                    end: Duration::from_secs(1),
                    text: "荼蘼 - 平行四界Quadimension".into(),
                    translation: None,
                    romaji: None,
                    words: Vec::new(),
                },
                capstan_core::lyrics::LyricLine {
                    start: Duration::from_secs(1),
                    end: Duration::from_secs(2),
                    text: "作词 : 某人".into(),
                    translation: None,
                    romaji: None,
                    words: Vec::new(),
                },
                capstan_core::lyrics::LyricLine {
                    start: Duration::from_secs(2),
                    end: Duration::from_secs(3),
                    text: "作曲/编曲：平行四界Quadimension".into(),
                    translation: None,
                    romaji: None,
                    words: Vec::new(),
                },
                capstan_core::lyrics::LyricLine {
                    start: Duration::from_secs(3),
                    end: Duration::from_secs(4),
                    text: "纯音乐，请欣赏".into(),
                    translation: None,
                    romaji: None,
                    words: Vec::new(),
                },
            ],
            ..Default::default()
        };
        assert!(!super::has_substantive_lyrics(
            &only_credits,
            Some("荼蘼"),
            &["平行四界Quadimension".into()],
        ));

        let mut with_body = only_credits;
        with_body.lines.push(capstan_core::lyrics::LyricLine {
            start: Duration::from_secs(10),
            end: Duration::from_secs(14),
            text: "花开到荼蘼之后".into(),
            translation: None,
            romaji: None,
            words: Vec::new(),
        });
        assert!(super::has_substantive_lyrics(
            &with_body,
            Some("荼蘼"),
            &["平行四界Quadimension".into()],
        ));
    }
}
