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
    CallError, CallErrorKind, CustomByteStreamReader, OpenedCustomStream, OpenedStream,
    PluginAudioDecoder, PluginAudioStreamInfo, PluginCall, PluginDecodedChunk, PluginHostManager,
    PluginLyricDocument, PluginLyricLine, PluginLyricWord, PluginPageEntry, PluginRuntimeBackend,
    PluginRuntimeState, PluginSearchGroup, PluginSourceEntry, PluginStatusOverview, PluginSummary,
    SecretChangeHook, StreamFailureHook,
};
pub use safe_mode::{SafeMode, StartupCrashGuard};
pub use secrets::{
    KeyringVault, MAX_SECRET_VALUE_BYTES, MemoryVault, SecretVault, record_secret_key,
    recorded_secret_keys, remove_secret_key,
};
pub use storage::PluginStorage;
pub use watchdog::{Watchdog, WatchdogConfig};

use std::sync::atomic::{AtomicU64, Ordering};

/// 进程内原子序号。只靠 PID 作临时文件名时，同进程多线程写同一个键会碰撞。
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 生成 `pid.seq` 形式的临时文件后缀，`seq` 在进程内全局递增。
pub(crate) fn temp_suffix() -> String {
    format!(
        "{}.{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}
