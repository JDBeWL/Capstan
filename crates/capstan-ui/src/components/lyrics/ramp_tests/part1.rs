use super::*;

#[test]
fn entity_ready_preserves_word_timing_and_romaji_without_rebuilding_same_document() {
    let mut timed = line("字", None, 1);
    timed.romaji = Some("ji".to_owned());
    let document = Arc::new(LyricDocument {
        lyrics: capstan_core::Lyrics {
            lines: vec![timed],
            ..Default::default()
        },
        source_format: SourceFormat::Lrc,
        has_word_timing: true,
        has_translation: false,
        has_romaji: true,
        lrc_preview: "[00:00.00]字".to_owned(),
        ass_preview: String::new(),
    });
    let resolved = Arc::new(ResolvedLyrics {
        track_id: capstan_core::TrackId(7),
        document: Arc::clone(&document),
        origin: LyricOrigin::Temporary {
            provider: capstan_lyrics::LyricProvider::QqMusic,
        },
    });
    let (loaded, origin) = map_lyrics_state(&LyricsState::Ready(Arc::clone(&resolved)), None);
    let Loaded::Ready(lyrics) = loaded else {
        panic!("Ready must remain renderable");
    };
    assert_eq!(lyrics.lines[0].words[0].text, "字");
    assert_eq!(lyrics.lines[0].romaji.as_deref(), Some("ji"));
    assert_eq!(origin, Some(resolved.origin.clone()));

    let before = Rc::as_ptr(&lyrics);
    let (again, _) = map_lyrics_state(&LyricsState::Ready(resolved), Some((&document, &lyrics)));
    let Loaded::Ready(again) = again else {
        panic!("same document must remain Ready");
    };
    assert_eq!(
        Rc::as_ptr(&again),
        before,
        "unrelated notifications rebuilt lyrics"
    );
}

#[test]
fn document_identity_uses_arc_identity_not_equal_contents() {
    let document = Arc::new(LyricDocument {
        lyrics: capstan_core::Lyrics::default(),
        source_format: SourceFormat::Lrc,
        has_word_timing: false,
        has_translation: false,
        has_romaji: false,
        lrc_preview: String::new(),
        ass_preview: String::new(),
    });
    let same = Arc::clone(&document);
    let equal_contents = Arc::new((*document).clone());
    assert!(same_document(Some(&document), Some(&same)));
    assert!(!same_document(Some(&document), Some(&equal_contents)));
    assert!(!same_document(Some(&document), None));
}

#[test]
fn romaji_rows_are_independent_from_translation_and_ignore_blank_lines() {
    let mut row = line("字", Some("译文一\n\n译文二"), 0);
    row.romaji = Some("\nji\n \n".to_owned());
    assert_eq!(translation_rows(&row), ["译文一", "译文二"]);
    assert_eq!(romaji_rows(&row, true), ["ji"]);
    assert!(romaji_rows(&row, false).is_empty());
    let without_romaji = line("plain", None, 0);
    assert!(!has_romaji(&capstan_core::Lyrics {
        lines: vec![without_romaji],
        ..Default::default()
    }));
}

#[test]
fn romaji_toggle_requires_nonempty_line_romaji() {
    let mut actual = line("字", None, 0);
    actual.romaji = Some("ji".to_owned());
    assert!(has_romaji(&capstan_core::Lyrics {
        lines: vec![actual],
        ..Default::default()
    }));
}

/// 歌词没有罗马音时不显示开关。本地歌词不再自动补罗马音，
/// 见 `entities::lyrics::local_document`。
#[test]
fn lyrics_without_romaji_do_not_enable_toggle() {
    let lyrics = capstan_core::Lyrics {
        lines: vec![line("がっこう", None, 0), line("東京へ", None, 0)],
        ..Default::default()
    };
    assert!(lyrics.lines.iter().all(|line| line.romaji.is_none()));
    assert!(!has_romaji(&lyrics));
}

#[test]
fn romaji_adds_its_own_wrapped_height_only_when_enabled() {
    let mut row = line("字", Some("译文"), 0);
    row.romaji = Some("ji".to_owned());
    let off = row_height(&row, true, WIDE, BASE, false);
    let on = row_height(&row, true, WIDE, BASE, true);
    assert_eq!(on - off, line_box(translation_size(BASE)));
    assert_eq!(row_height(&row, true, WIDE, BASE, false), off);
}

/// 字号仅由设置决定，不受预算与句子长度影响。
#[test]
fn 字号只由设置决定() {
    assert_eq!(BASE, LyricSize::Normal.base(), "默认档应当就是测试基准");
    let bases: Vec<f32> = LyricSize::ALL.iter().map(|size| size.base()).collect();
    assert!(
        bases.windows(2).all(|window| window[1] > window[0]),
        "档位必须严格递增，改设置才有可见差别：{bases:?}"
    );
    for size in LyricSize::ALL {
        let base = size.base();
        assert!(
            (24.0..=theme::FONT_HERO + 4.0).contains(&base),
            "{size:?} 档的基准 {base} 越界"
        );
        assert!(
            base - idle_size(base) >= 4.0,
            "{:?} 档：当前句 {base}、邻句 {}，差太小看不出来",
            size,
            idle_size(base)
        );
    }
}

/// 窄预算通过增加折行容纳文本，不改变字号。
#[test]
fn 窄预算靠折行而不是缩字() {
    let text = "最後の最後まで初心に麗らかでありますように";
    let row = line(text, None, 0);
    let wide = row_height(&row, true, WIDE, BASE, false);
    let narrow = row_height(&row, true, NARROW, BASE, false);
    assert_eq!(
        visual_rows(text, BASE, WIDE, true),
        1,
        "宽窗口里这句该是一行"
    );
    assert!(
        visual_rows(text, BASE, NARROW, true) > 3,
        "窄窗口应当折成多行，实测 {} 行",
        visual_rows(text, BASE, NARROW, true)
    );
    assert!(narrow > wide, "窄预算没靠折行腾出高度：{narrow} vs {wide}");
    // 行盒高度由字号决定，与折行行数无关。
    assert_eq!(line_box(BASE), (BASE * LINE_BOX_RATIO).round());
}

/// 槽位高度必须覆盖全部视觉行，否则后续行会被裁切。
#[test]
fn 长句按行数占位() {
    let budget = 608.0;
    let size = BASE;
    assert_eq!(
        visual_rows(&"字".repeat(30), size, budget, true),
        2,
        "30 em 在 {budget}px 里放不下两行都不止"
    );
    let short = line("短句", None, 0);
    let long = line(&"字".repeat(30), None, 0);
    assert!(
        row_height(&long, true, budget, BASE, false)
            >= 2.0 * line_box(size) + 2.0 * PILL_PAD_Y + ROW_GAP,
        "两行的句子只留了一行高：{}",
        row_height(&long, true, budget, BASE, false)
    );
    assert!(
        row_height(&long, true, budget, BASE, false)
            > row_height(&short, true, budget, BASE, false)
    );
}

/// 长句优先在标点后折行，避免拆分短语。
#[test]
fn 长句折行时优先断在标点处() {
    let size = 26.0;
    let column = 600.0;
    let text = "目前にして押し寄せてくる最後の痛みを、ああ越えたら";
    let wrapped = wrap_text(text, size, true, column);
    let rows: Vec<&str> = wrapped.lines().collect();
    assert_eq!(rows.len(), 2, "断点不对：{wrapped}");
    assert!(rows[0].ends_with('、'), "第一行没断在标点后：{wrapped}");
    for row in &rows {
        assert!(
            text_width(row, size, true) <= column,
            "折行后仍然超宽：{row}"
        );
    }
    assert_eq!(
        wrap_text("短句", size, true, column),
        "短句",
        "放得下就不该动它"
    );
}

/// 英文交由文本系统按词边界折行，避免拆开单词。
#[test]
fn 英文不手工折行() {
    let text = "a very long english line that has no business being split mid-word";
    assert_eq!(wrap_text(text, 26.0, true, 300.0), text);
}

/// 没有标点的长句照样要折行，只是断点由字符决定。
#[test]
fn 没有标点也能折行() {
    let column = 600.0;
    let wrapped = wrap_text(&"字".repeat(30), 26.0, true, column);
    assert_eq!(wrapped.lines().count(), 2, "{wrapped}");
    assert!(
        wrapped
            .lines()
            .all(|row| text_width(row, 26.0, true) <= column)
    );
}

/// 正文宽度需扣除药丸内边距，避免文字贴边。
#[test]
fn 正文列宽扣掉药丸内边距() {
    assert_eq!(text_column(500.0), 500.0 - 2.0 * theme::GAP_LG);
    assert_eq!(text_column(10.0), 1.0, "极窄窗口不能扣成 0 或负数");
}

/// 药丸的内边距只能扣一次，列上限扣掉左右内边距后，必须正好等于折行估算的列宽。
/// 否则临界长度的句子会按估算放得下、实际却多折一行。
#[test]
fn 列上限扣掉药丸内边距正好等于折行列宽() {
    for budget in [WIDE, 608.0, 355.0] {
        assert_eq!(
            inner_max(budget) - 2.0 * theme::GAP_LG,
            text_column(budget),
            "预算 {budget}：药丸内文字宽与折行估算不一致，临界句会多折一行"
        );
    }
}

/// 相邻行的视觉净间距不随文本长度或当前行状态变化。
#[test]
fn 邻行净间距不随句子长短变化() {
    let budget = 608.0;
    let short = line("日々", None, 0);
    let long = line("最後の最後まで初心に麗らかでありますように", None, 0);
    let slack = |row: &LyricLine| {
        row_height(row, false, budget, BASE, false)
            - (pill_height(row, idle_size(BASE), budget, false, false) + 2.0 * PILL_PAD_Y)
    };
    assert_eq!(
        slack(&short),
        slack(&long),
        "长短句的留白不一致：{} vs {}",
        slack(&short),
        slack(&long)
    );
    assert_eq!(slack(&short), ROW_GAP, "邻行净间距应恒为 ROW_GAP");
}

/// 译文需按自身字号计算行数，不能仅依据原文预留高度。
#[test]
fn 译文行按自己的字号数行数() {
    let budget = 608.0;
    let size = BASE;
    let trans = translation_size(size);
    let plain = line("答えは もう", None, 0);
    let bilingual = line("答えは もう", Some(&"我的回答是的".repeat(6)), 0);
    assert!(
        row_height(&bilingual, true, budget, BASE, false)
            >= row_height(&plain, true, budget, BASE, false) + line_box(trans),
        "长译文没多占行数：{} vs {}",
        row_height(&bilingual, true, budget, BASE, false),
        row_height(&plain, true, budget, BASE, false)
    );
}

#[test]
fn 宽度估算按全角半角分档() {
    assert!(text_width("ああああ", 20.0, false) > text_width("aaaa", 20.0, false));
    assert!(text_width("    ", 20.0, false) < text_width("aaaa", 20.0, false));
    assert!(text_width("同一句", 20.0, true) > text_width("同一句", 20.0, false));
    assert_eq!(text_width("", 32.0, true), 0.0, "空行不该占宽度");
}

/// 正文预算需扣除 `root.rs` 中的全部布局留白，避免句尾被裁切。
#[test]
fn 预算从窗口宽一路扣到正文() {
    let wide = text_budget(1920.0, theme::SIDEBAR_W, false);
    assert!(
        wide > 1500.0,
        "最大化窗口该给正文留下 1500px 以上，实测 {wide}"
    );
    assert!(
        text_budget(1920.0, theme::SIDEBAR_W, true) + theme::GUTTER + theme::RIGHT_PANEL_W == wide,
        "右面板展开时要正好扣掉一格面板宽"
    );
    assert!(
        text_budget(560.0, theme::SIDEBAR_ICON_W, true) > 0.0,
        "最小窗口不能扣成负数"
    );
    assert_eq!(
        text_budget(100.0, theme::SIDEBAR_W, true),
        0.0,
        "扣穿了要夹到 0"
    );
}

#[test]
fn 译文只比原文小四像素() {
    for size in LyricSize::ALL {
        let original = size.base();
        assert_eq!(
            translation_size(original),
            original - TRANSLATION_STEP,
            "{size:?} 档的译文差得不对"
        );
        assert!(
            translation_size(idle_size(original)) >= 12.0,
            "邻句的译文小到读不清：{}",
            translation_size(idle_size(original))
        );
    }
}

#[test]
fn 柔化带占小半个字身() {
    let band = std::hint::black_box(WIPE_FEATHER);
    assert!(
        (0.2..=0.6).contains(&band),
        "带太窄和硬切没区别，太宽整个字都泡在渐变里：{band}"
    );
}

/// 手动滚动的范围是首行居中到末行居中。再往外没有内容，硬滚只会露出空白。
#[test]
fn 手动滚动被夹在内容范围内() {
    let heights = vec![H; 3];
    assert_eq!(
        crate::components::lyrics::scroll_bounds(&heights),
        (0.0, 2.5 * H)
    );
    assert_eq!(
        crate::components::lyrics::scroll_bounds(&[]),
        (0.0, 0.0),
        "空列不能 panic"
    );
}

/// 手动浏览时视口可能离当前句很远，绘制窗口要按偏移算，否则那片区域是空白。
#[test]
fn 可见窗口跟着滚动偏移走() {
    let heights = vec![H; 5];
    // 可见带覆盖第 1、2 行，边界上的第 3 行不算。
    assert_eq!(
        crate::components::lyrics::rows_in_band(&heights, H, 3.0 * H),
        (1, 2),
        "带内首尾都算，边界外不算"
    );
    assert_eq!(
        crate::components::lyrics::rows_in_band(&heights, -H, H),
        (0, 0),
        "顶部只露首行"
    );
    assert_eq!(
        crate::components::lyrics::rows_in_band(&heights, 4.0 * H, 6.0 * H),
        (4, 4),
        "滚到底也要画出末行"
    );
    assert_eq!(
        crate::components::lyrics::rows_in_band(&[], 0.0, H),
        (0, 0),
        "空列不能 panic"
    );
}
