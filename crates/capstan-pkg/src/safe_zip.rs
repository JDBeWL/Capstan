//! 安全 ZIP 解压，安装链路的第一道防线。绝对路径、`..`、盘符与反斜杠统一归一化后
//! 逐段检查以拦截 Zip-Slip；文件数、单文件体积与解压总体积设三重上限，并按实际写入量
//! 再校验一次以拦截 ZIP 炸弹；符号链接与特殊文件一律拒绝，解压结果再由各自的校验器验收。

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use zip::ZipArchive;

use crate::error::PkgError;
use crate::url::PackageKind;

/// 解压限制。主题包 32MB，插件包 64MB，与分发包上限一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtractLimits {
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_depth: usize,
}

impl ExtractLimits {
    #[must_use]
    pub const fn for_kind(kind: PackageKind) -> Self {
        Self {
            max_files: 4096,
            max_file_bytes: kind.max_bytes(),
            max_total_bytes: kind.max_bytes(),
            max_depth: 32,
        }
    }

    /// 测试与工具用的自定义上限。
    #[must_use]
    pub const fn new(
        max_files: usize,
        max_file_bytes: u64,
        max_total_bytes: u64,
        max_depth: usize,
    ) -> Self {
        Self {
            max_files,
            max_file_bytes,
            max_total_bytes,
            max_depth,
        }
    }
}

/// 解压出的一个文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedFile {
    /// 归一化后的相对路径，正斜杠分隔。
    pub path: String,
    pub bytes: u64,
}

/// 解压结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtractOutcome {
    pub files: Vec<ExtractedFile>,
    pub total_bytes: u64,
}

/// 把 ZIP 解压到 `dest`。`dest` 不存在时创建。
pub fn extract_zip(
    zip_path: &Path,
    dest: &Path,
    limits: &ExtractLimits,
) -> Result<ExtractOutcome, PkgError> {
    let file = File::open(zip_path).map_err(|source| PkgError::Io {
        path: zip_path.to_path_buf(),
        source,
    })?;
    let mut archive = ZipArchive::new(file).map_err(|error| PkgError::Zip(error.to_string()))?;
    if archive.len() > limits.max_files {
        return Err(PkgError::ZipLimit(format!(
            "ZIP 条目数 {} 超过上限 {}",
            archive.len(),
            limits.max_files
        )));
    }
    fs::create_dir_all(dest).map_err(|source| PkgError::Io {
        path: dest.to_path_buf(),
        source,
    })?;

    let mut outcome = ExtractOutcome::default();
    let mut seen = BTreeSet::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| PkgError::Zip(error.to_string()))?;
        // 条目名按 UTF-8 或 CP437 解码，解码失败须直接报错而不是猜一个名字。
        let raw_name = entry
            .name()
            .map_err(|error| PkgError::Zip(error.to_string()))?
            .into_owned();
        let relative = normalize_entry_name(&raw_name, limits.max_depth)?;
        // Windows 文件系统不区分大小写，`Foo.txt` 与 `foo.txt` 会互相覆盖。
        if !seen.insert(relative.to_ascii_lowercase()) {
            return Err(PkgError::UnsafeEntry(format!(
                "ZIP 含大小写不敏感的重复条目 {relative}"
            )));
        }
        let target = dest.join(&relative);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|source| PkgError::Io {
                path: target.clone(),
                source,
            })?;
            continue;
        }
        ensure_regular_file(&entry, &relative)?;
        let declared = entry.size();
        let remaining = limits.max_total_bytes.saturating_sub(outcome.total_bytes);
        let file_cap = limits.max_file_bytes.min(remaining);
        if declared > file_cap {
            return Err(PkgError::ZipLimit(format!(
                "{relative} 声明体积 {declared} 超过当前可用上限 {file_cap}"
            )));
        }
        if outcome.files.len() >= limits.max_files {
            return Err(PkgError::ZipLimit("文件数超过上限".to_owned()));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|source| PkgError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let mut output = File::create(&target).map_err(|source| PkgError::Io {
            path: target.clone(),
            source,
        })?;
        // 头部声明可能撒谎，按「剩余总配额」与「单文件上限」的较小值再兜底，
        // 避免每文件都按 max_file_bytes 放开导致总解压量超限。
        let written =
            io::copy(&mut (&mut entry).take(file_cap + 1), &mut output).map_err(|source| {
                PkgError::Io {
                    path: target.clone(),
                    source,
                }
            })?;
        if written > file_cap {
            return Err(PkgError::ZipLimit(format!(
                "{relative} 实际体积超过当前可用上限 {file_cap}"
            )));
        }
        outcome.total_bytes += written;
        if outcome.total_bytes > limits.max_total_bytes {
            return Err(PkgError::ZipLimit(format!(
                "累计解压体积超过上限 {} 字节",
                limits.max_total_bytes
            )));
        }
        outcome.files.push(ExtractedFile {
            path: relative,
            bytes: written,
        });
    }
    Ok(outcome)
}

fn ensure_regular_file<R: Read>(
    entry: &zip::read::ZipFile<'_, R>,
    relative: &str,
) -> Result<(), PkgError> {
    let Some(mode) = entry.unix_mode() else {
        return Ok(());
    };
    let kind = mode & 0o170_000;
    if kind == 0o120_000 {
        return Err(PkgError::UnsafeEntry(format!(
            "{relative} 是符号链接，安装包不允许链接"
        )));
    }
    if kind != 0 && kind != 0o100_000 {
        return Err(PkgError::UnsafeEntry(format!(
            "{relative} 不是普通文件（mode {mode:o}）"
        )));
    }
    Ok(())
}

fn normalize_entry_name(raw: &str, max_depth: usize) -> Result<String, PkgError> {
    if raw.is_empty() {
        return Err(PkgError::UnsafeEntry("ZIP 条目名为空".to_owned()));
    }
    if raw.chars().any(char::is_control) {
        return Err(PkgError::UnsafeEntry(format!(
            "ZIP 条目名含控制字符：{raw:?}"
        )));
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || normalized.contains(':') {
        return Err(PkgError::UnsafeEntry(format!(
            "ZIP 条目使用绝对路径或盘符：{raw:?}"
        )));
    }
    let segments: Vec<&str> = normalized
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        return Err(PkgError::UnsafeEntry(format!("ZIP 条目名为空：{raw:?}")));
    }
    if segments.len() > max_depth {
        return Err(PkgError::ZipLimit(format!(
            "{raw:?} 的目录深度超过 {max_depth}"
        )));
    }
    for segment in &segments {
        // 末尾的点和空格会被 Windows 静默裁掉，可能造成路径冲突。
        if matches!(*segment, "." | "..") || segment.ends_with('.') || segment.ends_with(' ') {
            return Err(PkgError::UnsafeEntry(format!(
                "ZIP 条目 {raw:?} 含非法路径分段 {segment:?}"
            )));
        }
        if is_windows_device_name(segment) {
            return Err(PkgError::UnsafeEntry(format!(
                "ZIP 条目 {raw:?} 使用 Windows 保留设备名 {segment:?}"
            )));
        }
    }
    Ok(segments.join("/"))
}

/// `CON`、`NUL`、`COM1` 等设备名在 Windows 上不能作为普通文件创建，
/// 且带扩展名（`CON.txt`）同样会被解析成设备。
fn is_windows_device_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment).trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let Some(rest) = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
    else {
        return false;
    };
    rest.len() == 1 && matches!(rest.as_bytes()[0], b'1'..=b'9')
}

/// 在解压目录里定位包根，即包含 `manifest`（`theme.toml` 或 `manifest.toml`）的目录。
/// 归档通常带一层 `repo-main/` 前缀，Monorepo 还可能更深。`subpath` 优先精确命中，
/// 其次按后缀匹配，如 `repo-main/packages/themes/x` 以 `packages/themes/x` 结尾。
pub fn find_package_root(
    root: &Path,
    subpath: Option<&str>,
    manifest: &str,
) -> Result<PathBuf, PkgError> {
    let subpath = subpath
        .map(|raw| normalize_entry_name(raw, 16))
        .transpose()?;
    if let Some(subpath) = subpath.as_deref() {
        let direct = root.join(subpath);
        if direct.join(manifest).is_file() {
            return Ok(direct);
        }
    }

    let mut candidates = Vec::new();
    let mut queue = vec![(root.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    while let Some((dir, depth)) = queue.pop() {
        visited += 1;
        if visited > 4096 {
            return Err(PkgError::ZipLimit("解压目录过大，无法定位包根".to_owned()));
        }
        if depth > 8 {
            continue;
        }
        if dir.join(manifest).is_file() {
            candidates.push(dir.clone());
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            queue.push((entry.path(), depth + 1));
        }
    }

    if let Some(wanted) = subpath.as_deref() {
        let matches: Vec<PathBuf> = candidates
            .into_iter()
            .filter(|dir| {
                let relative = relative_slash(root, dir);
                relative == wanted || relative.ends_with(&format!("/{wanted}"))
            })
            .collect();
        return single_root(root, matches, manifest);
    }
    single_root(root, candidates, manifest)
}

fn single_root(
    root: &Path,
    mut candidates: Vec<PathBuf>,
    manifest: &str,
) -> Result<PathBuf, PkgError> {
    match candidates.len() {
        0 => Err(PkgError::MissingRoot(manifest.to_owned())),
        1 => Ok(candidates.remove(0)),
        _ => {
            let mut listed: Vec<String> = candidates
                .iter()
                .map(|dir| relative_slash(root, dir))
                .collect();
            listed.sort();
            Err(PkgError::AmbiguousRoot(listed))
        }
    }
}

fn relative_slash(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Write;

    use super::{ExtractLimits, extract_zip, find_package_root};
    use crate::url::PackageKind;

    fn write_zip(path: &std::path::Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).expect("建 ZIP");
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in entries {
            if name.ends_with('/') {
                writer.add_directory(*name, options).expect("建目录");
            } else {
                writer.start_file(*name, options).expect("建条目");
                writer.write_all(bytes).expect("写条目");
            }
        }
        writer.finish().expect("收尾");
    }

    #[test]
    fn extracts_a_normal_package_and_finds_its_root() {
        let temp = tempfile::tempdir().expect("临时目录");
        let zip_path = temp.path().join("pkg.zip");
        write_zip(
            &zip_path,
            &[
                ("repo-main/", b""),
                ("repo-main/theme.toml", b"schema_version = 1\n"),
                ("repo-main/assets/bg.png", b"png"),
            ],
        );
        let dest = temp.path().join("out");
        let outcome = extract_zip(
            &zip_path,
            &dest,
            &ExtractLimits::for_kind(PackageKind::Theme),
        )
        .expect("应能解压");
        assert_eq!(outcome.files.len(), 2);
        assert_eq!(outcome.total_bytes, 22);

        let root = find_package_root(&dest, None, "theme.toml").expect("定位根目录");
        assert!(root.ends_with("repo-main"));
        assert!(root.join("assets/bg.png").is_file());
    }

    #[test]
    fn locates_a_monorepo_subdirectory() {
        let temp = tempfile::tempdir().expect("临时目录");
        let zip_path = temp.path().join("pkg.zip");
        write_zip(
            &zip_path,
            &[
                ("repo-main/packages/themes/a/theme.toml", b"x"),
                ("repo-main/packages/themes/b/theme.toml", b"x"),
            ],
        );
        let dest = temp.path().join("out");
        extract_zip(
            &zip_path,
            &dest,
            &ExtractLimits::for_kind(PackageKind::Theme),
        )
        .expect("解压");
        let root = find_package_root(&dest, Some("packages/themes/b"), "theme.toml")
            .expect("按子目录定位");
        assert!(root.ends_with("packages/themes/b"));
        let ambiguous = find_package_root(&dest, None, "theme.toml").expect_err("应报歧义");
        assert!(ambiguous.to_string().contains("多个"), "{ambiguous}");
    }

    #[test]
    fn rejects_zip_slip_and_absolute_paths() {
        for name in [
            "../evil.txt",
            "/abs/evil.txt",
            "a/../../evil.txt",
            "C:/evil.txt",
        ] {
            let temp = tempfile::tempdir().expect("临时目录");
            let zip_path = temp.path().join("bad.zip");
            write_zip(&zip_path, &[(name, b"x")]);
            let result = extract_zip(
                &zip_path,
                &temp.path().join("out"),
                &ExtractLimits::for_kind(PackageKind::Theme),
            );
            assert!(result.is_err(), "{name:?} 必须被拒绝");
        }
    }

    #[test]
    fn rejects_case_insensitive_duplicates_and_device_names() {
        let temp = tempfile::tempdir().expect("临时目录");
        let zip_path = temp.path().join("dup.zip");
        write_zip(&zip_path, &[("A.txt", b"1"), ("a.txt", b"2")]);
        let error = extract_zip(
            &zip_path,
            &temp.path().join("out"),
            &ExtractLimits::for_kind(PackageKind::Theme),
        )
        .expect_err("大小写不同的同名条目必须拒绝");
        assert!(error.to_string().contains("重复"), "{error}");

        let device_zip = temp.path().join("device.zip");
        write_zip(&device_zip, &[("CON.txt", b"x")]);
        assert!(
            extract_zip(
                &device_zip,
                &temp.path().join("out2"),
                &ExtractLimits::for_kind(PackageKind::Theme),
            )
            .is_err(),
            "Windows 保留设备名必须拒绝"
        );
    }

    #[test]
    fn per_file_cap_is_reduced_by_remaining_total_quota() {
        let temp = tempfile::tempdir().expect("临时目录");
        let zip_path = temp.path().join("quota.zip");
        write_zip(&zip_path, &[("a.bin", &[0u8; 60]), ("b.bin", &[0u8; 60])]);
        // 单文件上限 100，但总配额只有 100，第二个文件只能用剩余的 40 字节。
        let limits = ExtractLimits::new(10, 100, 100, 8);
        let error = extract_zip(&zip_path, &temp.path().join("out"), &limits)
            .expect_err("累计体积必须受限");
        assert!(error.to_string().contains("上限"), "{error}");
    }

    #[test]
    fn enforces_size_and_count_limits() {
        let temp = tempfile::tempdir().expect("临时目录");
        let zip_path = temp.path().join("big.zip");
        write_zip(&zip_path, &[("a.bin", &[0u8; 128])]);
        let limits = ExtractLimits::new(10, 16, 1024, 8);
        let error = extract_zip(&zip_path, &temp.path().join("out"), &limits)
            .expect_err("超过单文件上限必须拒绝");
        assert!(error.to_string().contains("上限"), "{error}");
    }

    #[test]
    fn find_package_root_rejects_unsafe_subpath() {
        use std::fs;

        use crate::PkgError;

        let temp = tempfile::tempdir().expect("临时目录");
        let extracted = temp.path().join("extracted");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&extracted).expect("extracted");
        fs::create_dir_all(&outside).expect("outside");
        fs::write(outside.join("theme.toml"), "id = \"outside\"").expect("outside manifest");

        for bad in ["../outside", "/etc/passwd", r"C:\Windows", "a/../outside"] {
            let error = find_package_root(&extracted, Some(bad), "theme.toml")
                .expect_err("不安全子路径必须在直接拼接前被拒绝");
            assert!(
                matches!(error, PkgError::UnsafeEntry(_)),
                "{bad:?} 应返回 UnsafeEntry，实际为：{error}"
            );
        }
    }
}
