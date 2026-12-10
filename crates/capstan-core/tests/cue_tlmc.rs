//! CUE 与 TLMC 目录的端到端测试：歌本解析 → 认领音频 → 子轨区间 → 分组隔离。
//! `clippy.toml` 的 `allow-*-in-tests` 不覆盖独立集成测试 crate，故此处显式允许。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use capstan_core::{
    CachedStamp, FolderContext, ScanContext, Track, album_scope_key, album_scope_matches, cue,
    group_by_album, plan_scan, read_cue_tracks, same_album_consecutive, scan_plan_into_tracks_with,
    split_album_scope,
};

fn temp_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("capstan-core-cue-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

/// 极短静音 WAV，够 lofty 解析出容器头与时长。
fn wav_bytes(seconds: u32) -> Vec<u8> {
    let rate = 8000u32;
    let data = rate * seconds * 2;
    let mut buf = Vec::with_capacity(44 + data as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data).to_le_bytes());
    buf.extend_from_slice(b"WAVEfmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&rate.to_le_bytes());
    buf.extend_from_slice(&(rate * 2).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data.to_le_bytes());
    buf.resize(44 + data as usize, 0);
    buf
}

const CUE_TEXT: &str = r#"REM GENRE "Trance"
REM DATE 2007
REM DISCNUMBER 2
PERFORMER "Alstroemeria Records"
TITLE "EXSERENS"
FILE "Album.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Bad Apple"
    PERFORMER "nomico"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Interlude"
    INDEX 00 00:00:02
    INDEX 01 00:00:04
  TRACK 03 AUDIO
    TITLE "Last"
    INDEX 01 00:00:06
"#;

#[test]
fn 一份歌本认领音频并切出三条子轨() {
    let root = temp_root("expand");
    fs::write(root.join("Album.wav"), wav_bytes(8)).unwrap();
    fs::write(root.join("Album.cue"), CUE_TEXT).unwrap();

    let plan = plan_scan(std::slice::from_ref(&root), true);
    assert_eq!(plan.cues.len(), 1);
    assert!(
        plan.audio.is_empty(),
        "被歌本认领的音频不该再作为整轨参与扫描"
    );
    assert_eq!(plan.claimed.len(), 1);

    let tracks = read_cue_tracks(&root.join("Album.cue"), &FolderContext::default());
    assert_eq!(tracks.len(), 3);
    assert_eq!(tracks[0].title, "Bad Apple");
    assert_eq!(tracks[0].artist.as_deref(), Some("nomico"));
    assert_eq!(tracks[1].artist.as_deref(), Some("Alstroemeria Records"));
    assert_eq!(tracks[0].album.as_deref(), Some("EXSERENS"));
    assert_eq!(
        tracks[0].album_artist.as_deref(),
        Some("Alstroemeria Records")
    );
    assert_eq!(tracks[0].disc_no, Some(2));
    assert_eq!(tracks[0].year, Some(2007));

    // 区间按 `[index01, 下一轨 index01)` 切分，末轨到文件尾。
    assert_eq!(
        tracks[0].cue_range(),
        Some((
            Duration::ZERO,
            Some(cue::parse_timestamp("00:00:04").unwrap())
        ))
    );
    assert_eq!(
        tracks[1].cue_range(),
        Some((
            cue::parse_timestamp("00:00:04").unwrap(),
            Some(cue::parse_timestamp("00:00:06").unwrap())
        ))
    );
    assert_eq!(
        tracks[2].cue_range(),
        Some((cue::parse_timestamp("00:00:06").unwrap(), None))
    );
    // 末轨从 `INDEX 01` 一直播到文件尾。
    let total = capstan_core::probe_duration(&root.join("Album.wav")).expect("读到容器时长");
    assert_eq!(
        tracks[2].duration,
        Some(total.saturating_sub(cue::parse_timestamp("00:00:06").unwrap()))
    );

    // 三条子轨共用音频路径，但身份与存储键互不相同。
    assert_eq!(tracks[0].path, tracks[1].path);
    let keys: Vec<String> = tracks
        .iter()
        .map(|track| track.storage_key().into_owned())
        .collect();
    assert_eq!(keys[0], keys[0].clone());
    assert_ne!(keys[0], keys[1]);
    assert!(keys[0].starts_with("cue:"));
    assert!(keys[0].ends_with("#1"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn 同镜像相邻子轨可判为连续音轨() {
    let root = temp_root("consecutive");
    fs::write(root.join("Album.wav"), wav_bytes(8)).unwrap();
    fs::write(root.join("Album.cue"), CUE_TEXT).unwrap();
    let tracks = read_cue_tracks(&root.join("Album.cue"), &FolderContext::default());
    assert!(same_album_consecutive(&tracks[0], &tracks[1]));
    // 碟号不同的同名专辑不该被连播成一轨。
    let mut other_disc = tracks[1].clone();
    other_disc.disc_no = Some(3);
    assert!(!same_album_consecutive(&tracks[0], &other_disc));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn 孤儿歌本被静默跳过() {
    let root = temp_root("orphan");
    fs::write(root.join("Lost.cue"), CUE_TEXT).unwrap();
    let plan = plan_scan(std::slice::from_ref(&root), true);
    assert_eq!(plan.cues.len(), 1, "歌本本身会被收集");
    assert!(plan.audio.is_empty());
    assert!(plan.claimed.is_empty(), "没有音频就不该认领任何文件");
    let tracks = read_cue_tracks(&root.join("Lost.cue"), &FolderContext::default());
    assert!(tracks.is_empty(), "孤儿歌本不产出曲目");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn 补扫时歌本指纹未变则一条都不重读() {
    let root = temp_root("stamp");
    fs::write(root.join("Album.wav"), wav_bytes(8)).unwrap();
    fs::write(root.join("Album.cue"), CUE_TEXT).unwrap();
    let plan = plan_scan(std::slice::from_ref(&root), true);
    let context = ScanContext::default();
    let mut first = Vec::new();
    scan_plan_into_tracks_with(&plan, 8, context, |chunk| first.extend(chunk));
    assert_eq!(first.len(), 3);

    let cached: std::collections::HashMap<_, _> = first
        .iter()
        .map(|track| {
            (
                track.id,
                CachedStamp {
                    audio: track.stamp,
                    cue: track.source.cue_stamp(),
                },
            )
        })
        .collect();
    let context = ScanContext {
        cached: Some(&cached),
        ..ScanContext::default()
    };
    let mut second = Vec::new();
    scan_plan_into_tracks_with(&plan, 8, context, |chunk| second.extend(chunk));
    assert!(second.is_empty(), "音频与歌本都没变，不该重读");

    // 只改歌本：音频指纹不变，`cue_stamp` 变了，必须重读。
    std::thread::sleep(Duration::from_millis(5));
    fs::write(
        root.join("Album.cue"),
        CUE_TEXT.replace("Bad Apple", "Bad Apple (Remix)"),
    )
    .unwrap();
    let mut third = Vec::new();
    scan_plan_into_tracks_with(&plan, 8, context, |chunk| third.extend(chunk));
    assert_eq!(third.len(), 3, "改了歌本要整组刷新");
    assert_eq!(third[0].title, "Bad Apple (Remix)");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn 子轨歌词按歌本加轨号命名并兼容标题命名() {
    let root = temp_root("lyrics");
    fs::write(root.join("Album.wav"), wav_bytes(8)).unwrap();
    fs::write(root.join("Album.cue"), CUE_TEXT).unwrap();
    let tracks = read_cue_tracks(&root.join("Album.cue"), &FolderContext::default());

    let candidates = capstan_core::sidecar_candidates_for_track(&tracks[0]);
    let names: Vec<String> = candidates
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names[0], "Album.01.lrc", "首选「歌本 stem + 轨号」");
    assert!(
        names.iter().any(|name| name == "01 - Bad Apple.lrc"),
        "其次「轨号 - 标题」：{names:?}"
    );
    assert!(
        names.iter().any(|name| name == "Bad Apple.lrc"),
        "最后退回纯标题：{names:?}"
    );
    assert!(
        names.iter().any(|name| name == "Album.lrc"),
        "老库里的整轨歌词仍要能找到：{names:?}"
    );

    // 写到磁盘后能按候选顺序读回，且不会串到别的轨。
    fs::write(root.join("Album.02.lrc"), "[00:01.00]第二轨\n").unwrap();
    let loaded = capstan_core::lyrics::load_for_track(&tracks[1]).expect("应读到第二轨侧文件");
    assert_eq!(loaded.path.file_name().unwrap(), "Album.02.lrc");
    assert!(
        loaded
            .lyrics
            .lines
            .iter()
            .any(|line| line.text.contains("第二轨"))
    );
    assert!(
        capstan_core::lyrics::load_for_track(&tracks[0]).is_none(),
        "第一轨不该读到第二轨的歌词"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn 同名专辑按社团隔离且作用域可分别进入() {
    let mut a = Track::fallback(Path::new("/m/c1/BEST/01.flac"));
    a.album = Some("BEST".to_owned());
    a.album_artist = Some("Alstroemeria Records".to_owned());
    let mut b = Track::fallback(Path::new("/m/c2/BEST/01.flac"));
    b.album = Some("BEST".to_owned());
    b.album_artist = Some("IOSYS".to_owned());

    let groups = group_by_album(&[a.clone(), b.clone()]);
    assert_eq!(groups.len(), 2, "不同社团的同名专辑必须分组隔离");
    assert_eq!(groups[0].display_artist(), "Alstroemeria Records");

    let key = album_scope_key("BEST", Some("IOSYS"));
    assert!(album_scope_matches(&b, &key));
    assert!(!album_scope_matches(&a, &key));
    assert_eq!(split_album_scope(&key), ("BEST", Some("IOSYS")));

    // 没有社团的作用域只比标题，兼容插件来源与旧导航历史。
    assert!(album_scope_matches(&a, "BEST"));
    assert!(album_scope_matches(&b, "BEST"));
}

#[test]
fn 歌本子轨携带外置封面并支持分碟回退上级图包() {
    let root = temp_root("cue-cover");
    let disc1 = root.join("Disc 1");
    let scans = root.join("Scans");
    fs::create_dir_all(&disc1).unwrap();
    fs::create_dir_all(&scans).unwrap();
    fs::write(disc1.join("Album.wav"), wav_bytes(8)).unwrap();
    fs::write(disc1.join("Album.cue"), CUE_TEXT).unwrap();
    fs::write(scans.join("bk01.jpg"), b"fake-jpeg").unwrap();

    let tracks = read_cue_tracks(&disc1.join("Album.cue"), &FolderContext::default());
    assert_eq!(tracks.len(), 3);
    assert!(!tracks[0].has_cover);
    assert!(tracks[0].has_any_cover());
    assert_eq!(
        tracks[0]
            .external_cover
            .as_deref()
            .and_then(Path::file_name)
            .and_then(std::ffi::OsStr::to_str),
        Some("bk01.jpg")
    );

    let groups = group_by_album(&tracks);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].representative, tracks[0].id);

    let _ = fs::remove_dir_all(&root);
}
