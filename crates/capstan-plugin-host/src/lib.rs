//! 插件宿主，把注册表、权限门控、HTTP 代理、存储、凭据与熔断器装在一起。
//! 本 crate 不依赖 GPUI，也不依赖 `wasmtime`。WASM 实例由 `capstan-plugin-wasm`
//! 通过 trait 注入，宿主策略可以脱离运行时单独测试。

pub mod config;
pub mod error;
pub mod event_queue;
pub mod gate;
pub mod http;
pub mod plugin;
pub mod registry;
pub mod runtime;
pub mod safe_mode;
pub mod secrets;
pub mod storage;
pub mod watchdog;

pub use config::PluginConfig;
pub use error::HostError;
pub use event_queue::EventDispatcher;
pub use gate::{PermissionGate, is_private_or_local_host, is_private_or_local_ip};
pub use http::{HostRequest, HostResponse, HttpLimits, HttpProxy};
pub use plugin::LoadedPlugin;
pub use registry::PluginRegistry;
pub use runtime::{
    CallError, CallErrorKind, CustomByteStreamReader, OpenedCustomStream, OpenedStream, PluginCall,
    PluginHostManager, PluginLyricDocument, PluginLyricLine, PluginLyricWord, PluginPageEntry,
    PluginRuntimeBackend, PluginRuntimeState, PluginSearchGroup, PluginSourceEntry,
    PluginStatusOverview, PluginSummary,
};
pub use safe_mode::{SafeMode, StartupCrashGuard};
pub use secrets::{
    KeyringVault, MemoryVault, SecretVault, record_secret_key, recorded_secret_keys,
};
pub use storage::PluginStorage;
pub use watchdog::{Watchdog, WatchdogConfig};
