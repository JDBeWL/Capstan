//! 插件凭据保险箱。宿主只通过抽象 trait 暴露键值，不把明文写进插件目录；
//! 生产实现可替换为 Windows Credential Manager / macOS Keychain / Secret Service。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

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
}
