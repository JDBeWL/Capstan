//! 插件专属文件存储。所有键被限制为单段文件名，写入走临时文件再原子改名，
//! 每个插件只能看到自己的目录。

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::HostError;

#[derive(Clone, Debug)]
pub struct PluginStorage {
    root: PathBuf,
}

impl PluginStorage {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, HostError> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(|source| HostError::io(&root, source))?;
        Ok(Self { root })
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path_for(&self, key: &str) -> Result<PathBuf, HostError> {
        // 前导点会被 `list`/`used_bytes` 当作临时文件忽略，允许它等于把配额整体
        // 绕过；尾点与 Windows 保留设备名则会造成别名或打开失败。
        let reserved_stem = key.split('.').next().unwrap_or(key).trim_end();
        let valid = !key.is_empty()
            && key.len() <= 128
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            && !key.starts_with('.')
            && !key.ends_with('.')
            && key != ".."
            && !is_reserved_device_name(reserved_stem);
        if !valid {
            return Err(HostError::Config(format!("非法存储键 {key:?}")));
        }
        Ok(self.root.join(key))
    }

    pub fn read(&self, key: &str) -> Result<Option<Vec<u8>>, HostError> {
        let path = self.path_for(key)?;
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(HostError::io(path, source)),
        }
    }

    pub fn write(&self, key: &str, value: &[u8]) -> Result<(), HostError> {
        let path = self.path_for(key)?;
        let tmp = self
            .root
            .join(format!(".{key}.{}.tmp", crate::temp_suffix()));
        fs::write(&tmp, value).map_err(|source| HostError::io(&tmp, source))?;
        // `fs::rename` 在 Windows/Unix 上都会原子覆盖目标文件，先删目标反而制造丢数据窗口。
        fs::rename(&tmp, &path).map_err(|source| {
            let _ = fs::remove_file(&tmp);
            HostError::io(path, source)
        })
    }

    pub fn remove(&self, key: &str) -> Result<(), HostError> {
        let path = self.path_for(key)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(HostError::io(self.root.join(key), source)),
        }
    }

    pub fn list(&self) -> Result<Vec<String>, HostError> {
        let entries =
            fs::read_dir(&self.root).map_err(|source| HostError::io(&self.root, source))?;
        let mut keys = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| HostError::io(self.root.clone(), source))?;
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') {
                keys.push(name);
            }
        }
        keys.sort();
        Ok(keys)
    }

    /// 单个键已占用的字节数；键不存在时返回 0。
    pub fn size(&self, key: &str) -> Result<u64, HostError> {
        let path = self.path_for(key)?;
        match fs::metadata(&path) {
            Ok(meta) => Ok(meta.len()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(source) => Err(HostError::io(path, source)),
        }
    }

    /// 键是否已存在（空文件也算存在）。
    pub fn exists(&self, key: &str) -> Result<bool, HostError> {
        Ok(self.path_for(key)?.is_file())
    }

    /// 目录内所有有效键的字节总和，用于写入前的配额判断。
    pub fn used_bytes(&self) -> Result<u64, HostError> {
        let entries =
            fs::read_dir(&self.root).map_err(|source| HostError::io(&self.root, source))?;
        let mut total = 0u64;
        for entry in entries {
            let entry = entry.map_err(|source| HostError::io(self.root.clone(), source))?;
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            if !entry.file_name().to_string_lossy().starts_with('.') {
                total = total.saturating_add(
                    entry
                        .metadata()
                        .map_err(|source| HostError::io(entry.path(), source))?
                        .len(),
                );
            }
        }
        Ok(total)
    }
}

/// Windows 设备名对扩展名不敏感：`CON.txt` 与 `CON` 等价。
fn is_reserved_device_name(stem: &str) -> bool {
    let upper = stem.trim().to_ascii_uppercase();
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

#[cfg(test)]
mod tests {
    use super::PluginStorage;

    #[test]
    fn isolates_keys_and_rejects_traversal() {
        let temp = tempfile::tempdir().expect("临时目录");
        let storage = PluginStorage::open(temp.path()).expect("存储");
        storage.write("state.json", b"{}").expect("写入");
        assert_eq!(
            storage.read("state.json").expect("读取"),
            Some(b"{}".to_vec())
        );
        assert_eq!(storage.list().expect("列表"), vec!["state.json"]);
        assert!(storage.read("../outside").is_err());
        assert!(storage.write("a/b", b"x").is_err());
        storage.remove("state.json").expect("删除");
        assert!(storage.list().expect("列表").is_empty());
    }

    #[test]
    fn rejects_dot_prefixed_and_windows_device_names() {
        let temp = tempfile::tempdir().expect("临时目录");
        let storage = PluginStorage::open(temp.path()).expect("存储");
        for key in [
            ".blob1",
            "trailing.",
            "CON",
            "nul",
            "con.txt",
            "com1",
            "LPT9.dat",
        ] {
            assert!(
                storage.write(key, b"x").is_err(),
                "{key:?} 必须被拒绝，否则可绕过配额或命中设备名"
            );
        }
        // 含点但不是保留名的普通键仍可用。
        storage.write("state.v1.json", b"{}").expect("普通键");
        assert_eq!(storage.used_bytes().expect("占用"), 2);
    }
}
