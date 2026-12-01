use crate::LyricsError;
use capstan_core::lyrics::{LyricLine, LyricWord, Lyrics};
use lyrics_helper::LineInfo;
use std::time::Duration;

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
}
