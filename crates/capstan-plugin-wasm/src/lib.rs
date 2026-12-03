//! WASM 插件运行时边界。
//!
//! 提供 Component Model 编译/校验、完整 WIT 绑定调用与 epoch 超时中断：所有实例共享一个
//! epoch ticker，实例化与每次导出调用前都会设置 deadline，死循环或长时间占用会被 trap，
//! 不会卡住 UI 或音频线程。本 crate 刻意不依赖 GPUI。

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use capstan_plugin_host::{
    HttpLimits, HttpProxy, KeyringVault, LoadedPlugin, PermissionGate, PluginConfig,
    PluginRuntimeBackend, PluginStorage, SecretVault,
};
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Config, Engine, Module, Store};

mod imports;
pub use imports::HostState;

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub mod bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "plugin",
    });
}

use bindings::Plugin as PluginBindings;
use bindings::capstan::plugin::types::{MediaItem, Page, QualityPreference, StreamSpec};
use bindings::exports::capstan::plugin::audio_decoder::{DecodedChunk, ProbeInfo};
use bindings::exports::capstan::plugin::dsp::{
    Parameter as DspParameter, ProcessorInfo as DspProcessorInfo,
};
use bindings::exports::capstan::plugin::events::HostEvent as WitHostEvent;
use bindings::exports::capstan::plugin::lyrics_provider::LyricDocument;
use bindings::exports::capstan::plugin::metadata_provider::{Cover, TagCompletion};
use bindings::exports::capstan::plugin::ui_contribution::{
    Block as WitBlock, NavPage, PageRequest,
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
    #[error("插件超过 {0:?} 的执行预算")]
    Timeout(Duration),
    #[error("插件入口没有导出 run 函数")]
    MissingEntrypoint,
    #[error("插件包超过 {0} 字节上限")]
    TooLarge(u64),
}

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub timeout: Duration,
    pub max_bytes: u64,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_millis(500),
            max_bytes: 64 * 1024 * 1024,
        }
    }
}

/// 已编译、只读的插件运行时。`Engine` 可跨线程共享；每个实例必须有自己的 `Store`。
#[derive(Debug)]
pub struct PluginRuntime {
    engine: Engine,
    timeout: Duration,
    max_bytes: u64,
    ticker_stop: Arc<AtomicBool>,
    ticker: Option<JoinHandle<()>>,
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

    /// 用同一套 epoch 预算执行一个最小核心模块的 `run` 导出。
    ///
    /// 这是宿主的探针/连通性检查入口，也用于验证 trap 隔离；插件业务接口走
    /// Component 绑定，不会直接调用任意核心模块。
    pub fn probe_core(&self, wasm: &[u8]) -> Result<(), RuntimeError> {
        let module = Module::new(&self.engine, wasm)
            .map_err(|error| RuntimeError::Compile(error.to_string()))?;
        let mut store = Store::new(&self.engine, ());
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
        let mut linker = Linker::new(&self.engine);
        PluginBindings::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
            .map_err(|error| RuntimeError::Instantiate(error.to_string()))?;
        let mut store = Store::new(&self.engine, state);
        self.arm(&mut store);
        let bindings =
            PluginBindings::instantiate(&mut store, component, &linker).map_err(|error| {
                let debug = format!("{error:?}");
                if debug.contains("capstan-epoch-timeout") {
                    RuntimeError::Timeout(self.timeout)
                } else {
                    RuntimeError::Instantiate(error.to_string())
                }
            })?;
        Ok(PluginInstance {
            store,
            bindings,
            timeout: self.timeout,
        })
    }

    fn arm(&self, store: &mut Store<HostState>) {
        let ticks = (self.timeout.as_millis() / 5).max(1) as u64;
        store.epoch_deadline_callback(|_| Err(wasmtime::Error::msg("capstan-epoch-timeout")));
        store.set_epoch_deadline(ticks);
    }
}

/// 面向 [`capstan_plugin_host::PluginHostManager`] 的 WASM 后端适配器，由 `capstan-app` 注入。
#[derive(Debug)]
pub struct WasmRuntimeBackend {
    runtime: PluginRuntime,
}

impl WasmRuntimeBackend {
    pub fn new(config: &RuntimeConfig) -> Result<Self, RuntimeError> {
        Ok(Self {
            runtime: PluginRuntime::new(config)?,
        })
    }

    #[must_use]
    pub fn runtime(&self) -> &PluginRuntime {
        &self.runtime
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
    ) -> Result<(), String> {
        let component = self
            .runtime
            .validate_component(&plugin.entrypoint)
            .map_err(|error| error.to_string())?;
        let plugin_id = plugin.id().as_str();
        let gate = PermissionGate::new(plugin_id, plugin.permissions.clone());
        let http = HttpProxy::new(gate.clone(), limits.clone()).map_err(|e| e.to_string())?;
        let storage = PluginStorage::open(data_root.join(plugin_id).join("storage"))
            .map_err(|e| e.to_string())?;
        let secrets: Arc<dyn SecretVault> = Arc::new(KeyringVault::for_plugin(plugin_id));
        let log_path = logs_root.join(format!("{plugin_id}.log"));
        let state = HostState::new(
            plugin_id,
            gate,
            http,
            config.clone(),
            storage,
            secrets,
            Some(log_path),
        );
        self.runtime
            .instantiate_component(&component, state)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

/// 一次已实例化的插件。所有导出调用均附带 epoch 超时守卫与错误映射。
pub struct PluginInstance {
    pub store: Store<HostState>,
    pub bindings: PluginBindings,
    timeout: Duration,
}

impl PluginInstance {
    // --- media-source ---

    pub fn list_roots(&mut self) -> Result<Vec<MediaItem>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_list_roots(&mut self.store)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn browse(
        &mut self,
        node_id: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<Page, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_browse(&mut self.store, node_id, cursor, limit)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn search(
        &mut self,
        query: &str,
        scope: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<Page, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_search(&mut self.store, query, scope, cursor, limit)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn get_track(&mut self, item_id: &str) -> Result<Option<MediaItem>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_get_track(&mut self.store, item_id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn get_collection(
        &mut self,
        collection_id: &str,
    ) -> Result<Option<MediaItem>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_get_collection(&mut self.store, collection_id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn get_album(&mut self, album_id: &str) -> Result<Option<MediaItem>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_get_album(&mut self.store, album_id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn get_artist(&mut self, artist_id: &str) -> Result<Option<MediaItem>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_get_artist(&mut self.store, artist_id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn resolve_stream(
        &mut self,
        item_id: &str,
        quality: QualityPreference,
    ) -> Result<StreamSpec, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_resolve_stream(&mut self.store, item_id, quality)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn read_stream(&mut self, handle: u64, max_bytes: u32) -> Result<Vec<u8>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_read_stream(&mut self.store, handle, max_bytes)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn seek_stream(&mut self, handle: u64, offset: u64) -> Result<u64, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_seek_stream(&mut self.store, handle, offset)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn close_stream(&mut self, handle: u64) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_close_stream(&mut self.store, handle)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn sync_like(&mut self, item_id: &str, liked: bool) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_sync_like(&mut self.store, item_id, liked)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn report_play(&mut self, item_id: &str, played_ms: u64) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_report_play(&mut self.store, item_id, played_ms)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    // --- audio-decoder ---

    pub fn probe_decoder(
        &mut self,
        header: &[u8],
        file_name: &str,
    ) -> Result<Option<ProbeInfo>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_audio_decoder()
            .call_probe(&mut self.store, header, file_name)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn open_decoder(&mut self, total_len: Option<u64>) -> Result<u64, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_audio_decoder()
            .call_open(&mut self.store, total_len)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn decode_chunk(
        &mut self,
        handle: u64,
        max_frames: u32,
    ) -> Result<DecodedChunk, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_audio_decoder()
            .call_decode(&mut self.store, handle, max_frames)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn seek_decoder(&mut self, handle: u64, frame: u64) -> Result<u64, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_audio_decoder()
            .call_seek(&mut self.store, handle, frame)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    pub fn close_decoder(&mut self, handle: u64) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_audio_decoder()
            .call_close(&mut self.store, handle)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Trap(format!("插件返回错误：{error:?}")))
    }

    // --- dsp ---

    pub fn list_dsp_processors(&mut self) -> Result<Vec<DspProcessorInfo>, RuntimeError> {
        self.arm();
        self.bindings
            .capstan_plugin_dsp()
            .call_list_processors(&mut self.store)
            .map_err(|error| self.call_error(&error))
    }

    pub fn describe_dsp(&mut self, id: &str) -> Result<Vec<DspParameter>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_dsp()
            .call_describe(&mut self.store, id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Trap)
    }

    pub fn configure_dsp(
        &mut self,
        id: &str,
        params: &[(String, String)],
    ) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_dsp()
            .call_configure(&mut self.store, id, params)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Trap)
    }

    pub fn process_dsp(
        &mut self,
        id: &str,
        sample_rate: u32,
        channels: u16,
        interleaved_f32: &[f32],
    ) -> Result<Vec<f32>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_dsp()
            .call_process(&mut self.store, id, sample_rate, channels, interleaved_f32)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Trap)
    }

    // --- lyrics-provider ---

    pub fn search_lyrics(
        &mut self,
        title: &str,
        artist: &str,
        album: Option<&str>,
        duration_ms: Option<u64>,
    ) -> Result<Vec<String>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_lyrics_provider()
            .call_search(&mut self.store, title, artist, album, duration_ms)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Trap)
    }

    pub fn fetch_lyrics(&mut self, candidate_id: &str) -> Result<LyricDocument, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_lyrics_provider()
            .call_fetch(&mut self.store, candidate_id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Trap)
    }

    // --- metadata-provider ---

    pub fn fetch_cover(
        &mut self,
        artist: &str,
        album: &str,
    ) -> Result<Option<Cover>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_metadata_provider()
            .call_fetch_cover(&mut self.store, artist, album)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Trap)
    }

    pub fn complete_tags(
        &mut self,
        title: &str,
        artist: &str,
        album: &str,
    ) -> Result<Option<TagCompletion>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_metadata_provider()
            .call_complete_tags(&mut self.store, title, artist, album)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Trap)
    }

    // --- ui-contribution ---

    pub fn ui_pages(&mut self) -> Result<Vec<NavPage>, RuntimeError> {
        self.arm();
        self.bindings
            .capstan_plugin_ui_contribution()
            .call_pages(&mut self.store)
            .map_err(|error| self.call_error(&error))
    }

    pub fn ui_render(&mut self, request: &PageRequest) -> Result<Vec<WitBlock>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_ui_contribution()
            .call_render(&mut self.store, request)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Trap)
    }

    pub fn ui_on_action(&mut self, action_id: &str, payload: &str) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_ui_contribution()
            .call_on_action(&mut self.store, action_id, payload)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Trap)
    }

    // --- events ---

    pub fn deliver_event(&mut self, event: &WitHostEvent) -> Result<(), RuntimeError> {
        self.arm();
        self.bindings
            .capstan_plugin_events()
            .call_on_event(&mut self.store, event)
            .map_err(|error| self.call_error(&error))
    }

    #[must_use]
    pub fn logs(&self) -> &[String] {
        self.store.data().logs()
    }

    fn arm(&mut self) {
        let ticks = (self.timeout.as_millis() / 5).max(1) as u64;
        self.store
            .epoch_deadline_callback(|_| Err(wasmtime::Error::msg("capstan-epoch-timeout")));
        self.store.set_epoch_deadline(ticks);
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
    fn fixture_component(runtime: &PluginRuntime) -> wasmtime::component::Component {
        let wit = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../capstan-plugin-api/wit/capstan-plugin.wit");
        let mut resolve = wit_parser::Resolve::default();
        let (package, _) = resolve.push_path(&wit).expect("解析 WIT");
        let world = resolve
            .select_world(&[package], Some("plugin"))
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
        let component = fixture_component(&runtime);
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
}
