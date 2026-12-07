//! 插件凭据保险箱。宿主只通过抽象 trait 暴露键值，不把明文写进插件目录；
//! 生产实现可替换为 Windows Credential Manager / macOS Keychain / Secret Service。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

const SECRET_KEY_INDEX: &str = ".secret-keys.json";
/// 索引是共享文件的读-改-写，必须串行；否则两个线程各读到旧集合，
/// 后写者会静静覆盖掉另一个刚记录的键。
static SECRET_INDEX_LOCK: Mutex<()> = Mutex::new(());

/// 记录插件实际写入过的凭据键。插件可用任意键名调用 `host-secrets.set`，
/// 卸载时必须依据这份索引清理系统凭据库，避免产生孤儿凭据。
pub fn record_secret_key(plugin_data_dir: &Path, key: &str) -> Result<(), String> {
    let _guard = SECRET_INDEX_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let path = plugin_data_dir.join(SECRET_KEY_INDEX);
    let mut keys: BTreeSet<String> = fs::read_to_string(&path)
        .ok()
        .and_then(|source| serde_json::from_str(&source).ok())
        .unwrap_or_default();
    if !keys.insert(key.to_owned()) {
        return Ok(());
    }
    fs::create_dir_all(plugin_data_dir).map_err(|error| error.to_string())?;
    let tmp = plugin_data_dir.join(format!("{SECRET_KEY_INDEX}.{}.tmp", crate::temp_suffix()));
    fs::write(
        &tmp,
        serde_json::to_vec(&keys).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    fs::rename(&tmp, &path).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        error.to_string()
    })
}

/// 读取插件写入过的凭据键索引；索引不存在时返回空列表。
#[must_use]
pub fn recorded_secret_keys(plugin_data_dir: &Path) -> Vec<String> {
    fs::read_to_string(plugin_data_dir.join(SECRET_KEY_INDEX))
        .ok()
        .and_then(|source| serde_json::from_str::<BTreeSet<String>>(&source).ok())
        .map(|keys| keys.into_iter().collect())
        .unwrap_or_default()
}

pub trait SecretVault: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    fn delete(&self, key: &str) -> Result<(), String>;
}

/// 测试与无系统凭据服务环境下的内存实现。
#[derive(Clone, Debug, Default)]
pub struct MemoryVault {
    values: Arc<Mutex<BTreeMap<String, String>>>,
}

impl SecretVault for MemoryVault {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self
            .values
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.values
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        self.values
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
        Ok(())
    }
}

/// OS 凭据库：Windows Credential Manager / macOS Keychain / Secret Service。
/// 每个插件使用独立的 service 前缀，键名只作为用户名，避免跨插件读取。
#[derive(Clone, Debug)]
pub struct KeyringVault {
    service: String,
}

impl KeyringVault {
    #[must_use]
    pub fn for_plugin(plugin_id: &str) -> Self {
        Self {
            service: format!("Capstan/{plugin_id}"),
        }
    }

    fn entry(&self, key: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(&self.service, key).map_err(|error| error.to_string())
    }
}

impl SecretVault for KeyringVault {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        match self.entry(key)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.entry(key)?
            .set_password(value)
            .map_err(|error| error.to_string())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MemoryVault, SecretVault};

    #[test]
    fn secrets_round_trip_and_delete() {
        let vault = MemoryVault::default();
        vault.set("token", "s3cret").expect("写入");
        assert_eq!(vault.get("token").expect("读取").as_deref(), Some("s3cret"));
        vault.delete("token").expect("删除");
        assert!(vault.get("token").expect("读取").is_none());
    }

    #[test]
    fn records_secret_keys_for_uninstall_cleanup() {
        let temp = tempfile::tempdir().expect("临时目录");
        super::record_secret_key(temp.path(), "token").expect("记录");
        super::record_secret_key(temp.path(), "token").expect("重复记录");
        super::record_secret_key(temp.path(), "refresh").expect("记录");
        assert_eq!(
            super::recorded_secret_keys(temp.path()),
            vec!["refresh".to_owned(), "token".to_owned()]
        );
    }
}
