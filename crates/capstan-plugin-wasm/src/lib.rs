//! WASM 插件运行时边界，提供 Component Model 编译与校验、完整 WIT 绑定调用以及
//! epoch 超时中断。所有实例共享一个 epoch ticker，实例化与每次导出调用前都会设置
//! deadline，死循环或长时间占用会被 trap，不会卡住 UI 或音频线程。本 crate 不依赖 GPUI。

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use capstan_plugin_host::{
    CallError, CallErrorKind, CustomByteStreamReader, HttpLimits, HttpProxy, KeyringVault,
    LoadedPlugin, OpenedCustomStream, OpenedStream, PermissionGate, PluginCall, PluginConfig,
    PluginLyricDocument, PluginLyricLine, PluginLyricWord, PluginRuntimeBackend, PluginStorage,
    SecretVault, StreamFailureHook,
};
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Config, Engine, Module, Store};

use capstan_plugin_api::{
    Block, Card, CardAction, HlsStream, HttpStream, MediaItem as ApiItem, MediaKind as ApiKind,
    NavPage as ApiNavPage, SourceStatus as ApiSourceStatus, StreamSpec as ApiStream, Tab,
};

mod imports;
pub use imports::HostState;

mod convert;
use convert::*;

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub mod bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "plugin",
    });
}

// 单能力 world 的绑定：宿主按组件实际导出逐个加载，未导出的能力返回 unsupported。
#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod media_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "media-source-plugin",
        with: {
            "capstan:plugin/types": crate::bindings::capstan::plugin::types,
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod decoder_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "audio-decoder-plugin",
        with: {
            "capstan:plugin/types": crate::bindings::capstan::plugin::types,
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod dsp_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "dsp-plugin",
        with: {
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod lyrics_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "lyrics-provider-plugin",
        with: {
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod metadata_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "metadata-provider-plugin",
        with: {
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod ui_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "ui-contribution-plugin",
        with: {
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod events_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "events-plugin",
        with: {
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

use bindings::Plugin as PluginBindings;
use bindings::capstan::plugin::types::{
    MediaItem as WitItem, MediaKind as WitKind, Page as WitPage, QualityPreference as WitQuality,
    StreamSpec as WitStream,
};
use bindings::exports::capstan::plugin::audio_decoder::{DecodedChunk, ProbeInfo};
use bindings::exports::capstan::plugin::dsp::{
    Parameter as DspParameter, ProcessorInfo as DspProcessorInfo,
};
use bindings::exports::capstan::plugin::events::HostEvent as WitHostEvent;
use bindings::exports::capstan::plugin::lyrics_provider::LyricDocument;
use bindings::exports::capstan::plugin::metadata_provider::{Cover, TagCompletion};
use bindings::exports::capstan::plugin::ui_contribution::{
    Block as WitBlock, BlockKind as WitBlockKind, NavPage, PageRequest as WitPageRequest,
    SourceStatus as WitSourceStatus,
};

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("WASM 文件读取失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("WASM 编译失败：{0}")]
    Compile(String),
    #[error("WASM 实例化失败：{0}")]
    Instantiate(String),
    #[error("WASM 执行失败：{0}")]
    Trap(String),
    #[error("{0}")]
    Plugin(String),
    #[error("插件超过 {0:?} 的执行预算")]
    Timeout(Duration),
    #[error("插件入口没有导出 run 函数")]
    MissingEntrypoint,
    #[error("插件包超过 {0} 字节上限")]
    TooLarge(u64),
}

/// 把 WASM 运行期错误映射成宿主熔断器可识别的分类：只有 trap/超时/实例化失败计入熔断，
/// 插件业务错误（包含网络与 HTTP 状态失败）不触发自动停用。
#[allow(clippy::needless_pass_by_value)] // `?`/`map_err` 直接持有错误值，按值接收避免额外克隆调用点。
fn call_error(error: RuntimeError) -> CallError {
    let kind = match &error {
        RuntimeError::Trap(_) => CallErrorKind::Trap,
        RuntimeError::Timeout(_) => CallErrorKind::Timeout,
        RuntimeError::Instantiate(_) => CallErrorKind::Instantiate,
        RuntimeError::Plugin(_) => CallErrorKind::Plugin,
        RuntimeError::Io(_)
        | RuntimeError::Compile(_)
        | RuntimeError::MissingEntrypoint
        | RuntimeError::TooLarge(_) => CallErrorKind::Other,
    };
    CallError::new(kind, error.to_string())
}

/// 单个插件实例的线性内存上限（256 MiB）。插件每次调用都会新建实例，
/// 若不设限，恶意组件可申请 4 GiB 线性内存把宿主直接打到 OOM。
const MAX_INSTANCE_MEMORY_BYTES: usize = 256 * 1024 * 1024;
const MAX_INSTANCE_TABLE_ELEMENTS: usize = 1_000_000;
/// 合集一次最多返回的条目数。
const MAX_BROWSE_ITEMS: usize = 10_000;
/// 单个图片块的原始字节上限（解码前的第一道门）。
const MAX_BLOCK_IMAGE_BYTES: usize = 4 * 1024 * 1024;

fn instance_limits() -> wasmtime::StoreLimits {
    wasmtime::StoreLimitsBuilder::new()
        .memory_size(MAX_INSTANCE_MEMORY_BYTES)
        .table_elements(MAX_INSTANCE_TABLE_ELEMENTS)
        .instances(16)
        .tables(16)
        // 每个实例只允许一块线性内存；`memories(4)` 会变成 4 x 256 MiB。
        .memories(1)
        .build()
}

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub timeout: Duration,
    pub max_bytes: u64,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            // 与 `HttpLimits::default().timeout`（15s）对齐并留出解密/解析余量；
            // 测试可显式传 50ms 验证死循环 epoch 中断。
            timeout: Duration::from_secs(18),
            max_bytes: 64 * 1024 * 1024,
        }
    }
}

/// 已编译、只读的插件运行时。`Engine` 与 `Linker` 均可跨线程共享；每个实例有自己的 `Store`。
pub struct PluginRuntime {
    engine: Engine,
    linker: Linker<HostState>,
    timeout: Duration,
    max_bytes: u64,
    ticker_stop: Arc<AtomicBool>,
    ticker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for PluginRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PluginRuntime")
            .field("timeout", &self.timeout)
            .field("max_bytes", &self.max_bytes)
            .finish_non_exhaustive()
    }
}

impl Drop for PluginRuntime {
    fn drop(&mut self) {
        self.ticker_stop.store(true, Ordering::Release);
        if let Some(ticker) = self.ticker.take() {
            let _ = ticker.join();
        }
    }
}

impl PluginRuntime {
    pub fn new(config: &RuntimeConfig) -> Result<Self, RuntimeError> {
        let mut engine_config = Config::new();
        engine_config.epoch_interruption(true);
        engine_config.wasm_component_model(true);
        engine_config.consume_fuel(false);
        let engine = Engine::new(&engine_config)
            .map_err(|error| RuntimeError::Compile(error.to_string()))?;
        // Linker 只依赖 Engine 与宿主导入实现，可全局复用；每个 Store 实例化时直接借用。
        let mut linker = Linker::new(&engine);
        PluginBindings::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
            .map_err(|error| RuntimeError::Instantiate(error.to_string()))?;
        let ticker_stop = Arc::new(AtomicBool::new(false));
        let ticker_engine = engine.clone();
        let stop = Arc::clone(&ticker_stop);
        let ticker = std::thread::Builder::new()
            .name("capstan-plugin-epoch".to_owned())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                    ticker_engine.increment_epoch();
                }
            })
            .map_err(RuntimeError::Io)?;
        Ok(Self {
            engine,
            linker,
            timeout: config.timeout,
            max_bytes: config.max_bytes,
            ticker_stop,
            ticker: Some(ticker),
        })
    }

    /// 校验并编译 Component Model 组件，不实例化、不执行插件代码。
    pub fn validate_component(&self, path: &Path) -> Result<Component, RuntimeError> {
        let metadata = std::fs::metadata(path)?;
        if metadata.len() > self.max_bytes {
            return Err(RuntimeError::TooLarge(metadata.len()));
        }
        Component::from_file(&self.engine, path)
            .map_err(|error| RuntimeError::Compile(error.to_string()))
    }

    /// 从内存字节编译 Component，主要给测试夹具与后续缓存加载使用。
    pub fn validate_component_bytes(&self, bytes: &[u8]) -> Result<Component, RuntimeError> {
        if bytes.len() as u64 > self.max_bytes {
            return Err(RuntimeError::TooLarge(bytes.len() as u64));
        }
        Component::new(&self.engine, bytes)
            .map_err(|error| RuntimeError::Compile(error.to_string()))
    }

    /// 用同一套 epoch 预算执行一个最小核心模块的 `run` 导出。这是宿主的探针与连通性
    /// 检查入口，也用于验证 trap 隔离；插件业务接口走 Component 绑定，不会直接调用
    /// 任意核心模块。
    pub fn probe_core(&self, wasm: &[u8]) -> Result<(), RuntimeError> {
        let module = Module::new(&self.engine, wasm)
            .map_err(|error| RuntimeError::Compile(error.to_string()))?;
        let mut store = Store::new(&self.engine, instance_limits());
        store.limiter(|limits| limits);
        let ticks = (self.timeout.as_millis() / 5).max(1) as u64;
        store.epoch_deadline_callback(|_| Err(wasmtime::Error::msg("capstan-epoch-timeout")));
        store.set_epoch_deadline(ticks);
        let instance = wasmtime::Instance::new(&mut store, &module, &[])
            .map_err(|error| RuntimeError::Instantiate(error.to_string()))?;
        let run = instance
            .get_typed_func::<(), ()>(&mut store, "run")
            .map_err(|_| RuntimeError::MissingEntrypoint)?;
        run.call(&mut store, ()).map_err(|error| {
            let debug = format!("{error:?}");
            if debug.contains("capstan-epoch-timeout") {
                RuntimeError::Timeout(self.timeout)
            } else {
                RuntimeError::Trap(debug)
            }
        })
    }

    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// 用 WIT 绑定实例化一个 Component，并挂上宿主 HTTP/设置/存储/凭据/日志。
    pub fn instantiate_component(
        &self,
        component: &Component,
        state: HostState,
    ) -> Result<PluginInstance, RuntimeError> {
        let mut state = state;
        state.limits = instance_limits();
        let mut store = Store::new(&self.engine, state);
        store.limiter(|state| &mut state.limits);
        self.arm(&mut store);
        let pre = self
            .linker
            .instantiate_pre(component)
            .map_err(|error| RuntimeError::Instantiate(error.to_string()))?;
        let instance = pre
            .instantiate(&mut store)
            .map_err(|error| RuntimeError::Instantiate(error.to_string()))?;
        // 每个能力独立加载：组件未导出该接口时对应句柄为 None，不再要求导出全部 7 个接口。
        let media = media_bindings::MediaSourcePlugin::new(&mut store, &instance).ok();
        let decoder = decoder_bindings::AudioDecoderPlugin::new(&mut store, &instance).ok();
        let dsp = dsp_bindings::DspPlugin::new(&mut store, &instance).ok();
        let lyrics = lyrics_bindings::LyricsProviderPlugin::new(&mut store, &instance).ok();
        let metadata = metadata_bindings::MetadataProviderPlugin::new(&mut store, &instance).ok();
        let ui = ui_bindings::UiContributionPlugin::new(&mut store, &instance).ok();
        let events = events_bindings::EventsPlugin::new(&mut store, &instance).ok();
        if media.is_none()
            && decoder.is_none()
            && dsp.is_none()
            && lyrics.is_none()
            && metadata.is_none()
            && ui.is_none()
            && events.is_none()
        {
            return Err(RuntimeError::Instantiate(
                "组件没有导出任何受支持的插件接口".to_owned(),
            ));
        }
        Ok(PluginInstance {
            store,
            media,
            decoder,
            dsp,
            lyrics,
            metadata,
            ui,
            events,
            timeout: self.timeout,
            deadline: None,
        })
    }

    fn arm(&self, store: &mut Store<HostState>) {
        let ticks = (self.timeout.as_millis() / 5).max(1) as u64;
        store.epoch_deadline_callback(|_| Err(wasmtime::Error::msg("capstan-epoch-timeout")));
        store.set_epoch_deadline(ticks);
    }
}

#[derive(Clone)]
struct CachedComponent {
    len: u64,
    modified: Option<SystemTime>,
    component: Component,
}

/// 单插件实例缓存上限。实例保留线性内存与初始化状态，避免每次调用重新实例化；
/// 上限同时约束常驻内存（每实例最多 256 MiB），超出后淘汰最早插入的实例。
const MAX_CACHED_INSTANCES: usize = 4;
/// 自定义字节流专用实例在缓存键上的后缀。音频解码线程独享该实例的锁，
/// 不与控制面（`ui_render` / `search` / `browse`）共享，避免长请求阻塞读取。
const STREAM_INSTANCE_SUFFIX: &str = "#stream";

struct CachedInstance {
    len: u64,
    modified: Option<SystemTime>,
    config: String,
    permissions: String,
    instance: Arc<Mutex<PluginInstance>>,
    /// 最近一次命中的单调时刻，用于淘汰真正的 LRU，而不是 `HashMap` 的随机键顺序。
    last_used: u64,
}

/// 面向 [`capstan_plugin_host::PluginHostManager`] 的 WASM 后端适配器，由 `capstan-app` 注入。
/// 内部缓存已编译 [`Component`] 与已实例化的插件 `Store`，避免重复编译、实例化并保留插件内存状态。
pub struct WasmRuntimeBackend {
    runtime: PluginRuntime,
    cache: Mutex<HashMap<PathBuf, CachedComponent>>,
    /// 与 [`PluginCustomStream`] 共享：流式调用 trap/超时后能从解码线程直接驱逐损坏实例。
    instances: Arc<Mutex<HashMap<String, CachedInstance>>>,
    /// 串行化缓存未命中时的组件编译与实例化，防止启动首帧 `refresh_ui_pages` 与
    /// `render_page` 并发冷编译同一份 `plugin.wasm` 并重复分配 Store。
    build_lock: Mutex<()>,
    /// LRU 时钟，每次命中或插入都推进。
    clock: AtomicU64,
}

impl std::fmt::Debug for WasmRuntimeBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmRuntimeBackend")
            .field("runtime", &self.runtime)
            .finish_non_exhaustive()
    }
}

impl WasmRuntimeBackend {
    pub fn new(config: &RuntimeConfig) -> Result<Self, RuntimeError> {
        Ok(Self {
            runtime: PluginRuntime::new(config)?,
            cache: Mutex::new(HashMap::new()),
            instances: Arc::new(Mutex::new(HashMap::new())),
            build_lock: Mutex::new(()),
            clock: AtomicU64::new(0),
        })
    }

    #[must_use]
    pub fn runtime(&self) -> &PluginRuntime {
        &self.runtime
    }

    /// 读取或编译 Component，并按 `(len, modified)` 指纹失效旧缓存。
    fn load_component(&self, path: &Path) -> Result<Component, RuntimeError> {
        let meta = std::fs::metadata(path)?;
        let len = meta.len();
        let modified = meta.modified().ok();
        {
            let guard = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = guard.get(path)
                && entry.len == len
                && entry.modified == modified
            {
                return Ok(entry.component.clone());
            }
        }
        let component = self.runtime.validate_component(path)?;
        let mut guard = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.len() >= 32 && !guard.contains_key(path) {
            guard.clear();
        }
        guard.insert(
            path.to_path_buf(),
            CachedComponent {
                len,
                modified,
                component: component.clone(),
            },
        );
        Ok(component)
    }

    fn instantiate(&self, call: &PluginCall<'_>) -> Result<PluginInstance, CallError> {
        let component = self
            .load_component(&call.plugin.entrypoint)
            .map_err(call_error)?;
        let plugin_id = call.plugin.id().as_str();
        let gate = PermissionGate::new(plugin_id, call.plugin.permissions.clone());
        let http = HttpProxy::new(gate.clone(), call.limits.clone())
            .map_err(|error| CallError::plugin(error.to_string()))?;
        let storage = PluginStorage::open(call.data_root.join(plugin_id).join("storage"))
            .map_err(|error| CallError::plugin(error.to_string()))?;
        let secrets: Arc<dyn SecretVault> = Arc::new(KeyringVault::for_plugin(plugin_id));
        let state = HostState::new(
            plugin_id,
            gate,
            http,
            call.config.clone(),
            storage,
            secrets,
            Some(call.logs_root.join(format!("{plugin_id}.log"))),
        );
        self.runtime
            .instantiate_component(&component, state)
            .map_err(call_error)
    }

    /// 取得可复用的插件实例。仅在组件文件或配置/权限变化时重建，保留插件的线性内存状态。
    fn instance(&self, call: &PluginCall<'_>) -> Result<Arc<Mutex<PluginInstance>>, CallError> {
        self.instance_for(call, None)
    }

    /// 取得音频读取专用的插件实例。与 [`Self::instance`] 分开缓存与加锁，
    /// 避免 UI 的长请求占住同一把锁而让解码线程断流。
    fn stream_instance(
        &self,
        call: &PluginCall<'_>,
    ) -> Result<Arc<Mutex<PluginInstance>>, CallError> {
        self.instance_for(call, Some(STREAM_INSTANCE_SUFFIX))
    }

    fn instance_for(
        &self,
        call: &PluginCall<'_>,
        suffix: Option<&str>,
    ) -> Result<Arc<Mutex<PluginInstance>>, CallError> {
        let plugin_id = call.plugin.id().as_str().to_owned();
        let cache_key = suffix.map_or_else(
            || plugin_id.clone(),
            |suffix| format!("{plugin_id}{suffix}"),
        );
        let meta = std::fs::metadata(&call.plugin.entrypoint)
            .map_err(|error| CallError::plugin(error.to_string()))?;
        let len = meta.len();
        let modified = meta.modified().ok();
        let config = format!("{:?}", call.config);
        let permissions = format!("{:?}", call.plugin.permissions);
        let tick = self.clock.fetch_add(1, Ordering::Relaxed) + 1;
        {
            let mut cache = self
                .instances
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = cache.get_mut(&cache_key)
                && entry.len == len
                && entry.modified == modified
                && entry.config == config
                && entry.permissions == permissions
            {
                entry.last_used = tick;
                return Ok(Arc::clone(&entry.instance));
            }
        }

        let _build = self
            .build_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        {
            let mut cache = self
                .instances
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = cache.get_mut(&cache_key)
                && entry.len == len
                && entry.modified == modified
                && entry.config == config
                && entry.permissions == permissions
            {
                entry.last_used = tick;
                return Ok(Arc::clone(&entry.instance));
            }
        }

        let instance = Arc::new(Mutex::new(self.instantiate(call)?));
        let mut cache = self
            .instances
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // 淘汰真正最久未用的实例，而不是 `HashMap` 的随机遍历顺序。
        if !cache.contains_key(&cache_key)
            && cache.len() >= MAX_CACHED_INSTANCES
            && let Some(evicted) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&evicted);
        }
        cache.insert(
            cache_key,
            CachedInstance {
                len,
                modified,
                config,
                permissions,
                instance: Arc::clone(&instance),
                last_used: tick,
            },
        );
        Ok(instance)
    }

    /// 在独立实例上重新解析并持有自定义字节流句柄。
    fn open_custom_stream(
        &self,
        call: &PluginCall<'_>,
        item_id: &str,
        prefer_lossless: bool,
    ) -> Result<OpenedStream, CallError> {
        let instance = self.stream_instance(call)?;
        let cache_key = format!("{}{STREAM_INSTANCE_SUFFIX}", call.plugin.id());
        let resolved = {
            let mut guard = instance.lock().unwrap_or_else(PoisonError::into_inner);
            guard.resolve_stream(
                item_id,
                WitQuality {
                    max_bitrate_kbps: None,
                    prefer_lossless,
                },
            )
        };
        let custom = match resolved {
            Ok(stream) => match api_stream(stream) {
                ApiStream::CustomByteStream(custom) => custom,
                _ => {
                    return Err(CallError::plugin(
                        "open_stream 第二次解析未返回自定义字节流",
                    ));
                }
            },
            Err(error) => {
                if matches!(
                    error,
                    RuntimeError::Trap(_) | RuntimeError::Timeout(_) | RuntimeError::Instantiate(_)
                ) {
                    self.evict_instance(call.plugin.id().as_str());
                }
                let error = call_error(error);
                return Err(CallError::new(error.kind, format!("open_stream: {error}")));
            }
        };
        let reader = PluginCustomStream {
            instance,
            instances: Arc::clone(&self.instances),
            cache_key,
            on_failure: call.on_stream_failure.clone(),
            handle: custom.handle,
            total_len: custom.total_len,
            seekable: custom.seekable,
            offset: 0,
            buf: Vec::new(),
            buf_pos: 0,
            closed: false,
        };
        Ok(OpenedStream::Custom(OpenedCustomStream {
            format_hint: custom.format_hint,
            live: !custom.seekable && custom.total_len.is_none(),
            reader: Box::new(reader),
        }))
    }

    /// 丢弃单个插件的驻留实例（trap/超时后 Store 可能不一致，下次重新实例化）。
    fn evict_instance(&self, plugin_id: &str) {
        let mut cache = self
            .instances
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.remove(plugin_id);
        cache.remove(&format!("{plugin_id}{STREAM_INSTANCE_SUFFIX}"));
    }

    /// 释放指定插件的驻留实例与编译产物。停用/卸载后不再调用，但内存（最高 256 MiB
    /// 线性内存 + `HttpProxy` 后台线程）不能一直留着。
    fn evict(&self, plugin_id: &str) {
        self.evict_instance(plugin_id);
        // 编译缓存按入口路径归档；插件目录通常以插件 ID 命名，按路径分段匹配一并清掉。
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.retain(|path, _| {
            !path
                .components()
                .any(|component| component.as_os_str() == plugin_id)
        });
    }
}

/// 持有存活 WASM 实例的自定义字节流读取器，把 `read-stream` / `seek-stream` / `close-stream`
/// 适配成宿主原生 `Read + Seek`。
struct PluginCustomStream {
    /// 与后端实例缓存共用同一实例，避免每次切歌都重建整套 WASM 实例与 `HttpProxy` 线程。
    instance: Arc<Mutex<PluginInstance>>,
    /// 损坏实例驱逐需要访问后端缓存，实例在解码线程也必须能自行清理。
    instances: Arc<Mutex<HashMap<String, CachedInstance>>>,
    cache_key: String,
    /// 宿主注入的熔断回调，仅在 trap/超时这类可隔离异常时触发。
    on_failure: Option<StreamFailureHook>,
    handle: u64,
    total_len: Option<u64>,
    seekable: bool,
    offset: u64,
    buf: Vec<u8>,
    buf_pos: usize,
    closed: bool,
}

impl PluginCustomStream {
    /// 流式读取的 trap/超时说明实例 Store 可能已经不一致：驱逐缓存并计入熔断，
    /// 同时标记为已关闭，避免 `Drop` 或后续读取再向损坏/卡死的实例发起调用。
    fn stream_error(&mut self, action: &str, error: &RuntimeError) -> io::Error {
        if matches!(error, RuntimeError::Trap(_) | RuntimeError::Timeout(_)) {
            self.closed = true;
            if let Ok(mut cache) = self.instances.lock() {
                cache.remove(&self.cache_key);
            }
            if let Some(on_failure) = &self.on_failure {
                on_failure(&format!("{action}: {error}"));
            }
        }
        io::Error::other(error.to_string())
    }
}

impl Drop for PluginCustomStream {
    fn drop(&mut self) {
        if !self.closed {
            self.closed = true;
            let mut instance = self.instance.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = instance.close_stream(self.handle);
        }
    }
}

impl Read for PluginCustomStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.closed {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "插件自定义字节流因实例异常已关闭",
            ));
        }
        if out.is_empty() {
            return Ok(0);
        }
        if self.buf_pos >= self.buf.len() {
            let ask = out.len().clamp(16 * 1024, 256 * 1024) as u32;
            let result = self
                .instance
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .read_stream(self.handle, ask);
            let chunk = match result {
                Ok(chunk) => chunk,
                Err(error) => return Err(self.stream_error("read_stream", &error)),
            };
            if chunk.is_empty() {
                return Ok(0);
            }
            // 宿主分配缓冲区时按 `ask` 字节计，恶意插件返回更大的块会让后续
            // 拼接/拷贝越过预期容量。
            if chunk.len() > ask as usize {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "插件返回的数据块超过请求长度",
                ));
            }
            self.buf = chunk;
            self.buf_pos = 0;
        }
        let avail = self.buf.len().saturating_sub(self.buf_pos);
        let take = avail.min(out.len());
        out[..take].copy_from_slice(&self.buf[self.buf_pos..self.buf_pos + take]);
        self.buf_pos += take;
        self.offset = self.offset.saturating_add(take as u64);
        Ok(take)
    }
}

impl Seek for PluginCustomStream {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if self.closed {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "插件自定义字节流因实例异常已关闭",
            ));
        }
        if !self.seekable {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "plugin custom byte stream is not seekable",
            ));
        }
        let target: i128 = match pos {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(delta) => i128::from(self.offset) + i128::from(delta),
            SeekFrom::End(delta) => {
                let len = self.total_len.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::Unsupported,
                        "cannot seek from end without total_len",
                    )
                })?;
                i128::from(len) + i128::from(delta)
            }
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot seek before start of stream",
            ));
        }
        let target = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek offset out of range"))?;
        let result = self
            .instance
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .seek_stream(self.handle, target);
        let actual = match result {
            Ok(actual) => actual,
            Err(error) => return Err(self.stream_error("seek_stream", &error)),
        };
        self.offset = actual;
        self.buf.clear();
        self.buf_pos = 0;
        Ok(actual)
    }
}

impl CustomByteStreamReader for PluginCustomStream {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.total_len
    }
}

impl PluginRuntimeBackend for WasmRuntimeBackend {
    fn validate_and_probe(
        &self,
        plugin: &LoadedPlugin,
        data_root: &Path,
        logs_root: &Path,
        config: &PluginConfig,
        limits: &HttpLimits,
    ) -> Result<(), CallError> {
        let call = PluginCall {
            plugin,
            data_root,
            logs_root,
            config,
            limits,
            on_stream_failure: None,
        };
        self.with_instance(&call, "probe", |_instance| Ok(()))
    }

    fn evict(&self, plugin_id: &str) {
        Self::evict(self, plugin_id);
    }

    fn ui_pages(&self, call: &PluginCall<'_>) -> Result<Vec<ApiNavPage>, CallError> {
        self.with_instance(call, "ui_pages", |instance| {
            instance
                .ui_pages()
                .map(|pages| pages.into_iter().map(api_nav_page).collect())
                .map_err(call_error)
        })
    }

    fn ui_status(&self, call: &PluginCall<'_>) -> Result<ApiSourceStatus, CallError> {
        self.with_instance(call, "ui_status", |instance| {
            instance
                .ui_status()
                .map(api_source_status)
                .map_err(call_error)
        })
    }

    fn list_roots(&self, call: &PluginCall<'_>) -> Result<Vec<ApiItem>, CallError> {
        self.with_instance(call, "list_roots", |instance| {
            instance
                .list_roots()
                .map(|items| items.into_iter().filter_map(api_media_item).collect())
                .map_err(call_error)
        })
    }

    fn get_item(&self, call: &PluginCall<'_>, item_id: &str) -> Result<Option<ApiItem>, CallError> {
        self.with_instance(call, "get_item", |instance| {
            resolve_media_item(instance, item_id)
        })
    }

    fn ui_render(
        &self,
        call: &PluginCall<'_>,
        request: &capstan_plugin_api::PageRequest,
    ) -> Result<Vec<Block>, CallError> {
        let request = WitPageRequest {
            page_id: request.page_id.clone(),
            cursor: request.cursor.clone(),
            query: request.query.clone(),
        };
        self.with_instance(call, "ui_render", |instance| {
            // 整页共享一份总预算，避免每个 item 的 get_* 各自重置 18 秒。
            instance.begin_budget();
            let result = (|| {
                let blocks = instance.ui_render(&request).map_err(call_error)?;
                let mut rendered = Vec::with_capacity(blocks.len());
                for block in blocks {
                    if instance.budget_exhausted() {
                        return Err(CallError::new(
                            CallErrorKind::Timeout,
                            "页面渲染超过总执行预算",
                        ));
                    }
                    rendered.push(block_to_api(instance, block)?);
                }
                Ok(rendered)
            })();
            instance.end_budget();
            result
        })
    }

    fn ui_action(
        &self,
        call: &PluginCall<'_>,
        action_id: &str,
        payload: &str,
    ) -> Result<(), CallError> {
        self.with_instance(call, "ui_action", |instance| {
            instance
                .ui_on_action(action_id, payload)
                .map_err(call_error)
        })
    }

    fn search(
        &self,
        call: &PluginCall<'_>,
        query: &str,
        limit: u32,
    ) -> Result<Vec<ApiItem>, CallError> {
        self.with_instance(call, "search", |instance| {
            instance
                .search(query, "all", None, limit)
                .map(|page| page.items.into_iter().filter_map(api_media_item).collect())
                .map_err(call_error)
        })
    }

    fn browse(
        &self,
        call: &PluginCall<'_>,
        node_id: &str,
        limit: u32,
    ) -> Result<Vec<ApiItem>, CallError> {
        if limit > 0 {
            return self.with_instance(call, "browse", |instance| {
                instance
                    .browse(node_id, None, limit)
                    .map(|page| page.items.into_iter().filter_map(api_media_item).collect())
                    .map_err(call_error)
            });
        }
        // `limit == 0` 表示拉取完整合集，按游标分页逐页重置 WASM epoch 预算。
        self.with_instance(call, "browse", |instance| {
            instance.begin_budget();
            let result = (|| {
                let mut collected = Vec::new();
                let mut cursor: Option<String> = None;
                for _ in 0..100 {
                    if instance.budget_exhausted() {
                        return Err(CallError::new(
                            CallErrorKind::Timeout,
                            "合集浏览超过总执行预算",
                        ));
                    }
                    let page = instance
                        .browse(node_id, cursor.as_deref(), 1000)
                        .map_err(call_error)?;
                    collected.extend(page.items.into_iter().filter_map(api_media_item));
                    if collected.len() > MAX_BROWSE_ITEMS {
                        return Err(CallError::new(
                            CallErrorKind::Other,
                            format!("合集条目超过 {MAX_BROWSE_ITEMS} 上限"),
                        ));
                    }
                    match page.next_cursor {
                        Some(next)
                            if !next.is_empty() && cursor.as_deref() != Some(next.as_str()) =>
                        {
                            cursor = Some(next);
                        }
                        _ => break,
                    }
                }
                Ok(collected)
            })();
            instance.end_budget();
            result
        })
    }

    fn resolve_stream(
        &self,
        call: &PluginCall<'_>,
        item_id: &str,
        prefer_lossless: bool,
    ) -> Result<ApiStream, CallError> {
        self.with_instance(call, "resolve_stream", |instance| {
            instance
                .resolve_stream(
                    item_id,
                    WitQuality {
                        max_bitrate_kbps: None,
                        prefer_lossless,
                    },
                )
                .map(api_stream)
                .map_err(call_error)
        })
    }

    fn open_stream(
        &self,
        call: &PluginCall<'_>,
        item_id: &str,
        prefer_lossless: bool,
    ) -> Result<OpenedStream, CallError> {
        let quality = WitQuality {
            max_bitrate_kbps: None,
            prefer_lossless,
        };
        // 先用控制面实例解析：绝大多数插件直接返回 Http/Hls，不需要再常驻第二份
        // 256 MiB 的 WASM 实例；这样也不会割裂主实例里的登录态/临时令牌。
        let instance = self.instance(call)?;
        let resolved = {
            let mut guard = instance.lock().unwrap_or_else(PoisonError::into_inner);
            guard.resolve_stream(item_id, quality)
        };
        let stream = match resolved {
            Ok(stream) => api_stream(stream),
            Err(error) => {
                // 与 with_instance 同一口径：trap/超时/实例化失败后 Store 可能不一致，丢弃缓存实例。
                if matches!(
                    error,
                    RuntimeError::Trap(_) | RuntimeError::Timeout(_) | RuntimeError::Instantiate(_)
                ) {
                    self.evict_instance(call.plugin.id().as_str());
                }
                let error = call_error(error);
                return Err(CallError::new(error.kind, format!("open_stream: {error}")));
            }
        };
        match stream {
            ApiStream::Http(http) => Ok(OpenedStream::Http(http)),
            ApiStream::Hls(hls) => Ok(OpenedStream::Hls(hls)),
            ApiStream::CustomByteStream(custom) => {
                // 控制面实例上的句柄不再使用，先释放；下面在独立实例上重新解析，
                // 让解码线程的长时间 read 不再锁住 UI 的控制面调用。
                if let Ok(mut guard) = instance.lock() {
                    let _ = guard.close_stream(custom.handle);
                }
                self.open_custom_stream(call, item_id, prefer_lossless)
            }
        }
    }

    fn sync_like(
        &self,
        call: &PluginCall<'_>,
        item_id: &str,
        liked: bool,
    ) -> Result<(), CallError> {
        self.with_instance(call, "sync_like", |instance| {
            instance.sync_like(item_id, liked).map_err(call_error)
        })
    }

    fn lyrics_search(
        &self,
        call: &PluginCall<'_>,
        title: &str,
        artist: &str,
        album: Option<&str>,
        duration_ms: Option<u64>,
    ) -> Result<Vec<String>, CallError> {
        self.with_instance(call, "lyrics_search", |instance| {
            instance
                .search_lyrics(title, artist, album, duration_ms)
                .map_err(call_error)
        })
    }

    fn lyrics_fetch(
        &self,
        call: &PluginCall<'_>,
        candidate_id: &str,
    ) -> Result<PluginLyricDocument, CallError> {
        self.with_instance(call, "lyrics_fetch", |instance| {
            instance
                .fetch_lyrics(candidate_id)
                .map(|doc| PluginLyricDocument {
                    lines: doc
                        .lines
                        .into_iter()
                        .map(|line| PluginLyricLine {
                            start_ms: line.start_ms,
                            end_ms: line.end_ms,
                            words: line
                                .words
                                .into_iter()
                                .map(|word| PluginLyricWord {
                                    start_ms: word.start_ms,
                                    end_ms: word.end_ms,
                                    text: word.text,
                                })
                                .collect(),
                            translation: line.translation,
                            romaji: line.romaji,
                        })
                        .collect(),
                    offset_ms: doc.offset_ms,
                    synced: doc.synced,
                })
                .map_err(call_error)
        })
    }

    fn deliver_event(
        &self,
        call: &PluginCall<'_>,
        kind: &str,
        payload_json: &str,
    ) -> Result<(), CallError> {
        self.with_instance(call, "deliver_event", |instance| {
            instance
                .deliver_event(&WitHostEvent {
                    kind: kind.to_owned(),
                    payload_json: payload_json.to_owned(),
                })
                .map_err(call_error)
        })
    }
}

impl WasmRuntimeBackend {
    fn with_instance<T>(
        &self,
        call: &PluginCall<'_>,
        _operation: &str,
        invoke: impl FnOnce(&mut PluginInstance) -> Result<T, CallError>,
    ) -> Result<T, CallError> {
        let instance = self.instance(call)?;
        let result = {
            let mut guard = instance.lock().unwrap_or_else(PoisonError::into_inner);
            invoke(&mut guard)
        };
        // trap / 超时后的 Store 可能处于不一致状态，丢弃缓存，下次调用重新实例化。
        if let Err(error) = &result
            && matches!(
                error.kind,
                CallErrorKind::Trap | CallErrorKind::Timeout | CallErrorKind::Instantiate
            )
        {
            self.evict_instance(call.plugin.id().as_str());
        }
        result
    }
}

fn resolve_media_item(
    instance: &mut PluginInstance,
    item_id: &str,
) -> Result<Option<ApiItem>, CallError> {
    let lookups: [ItemLookup; 4] = [
        PluginInstance::get_track,
        PluginInstance::get_collection,
        PluginInstance::get_album,
        PluginInstance::get_artist,
    ];
    for lookup in lookups {
        match lookup(instance, item_id) {
            Ok(Some(wit)) => return Ok(api_media_item(wit)),
            // 超时/总预算耗尽必须立刻向上抛，不能被“换一种类型再试”吞掉。
            Err(error @ (RuntimeError::Timeout(_) | RuntimeError::Trap(_))) => {
                return Err(call_error(error));
            }
            // 空结果或 ID 类型不匹配：继续尝试下一个接口。
            Ok(None) | Err(_) => {}
        }
    }
    Ok(None)
}

fn block_to_api(instance: &mut PluginInstance, block: WitBlock) -> Result<Block, CallError> {
    let mut items = Vec::new();
    for item_id in &block.item_ids {
        if let Some(item) = resolve_media_item(instance, item_id)? {
            items.push(item);
        }
    }
    let actions: Vec<CardAction> = block
        .actions
        .iter()
        .map(|action| CardAction {
            id: action.id.clone(),
            label: action.label.clone(),
            primary: action.primary,
        })
        .collect();
    let cards: Vec<Card> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| Card {
            id: item.id.as_str().to_owned(),
            title: item.title.clone(),
            subtitle: item
                .subtitle
                .clone()
                .or_else(|| item.artist.clone())
                .or_else(|| item.album.clone()),
            cover_url: item.cover_url.clone(),
            action_id: actions
                .get(idx)
                .or_else(|| actions.first())
                .map(|action| action.id.clone()),
        })
        .collect();
    let action_id = actions
        .first()
        .map(|action| action.id.clone())
        .unwrap_or_default();
    let action_primary = actions.first().is_none_or(|action| action.primary);

    Ok(match block.kind {
        WitBlockKind::Heading => Block::Heading {
            text: block.text,
            level: 2,
        },
        WitBlockKind::Paragraph => Block::Paragraph { text: block.text },
        WitBlockKind::SearchBar => Block::SearchBar {
            placeholder: block.text,
            action_id,
        },
        WitBlockKind::Shelf => Block::Shelf {
            title: block.text,
            cards,
        },
        WitBlockKind::HeroRow => Block::HeroRow { cards },
        WitBlockKind::QuickGrid => Block::QuickGrid { cards },
        WitBlockKind::Tabs => Block::Tabs {
            tabs: actions
                .into_iter()
                .map(|action| Tab {
                    id: action.id,
                    label: action.label,
                    selected: action.primary,
                })
                .collect(),
        },
        WitBlockKind::Banner => {
            let (tone, text) = if let Some(rest) = block.text.strip_prefix("success:") {
                (
                    capstan_plugin_api::ui::BannerTone::Success,
                    rest.trim().to_owned(),
                )
            } else if let Some(rest) = block.text.strip_prefix("warning:") {
                (
                    capstan_plugin_api::ui::BannerTone::Warning,
                    rest.trim().to_owned(),
                )
            } else if let Some(rest) = block.text.strip_prefix("error:") {
                (
                    capstan_plugin_api::ui::BannerTone::Error,
                    rest.trim().to_owned(),
                )
            } else {
                (capstan_plugin_api::ui::BannerTone::Info, block.text)
            };
            Block::Banner { text, tone }
        }
        WitBlockKind::Button => Block::Button {
            label: block.text,
            action_id,
            primary: action_primary,
        },
        WitBlockKind::TrackTable => Block::TrackTable { items },
        WitBlockKind::CardGrid => Block::CardGrid { cards },
        WitBlockKind::QrCode => {
            let (data, caption) = match block.text.split_once('\n') {
                Some((head, tail)) if !tail.trim().is_empty() => {
                    (head.trim().to_owned(), Some(tail.trim().to_owned()))
                }
                _ => (block.text, None),
            };
            Block::QrCode {
                data,
                caption,
                poll_interval_ms: block.poll_interval_ms,
            }
        }
        WitBlockKind::Image => {
            // 图片字节会常驻 `Block` 缓存并进入 UI 解码器；必须在进入宿主前设上限。
            let bytes = block.image_bytes.unwrap_or_default();
            if bytes.len() > MAX_BLOCK_IMAGE_BYTES {
                return Err(CallError::new(
                    CallErrorKind::Other,
                    "插件图片块超过大小上限",
                ));
            }
            Block::Image {
                bytes,
                mime: "image/png".to_owned(),
                alt: (!block.text.trim().is_empty()).then_some(block.text),
                poll_interval_ms: block.poll_interval_ms,
            }
        }
    })
}

/// 一次已实例化的插件。所有导出调用均附带 epoch 超时守卫与错误映射。
/// 能力句柄按组件实际导出可选加载，缺失能力返回 unsupported。
pub struct PluginInstance {
    pub store: Store<HostState>,
    media: Option<media_bindings::MediaSourcePlugin>,
    decoder: Option<decoder_bindings::AudioDecoderPlugin>,
    dsp: Option<dsp_bindings::DspPlugin>,
    lyrics: Option<lyrics_bindings::LyricsProviderPlugin>,
    metadata: Option<metadata_bindings::MetadataProviderPlugin>,
    ui: Option<ui_bindings::UiContributionPlugin>,
    events: Option<events_bindings::EventsPlugin>,
    timeout: Duration,
    /// 整次复合操作（如页面渲染）的总截止时间；`None` 时每次导出各用一份完整预算。
    deadline: Option<Instant>,
}

impl PluginInstance {
    // --- media-source ---

    pub fn list_roots(&mut self) -> Result<Vec<WitItem>, RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_list_roots(&mut self.store)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|items| items.into_iter().map(media_item_from).collect())
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn browse(
        &mut self,
        node_id: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<WitPage, RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_browse(&mut self.store, node_id, cursor, limit)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(page_from)
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn search(
        &mut self,
        query: &str,
        scope: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<WitPage, RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_search(&mut self.store, query, scope, cursor, limit)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(page_from)
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_track(&mut self, item_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_get_track(&mut self.store, item_id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|item| item.map(media_item_from))
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_collection(&mut self, collection_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_get_collection(&mut self.store, collection_id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|item| item.map(media_item_from))
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_album(&mut self, album_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_get_album(&mut self.store, album_id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|item| item.map(media_item_from))
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_artist(&mut self, artist_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_get_artist(&mut self.store, artist_id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|item| item.map(media_item_from))
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn resolve_stream(
        &mut self,
        item_id: &str,
        quality: WitQuality,
    ) -> Result<WitStream, RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let quality = media_bindings::capstan::plugin::types::QualityPreference {
            max_bitrate_kbps: quality.max_bitrate_kbps,
            prefer_lossless: quality.prefer_lossless,
        };
        let result = media
            .capstan_plugin_media_source()
            .call_resolve_stream(&mut self.store, item_id, quality)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(stream_from)
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn read_stream(&mut self, handle: u64, max_bytes: u32) -> Result<Vec<u8>, RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_read_stream(&mut self.store, handle, max_bytes)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn seek_stream(&mut self, handle: u64, offset: u64) -> Result<u64, RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_seek_stream(&mut self.store, handle, offset)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn close_stream(&mut self, handle: u64) -> Result<(), RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_close_stream(&mut self.store, handle)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn sync_like(&mut self, item_id: &str, liked: bool) -> Result<(), RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_sync_like(&mut self.store, item_id, liked)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn report_play(&mut self, item_id: &str, played_ms: u64) -> Result<(), RuntimeError> {
        self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_report_play(&mut self.store, item_id, played_ms)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    // --- audio-decoder ---

    pub fn probe_decoder(
        &mut self,
        header: &[u8],
        file_name: &str,
    ) -> Result<Option<ProbeInfo>, RuntimeError> {
        self.arm()?;
        let Some(decoder) = self.decoder.as_mut() else {
            return Err(unsupported_capability("audio-decoder"));
        };
        let result = decoder
            .capstan_plugin_audio_decoder()
            .call_probe(&mut self.store, header, file_name)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|info| info.map(probe_info_from))
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn open_decoder(&mut self, total_len: Option<u64>) -> Result<u64, RuntimeError> {
        self.arm()?;
        let Some(decoder) = self.decoder.as_mut() else {
            return Err(unsupported_capability("audio-decoder"));
        };
        let result = decoder
            .capstan_plugin_audio_decoder()
            .call_open(&mut self.store, total_len)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn decode_chunk(
        &mut self,
        handle: u64,
        max_frames: u32,
    ) -> Result<DecodedChunk, RuntimeError> {
        self.arm()?;
        let Some(decoder) = self.decoder.as_mut() else {
            return Err(unsupported_capability("audio-decoder"));
        };
        let result = decoder
            .capstan_plugin_audio_decoder()
            .call_decode(&mut self.store, handle, max_frames)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(decoded_chunk_from)
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn seek_decoder(&mut self, handle: u64, frame: u64) -> Result<u64, RuntimeError> {
        self.arm()?;
        let Some(decoder) = self.decoder.as_mut() else {
            return Err(unsupported_capability("audio-decoder"));
        };
        let result = decoder
            .capstan_plugin_audio_decoder()
            .call_seek(&mut self.store, handle, frame)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn close_decoder(&mut self, handle: u64) -> Result<(), RuntimeError> {
        self.arm()?;
        let Some(decoder) = self.decoder.as_mut() else {
            return Err(unsupported_capability("audio-decoder"));
        };
        let result = decoder
            .capstan_plugin_audio_decoder()
            .call_close(&mut self.store, handle)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    // --- dsp ---

    pub fn list_dsp_processors(&mut self) -> Result<Vec<DspProcessorInfo>, RuntimeError> {
        self.arm()?;
        let Some(dsp) = self.dsp.as_mut() else {
            return Err(unsupported_capability("dsp"));
        };
        dsp.capstan_plugin_dsp()
            .call_list_processors(&mut self.store)
            .map(|items| items.into_iter().map(dsp_processor_info_from).collect())
            .map_err(|error| self.call_error(&error))
    }

    pub fn describe_dsp(&mut self, id: &str) -> Result<Vec<DspParameter>, RuntimeError> {
        self.arm()?;
        let Some(dsp) = self.dsp.as_mut() else {
            return Err(unsupported_capability("dsp"));
        };
        let result = dsp
            .capstan_plugin_dsp()
            .call_describe(&mut self.store, id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|params| params.into_iter().map(dsp_parameter_from).collect())
            .map_err(RuntimeError::Plugin)
    }

    pub fn configure_dsp(
        &mut self,
        id: &str,
        params: &[(String, String)],
    ) -> Result<(), RuntimeError> {
        self.arm()?;
        let Some(dsp) = self.dsp.as_mut() else {
            return Err(unsupported_capability("dsp"));
        };
        let result = dsp
            .capstan_plugin_dsp()
            .call_configure(&mut self.store, id, params)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
    }

    pub fn process_dsp(
        &mut self,
        id: &str,
        sample_rate: u32,
        channels: u16,
        interleaved_f32: &[f32],
    ) -> Result<Vec<f32>, RuntimeError> {
        self.arm()?;
        let Some(dsp) = self.dsp.as_mut() else {
            return Err(unsupported_capability("dsp"));
        };
        let result = dsp
            .capstan_plugin_dsp()
            .call_process(&mut self.store, id, sample_rate, channels, interleaved_f32)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
    }

    // --- lyrics-provider ---

    pub fn search_lyrics(
        &mut self,
        title: &str,
        artist: &str,
        album: Option<&str>,
        duration_ms: Option<u64>,
    ) -> Result<Vec<String>, RuntimeError> {
        self.arm()?;
        let Some(lyrics) = self.lyrics.as_mut() else {
            return Err(unsupported_capability("lyrics-provider"));
        };
        let result = lyrics
            .capstan_plugin_lyrics_provider()
            .call_search(&mut self.store, title, artist, album, duration_ms)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
    }

    pub fn fetch_lyrics(&mut self, candidate_id: &str) -> Result<LyricDocument, RuntimeError> {
        self.arm()?;
        let Some(lyrics) = self.lyrics.as_mut() else {
            return Err(unsupported_capability("lyrics-provider"));
        };
        let result = lyrics
            .capstan_plugin_lyrics_provider()
            .call_fetch(&mut self.store, candidate_id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(lyric_document_from)
            .map_err(RuntimeError::Plugin)
    }

    // --- metadata-provider ---

    pub fn fetch_cover(
        &mut self,
        artist: &str,
        album: &str,
    ) -> Result<Option<Cover>, RuntimeError> {
        self.arm()?;
        let Some(metadata) = self.metadata.as_mut() else {
            return Err(unsupported_capability("metadata-provider"));
        };
        let result = metadata
            .capstan_plugin_metadata_provider()
            .call_fetch_cover(&mut self.store, artist, album)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|cover| cover.map(cover_from))
            .map_err(RuntimeError::Plugin)
    }

    pub fn complete_tags(
        &mut self,
        title: &str,
        artist: &str,
        album: &str,
    ) -> Result<Option<TagCompletion>, RuntimeError> {
        self.arm()?;
        let Some(metadata) = self.metadata.as_mut() else {
            return Err(unsupported_capability("metadata-provider"));
        };
        let result = metadata
            .capstan_plugin_metadata_provider()
            .call_complete_tags(&mut self.store, title, artist, album)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|tags| tags.map(tag_completion_from))
            .map_err(RuntimeError::Plugin)
    }

    // --- ui-contribution ---

    pub fn ui_status(&mut self) -> Result<WitSourceStatus, RuntimeError> {
        self.arm()?;
        let Some(ui) = self.ui.as_mut() else {
            return Err(unsupported_capability("ui-contribution"));
        };
        ui.capstan_plugin_ui_contribution()
            .call_status(&mut self.store)
            .map(source_status_from)
            .map_err(|error| self.call_error(&error))
    }

    pub fn ui_pages(&mut self) -> Result<Vec<NavPage>, RuntimeError> {
        self.arm()?;
        let Some(ui) = self.ui.as_mut() else {
            return Err(unsupported_capability("ui-contribution"));
        };
        ui.capstan_plugin_ui_contribution()
            .call_pages(&mut self.store)
            .map(|pages| pages.into_iter().map(nav_page_from).collect())
            .map_err(|error| self.call_error(&error))
    }

    pub fn ui_render(&mut self, request: &WitPageRequest) -> Result<Vec<WitBlock>, RuntimeError> {
        self.arm()?;
        let Some(ui) = self.ui.as_mut() else {
            return Err(unsupported_capability("ui-contribution"));
        };
        let request = page_request_to(request);
        let result = ui
            .capstan_plugin_ui_contribution()
            .call_render(&mut self.store, &request)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|blocks| blocks.into_iter().map(block_from).collect())
            .map_err(RuntimeError::Plugin)
    }

    pub fn ui_on_action(&mut self, action_id: &str, payload: &str) -> Result<(), RuntimeError> {
        self.arm()?;
        let Some(ui) = self.ui.as_mut() else {
            return Err(unsupported_capability("ui-contribution"));
        };
        let result = ui
            .capstan_plugin_ui_contribution()
            .call_on_action(&mut self.store, action_id, payload)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
    }

    // --- events ---

    pub fn deliver_event(&mut self, event: &WitHostEvent) -> Result<(), RuntimeError> {
        self.arm()?;
        let Some(events) = self.events.as_mut() else {
            return Err(unsupported_capability("events"));
        };
        let event = events_bindings::exports::capstan::plugin::events::HostEvent {
            kind: event.kind.clone(),
            payload_json: event.payload_json.clone(),
        };
        events
            .capstan_plugin_events()
            .call_on_event(&mut self.store, &event)
            .map_err(|error| self.call_error(&error))
    }

    #[must_use]
    pub fn logs(&self) -> &[String] {
        self.store.data().logs()
    }

    /// 为一次复合操作开启总预算，期间所有导出调用共享同一截止时间。
    pub fn begin_budget(&mut self) {
        self.deadline = Some(Instant::now() + self.timeout);
    }

    pub fn end_budget(&mut self) {
        self.deadline = None;
    }

    #[must_use]
    pub fn budget_exhausted(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn arm(&mut self) -> Result<(), RuntimeError> {
        if self.budget_exhausted() {
            return Err(RuntimeError::Timeout(self.timeout));
        }
        let budget = self.deadline.map_or(self.timeout, |deadline| {
            deadline.saturating_duration_since(Instant::now())
        });
        let ticks = (budget.as_millis() / 5).max(1) as u64;
        self.store
            .epoch_deadline_callback(|_| Err(wasmtime::Error::msg("capstan-epoch-timeout")));
        self.store.set_epoch_deadline(ticks);
        Ok(())
    }

    fn call_error(&self, error: &wasmtime::Error) -> RuntimeError {
        let debug = format!("{error:?}");
        if debug.contains("capstan-epoch-timeout") {
            RuntimeError::Timeout(self.timeout)
        } else {
            RuntimeError::Trap(error.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use capstan_plugin_api::{PermissionSet, PermissionSpec, PluginManifest, SettingValue};
    use capstan_plugin_host::{
        HttpLimits, HttpProxy, MemoryVault, PermissionGate, PluginConfig, PluginStorage,
    };
    use wit_parser::ManglingAndAbi;

    use crate::bindings::capstan::plugin::host_log::Host as LogHost;
    use crate::bindings::capstan::plugin::host_secrets::Host as SecretsHost;
    use crate::bindings::capstan::plugin::host_settings::Host as SettingsHost;
    use crate::bindings::capstan::plugin::host_storage::Host as StorageHost;

    use super::{HostState, PluginRuntime, RuntimeConfig, RuntimeError};

    fn runtime(timeout_ms: u64) -> PluginRuntime {
        PluginRuntime::new(&RuntimeConfig {
            timeout: Duration::from_millis(timeout_ms),
            max_bytes: 1024 * 1024,
        })
        .expect("运行时")
    }

    #[test]
    fn interrupts_an_infinite_loop_without_hanging_the_host() {
        let runtime = runtime(50);
        let error = runtime
            .probe_core(b"(module (func (export \"run\") (loop br 0)))")
            .expect_err("死循环必须被 epoch 中断");
        assert!(matches!(error, RuntimeError::Timeout(_)), "{error}");
    }

    #[test]
    fn runs_a_normal_module_and_rejects_invalid_bytes() {
        let runtime = runtime(100);
        runtime
            .probe_core(b"(module (func (export \"run\")))")
            .expect("正常模块应执行");
        assert!(runtime.probe_core(b"not wasm").is_err());
    }

    #[test]
    fn rejects_modules_exceeding_the_memory_limit() {
        let runtime = runtime(100);
        // 8000 页 ≈ 500 MiB，超过单实例 256 MiB 上限，实例化必须失败。
        let error = runtime
            .probe_core(b"(module (memory 8000) (func (export \"run\")))")
            .expect_err("超过内存上限的模块必须拒绝实例化");
        assert!(matches!(error, RuntimeError::Instantiate(_)), "{error}");
    }

    #[test]
    fn rejects_oversized_component_files_before_compilation() {
        let temp = tempfile::tempdir().expect("临时目录");
        let path = temp.path().join("plugin.wasm");
        std::fs::write(&path, vec![0u8; 2048]).expect("写文件");
        let runtime = PluginRuntime::new(&RuntimeConfig {
            timeout: Duration::from_millis(50),
            max_bytes: 1024,
        })
        .expect("运行时");
        assert!(matches!(
            runtime.validate_component(&path),
            Err(RuntimeError::TooLarge(_))
        ));
    }

    /// 用正式 WIT 生成一个完整 world 的 dummy Component：
    /// 它真实导出七个接口，函数体为 `unreachable`，足以验证导入链接、
    /// 导出索引与 typed call 路径，同时不会误报成功结果。
    fn fixture_component(
        runtime: &PluginRuntime,
        world_name: &str,
    ) -> wasmtime::component::Component {
        let wit = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../capstan-plugin-api/wit/capstan-plugin.wit");
        let mut resolve = wit_parser::Resolve::default();
        let (package, _) = resolve.push_path(&wit).expect("解析 WIT");
        let world = resolve
            .select_world(&[package], Some(world_name))
            .expect("选择 world");
        let mut module = wit_component::dummy_module(&resolve, world, ManglingAndAbi::Standard32);
        wit_component::embed_component_metadata(
            &mut module,
            &resolve,
            world,
            wit_component::StringEncoding::UTF8,
            true,
        )
        .expect("嵌入组件元数据");
        let bytes = wit_component::ComponentEncoder::default()
            .module(&module)
            .expect("加载核心模块")
            .validate(true)
            .encode()
            .expect("编码 Component");
        runtime
            .validate_component_bytes(&bytes)
            .expect("校验 Component")
    }

    #[test]
    fn instantiates_the_full_wit_fixture_and_links_host_imports() {
        let temp = tempfile::tempdir().expect("临时目录");
        let runtime = runtime(200);
        let component = fixture_component(&runtime, "plugin");
        let spec = PermissionSpec {
            network: vec!["api.example.com".to_owned()],
            storage: true,
            ..PermissionSpec::default()
        };
        let gate = PermissionGate::new(
            "com.example.fixture",
            PermissionSet::from_spec(&spec).expect("权限"),
        );
        let state = HostState::new(
            "com.example.fixture",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP 代理"),
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            Some(temp.path().join("logs").join("com.example.fixture.log")),
        );
        let mut instance = runtime
            .instantiate_component(&component, state)
            .expect("完整 world 应能实例化并链接宿主导入");
        let error = instance
            .list_roots()
            .expect_err("dummy 组件函数体是 unreachable，调用应 trap");
        assert!(matches!(error, RuntimeError::Trap(_)), "{error}");
        assert!(
            matches!(instance.read_stream(1, 1024), Err(RuntimeError::Trap(_))),
            "custom-byte-stream 读写导出应已链接"
        );
        assert!(instance.logs().is_empty());
    }

    #[test]
    fn lyrics_only_component_needs_no_stubs_for_other_capabilities() {
        let temp = tempfile::tempdir().expect("临时目录");
        let runtime = runtime(200);
        let component = fixture_component(&runtime, "lyrics-provider-plugin");
        let gate = PermissionGate::new(
            "com.example.lyrics",
            PermissionSet::from_spec(&PermissionSpec::default()).expect("权限"),
        );
        let state = HostState::new(
            "com.example.lyrics",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP 代理"),
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            None,
        );
        let mut instance = runtime
            .instantiate_component(&component, state)
            .expect("纯歌词组件不需要实现 media-source 等接口");
        assert!(
            matches!(instance.list_roots(), Err(RuntimeError::Plugin(_))),
            "未导出 media-source 时应返回 unsupported，而不是实例化失败"
        );
        assert!(
            matches!(
                instance.fetch_lyrics("candidate"),
                Err(RuntimeError::Trap(_))
            ),
            "lyrics-provider 导出应已成功加载"
        );
    }

    #[test]
    fn enforces_storage_and_secrets_permissions_and_exposes_settings_and_log_file() {
        let temp = tempfile::tempdir().expect("临时目录");
        let log_path = temp.path().join("logs").join("com.example.denied.log");
        let gate = PermissionGate::new(
            "com.example.denied",
            PermissionSet::from_spec(&PermissionSpec::default()).expect("空权限"),
        );
        let manifest = PluginManifest::parse(
            r#"
schema_version = 1
id = "com.example.denied"
name = "Denied"
version = "1.0.0"

[[settings]]
key = "quality"
label = "音质"
type = "text"
default = "lossless"
"#,
        )
        .expect("清单");
        let mut config = PluginConfig::new();
        config.apply_defaults(&manifest.settings);
        config
            .set(&manifest.settings[0], SettingValue::Text("high".to_owned()))
            .expect("设置");

        let mut state = HostState::new(
            "com.example.denied",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP 代理"),
            config,
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            Some(log_path.clone()),
        );

        assert!(
            StorageHost::write(&mut state, "k".to_owned(), b"v".to_vec()).is_err(),
            "未授权 storage 必须被拒绝"
        );
        assert!(
            SecretsHost::set(&mut state, "token".to_owned(), "abc".to_owned()).is_err(),
            "未授权 secrets 必须被拒绝"
        );
        assert_eq!(
            SettingsHost::get(&mut state, "quality".to_owned()).as_deref(),
            Some("high")
        );
        assert_eq!(SettingsHost::list_keys(&mut state), vec!["quality"]);

        LogHost::log(&mut state, "info".to_owned(), "hello plugin".to_owned());
        let written = std::fs::read_to_string(&log_path).expect("插件日志文件应落盘");
        assert!(written.contains("[info] hello plugin"));
    }

    #[test]
    fn overlong_plugin_log_lines_are_truncated_instead_of_dropped() {
        let temp = tempfile::tempdir().expect("临时目录");
        let gate = PermissionGate::new(
            "com.example.logs",
            PermissionSet::from_spec(&PermissionSpec::default()).expect("权限"),
        );
        let http = HttpProxy::new(gate.clone(), HttpLimits::default()).expect("HTTP 代理");
        let mut state = HostState::new(
            "com.example.logs",
            gate,
            http,
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            None,
        );

        // 12 KiB 的消息体：旧实现先按 8192 截断再拼 "[info] " 前缀，稳定超限后整条丢弃。
        LogHost::log(&mut state, "info".to_owned(), "汉".repeat(4096));
        let logs = state.logs();
        assert_eq!(logs.len(), 1, "超长日志应截断保留，而不是整条丢弃");
        assert!(logs[0].starts_with("[info] "), "{}", &logs[0][..16]);
        assert!(
            logs[0].len() <= 8 * 1024,
            "单行必须落在上限内：{} 字节",
            logs[0].len()
        );
    }

    #[test]
    fn enforces_plugin_storage_quota() {
        let temp = tempfile::tempdir().expect("临时目录");
        let spec = PermissionSpec {
            storage: true,
            ..PermissionSpec::default()
        };
        let gate = PermissionGate::new(
            "com.example.quota",
            PermissionSet::from_spec(&spec).expect("权限"),
        );
        let http = HttpProxy::new(gate.clone(), HttpLimits::default()).expect("HTTP 代理");
        let mut state = HostState::new(
            "com.example.quota",
            gate,
            http,
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            None,
        );

        let oversized = vec![0u8; 4 * 1024 * 1024 + 1];
        assert!(
            StorageHost::write(&mut state, "big".to_owned(), oversized).is_err(),
            "单值超过上限必须拒绝"
        );
        assert!(StorageHost::write(&mut state, "ok".to_owned(), vec![0u8; 1024]).is_ok());
        assert_eq!(
            StorageHost::list_keys(&mut state).expect("列表"),
            vec!["ok"]
        );
    }

    /// 读取 workspace 根 `Cargo.toml` 的产品版本，避免测试里硬编码宿主版本与真实产物脱节。
    fn product_version() -> String {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
        let text = std::fs::read_to_string(&manifest)
            .unwrap_or_else(|error| panic!("读取 {} 失败：{error}", manifest.display()));
        let doc: toml::Value = toml::from_str(&text).expect("解析 workspace Cargo.toml");
        doc["workspace"]["metadata"]["product"]["version"]
            .as_str()
            .expect("缺少 [workspace.metadata.product] version")
            .to_owned()
    }

    #[test]
    fn loads_local_netease_reference_component_when_built() {
        let unpacked = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/capstan-plugin-netease/dist/unpacked");
        if !unpacked.join("plugin.wasm").is_file() {
            return;
        }
        let temp = tempfile::tempdir().expect("临时目录");
        let plugin_dir = temp.path().join("plugins").join("community.netease");
        std::fs::create_dir_all(&plugin_dir).expect("创建插件目录");
        std::fs::copy(
            unpacked.join("manifest.toml"),
            plugin_dir.join("manifest.toml"),
        )
        .expect("复制清单");
        std::fs::copy(unpacked.join("plugin.wasm"), plugin_dir.join("plugin.wasm"))
            .expect("复制组件");
        if unpacked.join("icon.png").is_file() {
            std::fs::copy(unpacked.join("icon.png"), plugin_dir.join("icon.png"))
                .expect("复制图标");
        }

        let backend =
            Arc::new(super::WasmRuntimeBackend::new(&RuntimeConfig::default()).expect("WASM 后端"));
        let manager = capstan_plugin_host::PluginHostManager::open(
            temp.path(),
            capstan_plugin_api::API_VERSION,
            product_version(),
            capstan_plugin_host::SafeMode::default(),
            Some(backend),
        )
        .expect("打开宿主管理器");

        let id = capstan_plugin_api::PluginId::parse("community.netease").expect("ID");
        manager
            .set_enabled(&id, true)
            .expect("真实编译的网易云 WASM 组件必须通过链接与实例化探针");
        manager.refresh_ui_pages().expect("刷新侧栏页与音乐来源");
        let pages = manager.ui_pages();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].page.id, "home");
        assert_eq!(pages[1].page.id, "library");

        let sources = manager.music_sources();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].plugin_id, "community.netease");
        assert!(sources[0].status.supports_auth);
        assert!(sources[0].icon_path.is_some());

        let blocks = manager
            .render_page("community.netease", "home", None, None)
            .expect("渲染网易云首页");
        assert!(!blocks.is_empty(), "网易云首页应返回至少一个内容块");
        manager
            .invoke_ui_action("community.netease", "refresh_cache", "")
            .expect("执行 UI 动作");
    }

    #[test]
    fn custom_stream_marks_closed_and_evicts_cache_after_trap() {
        use std::collections::HashMap;
        use std::io::Read;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let temp = tempfile::tempdir().expect("临时目录");
        let runtime = runtime(200);
        let component = fixture_component(&runtime, "plugin");
        let gate = PermissionGate::new(
            "com.example.stream",
            PermissionSet::from_spec(&PermissionSpec::default()).expect("权限"),
        );
        let state = HostState::new(
            "com.example.stream",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP 代理"),
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            None,
        );
        let instance = Arc::new(Mutex::new(
            runtime
                .instantiate_component(&component, state)
                .expect("实例化 dummy 组件"),
        ));
        let cache_key = "com.example.stream#stream".to_owned();
        let instances = Arc::new(Mutex::new(HashMap::from([(
            cache_key.clone(),
            super::CachedInstance {
                len: 0,
                modified: None,
                config: String::new(),
                permissions: String::new(),
                instance: Arc::clone(&instance),
                last_used: 1,
            },
        )])));
        let failures = Arc::new(AtomicUsize::new(0));
        let failures_hook = Arc::clone(&failures);

        let mut stream = super::PluginCustomStream {
            instance,
            instances: Arc::clone(&instances),
            cache_key: cache_key.clone(),
            on_failure: Some(Arc::new(move |_| {
                failures_hook.fetch_add(1, Ordering::SeqCst);
            })),
            handle: 1,
            total_len: Some(1024),
            seekable: true,
            offset: 0,
            buf: Vec::new(),
            buf_pos: 0,
            closed: false,
        };

        let mut buf = [0u8; 64];
        assert!(stream.read(&mut buf).is_err(), "dummy read_stream 应 trap");
        assert!(
            stream.closed,
            "trap 后必须标记 closed=true，避免 Drop 再次调用损坏实例的 close_stream"
        );
        assert!(
            !instances.lock().expect("lock").contains_key(&cache_key),
            "trap 后必须立即从缓存驱逐损坏实例"
        );
        assert_eq!(failures.load(Ordering::SeqCst), 1);

        // 后续再次读取应直接返回 BrokenPipe，不再重入损坏实例也不重复计数。
        let retry = stream
            .read(&mut buf)
            .expect_err("已关闭的损坏流不得再次进入 WASM");
        assert_eq!(retry.kind(), std::io::ErrorKind::BrokenPipe);
        assert_eq!(failures.load(Ordering::SeqCst), 1);

        drop(stream);
    }
}
