use super::*;

fn known(names: &[&str]) -> HashSet<String> {
    names.iter().map(|name| artist_key(name)).collect()
}

fn plain() -> FolderContext<'static> {
    FolderContext::default()
}

fn with_artists(artists: &HashSet<String>) -> FolderContext<'_> {
    FolderContext {
        known_artists: Some(artists),
        siblings: None,
    }
}

fn guess_plain(stem: &str) -> Option<Guess> {
    guess(stem, DirHints::default(), &plain())
}

#[test]
fn 歌手在前的常规写法能切开() {
    let found = guess_plain("周杰伦 - 七里香").expect("两段式应当切得开");
    assert_eq!(found.artist.as_deref(), Some("周杰伦"));
    assert_eq!(found.title, "七里香");
}

#[test]
fn 只有一段正文时一个字都不动() {
    assert!(
        guess_plain("纸飞机与旧磁带").is_none(),
        "看不出谁是艺术家就不该硬切"
    );
}

/// 用户最常抱怨的那种。`标题 - 艺术家` 与 `艺术家 - 标题` 长得一模一样，
/// 只能靠目录里重复出现的那一侧来定方向。
#[test]
fn 目录里重复的那一侧才是艺术家() {
    let artists = known(&["周杰伦", "陈奕迅"]);
    let stems: Vec<String> = ["七里香 - 周杰伦", "十年 - 陈奕迅", "富士山下 - 陈奕迅"]
        .iter()
        .map(ToString::to_string)
        .collect();
    let folder = FolderContext {
        known_artists: Some(&artists),
        siblings: None,
    };
    let found = guess_folder(&stems, DirHints::default(), &folder);

    let first = found[0].as_ref().expect("应当切开");
    assert_eq!(first.artist.as_deref(), Some("周杰伦"));
    assert_eq!(first.title, "七里香");

    let third = found[2].as_ref().expect("应当切开");
    assert_eq!(
        third.artist.as_deref(),
        Some("陈奕迅"),
        "重复出现的才是艺术家"
    );
    assert_eq!(third.title, "富士山下");
}

#[test]
fn 祖父目录点名时反而能纠正方向() {
    let artists = known(&["周杰伦"]);
    let dirs = DirHints {
        album: Some("七里香"),
        artist: Some("周杰伦"),
    };
    let found = guess("七里香 - 周杰伦", dirs, &with_artists(&artists)).expect("应当切开");
    assert_eq!(found.artist.as_deref(), Some("周杰伦"));
    assert_eq!(found.title, "七里香");

    // 正着写也一样，专辑名当艺术家要被 -6 压下去。
    let found = guess("周杰伦 - 七里香", dirs, &with_artists(&artists)).expect("应当切开");
    assert_eq!(found.artist.as_deref(), Some("周杰伦"));
}

#[test]
fn 全角与伪装的分隔符都折得回来() {
    let found = guess_plain("０１．周杰伦 － 七里香").expect("全角也要能切");
    assert_eq!(found.artist.as_deref(), Some("周杰伦"));
    assert_eq!(found.title, "七里香", "音轨号不该留在标题里");
}

/// 不补零的编号也是编号。放过它会把编号留在标题里，后续各段的位置信号还会整体错一位。
#[test]
fn 不补零的音轨号同样剥掉() {
    for (stem, no, title) in [
        ("1 - 七里香", 1, "七里香"),
        ("65 - 七里香", 65, "七里香"),
        ("track 7 - 七里香", 7, "七里香"),
    ] {
        let found = guess_plain(stem).unwrap_or_else(|| panic!("《{stem}》没切开"));
        assert_eq!(found.track_no, Some(no), "《{stem}》没记下编号");
        assert_eq!(found.title, title, "《{stem}》的标题没洗干净");
    }
}

/// 编号留在首段时，`标题 - 艺术家` 会变成三段，重复信号落到第三段就丢了。
/// 剥掉编号后，同目录统计照常认出尾段的艺术家。
#[test]
fn 编号前缀不遮住同目录重复信号() {
    let stems: Vec<String> = [
        "1 - 七里香 - 周杰伦",
        "2 - 十年 - 周杰伦",
        "3 - 富士山下 - 周杰伦",
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    let found = guess_folder(&stems, DirHints::default(), &FolderContext::default());
    for (guess, (no, title)) in found
        .iter()
        .zip([(1, "七里香"), (2, "十年"), (3, "富士山下")])
    {
        let guess = guess.as_ref().expect("编号前缀不该让推断放弃");
        assert_eq!(guess.artist.as_deref(), Some("周杰伦"));
        assert_eq!(guess.title, title);
        assert_eq!(guess.track_no, Some(no));
    }
}

#[test]
fn 数字开头的标题不会被当成音轨号() {
    for stem in ["2002年的第一场雪", "7 rings", "1989", "24K Magic"] {
        let found = guess_plain(stem);
        assert!(
            found.as_ref().is_none_or(|g| g.title == stem),
            "《{stem}》的标题被削了：{found:?}"
        );
    }
}

#[test]
fn 音轨号后面没有分隔符就不算音轨号() {
    let (no, rest) = strip_track_no("01七里香");
    assert_eq!(no, None);
    assert_eq!(rest, "01七里香", "没分隔符说明这串数字就是标题的一部分");
}

#[test]
fn 方头括号里的歌手能认出来() {
    let found = guess_plain("【周杰伦】七里香").expect("括号点名了就该切");
    assert_eq!(found.artist.as_deref(), Some("周杰伦"));
    assert_eq!(found.title, "七里香");
}

#[test]
fn 压制组前缀整段丢掉() {
    let found = guess_plain("[某某音乐论坛] 周杰伦 - 七里香").expect("应当切开");
    assert_eq!(found.artist.as_deref(), Some("周杰伦"));
    assert_eq!(found.title, "七里香", "论坛名不该混进标题：{}", found.title);
}

#[test]
fn 版本标记接回标题而不是当艺术家() {
    let found = guess_plain("周杰伦 - 七里香 (Live)").expect("应当切开");
    assert_eq!(found.artist.as_deref(), Some("周杰伦"), "Live 不是艺术家");
    assert_eq!(found.title, "七里香 (Live)", "版本信息要留着");
}

#[test]
fn 三段式把多出来的那段留在标题里() {
    let found = guess_plain("久石让 - 天空之城 - 钢琴版").expect("应当切开");
    assert_eq!(found.artist.as_deref(), Some("久石让"));
    assert_eq!(found.title, "天空之城 - 钢琴版");
}

/// 名字和标题自带的连字符不该按分隔符处理，有「空格 - 空格」时只认它。
#[test]
fn 带空格的连字符优先于裸连字符() {
    let found = guess_plain("塞壬唱片-MSR,z1on,ReStudio - 布道人").expect("应当切开");
    assert_eq!(
        found.artist.as_deref(),
        Some("塞壬唱片-MSR,z1on,ReStudio"),
        "名字里的连字符被切碎了"
    );
    assert_eq!(found.title, "布道人");

    let found = guess_plain("棗いつき - Secret of my heart-Hi-Res-5.1").expect("应当切开");
    assert_eq!(found.artist.as_deref(), Some("棗いつき"));
    assert_eq!(
        found.title, "Secret of my heart-Hi-Res-5.1",
        "标题里的连字符应当原样留着"
    );
}

/// 没有带空格的分隔符时，裸连字符仍然是分隔符。
#[test]
fn 裸连字符照旧当分隔符() {
    let found = guess_plain("MyGO!!!!!-春日影").expect("应当切开");
    assert_eq!(found.artist.as_deref(), Some("MyGO!!!!!"));
    assert_eq!(found.title, "春日影");
}

#[test]
fn 书名号里是作品名() {
    let found = guess_plain("周杰伦《七里香》").expect("应当切开");
    assert_eq!(found.artist.as_deref(), Some("周杰伦"));
    assert_eq!(found.title, "七里香");
}

#[test]
fn 泛用目录名不当提示() {
    assert_eq!(
        hints_for(Path::new("/music/下载/新建文件夹/x.flac")),
        DirHints::default(),
        "这几层说的都是「这里放音乐」，不是名字"
    );
    assert_eq!(
        hints_for(Path::new("/music/周杰伦/七里香/01. 七里香.flac")),
        DirHints {
            album: Some("七里香"),
            artist: Some("周杰伦")
        }
    );
}

#[test]
fn 目录提示只认目录名不认路径前缀() {
    let dirs = hints_for(Path::new("/music/周杰伦/七里香/live/x.flac"));
    assert_eq!(dirs.album, Some("live"), "真目录名照收，不做语义过滤");
    assert_eq!(dirs.artist, Some("七里香"));
}

/// 多碟专辑里 `Disc 1` 谁都不是，往上一层才是专辑名。
#[test]
fn 碟号那一层不算专辑名() {
    for path in [
        "/music/周杰伦/七里香/Disc 1/x.flac",
        "/music/周杰伦/七里香/CD2/x.flac",
        "/music/周杰伦/七里香/vol.1/x.flac",
    ] {
        let dirs = hints_for(Path::new(path));
        assert_eq!(dirs.album, Some("七里香"), "{path} 把碟号当成了专辑");
        assert_eq!(dirs.artist, Some("周杰伦"), "{path} 的艺术家错了");
    }
}

#[test]
fn 名字比较不吃全角与大小写() {
    assert_eq!(artist_key("ＡＢＢＡ"), artist_key("abba"));
    assert_eq!(artist_key(" 陈屿 "), artist_key("陈屿"));
    assert_ne!(artist_key("陈屿"), artist_key("陈与"));
}

/// 标记词必须要求词边界，否则 `Alive` 会被 `live` 命中，
/// 一首名为《Alive》的曲目会被判成现场版。
#[test]
fn ascii标记词要卡词边界() {
    assert!(has_version_marker("live version"));
    assert!(has_version_marker("(live)"));
    assert!(!has_version_marker("alive"), "Alive 不是现场版");
    assert!(!has_version_marker("olivia"));
    assert!(has_version_marker("钢琴版"), "中文按子串算");
}

#[test]
fn 纯数字当不了艺术家() {
    // 如 `1 - Intro`，数字被当成音轨号剥掉之后不该反过来变成艺术家。
    let found = guess_plain("1 - Intro");
    assert!(
        found.as_ref().is_none_or(|g| g.artist.is_none()),
        "把序号当成了艺术家：{found:?}"
    );
}

#[test]
fn 剥完什么都不剩时不动原样() {
    assert!(guess_plain("01").is_none());
    assert!(guess_plain("[]").is_none());
}
