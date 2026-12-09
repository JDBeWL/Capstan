use capstan_core::lyrics::{LyricWord, Lyrics};
use std::collections::HashSet;
use std::ops::Range;
use std::time::Duration;
use wana_kana::{ConvertJapanese, IsJapaneseChar, IsJapaneseStr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuxiliaryRole {
    Translation,
    Romaji,
}

/// Generate Hepburn romaji only for lines containing kana and no kanji.
/// Latin text and punctuation may coexist with kana; kanji readings are never guessed.
pub fn fallback_line(text: &str) -> Option<String> {
    let has_kana = text.chars().any(|character| character.is_kana());
    (has_kana && !text.contains_kanji()).then(|| text.to_romaji())
}

pub fn apply_fallback(lyrics: &mut Lyrics) {
    for line in &mut lyrics.lines {
        if line.romaji.is_none() {
            line.romaji = fallback_line(&line.text);
        }
    }
}

/// Attach auxiliary lines using timestamp matching first, then a strict whole-document sequence.
pub fn align(original: &mut Lyrics, auxiliary: &Lyrics, role: AuxiliaryRole) {
    align_impl(original, auxiliary, role, true);
}

pub fn align_missing(original: &mut Lyrics, auxiliary: &Lyrics, role: AuxiliaryRole) {
    align_impl(original, auxiliary, role, false);
}

pub fn align_romaji_segmented(original: &mut Lyrics, supplementary: &Lyrics) {
    let mut claimed = vec![false; original.lines.len()];
    for source in &supplementary.lines {
        let Some(romaji) = source
            .romaji
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            continue;
        };
        let source_text = compact(&source.text);
        let mut best: Option<(Duration, Vec<usize>)> = None;
        for start in 0..original.lines.len() {
            if claimed[start]
                || source.start.abs_diff(original.lines[start].start) > Duration::from_secs(5)
            {
                continue;
            }
            let mut combined = String::new();
            let mut targets = Vec::new();
            for (target_index, is_claimed) in claimed.iter().enumerate().skip(start) {
                if *is_claimed {
                    break;
                }
                combined.push_str(&compact(&original.lines[target_index].text));
                targets.push(target_index);
                if combined.len() >= source_text.len() {
                    if combined == source_text {
                        let distance = source.start.abs_diff(original.lines[start].start);
                        if best
                            .as_ref()
                            .is_none_or(|(best_distance, _)| distance < *best_distance)
                        {
                            best = Some((distance, targets));
                        }
                    }
                    break;
                }
            }
        }
        let Some((_, targets)) = best else {
            continue;
        };
        let tokens: Vec<_> = romaji.split_whitespace().collect();
        if targets.len() == 1 {
            assign(
                &mut original.lines[targets[0]],
                romaji,
                AuxiliaryRole::Romaji,
                false,
            );
            claimed[targets[0]] = true;
            continue;
        }
        let Some(boundaries) = token_boundaries(source, &targets, original, &tokens) else {
            continue;
        };
        let mut cursor = 0;
        for (&target, end) in targets.iter().zip(boundaries) {
            if end > cursor && original.lines[target].romaji.is_none() {
                assign(
                    &mut original.lines[target],
                    &tokens[cursor..end].join(" "),
                    AuxiliaryRole::Romaji,
                    false,
                );
            }
            cursor = end;
        }
        for target in targets {
            claimed[target] = true;
        }
    }
}

fn token_boundaries(
    source: &capstan_core::lyrics::LyricLine,
    targets: &[usize],
    original: &Lyrics,
    tokens: &[&str],
) -> Option<Vec<usize>> {
    // 动态规划是 O(words x tokens^2)；正常歌词行远低于该规模。恶意长行（数千 token）
    // 会卡死 UI，超过上限直接放弃对齐，让上层回退到整行对齐。
    const MAX_WORDS: usize = 64;
    const MAX_TOKENS: usize = 256;
    if source.words.len() > MAX_WORDS || tokens.len() > MAX_TOKENS {
        return None;
    }
    let ranges = word_ranges(source, targets, original)?;
    // 预计算每个词的读音，避免在 O(W*T^2) 内层反复 concat + to_romaji。
    let readings: Vec<Vec<String>> = source
        .words
        .iter()
        .map(|word| word_readings(&word.text))
        .collect();
    let mut forward = vec![HashSet::new(); source.words.len() + 1];
    forward[0].insert(0);
    for (index, readings) in readings.iter().enumerate() {
        for start in forward[index].clone() {
            for end in start + 1..=tokens.len() {
                if token_transition_readings(&source.words[index], readings, tokens, start, end) {
                    forward[index + 1].insert(end);
                }
            }
        }
    }
    if !forward[source.words.len()].contains(&tokens.len()) {
        return None;
    }

    let mut backward = vec![HashSet::new(); source.words.len() + 1];
    backward[source.words.len()].insert(tokens.len());
    for index in (0..source.words.len()).rev() {
        for end in backward[index + 1].clone() {
            for start in 0..end {
                if token_transition_readings(
                    &source.words[index],
                    &readings[index],
                    tokens,
                    start,
                    end,
                ) {
                    backward[index].insert(start);
                }
            }
        }
    }

    let mut boundaries = Vec::with_capacity(targets.len());
    let mut word_boundary = 0;
    for range in ranges {
        word_boundary += range.len();
        let possible: Vec<_> = forward[word_boundary]
            .intersection(&backward[word_boundary])
            .copied()
            .collect();
        if possible.len() != 1 {
            return None;
        }
        boundaries.push(possible[0]);
    }
    Some(boundaries)
}

fn word_ranges(
    source: &capstan_core::lyrics::LyricLine,
    targets: &[usize],
    original: &Lyrics,
) -> Option<Vec<Range<usize>>> {
    let mut ranges = Vec::with_capacity(targets.len());
    let mut word_index = 0;
    for &target in targets {
        let expected = compact(&original.lines[target].text);
        let mut actual = String::new();
        let start = word_index;
        while word_index < source.words.len() && actual.len() < expected.len() {
            actual.push_str(&compact(&source.words[word_index].text));
            word_index += 1;
            if actual.len() > expected.len() {
                return None;
            }
        }
        if actual != expected {
            return None;
        }
        ranges.push(start..word_index);
    }
    (word_index == source.words.len()).then_some(ranges)
}

fn token_transition_readings(
    word: &LyricWord,
    readings: &[String],
    tokens: &[&str],
    start: usize,
    end: usize,
) -> bool {
    if end <= start {
        return false;
    }
    if word.text.as_str().contains_kanji() || word.text.trim().is_empty() {
        return true;
    }
    let actual = tokens[start..end].concat().to_lowercase();
    readings.contains(&actual)
}

fn word_readings(text: &str) -> Vec<String> {
    let base = compact(&text.to_romaji()).to_lowercase();
    let mut readings = vec![base];
    match text {
        "は" => readings.push("wa".into()),
        "へ" => readings.push("e".into()),
        "を" => readings.push("o".into()),
        _ => {}
    }
    readings
}

fn compact(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}

/// 「这一句没有译文」的占位符。QQ 音乐的翻译文件里，不需要翻译的行写的是 `/`、`//`，
/// 直接当成译文显示会在歌词下面多出一条斜杠。
fn is_placeholder(text: &str) -> bool {
    text.chars()
        .all(|character| character.is_whitespace() || matches!(character, '/' | '／' | '\\' | '＼'))
}

fn align_impl(original: &mut Lyrics, auxiliary: &Lyrics, role: AuxiliaryRole, overwrite: bool) {
    let mut claimed = vec![false; original.lines.len()];
    for source in &auxiliary.lines {
        let mut best: Option<(Duration, usize)> = None;
        for (index, target) in original.lines.iter().enumerate() {
            if claimed[index] {
                continue;
            }
            let difference = source.start.abs_diff(target.start);
            if difference <= Duration::from_millis(50)
                && best.is_none_or(|(best_difference, _)| difference < best_difference)
            {
                best = Some((difference, index));
            }
        }
        if let Some((_, index)) = best {
            claimed[index] = true;
            assign(&mut original.lines[index], &source.text, role, overwrite);
        }
    }

    if original.lines.len() == auxiliary.lines.len()
        && let Some(offset) = consistent_offset(original, auxiliary)
    {
        for (target, source) in original.lines.iter_mut().zip(&auxiliary.lines) {
            let adjusted = source.start.as_millis().cast_signed() - offset;
            if (adjusted - target.start.as_millis().cast_signed()).abs() <= 300 {
                assign(target, &source.text, role, overwrite);
            }
        }
    }
}

fn consistent_offset(original: &Lyrics, auxiliary: &Lyrics) -> Option<i128> {
    if original.lines.len() < 2 || original.lines.len() != auxiliary.lines.len() {
        return None;
    }
    let mut offsets: Vec<_> = original
        .lines
        .iter()
        .zip(&auxiliary.lines)
        .map(|(target, source)| {
            source.start.as_millis().cast_signed() - target.start.as_millis().cast_signed()
        })
        .collect();
    offsets.sort_unstable();
    let median = offsets[offsets.len() / 2];
    let consistent = offsets
        .iter()
        .filter(|offset| (**offset - median).abs() <= 250)
        .count();
    (consistent * 100 >= offsets.len() * 80).then_some(median)
}

fn assign(
    line: &mut capstan_core::lyrics::LyricLine,
    text: &str,
    role: AuxiliaryRole,
    overwrite: bool,
) {
    let text = text.trim();
    if text.is_empty() || is_placeholder(text) {
        return;
    }
    let present = match role {
        AuxiliaryRole::Translation => line.translation.is_some(),
        AuxiliaryRole::Romaji => line.romaji.is_some(),
    };
    if present && !overwrite {
        return;
    }
    match role {
        AuxiliaryRole::Translation => line.translation = Some(text.to_owned()),
        AuxiliaryRole::Romaji => line.romaji = Some(text.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use capstan_core::lyrics::LyricLine;

    fn line(start: u64, text: &str) -> LyricLine {
        LyricLine {
            start: Duration::from_millis(start),
            end: Duration::from_millis(start + 1000),
            text: text.into(),
            translation: None,
            romaji: None,
            words: Vec::new(),
        }
    }

    /// 真实载荷取自 QQ 音乐《散り散り》，不需要翻译的行写的是 `//`。
    /// 当成译文显示，歌词下面就会多出一条斜杠。
    #[test]
    fn slash_placeholder_is_not_a_translation() {
        let mut original = Lyrics {
            lines: vec![line(1_000, "原唱：SPYAIR"), line(2_000, "本当の気持ち")],
            ..Default::default()
        };
        let auxiliary = Lyrics {
            lines: vec![line(1_000, "//"), line(2_000, "真正的心情")],
            ..Default::default()
        };
        align(&mut original, &auxiliary, AuxiliaryRole::Translation);

        assert_eq!(original.lines[0].translation, None, "占位符不能写成译文");
        assert_eq!(original.lines[1].translation.as_deref(), Some("真正的心情"));
        // 全角斜杠与反斜杠同样是占位符。
        assert!(super::is_placeholder("／／"));
        assert!(super::is_placeholder(r" \ "));
        assert!(!super::is_placeholder("A/B 测试"));
    }

    #[test]
    fn kana_fallback_handles_hepburn_and_never_guesses_kanji() {
        assert_eq!(super::fallback_line("がっこう"), Some("gakkou".into()));
        assert_eq!(super::fallback_line("とうきょう"), Some("toukyou".into()));
        assert_eq!(super::fallback_line("きょう"), Some("kyou".into()));
        assert_eq!(super::fallback_line("東京"), None);
        assert_eq!(super::fallback_line("東京へ"), None);
        assert_eq!(super::fallback_line("hello"), None);
    }

    #[test]
    fn fallback_does_not_replace_platform_romaji() {
        let mut lyrics = Lyrics {
            lines: vec![line(0, "あいう"), line(1000, "東京")],
            ..Default::default()
        };
        lyrics.lines[0].romaji = Some("platform reading".into());
        super::apply_fallback(&mut lyrics);
        assert_eq!(lyrics.lines[0].romaji.as_deref(), Some("platform reading"));
        assert_eq!(lyrics.lines[1].romaji, None);
    }

    #[test]
    fn auxiliary_lines_align_by_timestamp_then_strict_sequence() {
        let mut original = Lyrics {
            lines: vec![line(1000, "one"), line(3000, "two")],
            ..Default::default()
        };
        let auxiliary = Lyrics {
            lines: vec![line(1040, "uno"), line(3070, "dos")],
            ..Default::default()
        };
        super::align(&mut original, &auxiliary, super::AuxiliaryRole::Translation);
        assert_eq!(original.lines[0].translation.as_deref(), Some("uno"));
        assert_eq!(original.lines[1].translation.as_deref(), Some("dos"));
    }

    #[test]
    fn missing_romaji_alignment_preserves_existing_lines() {
        let mut original = Lyrics {
            lines: vec![line(0, "あいう"), line(1000, "東京")],
            ..Default::default()
        };
        original.lines[0].romaji = Some("primary reading".into());
        let auxiliary = Lyrics {
            lines: vec![line(0, "a i u"), line(1000, "toukyou")],
            ..Default::default()
        };

        super::align_missing(&mut original, &auxiliary, super::AuxiliaryRole::Romaji);

        assert_eq!(original.lines[0].romaji.as_deref(), Some("primary reading"));
        assert_eq!(original.lines[1].romaji.as_deref(), Some("toukyou"));
    }

    #[test]
    fn constant_timestamp_offset_aligns_equal_length_documents() {
        let mut original = Lyrics {
            lines: vec![line(1000, "one"), line(3000, "two")],
            ..Default::default()
        };
        let auxiliary = Lyrics {
            lines: vec![line(1170, "uno"), line(3170, "dos")],
            ..Default::default()
        };

        super::align(&mut original, &auxiliary, super::AuxiliaryRole::Romaji);

        assert_eq!(original.lines[0].romaji.as_deref(), Some("uno"));
        assert_eq!(original.lines[1].romaji.as_deref(), Some("dos"));
    }

    #[test]
    fn inconsistent_timestamp_offsets_are_not_forced() {
        let mut original = Lyrics {
            lines: vec![line(1000, "one"), line(3000, "two")],
            ..Default::default()
        };
        let auxiliary = Lyrics {
            lines: vec![line(1170, "uno"), line(3700, "dos")],
            ..Default::default()
        };

        super::align(&mut original, &auxiliary, super::AuxiliaryRole::Romaji);

        assert!(original.lines.iter().all(|line| line.romaji.is_none()));
    }

    #[test]
    fn segmented_romaji_splits_combined_source_lines_by_target_text() {
        let mut original = Lyrics {
            lines: vec![line(30_040, "怯えてた心を"), line(33_600, "夜は隠していた")],
            ..Default::default()
        };
        let supplementary = Lyrics {
            lines: vec![LyricLine {
                start: Duration::from_millis(29_870),
                end: Duration::from_millis(37_270),
                text: "怯えてた心を 夜は隠していた".into(),
                translation: None,
                romaji: Some("o bi e te ta ko ko ro wo yo ru wa ka ku shi te i ta".into()),
                words: [
                    "怯", "え", "て", "た", "心", "を", "夜", "は", "隠", "し", "て", "い", "た",
                ]
                .into_iter()
                .enumerate()
                .map(|(index, text)| capstan_core::lyrics::LyricWord {
                    start: Duration::from_millis(index as u64 * 100),
                    end: Duration::from_millis(index as u64 * 100 + 100),
                    text: text.into(),
                })
                .collect(),
            }],
            ..Default::default()
        };

        super::align_romaji_segmented(&mut original, &supplementary);

        assert_eq!(
            original.lines[0].romaji.as_deref(),
            Some("o bi e te ta ko ko ro wo")
        );
        assert_eq!(
            original.lines[1].romaji.as_deref(),
            Some("yo ru wa ka ku shi te i ta")
        );
    }

    #[test]
    fn segmented_romaji_uses_word_boundaries_instead_of_character_ratios() {
        let mut original = Lyrics {
            lines: vec![line(800, "あいう"), line(1800, "東京")],
            ..Default::default()
        };
        let supplementary = Lyrics {
            lines: vec![LyricLine {
                start: Duration::ZERO,
                end: Duration::from_secs(2),
                text: "あいう 東京".into(),
                translation: None,
                romaji: Some("a i u toukyou".into()),
                words: vec![
                    capstan_core::lyrics::LyricWord {
                        start: Duration::ZERO,
                        end: Duration::from_secs(1),
                        text: "あいう".into(),
                    },
                    capstan_core::lyrics::LyricWord {
                        start: Duration::from_secs(1),
                        end: Duration::from_secs(2),
                        text: "東京".into(),
                    },
                ],
            }],
            ..Default::default()
        };

        super::align_romaji_segmented(&mut original, &supplementary);

        assert_eq!(original.lines[0].romaji.as_deref(), Some("a i u"));
        assert_eq!(original.lines[1].romaji.as_deref(), Some("toukyou"));
    }

    #[test]
    fn segmented_romaji_leaves_ambiguous_word_boundaries_missing() {
        let mut original = Lyrics {
            lines: vec![line(0, "東京"), line(1000, "大阪")],
            ..Default::default()
        };
        let supplementary = Lyrics {
            lines: vec![LyricLine {
                start: Duration::ZERO,
                end: Duration::from_secs(2),
                text: "東京 大阪".into(),
                translation: None,
                romaji: Some("toukyou oo saka".into()),
                words: vec![
                    capstan_core::lyrics::LyricWord {
                        start: Duration::ZERO,
                        end: Duration::from_secs(1),
                        text: "東京".into(),
                    },
                    capstan_core::lyrics::LyricWord {
                        start: Duration::from_secs(1),
                        end: Duration::from_secs(2),
                        text: "大阪".into(),
                    },
                ],
            }],
            ..Default::default()
        };

        super::align_romaji_segmented(&mut original, &supplementary);

        assert!(original.lines.iter().all(|line| line.romaji.is_none()));
    }

    #[test]
    fn segmented_romaji_does_not_force_mismatched_text() {
        let mut original = Lyrics {
            lines: vec![line(30_040, "別の歌詞"), line(33_600, "違う文章")],
            ..Default::default()
        };
        let supplementary = Lyrics {
            lines: vec![LyricLine {
                start: Duration::from_millis(29_870),
                end: Duration::from_millis(37_270),
                text: "怯えてた心を 夜は隠していた".into(),
                translation: None,
                romaji: Some("o bi e te ta ko ko ro wo yo ru wa ka ku shi te i ta".into()),
                words: Vec::new(),
            }],
            ..Default::default()
        };

        super::align_romaji_segmented(&mut original, &supplementary);

        assert!(original.lines.iter().all(|line| line.romaji.is_none()));
    }

    #[test]
    fn mismatched_auxiliary_lines_are_not_forced() {
        let mut original = Lyrics {
            lines: vec![line(1000, "one"), line(3000, "two")],
            ..Default::default()
        };
        let auxiliary = Lyrics {
            lines: vec![line(1500, "wrong")],
            ..Default::default()
        };
        super::align(&mut original, &auxiliary, super::AuxiliaryRole::Romaji);
        assert!(original.lines.iter().all(|line| line.romaji.is_none()));
    }
}
