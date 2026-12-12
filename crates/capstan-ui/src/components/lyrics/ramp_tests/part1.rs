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

/// 正文宽度需扣除药丸内边距，避免文字贴边。
#[test]
fn 正文列宽扣掉药丸内边距() {
    assert_eq!(text_column(500.0), 500.0 - 2.0 * theme::GAP_LG);
    assert_eq!(text_column(10.0), 1.0, "极窄窗口不能扣成 0 或负数");
}

/// 单栏只从歌词层的可用宽度扣除自身留白。
#[test]
fn 单栏宽度从歌词层计算() {
    assert_eq!(
        text_budget(560.0),
        560.0 - 2.0 * (theme::GUTTER + theme::GAP_XL + theme::GAP_LG)
    );
    assert_eq!(text_budget(60.0), 0.0);
}

#[test]
fn 译文随各档原文缩放且保留可读下限() {
    for size in LyricSize::ALL {
        let original = size.base();
        let translated = translation_size(original);
        assert!((0.75..=0.8).contains(&(translated / original)));
        let idle = idle_size(original);
        assert!(translation_size(idle) >= 14.0);
        assert!(translation_size(idle) < idle);
    }
    assert_eq!(translation_size(BASE), 23.0);
    assert_eq!(translation_size(idle_size(BASE)), 17.0);
}

#[test]
fn 视口两端对称淡出且不压暗跨行长句() {
    let height = 80.0;
    let viewport = 500.0;
    assert_eq!(lyric_edge_opacity(0.0, height, viewport), 1.0);
    assert_eq!(lyric_edge_opacity(250.0, height, viewport), 0.5);
    assert_eq!(lyric_edge_opacity(-250.0, height, viewport), 0.5);
    assert_eq!(lyric_edge_opacity(275.0, height, viewport), 0.0);
    assert_eq!(lyric_edge_opacity(0.0, 420.0, 220.0), 1.0);
}

#[test]
fn 未唱字符比邻句明显且远句逐级淡出() {
    let levels = [
        lyric_opacity(0),
        OPACITY_UNSUNG,
        lyric_opacity(1),
        lyric_opacity(2),
        lyric_opacity(3),
    ];
    assert_eq!(levels[0], 1.0);
    assert!(levels.windows(2).all(|pair| pair[0] > pair[1]));
    assert_eq!(lyric_opacity(3), lyric_opacity(100));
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
    let mut offsets = RowOffsets::default();
    offsets.rebuild([H; 3]);
    assert_eq!(offsets.scroll_bounds(), (0.0, 2.5 * H));
    assert_eq!(
        RowOffsets::default().scroll_bounds(),
        (0.0, 0.0),
        "空列不能 panic"
    );
}

/// 手动浏览时视口可能离当前句很远，绘制窗口要按偏移算，否则那片区域是空白。
#[test]
fn 可见窗口跟着滚动偏移走() {
    let mut offsets = RowOffsets::default();
    offsets.rebuild([H; 5]);
    // 可见带覆盖第 1、2 行，边界上的第 3 行不算。
    assert_eq!(
        offsets.rows_in_band(H, 3.0 * H),
        (1, 2),
        "带内首尾都算，边界外不算"
    );
    assert_eq!(offsets.rows_in_band(-H, H), (0, 0), "顶部只露首行");
    assert_eq!(
        offsets.rows_in_band(4.0 * H, 6.0 * H),
        (4, 4),
        "滚到底也要画出末行"
    );
    assert_eq!(
        RowOffsets::default().rows_in_band(0.0, H),
        (0, 0),
        "空列不能 panic"
    );
}

#[test]
fn 长歌词只查询视口附近的行且跟随当前句高度变化() {
    let mut offsets = RowOffsets::default();
    offsets.rebuild(std::iter::repeat_n(H, 10_000));
    offsets.set_active(Some((10, H + T)));
    let band = 8_000.0 * H + T;
    assert_eq!(offsets.rows_in_band(band, band + 3.0 * H), (8_000, 8_002));
    assert_eq!(offsets.top(8_000), band);

    offsets.set_active(Some((8_001, H + 2.0 * T)));
    assert_eq!(offsets.top(8_000), 8_000.0 * H);
    assert_eq!(offsets.center(8_001), 8_001.5 * H + T);
    assert_eq!(
        offsets.rows_in_band(8_001.0 * H, 8_002.0 * H + 2.0 * T),
        (8_001, 8_001)
    );
}
