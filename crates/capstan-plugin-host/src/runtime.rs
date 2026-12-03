//! 插件运行时管理器：把注册表、安全模式、熔断看门狗、事件总线与可注入的 WASM 后端串成闭环。
//!
//! 本模块不依赖 `wasmtime`：`capstan-plugin-wasm` 实现 [`PluginRuntimeBackend`]，
//! 由 `capstan-app` 在二进制装配层注入，`capstan-ui` 只面对 [`PluginHostManager`]。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use capstan_pkg::SourceRecord;
use capstan_plugin_api::{PermissionSet, PluginId};

use crate::bus::EventBus;
use crate::config::PluginConfig;
use crate::error::HostError;
use crate::http::HttpLimits;
use crate::plugin::LoadedPlugin;
use crate::registry::PluginRegistry;
use crate::safe_mode::SafeMode;
use crate::watchdog::{Watchdog, WatchdogConfig};

/// 运行时后端抽象。`capstan-plugin-wasm` 实现它并在二进制入口注入。
pub trait PluginRuntimeBackend: Send + Sync {
    /// 编译并校验 Component 入口文件，同时在隔离 `Store` 中完成一次链接与实例化检查。
    fn validate_and_probe(
        &self,
        plugin: &LoadedPlugin,
        data_root: &Path,
        logs_root: &Path,
        config: &PluginConfig,
        limits: &HttpLimits,
    ) -> Result<(), String>;
}

/// 面向 UI 的单插件运行状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginRuntimeState {
    Disabled,
    Ready,
    SafeModeDisabled,
    Tripped { reason: String, failures: u32 },
    LoadError(String),
}

/// 设置页列表项快照。
#[derive(Clone, Debug)]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub permissions: String,
    pub permission_set: Option<PermissionSet>,
    pub settings_count: usize,
    pub source_repo: Option<String>,
    pub can_check_update: bool,
    pub runtime_state: PluginRuntimeState,
}

#[derive(Debug)]
struct WatchdogSlot {
    watchdog: Watchdog,
    last_error: Option<String>,
}

impl Default for WatchdogSlot {
    fn default() -> Self {
        Self {
            watchdog: Watchdog::new(WatchdogConfig::default()),
            last_error: None,
        }
    }
}

struct ManagerState {
    registry: PluginRegistry,
    watchdogs: BTreeMap<PluginId, WatchdogSlot>,
}

/// 跨 UI 与后台任务共享的插件宿主管理器。
pub struct PluginHostManager {
    plugins_dir: PathBuf,
    data_dir: PathBuf,
    logs_dir: PathBuf,
    host_api: String,
    host_capstan: String,
    safe_mode: SafeMode,
    events: EventBus,
    limits: HttpLimits,
    backend: Option<Arc<dyn PluginRuntimeBackend>>,
    state: Mutex<ManagerState>,
}

impl PluginHostManager {
    pub fn open(
        app_data_dir: &Path,
        host_api: impl Into<String>,
        host_capstan: impl Into<String>,
        safe_mode: SafeMode,
        backend: Option<Arc<dyn PluginRuntimeBackend>>,
    ) -> Result<Self, HostError> {
        let plugins_dir = app_data_dir.join("plugins");
        let data_dir = app_data_dir.join("plugins-data");
        let logs_dir = app_data_dir.join("logs").join("plugins");
        let host_api = host_api.into();
        let host_capstan = host_capstan.into();
        let registry = PluginRegistry::load(&plugins_dir, &host_api, &host_capstan)?;
        Ok(Self {
            plugins_dir,
            data_dir,
            logs_dir,
            host_api,
            host_capstan,
            safe_mode,
            events: EventBus::new(256),
            limits: HttpLimits::default(),
            backend,
            state: Mutex::new(ManagerState {
                registry,
                watchdogs: BTreeMap::new(),
            }),
        })
    }

    #[must_use]
    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    #[must_use]
    pub fn logs_dir(&self) -> &Path {
        &self.logs_dir
    }

    #[must_use]
    pub fn host_api(&self) -> &str {
        &self.host_api
    }

    #[must_use]
    pub fn host_capstan(&self) -> &str {
        &self.host_capstan
    }

    #[must_use]
    pub fn safe_mode(&self) -> &SafeMode {
        &self.safe_mode
    }

    #[must_use]
    pub fn events(&self) -> &EventBus {
        &self.events
    }

    /// 唯一真源：插件声明式设置始终持久化在 `plugins-data/<id>/config.json`，
    /// 避免插件升级替换 `plugins/<id>/` 时把用户设置一起清空。
    #[must_use]
    pub fn config_path_for(&self, plugin_id: &str) -> PathBuf {
        self.data_dir.join(plugin_id).join("config.json")
    }

    #[must_use]
    pub fn log_path_for(&self, plugin_id: &str) -> PathBuf {
        self.logs_dir.join(format!("{plugin_id}.log"))
    }

    /// 扫描磁盘并刷新注册表（安装、更新或卸载后调用）。
    pub fn refresh(&self) -> Result<(), HostError> {
        let registry = PluginRegistry::load(&self.plugins_dir, &self.host_api, &self.host_capstan)?;
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.registry = registry;
        Ok(())
    }

    /// 返回所有已安装插件（含清单加载失败的损坏目录）的 UI 展示快照。
    #[must_use]
    pub fn list_summaries(&self) -> Vec<PluginSummary> {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let mut rows: Vec<PluginSummary> = guard
            .registry
            .list()
            .into_iter()
            .map(|plugin| {
                let enabled = guard.registry.is_enabled(plugin.id());
                let slot = guard.watchdogs.get(plugin.id());
                let runtime_state = if self.safe_mode.enabled {
                    PluginRuntimeState::SafeModeDisabled
                } else if let Some(slot) = slot
                    && !slot.watchdog.allows(now)
                {
                    PluginRuntimeState::Tripped {
                        reason: slot
                            .last_error
                            .clone()
                            .unwrap_or_else(|| "连续异常，熔断冷却中".to_owned()),
                        failures: slot.watchdog.failures(),
                    }
                } else if enabled {
                    PluginRuntimeState::Ready
                } else if let Some(error) = slot.and_then(|slot| slot.last_error.as_ref()) {
                    PluginRuntimeState::LoadError(error.clone())
                } else {
                    PluginRuntimeState::Disabled
                };
                let source = SourceRecord::load(&plugin.root).ok().flatten();
                let can_check_update = source
                    .as_ref()
                    .is_some_and(|record| record.provider != capstan_pkg::Provider::Local);
                PluginSummary {
                    id: plugin.id().to_string(),
                    name: plugin.manifest.name.clone(),
                    version: plugin.manifest.version.to_string(),
                    enabled: enabled && !self.safe_mode.enabled,
                    permissions: plugin.permissions.to_string(),
                    permission_set: Some(plugin.permissions.clone()),
                    settings_count: plugin.manifest.settings.len(),
                    source_repo: source.map(|record| record.repo_url),
                    can_check_update,
                    runtime_state,
                }
            })
            .collect();

        for (dir_name, error) in guard.registry.load_errors() {
            rows.push(PluginSummary {
                id: dir_name.clone(),
                name: format!("{dir_name}（加载失败）"),
                version: "-".to_owned(),
                enabled: false,
                permissions: String::new(),
                permission_set: None,
                settings_count: 0,
                source_repo: None,
                can_check_update: false,
                runtime_state: PluginRuntimeState::LoadError(error.clone()),
            });
        }
        rows
    }

    pub fn load_config(&self, id: &PluginId) -> Result<(LoadedPlugin, PluginConfig), HostError> {
        let plugin = {
            let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .registry
                .get(id)
                .cloned()
                .ok_or_else(|| HostError::NotFound(id.to_string()))?
        };
        let path = self.config_path_for(id.as_str());
        let mut config = PluginConfig::load(&path)?;
        config.apply_defaults(&plugin.manifest.settings);
        Ok((plugin, config))
    }

    pub fn save_config(&self, id: &PluginId, config: &PluginConfig) -> Result<(), HostError> {
        let path = self.config_path_for(id.as_str());
        config.save(&path)
    }

    /// 启用或停用插件。启用时先检查安全模式与看门狗，再调用 WASM 后端做真实校验与实例化探测。
    pub fn set_enabled(&self, id: &PluginId, enabled: bool) -> Result<(), HostError> {
        if enabled && self.safe_mode.enabled {
            return Err(HostError::SafeModeActive(
                self.safe_mode
                    .reason
                    .clone()
                    .unwrap_or_else(|| "安全模式".to_owned()),
            ));
        }

        let plugin = {
            let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            if enabled
                && let Some(slot) = guard.watchdogs.get(id)
                && !slot.watchdog.allows(now)
            {
                return Err(HostError::CircuitOpen {
                    plugin: id.to_string(),
                });
            }
            guard
                .registry
                .get(id)
                .cloned()
                .ok_or_else(|| HostError::NotFound(id.to_string()))?
        };

        if enabled && let Some(backend) = &self.backend {
            let mut config =
                PluginConfig::load(&self.config_path_for(id.as_str())).unwrap_or_default();
            config.apply_defaults(&plugin.manifest.settings);
            if let Err(reason) = backend.validate_and_probe(
                &plugin,
                &self.data_dir,
                &self.logs_dir,
                &config,
                &self.limits,
            ) {
                let tripped = self.record_failure(id, &reason);
                if tripped {
                    return Err(HostError::CircuitOpen {
                        plugin: id.to_string(),
                    });
                }
                return Err(HostError::Runtime(reason));
            }
            self.record_success(id);
        }

        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.registry.set_enabled(id, enabled)
    }

    /// 仅把插件标为停用（例如刚安装完成等待用户授权时调用）。
    pub fn mark_disabled(&self, id: &PluginId) -> Result<(), HostError> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = guard.registry.reload(id);
        guard.registry.set_enabled(id, false)
    }

    /// 卸载插件，同时清理 `plugins-data/<id>/` 与清单声明的系统凭据项。
    pub fn uninstall(&self, id: &PluginId, clear_secrets: bool) -> Result<PathBuf, HostError> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.watchdogs.remove(id);
        guard
            .registry
            .uninstall_with_cleanup(id, Some(&self.data_dir), clear_secrets)
    }

    /// 记录一次运行期失败；若达到熔断阈值则自动停用插件并返回 `true`。
    pub fn record_failure(&self, id: &PluginId, reason: &str) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = guard.watchdogs.entry(id.clone()).or_default();
        slot.last_error = Some(reason.to_owned());
        let tripped = slot.watchdog.record_failure(Instant::now());
        if tripped {
            let _ = guard.registry.set_enabled(id, false);
        }
        tripped
    }

    pub fn record_success(&self, id: &PluginId) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = guard.watchdogs.get_mut(id) {
            slot.watchdog.record_success();
            slot.last_error = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;

    use capstan_plugin_api::PluginId;

    use super::{PluginHostManager, PluginRuntimeBackend, PluginRuntimeState};
    use crate::config::PluginConfig;
    use crate::error::HostError;
    use crate::http::HttpLimits;
    use crate::plugin::LoadedPlugin;
    use crate::safe_mode::SafeMode;

    const MANIFEST: &str = r#"
schema_version = 1
id = "com.example.demo"
name = "Demo"
version = "1.0.0"
entrypoint = "plugin.wasm"
"#;

    struct FailingBackend;

    impl PluginRuntimeBackend for FailingBackend {
        fn validate_and_probe(
            &self,
            _plugin: &LoadedPlugin,
            _data_root: &Path,
            _logs_root: &Path,
            _config: &PluginConfig,
            _limits: &HttpLimits,
        ) -> Result<(), String> {
            Err("simulated wasm trap".to_owned())
        }
    }

    fn seed_plugin(app_dir: &Path) {
        let dir = app_dir.join("plugins").join("com.example.demo");
        fs::create_dir_all(&dir).expect("目录");
        fs::write(dir.join("manifest.toml"), MANIFEST).expect("清单");
        fs::write(dir.join("plugin.wasm"), b"\0asm").expect("入口");
    }

    #[test]
    fn stores_config_under_plugins_data_and_trips_watchdog_on_repeated_failures() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(FailingBackend)),
        )
        .expect("管理器");
        let id = PluginId::parse("com.example.demo").expect("ID");
        assert!(
            manager
                .config_path_for(id.as_str())
                .starts_with(temp.path().join("plugins-data"))
        );

        assert!(matches!(
            manager.set_enabled(&id, true),
            Err(HostError::Runtime(_))
        ));
        assert!(matches!(
            manager.set_enabled(&id, true),
            Err(HostError::Runtime(_))
        ));
        assert!(matches!(
            manager.set_enabled(&id, true),
            Err(HostError::CircuitOpen { .. })
        ));
        let rows = manager.list_summaries();
        assert!(matches!(
            rows[0].runtime_state,
            PluginRuntimeState::Tripped { failures: 3, .. }
        ));
    }

    #[test]
    fn safe_mode_blocks_enabling_plugins() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode {
                enabled: true,
                reason: Some("测试安全模式".to_owned()),
            },
            None,
        )
        .expect("管理器");
        let id = PluginId::parse("com.example.demo").expect("ID");
        assert!(matches!(
            manager.set_enabled(&id, true),
            Err(HostError::SafeModeActive(_))
        ));
        assert_eq!(
            manager.list_summaries()[0].runtime_state,
            PluginRuntimeState::SafeModeDisabled
        );
    }
}
