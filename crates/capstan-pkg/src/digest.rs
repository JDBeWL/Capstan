//! SHA-256 校验与 `SHA256SUMS` 解析。发布资产优先按清单校验，
//! 没有校验文件时只记录实际摘要，由 `source.json` 供后续「检查更新」比对。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::PkgError;

/// 计算字节的 SHA-256，返回小写十六进制。
#[must_use]
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// 流式计算文件摘要，不把整包读进内存。
pub fn sha256_file(path: &Path) -> Result<String, PkgError> {
    let mut file = File::open(path).map_err(|source| PkgError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|source| PkgError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 解析 `SHA256SUMS` / `.sha256`。支持 `hash  name` 与 `hash *name`，忽略空行与注释。
#[must_use]
pub fn parse_sha256sums(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(digest), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let name = name.trim_start_matches('*');
        if name.is_empty() {
            continue;
        }
        out.insert(name.to_owned(), digest.to_ascii_lowercase());
    }
    out
}

/// 目录包的确定性摘要，按相对路径排序，把路径、长度与内容依次写入 SHA-256。
/// 跳过 `source.json`，重复安装同一目录时摘要保持稳定。
pub fn sha256_tree(root: &Path) -> Result<String, PkgError> {
    let mut files = Vec::new();
    collect_files(root, root, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (relative, path) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0]);
        let bytes = std::fs::read(&path).map_err(|source| PkgError::Io {
            path: path.clone(),
            source,
        })?;
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), PkgError> {
    let entries = std::fs::read_dir(dir).map_err(|source| PkgError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| PkgError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| PkgError::Io {
            path: path.clone(),
            source,
        })?;
        if file_type.is_dir() {
            collect_files(root, &path, out)?;
        } else if file_type.is_file() {
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if relative == "source.json" {
                continue;
            }
            out.push((relative, path));
        }
    }
    Ok(())
}

/// 校验文件摘要。大小写不敏感，允许调用方传入带空格的大写值。
pub fn verify_sha256(path: &Path, expected: &str) -> Result<(), PkgError> {
    let actual = sha256_file(path)?;
    if actual.eq_ignore_ascii_case(expected.trim()) {
        Ok(())
    } else {
        Err(PkgError::DigestMismatch {
            expected: expected.trim().to_ascii_lowercase(),
            actual,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_sha256sums, sha256_bytes, sha256_file, verify_sha256};

    /// NIST 示例中 `abc` 的 SHA-256。
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn known_vector_matches() {
        assert_eq!(sha256_bytes(b"abc"), ABC);
    }

    #[test]
    fn parses_common_checksum_listings() {
        let text = format!(
            "# generated\n{ABC}  endfield.capstan-theme\n{ABC} *shittim.capstan-theme\nbad\n"
        );
        let sums = parse_sha256sums(&text);
        assert_eq!(
            sums.get("endfield.capstan-theme").map(String::as_str),
            Some(ABC)
        );
        assert_eq!(
            sums.get("shittim.capstan-theme").map(String::as_str),
            Some(ABC)
        );
        assert_eq!(sums.len(), 2);
    }

    #[test]
    fn verifies_files_and_reports_mismatch() {
        let temp = tempfile::tempdir().expect("临时目录");
        let path = temp.path().join("asset.bin");
        std::fs::write(&path, b"abc").expect("写文件");
        assert_eq!(sha256_file(&path).expect("摘要"), ABC);
        verify_sha256(&path, &ABC.to_ascii_uppercase()).expect("大小写不敏感");
        let error = verify_sha256(&path, &"0".repeat(64)).expect_err("必须拒绝");
        assert!(error.to_string().contains("SHA-256"));
    }
}
