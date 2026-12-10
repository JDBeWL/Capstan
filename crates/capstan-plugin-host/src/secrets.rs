//! 插件凭据保险箱。宿主只通过抽象 trait 暴露键值，不把明文写进插件目录；
//! 生产实现可替换为 Windows Credential Manager / macOS Keychain / Secret Service。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

const SECRET_KEY_INDEX: &str = ".secret-keys.json";
/// 单插件允许记录的凭据键上限。恶意插件不能向系统凭据库无限写入条目。
const MAX_SECRET_KEYS: usize = 64;
/// 单条凭据值的上限。Windows Credential Manager 的 `CredentialBlob` 上限为
/// 2560 字节（`CRED_MAX_CREDENTIAL_BLOB_SIZE = 5 * 512`），这里取 1024 字节
/// 留足安全余量，避免宿主接受后系统凭据库写入失败并留下索引配额泄漏。
pub const MAX_SECRET_VALUE_BYTES: usize = 1024;
/// 索引是共享文件的读-改-写，必须串行；否则两个线程各读到旧集合，
/// 后写者会静静覆盖掉另一个刚记录的键。
static SECRET_INDEX_LOCK: Mutex<()> = Mutex::new(());

/// 在已持有索引锁的前提下读取索引。文件不存在视为空集合；读取或解析失败必须报错，
/// 由调用方决定是否中止，绝不能把「读失败」当成「空索引」再覆盖写回。
fn read_index_locked(plugin_data_dir: &Path) -> Result<BTreeSet<String>, String> {
    let path = plugin_data_dir.join(SECRET_KEY_INDEX);
    match fs::read_to_string(&path) {
        Ok(source) => {
            serde_json::from_str(&source).map_err(|error| format!("凭据索引解析失败：{error}"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(error) => Err(format!("凭据索引读取失败：{error}")),
    }
}

/// 记录插件实际写入过的凭据键。插件可用任意键名调用 `host-secrets.set`，
/// 卸载时必须依据这份索引清理系统凭据库，避免产生孤儿凭据。
pub fn record_secret_key(plugin_data_dir: &Path, key: &str) -> Result<(), String> {
    let _guard = SECRET_INDEX_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let path = plugin_data_dir.join(SECRET_KEY_INDEX);
    // 读失败必须上抛；若从空集合开始重写，会把已记录的所有键抹掉。
    let mut keys = read_index_locked(plugin_data_dir)?;
    if keys.contains(key) {
        return Ok(());
    }
    if keys.len() >= MAX_SECRET_KEYS {
        return Err(format!("单插件凭据键数已达上限 {MAX_SECRET_KEYS}"));
    }
    keys.insert(key.to_owned());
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

/// 从索引中移除一个凭据键。调用方应在系统凭据删除成功后同步调用，
/// 否则频繁轮换键名的插件会一直累积旧键，最终触及 `MAX_SECRET_KEYS` 上限。
pub fn remove_secret_key(plugin_data_dir: &Path, key: &str) -> Result<(), String> {
    let _guard = SECRET_INDEX_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let path = plugin_data_dir.join(SECRET_KEY_INDEX);
    let mut keys = read_index_locked(plugin_data_dir)?;
    if !keys.remove(key) {
        return Ok(());
    }
    if keys.is_empty() {
        match fs::remove_file(&path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.to_string()),
        }
    }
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
    // 与写入共用同一个锁，避免读到写一半的临时状态。
    let _guard = SECRET_INDEX_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match read_index_locked(plugin_data_dir) {
        Ok(keys) => keys.into_iter().collect(),
        Err(error) => {
            // 读取失败时明确留痕，而不是静默当成「没有记录任何键」。
            log::warn!("读取凭据索引失败（可能残留系统凭据）：{error}");
            Vec::new()
        }
    }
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

/// OS 凭据库包括 Windows Credential Manager、macOS Keychain 与 Secret Service。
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
