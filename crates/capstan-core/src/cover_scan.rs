//! 目录外置封面探测。TLMC 的专辑目录里通常没有内嵌封面，只放一张 `cover.jpg`，
//! 或者把图包放在 `Scans/` / `Booklet/` / `Artwork/` 子目录。
//!
//! 探测结果按「目录 + 目录修改时间」记忆。一次导入里同一目录有十几轨，
//! 每轨都 `read_dir` 一遍纯属浪费；目录里增删文件会改变 mtime，缓存自然失效。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

/// 认得的外置图扩展名。
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp"];

/// 正面图关键字，按优先级排列。
const FRONT_KEYWORDS: &[&str] = &[
    "cover", "folder", "front", "jacket", "album", "albumart", "bk", "bk01", "booklet", "00", "01",
];

/// 明确不是正面图的词。命中这些词的图只在「实在没有别的」时才会被选中。
const EXCLUDE_KEYWORDS: &[&str] = &["back", "disc", "cd", "obi", "tray", "matrix", "log"];

/// 允许浅扫一层的子目录名。
const PACK_DIRS: &[&str] = &["scans", "scan", "artwork", "booklet", "images", "art"];

/// 一次 `read_dir` 得到的目录图清单。按目录缓存，逐轨选择只在内存里比文件名。
#[derive(Clone, Debug, Default)]
struct DirIndex {
    images: Vec<PathBuf>,
    /// 按关键字排出来的正面图。
    front: Option<PathBuf>,
    /// `Scans/` 等图包里挑出来的图。
    pack: Option<PathBuf>,
}

type Memo = HashMap<(PathBuf, Option<u64>), DirIndex>;

fn memo() -> MutexGuard<'static, Memo> {
    static MEMO: OnceLock<Mutex<Memo>> = OnceLock::new();
    MEMO.get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// 目录里的正面图。`audio_stem` 给定时优先取同名图（`Album.tta` → `Album.jpg`）。
#[must_use]
pub fn detect(dir: &Path, audio_stem: Option<&str>) -> Option<PathBuf> {
    match audio_stem {
        Some(stem) => detect_for(dir, &[stem]),
        None => detect_for(dir, &[]),
    }
}

/// 目录里的正面图，支持按优先级尝试多个同名 stem（如音频镜像名与 `.cue` 文件名）。
/// 若当前目录为 `Disc 1` / `CD2` 等分碟子目录且自身无图，向上回退一层到专辑根目录。
#[must_use]
pub fn detect_for(dir: &Path, stems: &[&str]) -> Option<PathBuf> {
    if let Some(hit) = detect_in_dir(dir, stems) {
        return Some(hit);
    }
    let is_disc_dir = dir
        .file_name()
        .is_some_and(|name| crate::filename::part_number(&name.to_string_lossy()).is_some());
    if is_disc_dir && let Some(parent) = dir.parent() {
        return detect_in_dir(parent, &[]);
    }
    None
}

fn detect_in_dir(dir: &Path, stems: &[&str]) -> Option<PathBuf> {
    let key = (dir.to_path_buf(), dir_mtime(dir));
    let index = {
        let mut cache = memo();
        cache.entry(key).or_insert_with(|| build_index(dir)).clone()
    };
    pick(&index, stems)
}

fn pick(index: &DirIndex, stems: &[&str]) -> Option<PathBuf> {
    for stem in stems {
        if let Some(hit) = index.images.iter().find(|path| {
            path.file_stem()
                .is_some_and(|candidate| candidate.to_string_lossy().eq_ignore_ascii_case(stem))
        }) {
            return Some(hit.clone());
        }
    }
    index
        .front
        .clone()
        .or_else(|| first_non_excluded(&index.images))
        // `Scans/` 等图包里的正面图优先于根目录里的背面图/盘面图。
        .or_else(|| index.pack.clone())
        // 目录里只有背面图/盘面图时，聊胜于无。
        .or_else(|| index.images.first().cloned())
}

fn dir_mtime(dir: &Path) -> Option<u64> {
    std::fs::metadata(dir)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_secs())
}

fn build_index(dir: &Path) -> DirIndex {
    let images = list_images(dir);
    let front_image = front(&images);
    let pack = scan_pack_dirs(dir);
    DirIndex {
        images,
        front: front_image,
        pack,
    }
}

/// 在 `Scans/` 这类图包里找正面图。先看文件名关键字，再退回第一张图。
fn scan_pack_dirs(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in entries.filter_map(std::result::Result::ok) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let named = path
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if PACK_DIRS.iter().any(|known| named == *known) {
            dirs.push(path);
        }
    }
    // 名字越靠前优先级越高（按 `PACK_DIRS` 顺序，`scans` 先于 `images`）。
    dirs.sort_by_key(|path| {
        let lower = path
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        PACK_DIRS
            .iter()
            .position(|known| *known == lower)
            .unwrap_or(PACK_DIRS.len())
    });
    for candidate in dirs {
        let images = list_images(&candidate);
        if let Some(hit) = front(&images)
            .or_else(|| first_non_excluded(&images))
            .or_else(|| images.first().cloned())
        {
            return Some(hit);
        }
    }
    None
}

fn list_images(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut images: Vec<PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_image(path))
        .collect();
    images.sort();
    images
}

fn is_image(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                IMAGE_EXTENSIONS
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(ext))
            })
}

/// 按关键字优先级挑正面图。关键字是「包含」判定。`bk01.jpg` 命中 `bk`，
/// `AlbumArtSmall.jpg` 命中 `albumart`。先跳过带排除词的文件（如 `back_cover.jpg`），
/// 防止背面图借着 `cover` 关键字压过真正的正面图。
fn front(images: &[PathBuf]) -> Option<PathBuf> {
    for keyword in FRONT_KEYWORDS {
        if let Some(hit) = images.iter().find(|path| {
            let not_excluded = !path
                .file_name()
                .is_some_and(|name| excluded(&name.to_string_lossy()));
            not_excluded
                && path
                    .file_stem()
                    .is_some_and(|stem| stem.to_string_lossy().to_lowercase().contains(keyword))
        }) {
            return Some(hit.clone());
        }
    }
    None
}

fn first_non_excluded(images: &[PathBuf]) -> Option<PathBuf> {
    images
        .iter()
        .find(|path| {
            !path
                .file_name()
                .is_some_and(|name| excluded(&name.to_string_lossy()))
        })
        .cloned()
}

fn excluded(name: &str) -> bool {
    let lower = name.to_lowercase();
    EXCLUDE_KEYWORDS
        .iter()
        .any(|keyword| lower.contains(keyword))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("capstan-cover-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    #[test]
    fn 同名图优先于cover关键字() {
        let dir = temp_dir("stem");
        std::fs::write(dir.join("cover.jpg"), b"a").unwrap();
        std::fs::write(dir.join("Album.jpg"), b"b").unwrap();
        let hit = detect(&dir, Some("Album")).expect("应当有封面");
        assert_eq!(hit.file_name().unwrap(), "Album.jpg");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn 正面关键字优先且排除背面图() {
        let dir = temp_dir("front");
        std::fs::write(dir.join("back.jpg"), b"a").unwrap();
        std::fs::write(dir.join("bk01.png"), b"b").unwrap();
        let hit = detect(&dir, None).expect("应当有封面");
        assert_eq!(hit.file_name().unwrap(), "bk01.png");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn 只有背面图时退回第一张() {
        let dir = temp_dir("back");
        std::fs::write(dir.join("back.jpg"), b"a").unwrap();
        let hit = detect(&dir, None).expect("应当有封面");
        assert_eq!(hit.file_name().unwrap(), "back.jpg");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn 向后一层扫scans图包() {
        let dir = temp_dir("pack");
        let scans = dir.join("Scans");
        std::fs::create_dir_all(&scans).unwrap();
        std::fs::write(scans.join("bk01.jpg"), b"a").unwrap();
        let hit = detect(&dir, None).expect("应当扫到 Scans");
        assert_eq!(hit.file_name().unwrap(), "bk01.jpg");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn 没有图时返回none() {
        let dir = temp_dir("empty");
        std::fs::write(dir.join("Album.tta"), b"x").unwrap();
        assert!(detect(&dir, Some("Album")).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn back_cover不压过front与scans图包() {
        let dir = temp_dir("back-cover");
        std::fs::write(dir.join("back_cover.jpg"), b"a").unwrap();
        std::fs::write(dir.join("front.jpg"), b"b").unwrap();
        let hit = detect(&dir, None).expect("应当选中 front.jpg");
        assert_eq!(hit.file_name().unwrap(), "front.jpg");
        std::fs::remove_dir_all(&dir).ok();

        let dir2 = temp_dir("back-vs-scans");
        let scans = dir2.join("Scans");
        std::fs::create_dir_all(&scans).unwrap();
        std::fs::write(dir2.join("back_cover.jpg"), b"a").unwrap();
        std::fs::write(scans.join("bk01.jpg"), b"b").unwrap();
        let hit2 = detect(&dir2, None).expect("应当优先选 Scans/bk01.jpg");
        assert_eq!(hit2.file_name().unwrap(), "bk01.jpg");
        std::fs::remove_dir_all(&dir2).ok();
    }

    #[test]
    fn 分碟子目录无图时向上回退到专辑根目录() {
        let root = temp_dir("multidisc");
        let disc1 = root.join("Disc 1");
        std::fs::create_dir_all(&disc1).unwrap();
        std::fs::write(root.join("cover.jpg"), b"a").unwrap();
        let hit = detect(&disc1, Some("Disc1")).expect("应当回退到上级 cover.jpg");
        assert_eq!(hit.file_name().unwrap(), "cover.jpg");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn 多stem按优先级匹配cue同名图() {
        let dir = temp_dir("multi-stem");
        std::fs::write(dir.join("cover.jpg"), b"a").unwrap();
        std::fs::write(dir.join("Album.jpg"), b"b").unwrap();
        let hit = detect_for(&dir, &["CDImage", "Album"]).expect("应当匹配到 Album.jpg");
        assert_eq!(hit.file_name().unwrap(), "Album.jpg");
        std::fs::remove_dir_all(&dir).ok();
    }
}
