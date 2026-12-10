use crate::LyricsError;
use crate::document::LyricDocument;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// 覆盖已有侧文件时，旧文件怎么处理。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplaceMode {
    /// 旧文件改名成 `<名字>.capstan-backup` 留着，写坏了还能拿回来。
    #[default]
    Backup,
    /// 直接删掉旧文件再写入。用户在确认框里明确选过才走这条路，
    /// 因为它不可回退，旧内容就此消失。
    Overwrite,
}

/// Transactionally replace all sidecars for an audio file with one canonical `.ass` or `.lrc`.
pub fn write_sidecar(audio: &Path, document: &LyricDocument) -> Result<PathBuf, LyricsError> {
    write_sidecar_with(audio, document, ReplaceMode::Backup)
}

/// 同 [`write_sidecar`]，由调用方决定覆盖旧侧文件时是否留备份。
pub fn write_sidecar_with(
    audio: &Path,
    document: &LyricDocument,
    mode: ReplaceMode,
) -> Result<PathBuf, LyricsError> {
    if !audio.is_file() {
        return Err(write_error("audio file does not exist"));
    }
    let stem = audio
        .file_stem()
        .ok_or_else(|| write_error("audio file has no stem"))?
        .to_string_lossy()
        .into_owned();
    let existing = existing_sidecars(audio)?;
    write_at(audio, &stem, document, &existing, mode)
}

/// 为曲目写侧文件。CUE 子轨写成 `<歌本 stem>.<NN>.ass/.lrc`，
/// 避免同一镜像的十几轨共用 `Album.lrc` 而互相覆盖。
pub fn write_sidecar_for_track(
    track: &capstan_core::Track,
    document: &LyricDocument,
) -> Result<PathBuf, LyricsError> {
    write_sidecar_for_track_with(track, document, ReplaceMode::Backup)
}

/// 同 [`write_sidecar_for_track`]，可指定旧侧文件处理方式。
pub fn write_sidecar_for_track_with(
    track: &capstan_core::Track,
    document: &LyricDocument,
    mode: ReplaceMode,
) -> Result<PathBuf, LyricsError> {
    if !track.path.is_file() {
        return Err(write_error("audio file does not exist"));
    }
    let base = match (track.is_cue(), track.track_no) {
        (true, Some(no)) => {
            let anchor = track.cue_path().unwrap_or(&track.path);
            let stem = anchor
                .file_stem()
                .ok_or_else(|| write_error("cue file has no stem"))?
                .to_string_lossy()
                .into_owned();
            format!("{stem}.{no:02}")
        }
        _ => track
            .path
            .file_stem()
            .ok_or_else(|| write_error("audio file has no stem"))?
            .to_string_lossy()
            .into_owned(),
    };
    let existing = existing_sidecars_of(capstan_core::lyrics::sidecar_candidates_for_track(track))?;
    write_at(&track.path, &base, document, &existing, mode)
}

/// 公共写入流程。按 `base` 决定目标名，`existing` 是要被顶掉的旧侧文件。
fn write_at(
    audio: &Path,
    base: &str,
    document: &LyricDocument,
    existing: &[PathBuf],
    mode: ReplaceMode,
) -> Result<PathBuf, LyricsError> {
    let directory = audio.parent().unwrap_or_else(|| Path::new("."));
    let use_ass = document.has_word_timing || document.has_translation || document.has_romaji;
    let extension = if use_ass { "ass" } else { "lrc" };
    let target = directory.join(format!("{base}.{extension}"));
    let body = if use_ass {
        &document.ass_preview
    } else {
        &document.lrc_preview
    };
    validate_body(body)?;

    let temporary = create_temporary(directory, body)?;
    replace_sidecars(&temporary, &target, existing, mode, &|old| {
        allocate_backup(old)
    })?;
    Ok(target)
}

fn replace_sidecars(
    temporary: &Path,
    target: &Path,
    existing: &[PathBuf],
    mode: ReplaceMode,
    allocate: &dyn Fn(&Path) -> Result<PathBuf, LyricsError>,
) -> Result<(), LyricsError> {
    replace_sidecars_with_rename(temporary, target, existing, mode, allocate, &|from, to| {
        std::fs::rename(from, to)
    })
}

fn replace_sidecars_with_rename(
    temporary: &Path,
    target: &Path,
    existing: &[PathBuf],
    mode: ReplaceMode,
    allocate: &dyn Fn(&Path) -> Result<PathBuf, LyricsError>,
    rename: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), LyricsError> {
    if mode == ReplaceMode::Overwrite {
        return overwrite_sidecars(temporary, target, existing, allocate, rename);
    }
    let backups = match existing
        .iter()
        .map(|old| allocate(old).map(|backup| (old.clone(), backup)))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(backups) => backups,
        Err(error) => {
            let _ = std::fs::remove_file(temporary);
            return Err(error);
        }
    };
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (old, backup) in backups {
        if let Err(error) = rename(&old, &backup) {
            let rollback = restore(&moved);
            let _ = std::fs::remove_file(temporary);
            return Err(write_error(format!(
                "could not back up {}: {error}{rollback}",
                old.display()
            )));
        }
        moved.push((old, backup));
    }

    if let Err(error) = rename(temporary, target) {
        let rollback = restore(&moved);
        let _ = std::fs::remove_file(temporary);
        return Err(write_error(format!(
            "could not install {}: {error}{rollback}",
            target.display()
        )));
    }
    Ok(())
}

/// 不留备份的替换，旧侧文件先改名到临时备份，新文件就位成功后再删备份；
/// 任何一步失败都能把旧文件恢复回来，不会出现「旧的删了、新的没装上」的双丢。
fn overwrite_sidecars(
    temporary: &Path,
    target: &Path,
    existing: &[PathBuf],
    allocate: &dyn Fn(&Path) -> Result<PathBuf, LyricsError>,
    rename: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), LyricsError> {
    let backups = match existing
        .iter()
        .map(|old| allocate(old).map(|backup| (old.clone(), backup)))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(backups) => backups,
        Err(error) => {
            let _ = std::fs::remove_file(temporary);
            return Err(error);
        }
    };
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (old, backup) in backups {
        if let Err(error) = rename(&old, &backup) {
            let rollback = restore(&moved);
            let _ = std::fs::remove_file(temporary);
            return Err(write_error(format!(
                "could not back up {}: {error}{rollback}",
                old.display()
            )));
        }
        moved.push((old, backup));
    }
    // `existing_sidecars` 可能漏掉目标本身，这里补一次，避免 Windows 上 rename 因目标存在而失败。
    if target.exists() && !moved.iter().any(|(old, _)| old == target) {
        match allocate(target) {
            Ok(backup) => match rename(target, &backup) {
                Ok(()) => moved.push((target.to_path_buf(), backup)),
                Err(error) => {
                    let rollback = restore(&moved);
                    let _ = std::fs::remove_file(temporary);
                    return Err(write_error(format!(
                        "could not back up {}: {error}{rollback}",
                        target.display()
                    )));
                }
            },
            Err(error) => {
                let rollback = restore(&moved);
                let _ = std::fs::remove_file(temporary);
                return Err(write_error(format!(
                    "could not allocate backup for {}: {error}{rollback}",
                    target.display()
                )));
            }
        }
    }
    if let Err(error) = rename(temporary, target) {
        let rollback = restore(&moved);
        let _ = std::fs::remove_file(temporary);
        return Err(write_error(format!(
            "could not install {}: {error}{rollback}",
            target.display()
        )));
    }
    // 新文件已就位，备份不再需要。
    for (_, backup) in moved {
        let _ = std::fs::remove_file(backup);
    }
    Ok(())
}

/// 回读校验，写出去的内容必须还能被读回来。逐字区间允许零时长，QQ 把 `(`、`”`、
/// `・` 这类不发声的符号标成 `(t,0)`，导出为 `{\kf0}`，读回来正好是起点等于终点
/// 的字；要求严格正时长会把整份歌词判成坏时间轴。
fn validate_body(body: &str) -> Result<(), LyricsError> {
    let parsed = capstan_core::lyrics::parse_document(body);
    if parsed.lines.is_empty() {
        return Err(invalid_document("generated lyrics document is empty"));
    }
    let valid = parsed.lines.iter().all(|line| {
        !line.text.trim().is_empty()
            && line.end >= line.start
            && line.words.iter().all(|word| {
                !word.text.is_empty()
                    && word.start >= line.start
                    && word.end <= line.end
                    && word.end >= word.start
            })
    }) && parsed
        .lines
        .windows(2)
        // 允许同一时刻起两行，对唱轨、双语行和 10ms 精度截断都会产生相等的时间戳，
        // 严格要求递增会把整份歌词判成坏时间轴而拒绝落盘。
        .all(|pair| pair[0].start <= pair[1].start);
    valid
        .then_some(())
        .ok_or_else(|| invalid_document("generated lyrics timeline is invalid"))
}

fn existing_sidecars(audio: &Path) -> Result<Vec<PathBuf>, LyricsError> {
    existing_sidecars_of(capstan_core::lyrics::sidecar_candidates(audio))
}

/// 按候选清单收集真实存在的旧侧文件。
///
/// 必须按规范化后的真实路径去重。`song.lrc` 与 `song.LRC` 在 Windows 上指向同一个文件，
/// 不去重会在备份阶段对同一份文件改名两次，第二次报「找不到文件」。
fn existing_sidecars_of(
    candidates: impl IntoIterator<Item = PathBuf>,
) -> Result<Vec<PathBuf>, LyricsError> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        let identity = std::fs::canonicalize(&candidate).map_err(|error| {
            write_error(format!("cannot inspect {}: {error}", candidate.display()))
        })?;
        if seen.insert(identity.clone()) {
            // 用规范化路径。大小写与实际文件名一致，后续 rename 才不会失败。
            out.push(identity);
        }
    }
    Ok(out)
}

fn create_temporary(directory: &Path, body: &str) -> Result<PathBuf, LyricsError> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| write_error(format!("system clock error: {error}")))?
        .as_nanos();
    for attempt in 0..100 {
        let path = directory.join(format!(
            ".capstan-lyrics-{}-{nonce}-{attempt}.tmp",
            std::process::id()
        ));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(write_error(format!(
                    "cannot create {}: {error}",
                    path.display()
                )));
            }
        };
        if let Err(error) = file
            .write_all(body.as_bytes())
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all())
        {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(write_error(format!(
                "cannot sync {}: {error}",
                path.display()
            )));
        }
        drop(file);
        return Ok(path);
    }
    Err(write_error("could not allocate a unique temporary file"))
}

fn allocate_backup(old: &Path) -> Result<PathBuf, LyricsError> {
    let directory = old.parent().unwrap_or_else(|| Path::new("."));
    let name = old
        .file_name()
        .ok_or_else(|| write_error("sidecar has no file name"))?
        .to_os_string();
    for index in 0..10_000 {
        let mut backup_name = name.clone();
        if index == 0 {
            backup_name.push(".capstan-backup");
        } else {
            backup_name.push(format!(".{index}.capstan-backup"));
        }
        let backup = directory.join(backup_name);
        if std::fs::symlink_metadata(&backup).is_err() {
            return Ok(backup);
        }
    }
    Err(write_error(format!(
        "could not allocate a backup for {}",
        old.display()
    )))
}

fn restore(moved: &[(PathBuf, PathBuf)]) -> String {
    let mut failures = Vec::new();
    for (old, backup) in moved.iter().rev() {
        if let Err(error) = std::fs::rename(backup, old) {
            failures.push(format!("{}: {error}", old.display()));
        }
    }
    if failures.is_empty() {
        String::new()
    } else {
        format!("; rollback failures: {}", failures.join("; "))
    }
}

fn write_error(message: impl Into<String>) -> LyricsError {
    LyricsError::WriteFailed(message.into())
}

fn invalid_document(message: impl Into<String>) -> LyricsError {
    LyricsError::InvalidDocument(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{DocumentMetadata, build};
    use crate::provider::SourceFormat;
    use capstan_core::lyrics::{LyricLine, LyricWord, Lyrics};
    use std::time::Duration;

    fn temp_dir(tag: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("capstan-lyrics-{tag}-{nonce}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn lyrics(word_timed: bool) -> Lyrics {
        Lyrics {
            lines: vec![LyricLine {
                start: Duration::from_secs(1),
                end: Duration::from_secs(3),
                text: "Hello world".into(),
                translation: word_timed.then(|| "你好世界".into()),
                romaji: None,
                words: if word_timed {
                    vec![
                        LyricWord {
                            start: Duration::from_secs(1),
                            end: Duration::from_secs(2),
                            text: "Hello".into(),
                        },
                        LyricWord {
                            start: Duration::from_secs(2),
                            end: Duration::from_secs(3),
                            text: " world".into(),
                        },
                    ]
                } else {
                    Vec::new()
                },
            }],
            ..Default::default()
        }
    }

    fn document(word_timed: bool) -> LyricDocument {
        build(
            &lyrics(word_timed),
            SourceFormat::Lrc,
            "test",
            &DocumentMetadata::default(),
        )
    }

    #[test]
    fn lrc_to_ass_replaces_and_backs_up_old_sidecar() {
        let dir = temp_dir("replace");
        let audio = dir.join("song.flac");
        std::fs::write(&audio, b"audio").unwrap();
        let old = dir.join("song.lrc");
        std::fs::write(&old, b"[00:00.00]old").unwrap();
        let path = super::write_sidecar(&audio, &document(true)).unwrap();
        assert_eq!(path, dir.join("song.ass"));
        assert_eq!(
            std::fs::read(dir.join("song.lrc.capstan-backup")).unwrap(),
            b"[00:00.00]old"
        );
        assert!(!old.exists());
        assert!(capstan_core::lyrics::load_for_audio(&audio).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ass_to_lrc_backs_up_every_conflicting_sidecar() {
        let dir = temp_dir("conflicts");
        let audio = dir.join("song.flac");
        std::fs::write(&audio, b"audio").unwrap();
        for name in ["song.ass", "song.ssa", "song.flac.lrc"] {
            std::fs::write(dir.join(name), format!("old {name}")).unwrap();
        }
        let path = super::write_sidecar(&audio, &document(false)).unwrap();
        assert_eq!(path, dir.join("song.lrc"));
        for name in ["song.ass", "song.ssa", "song.flac.lrc"] {
            assert!(!dir.join(name).exists());
            assert!(dir.join(format!("{name}.capstan-backup")).exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn same_format_replacement_preserves_old_content_in_backup() {
        let dir = temp_dir("same");
        let audio = dir.join("song.flac");
        std::fs::write(&audio, b"audio").unwrap();
        std::fs::write(dir.join("song.lrc"), b"old").unwrap();
        super::write_sidecar(&audio, &document(false)).unwrap();
        assert_eq!(
            std::fs::read(dir.join("song.lrc.capstan-backup")).unwrap(),
            b"old"
        );
        assert!(
            std::fs::read_to_string(dir.join("song.lrc"))
                .unwrap()
                .contains("Hello world")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn backup_collision_never_overwrites_existing_content() {
        let dir = temp_dir("backup-collision");
        let audio = dir.join("song.flac");
        std::fs::write(&audio, b"audio").unwrap();
        std::fs::write(dir.join("song.lrc"), b"old").unwrap();
        std::fs::write(dir.join("song.lrc.capstan-backup"), b"older").unwrap();
        super::write_sidecar(&audio, &document(false)).unwrap();
        assert_eq!(
            std::fs::read(dir.join("song.lrc.capstan-backup")).unwrap(),
            b"older"
        );
        assert_eq!(
            std::fs::read(dir.join("song.lrc.1.capstan-backup")).unwrap(),
            b"old"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_final_rename_restores_moved_sidecars() {
        let dir = temp_dir("rollback");
        let audio = dir.join("song.flac");
        std::fs::write(&audio, b"audio").unwrap();
        std::fs::write(dir.join("song.lrc"), b"old").unwrap();
        std::fs::create_dir(dir.join("song.ass")).unwrap();
        let error = super::write_sidecar(&audio, &document(true)).unwrap_err();
        assert!(matches!(error, crate::LyricsError::WriteFailed(_)));
        assert_eq!(std::fs::read(dir.join("song.lrc")).unwrap(), b"old");
        assert!(!dir.join("song.lrc.capstan-backup").exists());
        assert!(dir.join("song.ass").is_dir());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_final_rename_preserves_foreign_target_and_restores_sidecars() {
        let dir = temp_dir("foreign-target");
        std::fs::write(dir.join("song.flac"), b"audio").unwrap();
        let old = dir.join("song.lrc");
        let target = dir.join("song.ass");
        std::fs::write(&old, b"old lrc").unwrap();
        let temporary = create_temporary(&dir, "new ass").unwrap();
        let existing = vec![old.clone()];
        let error = replace_sidecars_with_rename(
            &temporary,
            &target,
            &existing,
            ReplaceMode::Backup,
            &allocate_backup,
            &|from, to| {
                if from == temporary && to == target {
                    std::fs::write(to, b"foreign target").unwrap();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "injected final rename failure",
                    ));
                }
                std::fs::rename(from, to)
            },
        )
        .unwrap_err();
        assert!(matches!(error, crate::LyricsError::WriteFailed(_)));
        assert_eq!(std::fs::read(&target).unwrap(), b"foreign target");
        assert_eq!(std::fs::read(&old).unwrap(), b"old lrc");
        assert!(!dir.join("song.lrc.capstan-backup").exists());
        assert!(!temporary.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn backup_allocation_failure_restores_originals_and_removes_temporary() {
        let dir = temp_dir("allocation-rollback");
        let audio = dir.join("song.flac");
        std::fs::write(&audio, b"audio").unwrap();
        std::fs::write(dir.join("song.lrc"), b"old lrc").unwrap();
        std::fs::write(dir.join("song.ass"), b"old ass").unwrap();
        let temporary = create_temporary(&dir, "new").unwrap();
        let existing = vec![dir.join("song.lrc"), dir.join("song.ass")];
        let allocations = std::cell::Cell::new(0);
        let error = replace_sidecars(
            &temporary,
            &dir.join("song.lrc"),
            &existing,
            ReplaceMode::Backup,
            &|old| {
                allocations.set(allocations.get() + 1);
                if allocations.get() == 2 {
                    Err(write_error("injected allocation failure"))
                } else {
                    allocate_backup(old)
                }
            },
        )
        .unwrap_err();
        assert!(matches!(error, crate::LyricsError::WriteFailed(_)));
        assert_eq!(std::fs::read(dir.join("song.lrc")).unwrap(), b"old lrc");
        assert_eq!(std::fs::read(dir.join("song.ass")).unwrap(), b"old ass");
        assert!(!temporary.exists());
        assert!(!dir.join("song.lrc.capstan-backup").exists());
        assert!(!dir.join("song.ass.capstan-backup").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn empty_document_and_missing_audio_are_rejected_without_writes() {
        let dir = temp_dir("invalid");
        let audio = dir.join("song.flac");
        std::fs::write(&audio, b"audio").unwrap();
        let empty = build(
            &Lyrics::default(),
            SourceFormat::Lrc,
            "test",
            &DocumentMetadata::default(),
        );
        // 数据本身有问题与磁盘写不进去要分开报，前者查权限没用。
        assert!(matches!(
            super::write_sidecar(&audio, &empty),
            Err(crate::LyricsError::InvalidDocument(_))
        ));
        assert!(matches!(
            super::write_sidecar(&dir.join("missing.flac"), &document(false)),
            Err(crate::LyricsError::WriteFailed(_))
        ));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 「直接替换」不留下备份，旧侧文件（哪怕是别的写法）删干净，目录里只剩新的那一个。
    #[test]
    fn overwrite_leaves_no_backup() {
        let dir = temp_dir("overwrite");
        let audio = dir.join("song.flac");
        std::fs::write(&audio, b"audio").unwrap();
        std::fs::write(dir.join("song.lrc"), b"old lrc").unwrap();
        std::fs::write(dir.join("song.ssa"), b"old ssa").unwrap();

        let path = super::write_sidecar_with(&audio, &document(true), ReplaceMode::Overwrite)
            .expect("直接替换应当成功");
        assert_eq!(path, dir.join("song.ass"));
        assert!(!dir.join("song.lrc").exists(), "旧 lrc 要删掉");
        assert!(!dir.join("song.ssa").exists(), "旧 ssa 也要删掉");
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names.iter().any(|name| name.contains("capstan-backup")),
            "不该留下备份：{names:?}"
        );
        assert!(capstan_core::lyrics::load_for_audio(&audio).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 真实载荷取自 QQ 音乐《散り散り》，空格与 `・` 的逐字标签是 0 时长。
    /// 它们导出成 `{\kf0}`，回读后起点等于终点。要求严格正时长会把整份歌词判成坏时间轴，
    /// 用户看到的是「歌词保存失败，请检查权限」，而文件根本没问题。
    #[test]
    fn zero_duration_punctuation_still_writes() {
        let dir = temp_dir("zero-duration");
        let audio = dir.join("song.flac");
        std::fs::write(&audio, b"audio").unwrap();
        let timed = |text: &str, start: u64| LyricWord {
            start: Duration::from_millis(start),
            end: Duration::from_millis(start),
            text: text.to_owned(),
        };
        let lyrics = Lyrics {
            lines: vec![LyricLine {
                start: Duration::from_secs(1),
                end: Duration::from_millis(3_000),
                text: "ダム・ゼル イン".into(),
                translation: None,
                romaji: None,
                words: vec![
                    LyricWord {
                        start: Duration::from_millis(1_000),
                        end: Duration::from_millis(1_400),
                        text: "ダム".into(),
                    },
                    timed("・", 1_400),
                    LyricWord {
                        start: Duration::from_millis(1_400),
                        end: Duration::from_millis(2_600),
                        text: "ゼル".into(),
                    },
                    timed(" ", 2_600),
                    LyricWord {
                        start: Duration::from_millis(2_600),
                        end: Duration::from_millis(3_000),
                        text: "イン".into(),
                    },
                ],
            }],
            ..Default::default()
        };
        let doc = build(
            &lyrics,
            SourceFormat::Qrc,
            "test",
            &DocumentMetadata::default(),
        );
        let path = super::write_sidecar(&audio, &doc).expect("零时长标点不该挡住写盘");
        assert_eq!(path, dir.join("song.ass"));

        // 读回来的逐字必须和写出去的一模一样，零时长也要在。
        let loaded = capstan_core::lyrics::load_for_audio(&audio).expect("侧文件应能读回");
        assert_eq!(loaded.lines[0].words, lyrics.lines[0].words);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
