use crate::LyricsError;
use crate::document::LyricDocument;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Transactionally replace all sidecars for an audio file with one canonical `.ass` or `.lrc`.
pub fn write_sidecar(audio: &Path, document: &LyricDocument) -> Result<PathBuf, LyricsError> {
    if !audio.is_file() {
        return Err(write_error("audio file does not exist"));
    }
    let stem = audio
        .file_stem()
        .ok_or_else(|| write_error("audio file has no stem"))?
        .to_os_string();
    let directory = audio.parent().unwrap_or_else(|| Path::new("."));
    let use_ass = document.has_word_timing || document.has_translation || document.has_romaji;
    let extension = if use_ass { "ass" } else { "lrc" };
    let mut target_name = stem.clone();
    target_name.push(format!(".{extension}"));
    let target = directory.join(target_name);
    let body = if use_ass {
        &document.ass_preview
    } else {
        &document.lrc_preview
    };
    validate_body(body)?;

    let existing = existing_sidecars(audio)?;
    let temporary = create_temporary(directory, body)?;
    replace_sidecars(&temporary, &target, &existing, &|old| allocate_backup(old))?;
    Ok(target)
}

fn replace_sidecars(
    temporary: &Path,
    target: &Path,
    existing: &[PathBuf],
    allocate: &dyn Fn(&Path) -> Result<PathBuf, LyricsError>,
) -> Result<(), LyricsError> {
    replace_sidecars_with_rename(temporary, target, existing, allocate, &|from, to| {
        std::fs::rename(from, to)
    })
}

fn replace_sidecars_with_rename(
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

fn validate_body(body: &str) -> Result<(), LyricsError> {
    let parsed = capstan_core::lyrics::parse_document(body);
    if parsed.lines.is_empty() {
        return Err(write_error("generated lyrics document is empty"));
    }
    let valid = parsed.lines.iter().all(|line| {
        !line.text.trim().is_empty()
            && line.end >= line.start
            && line.words.iter().all(|word| {
                !word.text.is_empty()
                    && word.start >= line.start
                    && word.end <= line.end
                    && word.end > word.start
            })
    }) && parsed
        .lines
        .windows(2)
        .all(|pair| pair[0].start < pair[1].start);
    valid
        .then_some(())
        .ok_or_else(|| write_error("generated lyrics timeline is invalid"))
}

fn existing_sidecars(audio: &Path) -> Result<Vec<PathBuf>, LyricsError> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for candidate in capstan_core::lyrics::sidecar_candidates(audio) {
        if !candidate.is_file() {
            continue;
        }
        let identity = std::fs::canonicalize(&candidate).map_err(|error| {
            write_error(format!("cannot inspect {}: {error}", candidate.display()))
        })?;
        if seen.insert(identity) {
            out.push(candidate);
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
        let error = replace_sidecars(&temporary, &dir.join("song.lrc"), &existing, &|old| {
            allocations.set(allocations.get() + 1);
            if allocations.get() == 2 {
                Err(write_error("injected allocation failure"))
            } else {
                allocate_backup(old)
            }
        })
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
        assert!(matches!(
            super::write_sidecar(&audio, &empty),
            Err(crate::LyricsError::WriteFailed(_))
        ));
        assert!(matches!(
            super::write_sidecar(&dir.join("missing.flac"), &document(false)),
            Err(crate::LyricsError::WriteFailed(_))
        ));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
