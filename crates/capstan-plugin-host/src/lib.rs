//! 插件宿主，把注册表、权限门控、HTTP 代理、存储、凭据与熔断器装在一起。
//! 本 crate 不依赖 GPUI，也不依赖 `wasmtime`。WASM 实例由 `capstan-plugin-wasm`
//! 通过 trait 注入，宿主策略可以脱离运行时单独测试。

pub mod bus;
pub mod config;
pub mod error;
pub mod gate;
pub mod http;
pub mod plugin;
pub mod registry;
pub mod runtime;
pub mod safe_mode;
pub mod secrets;
pub mod storage;
pub mod watchdog;

use std::path::PathBuf;
use std::sync::Arc;

pub use bus::EventBus;
pub use config::PluginConfig;
pub use error::HostError;
pub use gate::{PermissionGate, is_private_or_local_host, is_private_or_local_ip};
pub use http::{HostRequest, HostResponse, HttpLimits, HttpProxy};
pub use plugin::LoadedPlugin;
pub use registry::PluginRegistry;
pub use runtime::{
    CustomByteStreamReader, OpenedCustomStream, OpenedStream, PluginCall, PluginHostManager,
    PluginLyricDocument, PluginLyricLine, PluginLyricWord, PluginPageEntry, PluginRuntimeBackend,
    PluginRuntimeState, PluginSearchGroup, PluginSourceEntry, PluginStatusOverview, PluginSummary,
};
pub use safe_mode::{SafeMode, StartupCrashGuard};
pub use secrets::{KeyringVault, MemoryVault, SecretVault};
pub use storage::PluginStorage;
pub use watchdog::{Watchdog, WatchdogConfig};

/// 一个插件在宿主机上的全部伴生资源。运行期对象不跨线程共享，
/// 只有 HTTP 代理与事件总线内部使用 `Arc`。
pub struct PluginContext {
    pub plugin: LoadedPlugin,
    pub gate: PermissionGate,
    pub http: HttpProxy,
    pub storage: PluginStorage,
    pub secrets: Arc<dyn SecretVault>,
    pub config: PluginConfig,
    pub config_path: PathBuf,
    pub events: EventBus,
    pub watchdog: Watchdog,
}

impl PluginContext {
    pub fn open(
        plugin: LoadedPlugin,
        data_root: &std::path::Path,
        events: EventBus,
        limits: HttpLimits,
    ) -> Result<Self, HostError> {
        let plugin_root = data_root.join(plugin.id().as_str());
        let storage = PluginStorage::open(plugin_root.join("storage"))?;
        let config_path = plugin_root.join("config.json");
        let mut config = PluginConfig::load(&config_path)?;
        config.apply_defaults(&plugin.manifest.settings);
        let gate = PermissionGate::new(plugin.id().to_string(), plugin.permissions.clone());
        let http = HttpProxy::new(gate.clone(), limits)?;
        let secrets: Arc<dyn SecretVault> =
            Arc::new(KeyringVault::for_plugin(plugin.id().as_str()));
        Ok(Self {
            plugin,
            gate,
            http,
            storage,
            secrets,
            config,
            config_path,
            events,
            watchdog: Watchdog::new(WatchdogConfig::default()),
        })
    }

    pub fn save_config(&self) -> Result<(), HostError> {
        self.config.save(&self.config_path)
    }
}

/// 跨插件共享的宿主服务。
#[derive(Clone)]
pub struct HostServices {
    pub events: EventBus,
    pub secrets: Arc<dyn SecretVault>,
    pub limits: HttpLimits,
}

impl Default for HostServices {
    fn default() -> Self {
        Self {
            events: EventBus::new(256),
            secrets: Arc::new(MemoryVault::default()),
            limits: HttpLimits::default(),
        }
    }
}
