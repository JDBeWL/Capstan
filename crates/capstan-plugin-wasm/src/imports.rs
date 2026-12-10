//! WIT 生成绑定的宿主实现。插件只能通过这里访问 HTTP、设置、存储、凭据与日志，
//! 每个实例拿到的是已经按插件 ID 与 [`PermissionGate`] 严格隔离的 `HostState`。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use capstan_plugin_api::Permission;
use capstan_plugin_host::{
    HostRequest, HttpProxy, MAX_SECRET_VALUE_BYTES, PermissionGate, PluginConfig, PluginStorage,
    SecretChangeHook, SecretVault,
};

use crate::bindings::capstan::plugin::host_http::{Host as HttpHost, Response};
use crate::bindings::capstan::plugin::host_log::Host as LogHost;
use crate::bindings::capstan::plugin::host_secrets::Host as SecretsHost;
use crate::bindings::capstan::plugin::host_settings::Host as SettingsHost;
use crate::bindings::capstan::plugin::host_storage::Host as StorageHost;
use crate::bindings::capstan::plugin::types::Host as TypesHost;

/// 单插件日志文件软上限（2 MiB），超限时截断重开避免刷爆磁盘。
const MAX_PLUGIN_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// 插件存储配额由单值上限、键数量上限与总占用上限组成，防止插件写满磁盘。
const MAX_STORAGE_VALUE_BYTES: usize = 4 * 1024 * 1024;
const MAX_STORAGE_KEYS: usize = 512;
const MAX_STORAGE_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
/// 单条日志与内存日志总量上限。插件可以把 `log()` 当内存分配原语，必须设内存上限。
const MAX_LOG_LINE_BYTES: usize = 8 * 1024;
/// 日志层级名（`[level] `）的预算，其余字节全部留给消息体。
const MAX_LOG_LEVEL_BYTES: usize = 64;
const MAX_LOG_TOTAL_BYTES: usize = 512 * 1024;
/// 凭据键的上限，防止插件把密钥库当成大对象存储。单条凭据值上限由
/// [`capstan_plugin_host::MAX_SECRET_VALUE_BYTES`] 统一约束。
const MAX_SECRET_KEY_BYTES: usize = 128;

/// 一次插件实例的宿主数据。`Store<HostState>` 持有它，插件无法绕过权限门控直接拿资源。
pub struct HostState {
    pub plugin_id: String,
    gate: PermissionGate,
    http: HttpProxy,
    config: PluginConfig,
    storage: PluginStorage,
    secrets: Arc<dyn SecretVault>,
    /// 凭据写入与删除成功后的回调，宿主用它推进流缓存代次。
    secret_change_hook: Option<SecretChangeHook>,
    log_path: Option<PathBuf>,
    logs: Vec<String>,
    logs_bytes: usize,
    /// 线性内存与表增长上限，由 `Store::limiter` 读取，防止插件把宿主打到 OOM。
    pub(crate) limits: wasmtime::StoreLimits,
}

impl HostState {
    #[must_use]
    pub fn new(
        plugin_id: impl Into<String>,
        gate: PermissionGate,
        http: HttpProxy,
        config: PluginConfig,
        storage: PluginStorage,
        secrets: Arc<dyn SecretVault>,
        log_path: Option<PathBuf>,
    ) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            gate,
            http,
            config,
            storage,
            secrets,
            secret_change_hook: None,
            log_path,
            logs: Vec::new(),
            logs_bytes: 0,
            limits: wasmtime::StoreLimits::default(),
        }
    }

    #[must_use]
    pub fn logs(&self) -> &[String] {
        &self.logs
    }

    /// 注入凭据变更回调。插件扫码登录等场景会在 `ui_render`/`ui_action` 中写入凭据，
    /// 宿主据此推进流缓存代次，避免继续复用登录前的试听或低音质缓存。
    #[must_use]
    pub fn with_secret_change_hook(mut self, hook: SecretChangeHook) -> Self {
        self.secret_change_hook = Some(hook);
        self
    }

    #[must_use]
    pub fn into_logs(self) -> Vec<String> {
        self.logs
    }

    fn append_log_file(&self, line: &str) {
        let Some(path) = &self.log_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let truncate = fs::metadata(path)
            .is_ok_and(|meta| meta.len().saturating_add(line.len() as u64) > MAX_PLUGIN_LOG_BYTES);
        let mut options = OpenOptions::new();
        options.create(true).write(true);
        if truncate {
            options.truncate(true);
        } else {
            options.append(true);
        }
        if let Ok(mut file) = options.open(path) {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs());
            let _ = writeln!(file, "{ts} {line}");
        }
    }
}

impl TypesHost for HostState {}

impl HttpHost for HostState {
    fn fetch(
        &mut self,
        method: String,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    ) -> Result<Response, String> {
        let response = self
            .http
            .fetch(HostRequest {
                method,
                url,
                headers,
                body,
            })
            .map_err(|error| error.to_string())?;
        Ok(Response {
            status: response.status,
            headers: response.headers,
            body: response.body,
        })
    }
}

impl SettingsHost for HostState {
    fn get(&mut self, key: String) -> Option<String> {
        self.config.get_string(&key)
    }

    fn list_keys(&mut self) -> Vec<String> {
        self.config.keys()
    }
}

impl StorageHost for HostState {
    fn read(&mut self, key: String) -> Result<Option<Vec<u8>>, String> {
        self.gate
            .require(Permission::Storage)
            .map_err(|error| error.to_string())?;
        self.storage.read(&key).map_err(|error| error.to_string())
    }

    fn write(&mut self, key: String, value: Vec<u8>) -> Result<(), String> {
        self.gate
            .require(Permission::Storage)
            .map_err(|error| error.to_string())?;
        if value.len() > MAX_STORAGE_VALUE_BYTES {
            return Err(format!("单个存储值超过 {MAX_STORAGE_VALUE_BYTES} 字节上限"));
        }
        // 配额检查与写入必须在同一个存储锁内完成；控制面与 `#stream` 实例
        // 并发写同一插件目录时，分开检查会一起越过键数与总字节上限。
        self.storage
            .write_checked(
                &key,
                &value,
                MAX_STORAGE_VALUE_BYTES,
                MAX_STORAGE_KEYS,
                MAX_STORAGE_TOTAL_BYTES,
            )
            .map_err(|error| error.to_string())
    }

    fn remove(&mut self, key: String) -> Result<(), String> {
        self.gate
            .require(Permission::Storage)
            .map_err(|error| error.to_string())?;
        self.storage.remove(&key).map_err(|error| error.to_string())
    }

    fn list_keys(&mut self) -> Result<Vec<String>, String> {
        self.gate
            .require(Permission::Storage)
            .map_err(|error| error.to_string())?;
        self.storage.list().map_err(|error| error.to_string())
    }
}

impl SecretsHost for HostState {
    fn get(&mut self, key: String) -> Result<Option<String>, String> {
        self.gate
            .require(Permission::Secrets)
            .map_err(|error| error.to_string())?;
        self.secrets.get(&key)
    }

    fn set(&mut self, key: String, value: String) -> Result<(), String> {
        self.gate
            .require(Permission::Secrets)
            .map_err(|error| error.to_string())?;
        let key_valid = !key.is_empty()
            && key.len() <= MAX_SECRET_KEY_BYTES
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
        if !key_valid {
            return Err("凭据键名非法或过长".to_owned());
        }
        if value.len() > MAX_SECRET_VALUE_BYTES {
            return Err(format!("凭据值超过 {MAX_SECRET_VALUE_BYTES} 字节上限"));
        }
        // 先记录键（写索引会串行化并强制单插件键数上限），再写入系统凭据库。
        // 反过来的顺序会在索引写失败时留下无法被卸载清理的孤儿凭据。
        let data_dir = self
            .storage
            .root()
            .parent()
            .map(std::path::Path::to_path_buf);
        let mut newly_recorded = false;
        if let Some(data_dir) = &data_dir {
            // 已有索引项在更新失败时不能删，否则会把仍然存在的旧凭据变成孤儿。
            newly_recorded = !capstan_plugin_host::recorded_secret_keys(data_dir)
                .iter()
                .any(|recorded| recorded == &key);
            capstan_plugin_host::record_secret_key(data_dir, &key)
                .map_err(|error| format!("记录凭据键 {key} 失败：{error}"))?;
        }
        if let Err(error) = self.secrets.set(&key, &value) {
            // 系统凭据写入失败（例如 Windows 单条长度限制）时必须回滚索引，
            // 否则这个键会永久占掉 `MAX_SECRET_KEYS` 配额却没有任何对应凭据。
            if newly_recorded
                && let Some(data_dir) = &data_dir
                && let Err(rollback) = capstan_plugin_host::remove_secret_key(data_dir, &key)
            {
                log::warn!("回滚凭据索引 {key} 失败：{rollback}");
            }
            return Err(error);
        }
        if let Some(hook) = &self.secret_change_hook {
            hook(&self.plugin_id);
        }
        Ok(())
    }

    fn delete(&mut self, key: String) -> Result<(), String> {
        self.gate
            .require(Permission::Secrets)
            .map_err(|error| error.to_string())?;
        self.secrets.delete(&key)?;
        if let Some(hook) = &self.secret_change_hook {
            hook(&self.plugin_id);
        }
        // 系统凭据删除成功后再同步移除索引；否则残留索引会占用单插件键数上限。
        if let Some(data_dir) = self
            .storage
            .root()
            .parent()
            .map(std::path::Path::to_path_buf)
        {
            capstan_plugin_host::remove_secret_key(&data_dir, &key)
                .map_err(|error| format!("移除凭据键 {key} 索引失败：{error}"))?;
        }
        Ok(())
    }
}

impl LogHost for HostState {
    fn log(&mut self, level: String, message: String) {
        // 前缀也占单行上限，先把消息截到「上限减前缀」，否则截到 8192 再拼前缀必然超限，
        // 整条日志会被下面的长度检查静默丢掉。层级名本身的长度也先压住。
        let level = escape_log(&level, MAX_LOG_LEVEL_BYTES);
        let prefix = format!("[{level}] ");
        let budget = MAX_LOG_LINE_BYTES.saturating_sub(prefix.len());
        let message = escape_log(&message, budget);
        let line = format!("{prefix}{message}");
        debug_assert!(line.len() <= MAX_LOG_LINE_BYTES, "日志行必须落在单行上限内");
        while self.logs_bytes.saturating_add(line.len()) > MAX_LOG_TOTAL_BYTES {
            let Some(dropped) = self.logs.first() else {
                break;
            };
            self.logs_bytes = self.logs_bytes.saturating_sub(dropped.len());
            self.logs.remove(0);
        }
        self.logs_bytes = self.logs_bytes.saturating_add(line.len());
        self.append_log_file(&line);
        self.logs.push(line);
    }
}

/// 截断到 `budget` 字节，并保证不切断 UTF-8 字符边界。`\n` `\r` `\t`
/// 会被转义，否则一条日志能伪装成多条。
fn escape_log(text: &str, budget: usize) -> String {
    let mut escaped = String::with_capacity(text.len().min(budget));
    for character in text.chars() {
        let piece = match character {
            '\n' => "\\n",
            '\r' => "\\r",
            '\t' => "\\t",
            other => {
                if escaped.len() + other.len_utf8() > budget {
                    break;
                }
                escaped.push(other);
                continue;
            }
        };
        if escaped.len() + piece.len() > budget {
            break;
        }
        escaped.push_str(piece);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use capstan_plugin_api::{PermissionSet, PermissionSpec};
    use capstan_plugin_host::HttpLimits;

    use super::*;

    struct FailingVault;

    impl SecretVault for FailingVault {
        fn get(&self, _key: &str) -> Result<Option<String>, String> {
            Ok(None)
        }

        fn set(&self, _key: &str, _value: &str) -> Result<(), String> {
            Err("系统凭据库写入失败".to_owned())
        }

        fn delete(&self, _key: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn host_state(root: &Path, vault: Arc<dyn SecretVault>) -> HostState {
        let spec = PermissionSpec {
            secrets: true,
            ..PermissionSpec::default()
        };
        let gate = PermissionGate::new(
            "com.example.secret",
            PermissionSet::from_spec(&spec).expect("权限"),
        );
        HostState::new(
            "com.example.secret",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP 代理"),
            PluginConfig::new(),
            PluginStorage::open(root.join("plugins-data/com.example.secret/storage"))
                .expect("存储"),
            vault,
            None,
        )
    }

    #[test]
    fn rolls_back_secret_index_when_system_vault_write_fails() {
        let temp = tempfile::tempdir().expect("临时目录");
        let mut state = host_state(temp.path(), Arc::new(FailingVault));

        let error = SecretsHost::set(&mut state, "token".to_owned(), "value".to_owned())
            .expect_err("模拟的系统凭据写入失败必须向上返回");
        assert!(error.contains("系统凭据库写入失败"), "{error}");

        let plugin_data = temp.path().join("plugins-data").join("com.example.secret");
        assert!(
            capstan_plugin_host::recorded_secret_keys(&plugin_data).is_empty(),
            "写入失败后必须回滚索引，不能永久占用凭据键配额"
        );
    }

    #[test]
    fn rejects_secret_values_above_the_windows_blob_safe_limit() {
        let temp = tempfile::tempdir().expect("临时目录");
        let mut state = host_state(
            temp.path(),
            Arc::new(capstan_plugin_host::MemoryVault::default()),
        );
        let plugin_data = temp.path().join("plugins-data").join("com.example.secret");

        let over = "x".repeat(MAX_SECRET_VALUE_BYTES + 1);
        assert!(
            SecretsHost::set(&mut state, "token".to_owned(), over).is_err(),
            "超过 Windows 凭据 blob 安全上限的值必须拒绝"
        );
        assert!(capstan_plugin_host::recorded_secret_keys(&plugin_data).is_empty());

        let exact = "x".repeat(MAX_SECRET_VALUE_BYTES);
        SecretsHost::set(&mut state, "token".to_owned(), exact).expect("上限内的值应可写入");
        assert_eq!(
            capstan_plugin_host::recorded_secret_keys(&plugin_data),
            vec!["token".to_owned()]
        );
    }
}
