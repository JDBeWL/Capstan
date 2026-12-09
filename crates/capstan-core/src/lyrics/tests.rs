use std::path::PathBuf;
use std::time::Duration;

use super::{
    Lyrics, decode_text, load_for_audio, load_for_audio_with_path, parse, parse_ass,
    parse_document, sidecar_candidates, sidecar_path,
};

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn starts(lyrics: &Lyrics) -> Vec<u64> {
    lyrics
        .lines
        .iter()
        .map(|line| line.start.as_millis() as u64)
        .collect()
}

fn texts(lyrics: &Lyrics) -> Vec<&str> {
    lyrics.lines.iter().map(|line| line.text.as_str()).collect()
}

/// LDDC 真实样本的形状。`ts` 整块写在 `orig` 之前，同一句的两个 Style 时刻相同，`orig` 带 `{\kf}` 逐字。
const ASS_SAMPLE: &str = "[Script Info]\n\
Title: 示例曲\n\
ScriptType: v4.00+\n\
\n\
[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: orig,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n\
Style: ts,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n\
Style: roma,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n\
\n\
[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,00:00:03.24,00:00:06.69,ts,,0,0,0,,甲译文\n\
Dialogue: 0,00:00:06.69,00:00:10.29,ts,,0,0,0,,乙译文\n\
Dialogue: 0,00:00:03.24,00:00:06.69,orig,,0,0,0,,{\\kf14}一{\\kf16}二{\\kf20}三{\\kf16}四{\\kf24}五{\\kf24}六{\\kf16}七{\\kf21}八{\\kf24}九{\\kf16}十{\\kf35}十一\n\
Dialogue: 0,00:00:06.69,00:00:10.29,orig,,0,0,0,,{\\kf39}字{\\kf21}符{\\kf41}串{\\kf17}甲{\\kf42}乙{\\kf24}丙\n\
Dialogue: 0,00:00:13.97,00:00:17.64,roma,,0,0,0,,romaji placeholder\n";

#[test]
fn ass_romaji_is_independent_from_translation() {
    let text = "[Script Info]\nScriptType: v4.00+\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Orig,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\nStyle: Ts,Arial,16,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\nStyle: Roma,Arial,16,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:03.00,Roma,,0,0,0,,aishiteru\nDialogue: 0,0:00:01.00,0:00:03.00,Ts,,0,0,0,,我爱你\nDialogue: 0,0:00:01.00,0:00:03.00,Orig,,0,0,0,,あいしてる\n";
    let lyrics = parse_ass(text);
    assert_eq!(lyrics.lines.len(), 1);
    assert_eq!(lyrics.lines[0].text, "あいしてる");
    assert_eq!(lyrics.lines[0].translation.as_deref(), Some("我爱你"));
    assert_eq!(lyrics.lines[0].romaji.as_deref(), Some("aishiteru"));
}

#[test]
fn sidecar_loader_reports_the_file_it_used() {
    let dir = temp_dir("source");
    let audio = dir.join("song.flac");
    std::fs::write(&audio, b"not audio at all").unwrap();
    let path = dir.join("song.ass");
    std::fs::write(&path, ASS_SAMPLE).unwrap();

    let loaded = load_for_audio_with_path(&audio).unwrap();
    assert_eq!(loaded.path, path);
    assert_eq!(loaded.lyrics.lines.len(), 3);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn ass_按_style_认原文与译文() {
    let lyrics = parse_ass(ASS_SAMPLE);
    assert_eq!(lyrics.title.as_deref(), Some("示例曲"));
    assert_eq!(lyrics.lines.len(), 3, "同刻的 ts/orig 要配成一行");
    assert_eq!(starts(&lyrics), [3_240, 6_690, 13_970]);

    let first = &lyrics.lines[0];
    // 译文行写在前面，靠角色排序也必须让原文当 text。
    assert_eq!(first.text, "一二三四五六七八九十十一");
    assert_eq!(first.translation.as_deref(), Some("甲译文"));
}

#[test]
fn ass_时间戳接受一位或三位小数() {
    // 规范是两位厘秒，但实际文件里有 `.5`（= 500ms）与 `.345`（= 345ms）这类写法，
    // 一律乘 10 会把 0.5s 算成 50ms、0.345s 算成 3450ms。
    let text = "[Events]\n\
        Dialogue: 0,0:00:01.5,0:00:02.5,orig,,0,0,0,,一\n\
        Dialogue: 0,0:00:03.345,0:00:04.345,orig,,0,0,0,,二\n";
    let lyrics = parse_ass(text);
    assert_eq!(starts(&lyrics), [1_500, 3_345]);
}

#[test]
fn ass_逐字区间按时长累加() {
    let lyrics = parse_ass(ASS_SAMPLE);
    let words = &lyrics.lines[0].words;
    assert_eq!(words.len(), 11);
    assert_eq!(words[0].text, "一");
    assert_eq!(words[0].start, ms(3_240));
    assert_eq!(words[0].end, ms(3_380), "\\kf14 = 140ms");
    assert_eq!(words[1].start, ms(3_380), "下一字接着上一字的末尾");
    assert_eq!(words[1].text, "二");
    // 11 格累计 = 3.24s + 2.26s。
    assert_eq!(words.last().unwrap().end, ms(5_500));
}

#[test]
fn ass_逐字越过行尾时夹住() {
    // 行只有 2 秒，两格各标 3 秒。第二格开始于 4s，已经在本行之外，只能丢掉。
    // 剩下不足两格就不再有「逐字」的意义，退化成整行点亮。
    let text =
        "[Events]\nDialogue: 0,00:00:01.00,00:00:03.00,orig,,0,0,0,,{\\kf300}甲{\\kf300}乙\n";
    let lyrics = parse_ass(text);
    assert!(
        lyrics.lines[0].words.is_empty(),
        "越界到只剩一格时不该保留逐字"
    );
    assert_eq!(lyrics.lines[0].text, "甲乙");
}

#[test]
fn ass_末格被夹到行尾但仍保留逐字() {
    // 行 1s→5s，三格各 2 秒。第三格 [5s,7s] 整格越界被丢，前两格仍是有效的逐字。
    let text = "[Events]\nDialogue: 0,00:00:01.00,00:00:05.00,orig,,0,0,0,,{\\kf200}甲{\\kf200}乙{\\kf200}丙\n";
    let lyrics = parse_ass(text);
    let words = &lyrics.lines[0].words;
    assert_eq!(words.len(), 2);
    assert_eq!((words[0].start, words[0].end), (ms(1_000), ms(3_000)));
    assert_eq!((words[1].start, words[1].end), (ms(3_000), ms(5_000)));
    assert_eq!(lyrics.lines[0].text, "甲乙丙", "正文仍含被丢掉的字");
}

/// 文件里的数字没有上界。小时位和 `{\kf}` 的厘秒都能写满 19 位，直接乘会溢出。
#[test]
fn ass_溢出时间戳被丢弃而不是溢出() {
    let text = "[Events]\nDialogue: 0,9999999999999999999:00:00.00,00:00:05.00,orig,,0,0,0,,{\\kf99999999999999999999}甲\n";
    assert!(parse_ass(text).lines.is_empty());
}

#[test]
fn lrc_溢出分钟被丢弃而不是溢出() {
    assert!(parse("[99999999999999999999:00]甲").lines.is_empty());
}

#[test]
fn ass_逐字定位与行定位一致() {
    let lyrics = parse_ass(ASS_SAMPLE);
    let line = &lyrics.lines[0];
    assert_eq!(line.word_index(ms(3_240)), Some(0));
    assert_eq!(line.word_index(ms(3_379)), Some(0));
    assert_eq!(line.word_index(ms(3_380)), Some(1));
    assert_eq!(line.word_index(ms(6_600)), Some(10));
    // 行首之前也要落在第一个字上，不能返回 None 使界面出现空白。
    assert_eq!(line.word_index(ms(1_000)), Some(0));
    // 没有逐字信息的行返回 None，界面退化成整行点亮。
    assert_eq!(lyrics.lines[2].word_index(ms(14_000)), None);
}

#[test]
fn ass_只取_events_且跳过注释与样式表() {
    let lyrics = parse_ass(ASS_SAMPLE);
    // Style 行里的 `Arial` 之类不能被当成歌词，Script Info 的 URL 注释也不能。
    assert!(lyrics.lines.iter().all(|line| !line.text.contains("Arial")));
    assert!(
        lyrics
            .lines
            .iter()
            .all(|line| !line.text.contains("github"))
    );
}

#[test]
fn ass_正文里的逗号不切字段() {
    let text = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,00:00:01.00,00:00:02.00,orig,,0,0,0,,你好，世界, 还有逗号\n";
    let lyrics = parse_ass(text);
    assert_eq!(lyrics.lines[0].text, "你好，世界, 还有逗号");
}

#[test]
fn ass_escaped_literal_text_round_trips_without_tags_or_line_breaks() {
    let text = r"literal {text} } \N C:\music\\next";
    let escaped = text
        .replace('\\', "\\\\")
        .replace('{', "\\{")
        .replace('}', "\\}");
    let ass = format!("[Events]\nDialogue: 0,00:00:01.00,00:00:03.00,Orig,,0,0,0,,{escaped}\n");
    let lyrics = parse_ass(&ass);
    assert_eq!(lyrics.lines.len(), 1);
    assert_eq!(lyrics.lines[0].text, text);
    assert_eq!(lyrics.lines[0].translation, None);
}

#[test]
fn ass_romaji_alias_accepts_multiple_rows_at_one_timestamp() {
    let text = "[Events]\nDialogue: 0,00:00:01.00,00:00:03.00,Orig,,0,0,0,,あい\n\
Dialogue: 0,00:00:01.00,00:00:03.00,Roma,,0,0,0,,a i\n\
Dialogue: 0,00:00:01.00,00:00:03.00,romaji,,0,0,0,,ai\n";
    let lyrics = parse_ass(text);
    assert_eq!(lyrics.lines[0].romaji.as_deref(), Some("a i\nai"));
}

#[test]
fn ass_换行标记的第二段算译文() {
    let text = "[Events]\nDialogue: 0,00:00:01.00,00:00:02.00,orig,,0,0,0,,原文第一行\\N译文第二行\\N第三行\n";
    let lyrics = parse_ass(text);
    assert_eq!(lyrics.lines.len(), 1);
    assert_eq!(lyrics.lines[0].text, "原文第一行");
    assert_eq!(
        lyrics.lines[0].translation.as_deref(),
        Some("译文第二行\n第三行")
    );
}

#[test]
fn ass_无逐字标记时退化成整行() {
    let text =
        "[Events]\nDialogue: 0,00:00:01.00,00:00:02.00,orig,,0,0,0,,{\\an8}只有排版标记的一行\n";
    let lyrics = parse_ass(text);
    assert!(lyrics.lines[0].words.is_empty());
    assert_eq!(lyrics.lines[0].text, "只有排版标记的一行");
}

#[test]
fn ass_单格标记不算逐字() {
    let text = "[Events]\nDialogue: 0,00:00:01.00,00:00:09.00,orig,,0,0,0,,{\\kf800}作词：某人\n";
    let lyrics = parse_ass(text);
    assert!(
        lyrics.lines[0].words.is_empty(),
        "只有一格时逐字没有意义，应当整行显示"
    );
    assert_eq!(lyrics.lines[0].text, "作词：某人");
}

#[test]
fn ass_坏行与未知段直接跳过() {
    let text = "[Events]\nDialogue: 0,00:00:01.00,00:00:02.00,orig,,0,0,0,,好行\n\
Dialogue: 0,99:99:99.99,00:00:02.00,orig,,0,0,0,,坏时刻\n\
Dialogue: 太短了\nComment: 0,00:00:05.00,00:00:06.00,orig,,0,0,0,,注释行\n\n";
    let lyrics = parse_ass(text);
    assert_eq!(texts(&lyrics), ["好行"]);
}

#[test]
fn 嗅探能认出被改名成_lrc_的_ass() {
    let lyrics = parse_document(ASS_SAMPLE);
    assert_eq!(lyrics.lines.len(), 3);
    assert!(!lyrics.lines[0].words.is_empty());
}

#[test]
fn 同刻两行配成原文加译文且保持升序() {
    let lyrics = parse("[00:01.00]中文\n[00:01.00]english\n[00:02.00]下一句\n");
    assert_eq!(lyrics.lines.len(), 2);
    assert_eq!(lyrics.lines[0].text, "中文");
    assert_eq!(lyrics.lines[0].translation.as_deref(), Some("english"));
    assert_eq!(starts(&lyrics), [1_000, 2_000]);
}

#[test]
fn 三行同刻时后两行并进译文() {
    let lyrics = parse("[00:01.00]原文\n[00:01.00]译文\n[00:01.00]罗马音\n");
    assert_eq!(lyrics.lines.len(), 1);
    assert_eq!(
        lyrics.lines[0].translation.as_deref(),
        Some("译文\n罗马音"),
        "三种语言不能丢内容"
    );
}

#[test]
fn 行尾等于下一行行首_末行留尾巴() {
    let lyrics = parse("[00:01.00]一\n[00:03.00]二\n");
    assert_eq!(lyrics.lines[0].end, ms(3_000));
    assert!(
        lyrics.lines[1].end > ms(3_000),
        "末行没有下一行可参照，要留一段尾巴"
    );
}

#[test]
fn active_index_before_first_line_is_none() {
    let lyrics = parse("[00:10.00]第一句");
    assert_eq!(lyrics.active_index(ms(9_000)), None);
    assert_eq!(
        lyrics.active_index(ms(10_000)),
        Some(0),
        "正好落在时间戳上要算命中"
    );
    assert_eq!(lyrics.active_index(ms(600_000)), Some(0));
}

#[test]
fn active_index_picks_the_last_line_at_or_before_position() {
    let lyrics = parse("[00:01.00]一\n[00:02.50]二\n[00:05.00]三");
    assert_eq!(lyrics.active_index(ms(2_499)), Some(0));
    assert_eq!(lyrics.active_index(ms(2_500)), Some(1));
    assert_eq!(lyrics.active_index(ms(4_999)), Some(1));
    assert_eq!(lyrics.active_index(ms(5_000)), Some(2));
}

#[test]
fn parsed_lines_stay_sorted_for_binary_search() {
    let lyrics = parse("[00:20.00]后\n[00:05.00]前\n[01:00.00]末\n[00:10.00]中");
    assert_eq!(starts(&lyrics), [5_000, 10_000, 20_000, 60_000]);
    assert!(
        lyrics
            .lines
            .windows(2)
            .all(|pair| pair[0].start < pair[1].start)
    );
}

#[test]
fn fractions_of_one_two_and_three_digits_are_all_milliseconds() {
    let lyrics = parse("[00:01.0]a\n[00:02.00]b\n[00:03.000]c\n[00:04.50]d\n[00:05.5]e");
    assert_eq!(starts(&lyrics), [1_000, 2_000, 3_000, 4_500, 5_500]);
}

#[test]
fn timestamp_without_fraction_and_with_comma_or_colon() {
    let lyrics = parse("[01:02]甲\n[00:10,500]乙\n[00:20:50]丙");
    assert_eq!(starts(&lyrics), [10_500, 20_500, 62_000]);
}

#[test]
fn one_line_can_carry_several_timestamps() {
    let lyrics = parse("[00:01.00][01:30.00]副歌重复");
    assert_eq!(starts(&lyrics), [1_000, 90_000]);
    assert_eq!(texts(&lyrics), ["副歌重复", "副歌重复"]);
}

#[test]
fn identical_timestamp_and_text_collapses() {
    let lyrics = parse("[00:01.00][00:01.00]同一句");
    assert_eq!(lyrics.lines.len(), 1);
}

#[test]
fn offset_shifts_every_timestamp_and_clamps_at_zero() {
    let earlier = parse("[offset:+1500]\n[00:02.00]提前一秒半\n[00:00.50]夹到零");
    assert_eq!(
        starts(&earlier),
        [0, 500],
        "减去偏移后再夹到零，顺序仍然升序"
    );
    assert_eq!(
        starts(&parse("[offset:-2000]\n[00:01.00]延后两秒")),
        [3_000]
    );
}

/// `[offset:]` 是文件级的。写在某行之后，也要平移它前面已经解析出来的行。
#[test]
fn offset_applies_to_the_whole_file_even_when_it_comes_late() {
    let lyrics = parse("[00:02.00]先来的那行\n[offset:+1000]\n[00:05.00]后来的那行");
    assert_eq!(starts(&lyrics), [1_000, 4_000]);
}

#[test]
fn metadata_tags_are_read_and_not_turned_into_lines() {
    let lyrics = parse("[ti:曲目名]\n[ar:歌手]\n[AL:专辑]\n[by:打字的人]\n[00:01.00]正文");
    assert_eq!(lyrics.title.as_deref(), Some("曲目名"));
    assert_eq!(lyrics.artist.as_deref(), Some("歌手"));
    assert_eq!(lyrics.album.as_deref(), Some("专辑"));
    assert_eq!(texts(&lyrics), ["正文"]);
}

#[test]
fn empty_and_untimed_lines_are_dropped() {
    let lyrics = parse("纯文字前言\n[00:01.00] 有时刻 \n[00:02.00]   \n[00:03.00]/\n");
    assert_eq!(texts(&lyrics), ["有时刻", "/"], "空白行不该占一个高亮位");
}

#[test]
fn bracketed_section_label_stays_lyric_text() {
    let lyrics = parse("[00:01.00][副歌]唱这里");
    assert_eq!(texts(&lyrics), ["[副歌]唱这里"]);
}

#[test]
fn malformed_timestamps_are_skipped_not_coerced() {
    let lyrics = parse("[00:6a.00]坏分钟\n[00:99.00]秒越界\n[ab:cd]怪键\n[00:01.00]好行");
    assert_eq!(texts(&lyrics), ["好行"]);
    assert!(lyrics.title.is_none());
}

#[test]
fn a_file_that_is_not_lyrics_yields_no_lines() {
    assert!(parse("这根本不是歌词文件").is_empty());
    assert!(parse("").is_empty());
    assert!(parse("[]\n[[[\n[00:01.00").is_empty());
    assert!(parse_document("").is_empty());
    assert!(Lyrics::default().active_index(Duration::ZERO).is_none());
}

#[test]
fn candidate_names_cover_both_spellings_and_all_suffixes() {
    let paths = sidecar_candidates(&PathBuf::from("D:/music/歌.mp3"));
    let names: Vec<String> = paths
        .iter()
        .take(6)
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        ["歌.lrc", "歌.LRC", "歌.ass", "歌.ASS", "歌.ssa", "歌.SSA"]
    );
    assert!(
        paths
            .iter()
            .any(|path| { path.file_name().is_some_and(|name| name == "歌.mp3.ass") })
    );
}

#[test]
fn sidecar_lookup_prefers_lrc_over_ass() {
    let dir = temp_dir("prefer");
    let audio = dir.join("song.flac");
    std::fs::write(&audio, b"not audio at all").unwrap();
    assert_eq!(sidecar_path(&audio), None, "没有侧文件时不该凭空造一个路径");

    std::fs::write(dir.join("song.ass"), ASS_SAMPLE).unwrap();
    assert_eq!(sidecar_path(&audio), Some(dir.join("song.ass")));
    assert_eq!(load_for_audio(&audio).unwrap().lines.len(), 3);

    // 同时存在时 .lrc 优先，已有纯文本歌词的人不该被旁边的 ASS 换掉显示。
    std::fs::write(dir.join("song.lrc"), "[00:01.00]纯文本歌词").unwrap();
    assert_eq!(sidecar_path(&audio), Some(dir.join("song.lrc")));
    assert_eq!(load_for_audio(&audio).unwrap().lines.len(), 1);

    std::fs::remove_dir_all(&dir).ok();
}

/// Windows 记事本导出的 UTF-16LE/BE 侧文件带 BOM。ASCII 时间标签里的 0x00 会让
/// `from_utf8` 误判成功，必须在 UTF-8 之前按 BOM 解码。
#[test]
fn utf16_sidecar_text_decodes_from_bom() {
    let text = "[00:01.00]城市漫游\n";
    for (bom, encode) in [
        ([0xFF, 0xFE], u16::to_le_bytes as fn(u16) -> [u8; 2]),
        ([0xFE, 0xFF], u16::to_be_bytes as fn(u16) -> [u8; 2]),
    ] {
        let mut bytes = bom.to_vec();
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&encode(unit));
        }
        assert_eq!(decode_text(&bytes), text);
    }

    // 末尾落单字节属于损坏文件，丢弃即可，不影响前面的内容。
    let mut odd = vec![0xFF, 0xFE];
    odd.extend_from_slice(&u16::to_le_bytes(u16::from(b'[')));
    odd.push(0x00);
    assert_eq!(decode_text(&odd), "[");
}

#[test]
fn load_for_audio_accepts_utf8_and_gb18030() {
    let dir = temp_dir("encoding");

    let utf8 = dir.join("utf8.mp3");
    std::fs::write(&utf8, b"x").unwrap();
    std::fs::write(dir.join("utf8.lrc"), "[00:01.00]城市漫游").unwrap();
    assert_eq!(load_for_audio(&utf8).unwrap().lines[0].text, "城市漫游");

    // 「测试」的 GB18030 字节不是合法 UTF-8，必须整段换编码。
    let gbk = dir.join("gbk.mp3");
    std::fs::write(&gbk, b"x").unwrap();
    let mut gbk_bytes = b"[00:02.00]".to_vec();
    gbk_bytes.extend_from_slice(&[0xB2, 0xE2, 0xCA, 0xD4]);
    std::fs::write(dir.join("gbk.lrc"), gbk_bytes).unwrap();
    assert_eq!(load_for_audio(&gbk).unwrap().lines[0].text, "测试");

    // 有文件但一行歌词都没有。按「没有歌词」处理，不应向界面返回空列表。
    let silent = dir.join("silent.mp3");
    std::fs::write(&silent, b"x").unwrap();
    std::fs::write(dir.join("silent.lrc"), "只有文字没有时刻").unwrap();
    assert!(load_for_audio(&silent).is_none());
    assert!(load_for_audio(&dir.join("不存在.mp3")).is_none());

    std::fs::remove_dir_all(&dir).ok();
}

/// 每个用例使用独立子目录，避免并行执行时写入同名文件。
fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("系统时间早于 UNIX 纪元")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("capstan-core-lyrics-{tag}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
