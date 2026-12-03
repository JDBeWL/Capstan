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
        let valid = !key.is_empty()
            && key.len() <= 128
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            && key != "."
            && key != "..";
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
        let tmp = self.root.join(format!(".{key}.{}.tmp", std::process::id()));
        fs::write(&tmp, value).map_err(|source| HostError::io(&tmp, source))?;
        if path.exists() {
            fs::remove_file(&path).map_err(|source| HostError::io(&path, source))?;
        }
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
}
