//! 已安装插件注册表。扫描 `<plugins>/<id>/manifest.toml`，禁用状态记在
//! 独立 JSON 文件里；卸载只删除注册表根目录下的插件目录。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use capstan_plugin_api::{PluginId, PluginManifest, SettingKind};
use serde::{Deserialize, Serialize};

use crate::error::HostError;
use crate::plugin::LoadedPlugin;
use crate::secrets::{KeyringVault, SecretVault};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct DisabledList {
    #[serde(default)]
    ids: BTreeSet<String>,
}

#[derive(Debug)]
pub struct PluginRegistry {
    root: PathBuf,
    host_api: String,
    host_capstan: String,
    plugins: BTreeMap<PluginId, LoadedPlugin>,
    disabled: BTreeSet<PluginId>,
    /// 加载失败的目录名与原因，便于设置页展示故障插件而不拖垮整个列表。
    load_errors: BTreeMap<String, String>,
}

impl PluginRegistry {
    pub fn load(
        root: impl Into<PathBuf>,
        host_api: impl Into<String>,
        host_capstan: impl Into<String>,
    ) -> Result<Self, HostError> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(|source| HostError::io(&root, source))?;
        let host_api = host_api.into();
        let host_capstan = host_capstan.into();
        let disabled = load_disabled(&root)?;
        let mut plugins = BTreeMap::new();
        let mut load_errors = BTreeMap::new();
        let entries = fs::read_dir(&root).map_err(|source| HostError::io(&root, source))?;
        for entry in entries {
            let entry = entry.map_err(|source| HostError::io(&root, source))?;
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            // 一个坏插件不能拖垮整个列表，但保留错误原因供 UI 展示。
            match LoadedPlugin::load(&entry.path(), &host_api, &host_capstan) {
                Ok(plugin) => {
                    let id = plugin.id().clone();
                    // 目录名必须与清单 ID 一致：reload / uninstall / set_enabled 都按
                    // `root/<id>` 定位目录，改名后的目录会变成加载得到却管不了的幽灵插件。
                    if name != id.as_str() {
                        load_errors.insert(
                            id.to_string(),
                            format!("插件目录名 {name} 与清单 ID {id} 不一致"),
                        );
                        continue;
                    }
                    if plugins.contains_key(&id) {
                        load_errors.insert(id.to_string(), format!("插件 ID {id} 重复出现"));
                        continue;
                    }
                    plugins.insert(id, plugin);
                }
                Err(error) => {
                    // 能解析出插件 ID 时按 ID 记录，保证 reload/set_enabled/uninstall 与
                    // 首次扫描使用同一个键；清单本身损坏时才退回目录名。
                    let key = error_key(&entry.path(), &name);
                    load_errors.insert(key, error.to_string());
                }
            }
        }
        Ok(Self {
            root,
            host_api,
            host_capstan,
            plugins,
            disabled,
            load_errors,
        })
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn list(&self) -> Vec<&LoadedPlugin> {
        self.plugins.values().collect()
    }

    #[must_use]
    pub fn load_errors(&self) -> &BTreeMap<String, String> {
        &self.load_errors
    }

    #[must_use]
    pub fn get(&self, id: &PluginId) -> Option<&LoadedPlugin> {
        self.plugins.get(id)
    }

    #[must_use]
    pub fn is_enabled(&self, id: &PluginId) -> bool {
        self.plugins.contains_key(id) && !self.disabled.contains(id)
    }

    /// 取不到插件时该报什么错。目录存在但加载失败时带出真实原因，
    /// 避免统一报 `NotFound` 掩盖版本不符、清单损坏等问题。
    #[must_use]
    pub fn missing_error(&self, id: &PluginId) -> HostError {
        match self.load_errors.get(id.as_str()) {
            Some(reason) => HostError::LoadFailed {
                plugin: id.to_string(),
                reason: reason.clone(),
            },
            None => HostError::NotFound(id.to_string()),
        }
    }

    pub fn set_enabled(&mut self, id: &PluginId, enabled: bool) -> Result<(), HostError> {
        if !self.plugins.contains_key(id) {
            return Err(self.missing_error(id));
        }
        if enabled {
            self.disabled.remove(id);
        } else {
            self.disabled.insert(id.clone());
        }
        self.save_disabled()
    }

    /// 重新读取一个目录，用于安装完成后的热挂载。
    pub fn reload(&mut self, id: &PluginId) -> Result<(), HostError> {
        let root = self.root.join(id.as_str());
        match LoadedPlugin::load(&root, &self.host_api, &self.host_capstan) {
            Ok(plugin) => {
                // 热挂载同样校验目录名与清单 ID，避免把另一个插件塞进这个 ID 的槽位。
                if plugin.id() != id {
                    let error = HostError::LoadFailed {
                        plugin: id.to_string(),
                        reason: format!("清单 ID {} 与目录名 {id} 不一致", plugin.id()),
                    };
                    self.load_errors
                        .insert(id.as_str().to_owned(), error.to_string());
                    return Err(error);
                }
                self.load_errors.remove(id.as_str());
                self.plugins.insert(id.clone(), plugin);
                Ok(())
            }
            Err(error) => {
                self.load_errors
                    .insert(id.as_str().to_owned(), error.to_string());
                Err(error)
            }
        }
    }

    /// 卸载：只允许删除注册表根目录内的子目录。
    pub fn uninstall(&mut self, id: &PluginId) -> Result<PathBuf, HostError> {
        self.uninstall_with_cleanup(id, None, false)
    }

    /// 卸载并可选清理 `plugins-data/<id>/` 以及清单声明的系统凭据项。
    pub fn uninstall_with_cleanup(
        &mut self,
        id: &PluginId,
        data_root: Option<&Path>,
        clear_secrets: bool,
    ) -> Result<PathBuf, HostError> {
        let root = self.root.join(id.as_str());
        if !root.starts_with(&self.root) || !root.exists() {
            return Err(HostError::NotFound(id.to_string()));
        }
        if clear_secrets {
            let vault = KeyringVault::for_plugin(id.as_str());
            let mut keys = BTreeSet::new();
            if let Some(plugin) = self.plugins.get(id) {
                for schema in &plugin.manifest.settings {
                    if matches!(schema.kind, SettingKind::Secret) {
                        keys.insert(schema.key.clone());
                    }
                }
            }
            // 插件可以用任意键名写入系统凭据库，清单里的声明只是一部分。
            if let Some(data_root) = data_root {
                keys.extend(crate::secrets::recorded_secret_keys(
                    &data_root.join(id.as_str()),
                ));
            }
            for key in keys {
                let _ = vault.delete(&key);
            }
        }
        fs::remove_dir_all(&root).map_err(|source| HostError::io(&root, source))?;
        if let Some(data_root) = data_root {
            let data_dir = data_root.join(id.as_str());
            if data_dir.starts_with(data_root) && data_dir.exists() {
                let _ = fs::remove_dir_all(&data_dir);
            }
        }
        self.plugins.remove(id);
        self.disabled.remove(id);
        self.load_errors.remove(id.as_str());
        self.save_disabled()?;
        Ok(root)
    }

    fn save_disabled(&self) -> Result<(), HostError> {
        let path = self.root.join(".disabled.json");
        let list = DisabledList {
            ids: self
                .disabled
                .iter()
                .map(|id| id.as_str().to_owned())
                .collect(),
        };
        let json = serde_json::to_vec_pretty(&list)
            .map_err(|error| HostError::Config(error.to_string()))?;
        let tmp = self
            .root
            .join(format!(".disabled.{}.tmp", crate::temp_suffix()));
        fs::write(&tmp, json).map_err(|source| HostError::io(&tmp, source))?;
        fs::rename(&tmp, &path).map_err(|source| {
            let _ = fs::remove_file(&tmp);
            HostError::io(path, source)
        })
    }
}

/// 加载失败条目使用的索引键：清单能解析时优先用插件 ID，否则退回目录名。
fn error_key(dir: &Path, dir_name: &str) -> String {
    let manifest_path = dir.join("manifest.toml");
    match fs::metadata(&manifest_path) {
        Ok(meta) if meta.len() <= crate::plugin::MAX_MANIFEST_BYTES => {}
        _ => return dir_name.to_owned(),
    }
    fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|source| PluginManifest::parse(&source).ok())
        .map_or_else(|| dir_name.to_owned(), |manifest| manifest.id.to_string())
}

fn load_disabled(root: &Path) -> Result<BTreeSet<PluginId>, HostError> {
    let path = root.join(".disabled.json");
    let source = match fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BTreeSet::new());
        }
        Err(source) => return Err(HostError::io(path, source)),
    };
    let list: DisabledList =
        serde_json::from_str(&source).map_err(|error| HostError::Config(error.to_string()))?;
    Ok(list
        .ids
        .into_iter()
        .filter_map(|id| PluginId::parse(id).ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use capstan_plugin_api::PluginId;

    use crate::error::HostError;

    use super::PluginRegistry;

    const MANIFEST: &str = r#"
schema_version = 1
id = "com.example.test"
name = "Test"
version = "1.0.0"
entrypoint = "plugin.wasm"
"#;

    #[test]
    fn loads_disables_and_uninstalls_only_managed_directories() {
        let temp = tempfile::tempdir().expect("临时目录");
        let dir = temp.path().join("com.example.test");
        fs::create_dir_all(&dir).expect("目录");
        fs::write(dir.join("manifest.toml"), MANIFEST).expect("清单");
        fs::write(dir.join("plugin.wasm"), b"\0asm").expect("入口");

        let mut registry = PluginRegistry::load(temp.path(), "0.1.0", "0.9.0").expect("注册表");
        let id = registry.list()[0].id().clone();
        assert!(registry.is_enabled(&id));
        registry.set_enabled(&id, false).expect("禁用");
        assert!(!registry.is_enabled(&id));

        let mut reloaded = PluginRegistry::load(temp.path(), "0.1.0", "0.9.0").expect("重载");
        assert!(!reloaded.is_enabled(&id), "禁用状态必须持久化");
        reloaded.uninstall(&id).expect("卸载");
        assert!(!dir.exists());
    }

    #[test]
    fn enabling_unloaded_plugin_reports_the_load_error() {
        let temp = tempfile::tempdir().expect("临时目录");
        let dir = temp.path().join("com.example.future");
        fs::create_dir_all(&dir).expect("目录");
        fs::write(
            dir.join("manifest.toml"),
            r#"
schema_version = 1
id = "com.example.future"
name = "Future"
version = "1.0.0"
min_capstan_version = "9.0.0"
entrypoint = "plugin.wasm"
"#,
        )
        .expect("清单");
        fs::write(dir.join("plugin.wasm"), b"\0asm").expect("入口");

        let mut registry = PluginRegistry::load(temp.path(), "0.1.0", "0.9.0").expect("注册表");
        let id = PluginId::parse("com.example.future").expect("ID");
        match registry.set_enabled(&id, true) {
            Err(HostError::LoadFailed { plugin, reason }) => {
                assert_eq!(plugin, "com.example.future");
                assert!(reason.contains("9.0.0"), "应保留真实原因：{reason}");
            }
            other => panic!("应返回加载失败而非 NotFound：{other:?}"),
        }
    }

    #[test]
    fn load_errors_are_keyed_by_plugin_id_even_when_directory_differs() {
        let temp = tempfile::tempdir().expect("临时目录");
        let dir = temp.path().join("manually-renamed-dir");
        fs::create_dir_all(&dir).expect("目录");
        fs::write(
            dir.join("manifest.toml"),
            r#"
schema_version = 1
id = "com.example.mismatch"
name = "Mismatch"
version = "1.0.0"
min_capstan_version = "9.0.0"
entrypoint = "plugin.wasm"
"#,
        )
        .expect("清单");
        fs::write(dir.join("plugin.wasm"), b"\0asm").expect("入口");

        let mut registry = PluginRegistry::load(temp.path(), "0.1.0", "0.9.0").expect("注册表");
        assert!(registry.load_errors().contains_key("com.example.mismatch"));
        assert!(!registry.load_errors().contains_key("manually-renamed-dir"));
        let id = PluginId::parse("com.example.mismatch").expect("ID");
        assert!(matches!(
            registry.set_enabled(&id, true),
            Err(HostError::LoadFailed { .. })
        ));
    }
}
