//! 缓存根目录。默认与数据目录同处；用户可以在设置里改到任意目录，
//! 改动时把已有的封面缩略图与流媒体缓存整体迁移到新位置。

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, PoisonError, RwLock};

use super::data_dir;

/// 封面缩略图二级缓存的子目录名。
pub const COVER_SUBDIR: &str = "cover-cache";
/// 远程流媒体落盘缓存的子目录名。
pub const STREAM_SUBDIR: &str = "stream-cache";
/// 迁移时搬走的子目录。曲库、设置与日志都不在其中，换位置不会动它们。
const CACHE_SUBDIRS: [&str; 2] = [COVER_SUBDIR, STREAM_SUBDIR];

static ROOT: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();

fn slot() -> &'static RwLock<Option<PathBuf>> {
    ROOT.get_or_init(|| RwLock::new(None))
}

/// 记住用户选的缓存根目录；`None` 表示回到数据目录。
pub fn set_root(dir: Option<PathBuf>) {
    *slot().write().unwrap_or_else(PoisonError::into_inner) = dir;
}

/// 当前生效的缓存根目录。用户没选过就是数据目录。
pub fn root() -> Option<PathBuf> {
    slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .or_else(data_dir)
}

/// 封面缩略图缓存目录。
pub fn cover_dir() -> Option<PathBuf> {
    root().map(|dir| dir.join(COVER_SUBDIR))
}

/// 流媒体缓存目录。
pub fn stream_dir() -> Option<PathBuf> {
    root().map(|dir| dir.join(STREAM_SUBDIR))
}

/// 一次迁移移动了多少条目。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Migration {
    pub files: u64,
    pub bytes: u64,
}

/// 主动清理缓存的作用范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheScope {
    /// 同时清理封面与流媒体磁盘缓存。
    All,
    /// 仅清理封面缩略图与原图缓存。
    Covers,
    /// 仅清理远程流媒体音频缓存。
    Streams,
}

impl CacheScope {
    #[must_use]
    pub const fn includes_covers(self) -> bool {
        matches!(self, Self::All | Self::Covers)
    }

    #[must_use]
    pub const fn includes_streams(self) -> bool {
        matches!(self, Self::All | Self::Streams)
    }
}

/// 缓存根目录下的磁盘占用快照。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheUsage {
    pub cover_files: u64,
    pub cover_bytes: u64,
    pub stream_files: u64,
    pub stream_bytes: u64,
}

impl CacheUsage {
    #[must_use]
    pub const fn total_files(self) -> u64 {
        self.cover_files.saturating_add(self.stream_files)
    }

    #[must_use]
    pub const fn total_bytes(self) -> u64 {
        self.cover_bytes.saturating_add(self.stream_bytes)
    }
}

/// 一次主动清理的结果摘要。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClearReport {
    pub removed_files: u64,
    pub freed_bytes: u64,
    /// 因被播放或解码句柄占用而跳过的文件数。
    pub skipped_files: u64,
}

/// 统计缓存根目录下封面与流媒体子目录的文件数与字节数。
#[must_use]
pub fn usage(root: &Path) -> CacheUsage {
    let (cover_files, cover_bytes) = measure(&root.join(COVER_SUBDIR));
    let (stream_files, stream_bytes) = measure(&root.join(STREAM_SUBDIR));
    CacheUsage {
        cover_files,
        cover_bytes,
        stream_files,
        stream_bytes,
    }
}

/// 清空指定范围的磁盘缓存文件，保留顶层缓存子目录；被占用无法删除的文件跳过计数而不中断。
#[must_use]
pub fn clear(root: &Path, scope: CacheScope) -> ClearReport {
    let mut report = ClearReport::default();
    let subdirs: &[&str] = match scope {
        CacheScope::All => &CACHE_SUBDIRS,
        CacheScope::Covers => &[COVER_SUBDIR],
        CacheScope::Streams => &[STREAM_SUBDIR],
    };
    for name in subdirs {
        let dir = root.join(name);
        if dir.is_dir() {
            clear_dir_contents(&dir, &mut report);
        }
    }
    report
}

fn clear_dir_contents(dir: &Path, report: &mut ClearReport) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            clear_dir_contents(&path, report);
            let _ = fs::remove_dir(&path);
            continue;
        }
        let size = entry.metadata().map_or(0, |meta| meta.len());
        match fs::remove_file(&path) {
            Ok(()) => {
                report.removed_files = report.removed_files.saturating_add(1);
                report.freed_bytes = report.freed_bytes.saturating_add(size);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {
                report.skipped_files = report.skipped_files.saturating_add(1);
            }
        }
    }
}

/// 把 `from` 下的缓存整体迁移到 `to`。同卷走 `rename`；跨卷或目标已存在时逐个文件
/// 「先复制、核对大小、再删源」，中途失败时源文件都还在，重跑一次即可继续迁移。
pub fn migrate(from: &Path, to: &Path) -> io::Result<Migration> {
    let mut report = Migration::default();
    // `from == to` 只比较字面量，Windows 盘符大小写、尾部分隔符或符号链接指向同一
    // 目录时，会把 `index.log` 追加到自身，再删光所有缓存。
    let from_c = match fs::canonicalize(from) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error),
    };
    // 目标目录可能还不存在。必须在创建任何目录之前完成父子校验，否则拒绝迁移到
    // 子目录时会在旧缓存目录下留下刚建好的空目录。
    let to_c = canonicalize_existing_ancestor(to)?;
    let from_key = path_key(&from_c);
    let to_key = path_key(&to_c);
    if from_key == to_key {
        return Ok(report);
    }
    if is_within(&to_key, &from_key) || is_within(&from_key, &to_key) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "缓存源目录与目标目录不能互为父子目录",
        ));
    }
    fs::create_dir_all(to)?;
    for name in CACHE_SUBDIRS {
        let src = from.join(name);
        if !src.is_dir() {
            continue;
        }
        let dst = to.join(name);
        if !dst.exists() {
            let (files, bytes) = measure(&src);
            if fs::rename(&src, &dst).is_ok() {
                report.files += files;
                report.bytes += bytes;
                continue;
            }
        }
        fs::create_dir_all(&dst)?;
        move_files(&src, &dst, &mut report)?;
        // 只回收已经搬空的目录，迁移过程中可能还有新缓存写进源目录，
        // `remove_dir_all` 会把它们一并误删。
        remove_empty_dirs(&src);
    }
    Ok(report)
}

/// 词法折叠 `.` 与 `..`，不要求路径存在。Unix 上 `std::path::absolute` 不会折叠
/// 尚未创建路径里的 `..`，直接拿来做父子判断会被这类写法绕过。
fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match normalized.components().next_back() {
                Some(Component::Normal(_)) => {
                    normalized.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                // 相对路径开头的 `..` 无法回退，保留原样。
                _ => normalized.push(component.as_os_str()),
            },
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// 递归删除已经搬空的子目录；非空目录（并发新写入、删不掉的残留）原样保留。
fn remove_empty_dirs(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_empty_dirs(&entry.path());
        }
    }
    let _ = fs::remove_dir(dir);
}

/// 规范化目标路径，允许它尚不存在。先词法折叠 `.`/`..`，再对最近的已存在祖先做
/// `canonicalize`，最后把还没创建的组件拼回去。这样在 `create_dir_all` 之前就能按
/// 真实路径判断父子关系，而不会被未创建路径里的 `..` 绕过。
fn canonicalize_existing_ancestor(path: &Path) -> io::Result<PathBuf> {
    let mut missing = Vec::new();
    let mut cursor = lexical_normalize(&std::path::absolute(path)?);
    loop {
        match fs::canonicalize(&cursor) {
            Ok(mut resolved) => {
                for part in missing.iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (Some(name), Some(parent)) = (cursor.file_name(), cursor.parent()) else {
                    return Err(error);
                };
                missing.push(name.to_owned());
                cursor = parent.to_owned();
            }
            Err(error) => return Err(error),
        }
    }
}

fn measure(dir: &Path) -> (u64, u64) {
    let mut files = 0u64;
    let mut bytes = 0u64;
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        // 用 `file_type` 而不是 `metadata`，后者会跟随符号链接，环会无限递归。
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            let (sub_files, sub_bytes) = measure(&entry.path());
            files += sub_files;
            bytes += sub_bytes;
        } else if kind.is_file() {
            let size = entry.metadata().map_or(0, |meta| meta.len());
            files += 1;
            bytes += size;
        }
    }
    (files, bytes)
}

/// 规范化后的路径键在 Windows 上对大小写与 `/`、`\` 都不敏感。
fn path_key(path: &Path) -> String {
    let mut text = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        text = text.replace('/', "\\").to_ascii_lowercase();
    }
    // 根目录（`/`、`C:\`、`\\?\D:\`）统一去掉尾部分隔符。之前直接拼
    // `format!("{key}{separator()}")`，遇到 `\\?\D:\` 会拼出双分隔符，
    // 而且非 Windows 上 key 是反斜杠、separator() 是斜杠，父子判断永远为假。
    while text.len() > 1 && text.ends_with(std::path::MAIN_SEPARATOR) {
        text.pop();
    }
    text
}

/// `path` 是否位于 `base` 之下（相等不算）。按分隔符边界比较，
/// 避免 `cache` 与 `cache2` 这种同前缀兄弟目录被误判为父子。
fn is_within(path: &str, base: &str) -> bool {
    if base == path {
        return false;
    }
    let separator = std::path::MAIN_SEPARATOR;
    if base.ends_with(separator) {
        // 归一后只剩 Unix 根目录 `/` 会保留尾分隔符。
        return path.starts_with(base);
    }
    path.len() > base.len()
        && path.starts_with(base)
        && path.as_bytes().get(base.len()) == Some(&(separator as u8))
}

fn move_files(src: &Path, dst: &Path, report: &mut Migration) -> io::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&target)?;
            move_files(&path, &target, report)?;
            continue;
        }
        // 写了一半的临时文件没有价值，搬过去只会被当成坏缓存。
        if path.extension().is_some_and(|ext| ext == "tmp") {
            let _ = fs::remove_file(&path);
            continue;
        }
        let size = entry.metadata()?.len();
        if target.exists() {
            // 缓存键是内容哈希，同名即同内容；索引日志是追加写的，两份都要留下。
            if entry.file_name() == "index.log" {
                let text = fs::read(&path)?;
                let mut file = fs::OpenOptions::new().append(true).open(&target)?;
                file.write_all(&text)?;
            }
            // 源文件可能仍被播放中的流握着，删不掉就留着，不为它中断整次迁移。
            let _ = fs::remove_file(&path);
            continue;
        }
        fs::copy(&path, &target)?;
        if fs::metadata(&target)?.len() != size {
            let _ = fs::remove_file(&target);
            return Err(io::Error::other(format!("{} 复制不完整", path.display())));
        }
        let _ = fs::remove_file(&path);
        report.files += 1;
        report.bytes += size;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        COVER_SUBDIR, STREAM_SUBDIR, lexical_normalize, measure, migrate, move_files,
        remove_empty_dirs, root, set_root,
    };
    use std::path::{Path, PathBuf};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("capstan-cache-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn migration_moves_both_cache_dirs_and_empties_the_source() {
        let from = temp_dir("migrate-from");
        let to = temp_dir("migrate-to");
        write(&from.join(COVER_SUBDIR).join("a.thumb"), "thumb");
        write(&from.join(STREAM_SUBDIR).join("b.media"), "media");

        let report = migrate(&from, &to).expect("迁移不该失败");

        assert_eq!(report.files, 2);
        assert_eq!(report.bytes, 10);
        assert!(to.join(COVER_SUBDIR).join("a.thumb").is_file());
        assert!(to.join(STREAM_SUBDIR).join("b.media").is_file());
        assert!(!from.join(COVER_SUBDIR).exists(), "搬空后源目录应被收走");
        std::fs::remove_dir_all(&from).unwrap();
        std::fs::remove_dir_all(&to).unwrap();
    }

    #[test]
    fn migration_into_the_same_dir_is_a_no_op() {
        let dir = temp_dir("migrate-same");
        write(&dir.join(COVER_SUBDIR).join("a.thumb"), "thumb");

        let report = migrate(&dir, &dir).expect("同目录迁移不该失败");

        assert_eq!(report.files, 0);
        assert!(dir.join(COVER_SUBDIR).join("a.thumb").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn migration_into_a_child_directory_is_rejected() {
        let from = temp_dir("migrate-child");
        let to = from.join("nested");
        std::fs::create_dir_all(&to).unwrap();

        let error = migrate(&from, &to).expect_err("迁移到子目录必须被拒绝");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        std::fs::remove_dir_all(&from).unwrap();
    }

    #[test]
    fn rejecting_a_missing_child_target_leaves_no_empty_directory() {
        let from = temp_dir("migrate-missing-child");
        let to = from.join("nested");

        let error = migrate(&from, &to).expect_err("迁移到不存在的子目录也必须被拒绝");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!to.exists(), "被拒绝的迁移不能在源目录下留下空文件夹");
        std::fs::remove_dir_all(&from).unwrap();
    }

    /// 未创建路径里的 `..` 必须在比较前折叠，否则可以绕道兄弟目录名进到子目录。
    #[test]
    fn a_child_target_hidden_behind_dotdot_is_rejected() {
        let root_dir = temp_dir("migrate-dotdot");
        let from = root_dir.join("cache");
        std::fs::create_dir_all(&from).unwrap();
        write(&from.join(COVER_SUBDIR).join("a.thumb"), "thumb");
        // `cache-missing` 不存在时 `std::path::absolute` 不会折叠 `..`。
        let to = root_dir
            .join("cache-missing")
            .join("..")
            .join("cache")
            .join("nested");

        let error = migrate(&from, &to).expect_err("绕道 `..` 进入子目录必须被拒绝");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(
            !from.join("nested").exists(),
            "被拒绝的迁移不能创建任何目录"
        );
        std::fs::remove_dir_all(&root_dir).unwrap();
    }

    #[test]
    fn lexical_normalization_folds_dot_and_dotdot() {
        let separator = std::path::MAIN_SEPARATOR;
        let raw = PathBuf::from(format!(
            "a{separator}missing{separator}..{separator}b{separator}.{separator}c"
        ));
        assert_eq!(
            lexical_normalize(&raw),
            PathBuf::from(format!("a{separator}b{separator}c")),
            "`.` 与 `..` 必须在路径比较前折叠"
        );
        assert_eq!(
            lexical_normalize(Path::new("..")),
            PathBuf::from(".."),
            "相对路径开头的 `..` 不能丢"
        );
    }

    /// 迁移结束只回收空目录。并发写入源目录的新文件不能被整体删除。
    #[test]
    fn cleanup_only_removes_directories_that_are_already_empty() {
        let dir = temp_dir("cleanup-dirs");
        std::fs::create_dir_all(dir.join("nested").join("deeper")).unwrap();
        write(&dir.join("late.thumb"), "late");

        remove_empty_dirs(&dir);
        assert!(dir.join("late.thumb").is_file(), "并发新写入的文件不能被删");
        assert!(dir.is_dir(), "非空目录必须原样保留");

        std::fs::remove_file(dir.join("late.thumb")).unwrap();
        remove_empty_dirs(&dir);
        assert!(!dir.exists(), "搬空后的目录才允许收走");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_keys_trim_trailing_separators_and_compare_by_component() {
        let separator = std::path::MAIN_SEPARATOR;
        let base = format!("home{separator}u{separator}cache");
        let child = format!("{base}{separator}sub");

        assert_eq!(
            super::path_key(Path::new(&format!("{base}{separator}"))),
            base,
            "尾部分隔符应被去掉，否则父子判定会拼出双分隔符"
        );
        assert!(super::is_within(&child, &base));
        assert!(!super::is_within(&base, &child), "父目录不在子目录之下");
        assert!(!super::is_within(&base, &base), "同一目录不算父子");
        assert!(
            !super::is_within(&format!("{base}2"), &base),
            "同前缀的兄弟目录不能误判为子目录"
        );
    }

    /// 目标已有同名文件时保留目标；`index.log` 是追加写的，两份内容都要留下。
    #[test]
    fn existing_targets_are_kept_and_index_logs_are_appended() {
        let from = temp_dir("merge-from");
        let to = temp_dir("merge-to");
        write(&from.join(COVER_SUBDIR).join("a.thumb"), "old");
        write(&from.join(COVER_SUBDIR).join("index.log"), "from\n");
        write(&to.join(COVER_SUBDIR).join("a.thumb"), "new");
        write(&to.join(COVER_SUBDIR).join("index.log"), "to\n");

        let report = migrate(&from, &to).expect("合并迁移不该失败");

        assert_eq!(report.files, 0, "同名文件不该算作搬走");
        assert_eq!(
            std::fs::read_to_string(to.join(COVER_SUBDIR).join("a.thumb")).unwrap(),
            "new",
            "目标已有的缓存优先"
        );
        assert_eq!(
            std::fs::read_to_string(to.join(COVER_SUBDIR).join("index.log")).unwrap(),
            "to\nfrom\n",
            "索引日志要合并而不是覆盖"
        );
        std::fs::remove_dir_all(&from).unwrap();
        std::fs::remove_dir_all(&to).unwrap();
    }

    #[test]
    fn half_written_temp_files_are_dropped_instead_of_moved() {
        let from = temp_dir("tmp-from");
        let to = temp_dir("tmp-to");
        write(&from.join(STREAM_SUBDIR).join(".x.1.2.tmp"), "partial");
        write(&from.join(STREAM_SUBDIR).join("x.media"), "whole");
        std::fs::create_dir_all(to.join(STREAM_SUBDIR)).unwrap();

        let mut report = super::Migration::default();
        move_files(
            &from.join(STREAM_SUBDIR),
            &to.join(STREAM_SUBDIR),
            &mut report,
        )
        .expect("逐文件迁移不该失败");

        assert_eq!(report.files, 1);
        assert!(to.join(STREAM_SUBDIR).join("x.media").is_file());
        assert!(!to.join(STREAM_SUBDIR).join(".x.1.2.tmp").exists());
        std::fs::remove_dir_all(&from).unwrap();
        std::fs::remove_dir_all(&to).unwrap();
    }

    #[test]
    fn measure_counts_nested_files() {
        let dir = temp_dir("measure");
        write(&dir.join("a.thumb"), "12345");
        write(&dir.join("nested").join("b.thumb"), "123");

        assert_eq!(measure(&dir), (2, 8));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 全局根目录只有一个槽位，单独一条用例覆盖，避免与其它用例并行时互相干扰。
    #[test]
    fn root_follows_the_override_and_falls_back_to_the_data_dir() {
        let chosen = temp_dir("root-override");
        set_root(Some(chosen.clone()));
        assert_eq!(root(), Some(chosen.clone()));
        assert_eq!(super::cover_dir(), Some(chosen.join(COVER_SUBDIR)));
        assert_eq!(super::stream_dir(), Some(chosen.join(STREAM_SUBDIR)));

        set_root(None);
        assert_eq!(root(), super::data_dir());
        std::fs::remove_dir_all(&chosen).unwrap();
    }

    #[test]
    fn usage_and_scoped_clear_handle_cover_and_stream_dirs_independently() {
        let dir = temp_dir("clear-scope");
        write(&dir.join(COVER_SUBDIR).join("a.thumb"), "12345");
        write(&dir.join(COVER_SUBDIR).join("a.src"), "123");
        write(&dir.join(STREAM_SUBDIR).join("b.media"), "1234567890");
        write(&dir.join("settings.json"), "keep");

        let before = super::usage(&dir);
        assert_eq!(before.cover_files, 2);
        assert_eq!(before.cover_bytes, 8);
        assert_eq!(before.stream_files, 1);
        assert_eq!(before.stream_bytes, 10);
        assert_eq!(before.total_files(), 3);
        assert_eq!(before.total_bytes(), 18);

        let cover_report = super::clear(&dir, super::CacheScope::Covers);
        assert_eq!(cover_report.removed_files, 2);
        assert_eq!(cover_report.freed_bytes, 8);
        assert_eq!(cover_report.skipped_files, 0);
        assert!(
            dir.join(COVER_SUBDIR).is_dir(),
            "清理后应保留顶层缓存子目录"
        );
        assert!(
            dir.join(STREAM_SUBDIR).join("b.media").is_file(),
            "仅清封面不应影响流媒体缓存"
        );
        assert!(
            dir.join("settings.json").is_file(),
            "清理缓存不得触碰根目录下的用户数据文件"
        );

        write(&dir.join(COVER_SUBDIR).join("c.thumb"), "xy");
        let stream_report = super::clear(&dir, super::CacheScope::Streams);
        assert_eq!(stream_report.removed_files, 1);
        assert_eq!(stream_report.freed_bytes, 10);
        assert!(
            dir.join(COVER_SUBDIR).join("c.thumb").is_file(),
            "仅清流媒体不应影响封面缓存"
        );

        let all_report = super::clear(&dir, super::CacheScope::All);
        assert_eq!(all_report.removed_files, 1);
        assert_eq!(all_report.freed_bytes, 2);
        assert_eq!(super::usage(&dir), super::CacheUsage::default());
        assert!(dir.join("settings.json").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
