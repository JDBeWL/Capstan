//! WASM �������ʱ�߽磬�ṩ Component Model ������У�顢���� WIT �󶨵����Լ�
//! epoch ��ʱ�жϡ�����ʵ������һ�� epoch ticker��ʵ������ÿ�ε�������ǰ��������
//! deadline����ѭ����ʱ��ռ�ûᱻ trap�����Ῠס UI ����Ƶ�̡߳��� crate ������ GPUI��

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use capstan_plugin_host::{
    CallError, CallErrorKind, CustomByteStreamReader, HttpLimits, HttpProxy, KeyringVault,
    LoadedPlugin, OpenedCustomStream, OpenedStream, PermissionGate, PluginCall, PluginConfig,
    PluginLyricDocument, PluginLyricLine, PluginLyricWord, PluginRuntimeBackend, PluginStorage,
    SecretVault,
};
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Config, Engine, Module, Store};

use capstan_plugin_api::{
    Block, Card, CardAction, HlsStream, HttpStream, MediaItem as ApiItem, MediaKind as ApiKind,
    NavPage as ApiNavPage, SourceStatus as ApiSourceStatus, StreamSpec as ApiStream, Tab,
};

mod imports;
pub use imports::HostState;

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub mod bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "plugin",
    });
}

// ������ world �İ󶨣����������ʵ�ʵ���������أ�δ�������������� unsupported��
#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod media_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "media-source-plugin",
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod decoder_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "audio-decoder-plugin",
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod dsp_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "dsp-plugin",
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod lyrics_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "lyrics-provider-plugin",
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod metadata_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "metadata-provider-plugin",
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod ui_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "ui-contribution-plugin",
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
mod events_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "events-plugin",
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
    #[error("WASM �ļ���ȡʧ�ܣ�{0}")]
    Io(#[from] std::io::Error),
    #[error("WASM ����ʧ�ܣ�{0}")]
    Compile(String),
    #[error("WASM ʵ����ʧ�ܣ�{0}")]
    Instantiate(String),
    #[error("WASM ִ��ʧ�ܣ�{0}")]
    Trap(String),
    #[error("{0}")]
    Plugin(String),
    #[error("������� {0:?} ��ִ��Ԥ��")]
    Timeout(Duration),
    #[error("������û�е��� run ����")]
    MissingEntrypoint,
    #[error("��������� {0} �ֽ�����")]
    TooLarge(u64),
}

/// �� WASM �����ڴ���ӳ��������۶�����ʶ��ķ��ֻࣺ�� trap/��ʱ/ʵ����ʧ�ܼ����۶ϣ�
/// ���ҵ����󣨰��������� HTTP ״̬ʧ�ܣ��������Զ�ͣ�á�
#[allow(clippy::needless_pass_by_value)] // `?`/`map_err` ֱ�ӳ��д���ֵ����ֵ���ձ�������¡���õ㡣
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

/// �������ʵ���������ڴ����ޣ�256 MiB�������ÿ�ε��ö����½�ʵ����
/// �������ޣ�������������� 4 GiB �����ڴ������ֱ�Ӵ� OOM��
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
            // �� `HttpLimits::default().timeout`��15s�����벢��������/����������
            // ���Կ���ʽ�� 50ms ��֤��ѭ�� epoch �жϡ�
            timeout: Duration::from_secs(18),
            max_bytes: 64 * 1024 * 1024,
        }
    }
}

/// �ѱ��롢ֻ���Ĳ������ʱ��`Engine` �� `Linker` ���ɿ��̹߳�����ÿ��ʵ�����Լ��� `Store`��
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
        // Linker ֻ���� Engine ����������ʵ�֣���ȫ�ָ��ã�ÿ�� Store ʵ����ʱֱ�ӽ��á�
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

    /// У�鲢���� Component Model �������ʵ��������ִ�в�����롣
    pub fn validate_component(&self, path: &Path) -> Result<Component, RuntimeError> {
        let metadata = std::fs::metadata(path)?;
        if metadata.len() > self.max_bytes {
            return Err(RuntimeError::TooLarge(metadata.len()));
        }
        Component::from_file(&self.engine, path)
            .map_err(|error| RuntimeError::Compile(error.to_string()))
    }

    /// ���ڴ��ֽڱ��� Component����Ҫ�����Լо�������������ʹ�á�
    pub fn validate_component_bytes(&self, bytes: &[u8]) -> Result<Component, RuntimeError> {
        if bytes.len() as u64 > self.max_bytes {
            return Err(RuntimeError::TooLarge(bytes.len() as u64));
        }
        Component::new(&self.engine, bytes)
            .map_err(|error| RuntimeError::Compile(error.to_string()))
    }

    /// ��ͬһ�� epoch Ԥ��ִ��һ����С����ģ��� `run` ����������������̽������ͨ��
    /// �����ڣ�Ҳ������֤ trap ���룻���ҵ��ӿ��� Component �󶨣�����ֱ�ӵ���
    /// �������ģ�顣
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

    /// �� WIT ��ʵ����һ�� Component������������ HTTP/����/�洢/ƾ��/��־��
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
        // ÿ�������������أ����δ�����ýӿ�ʱ��Ӧ���Ϊ None������Ҫ�󵼳�ȫ�� 7 ���ӿڡ�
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
                "���û�е����κ���֧�ֵĲ���ӿ�".to_owned(),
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

/// �����ʵ���������ޡ�ʵ�����������ڴ����ʼ��״̬������ÿ�ε�������ʵ������
/// ����ͬʱԼ����פ�ڴ棨ÿʵ����� 256 MiB������������̭��������ʵ����
const MAX_CACHED_INSTANCES: usize = 4;

struct CachedInstance {
    len: u64,
    modified: Option<SystemTime>,
    config: String,
    permissions: String,
    instance: Arc<Mutex<PluginInstance>>,
}

/// ���� [`capstan_plugin_host::PluginHostManager`] �� WASM ������������� `capstan-app` ע�롣
/// �ڲ������ѱ��� [`Component`] ����ʵ�����Ĳ�� `Store`�������ظ����롢ʵ��������������ڴ�״̬��
pub struct WasmRuntimeBackend {
    runtime: PluginRuntime,
    cache: Mutex<HashMap<PathBuf, CachedComponent>>,
    instances: Mutex<HashMap<String, CachedInstance>>,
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
            instances: Mutex::new(HashMap::new()),
        })
    }

    #[must_use]
    pub fn runtime(&self) -> &PluginRuntime {
        &self.runtime
    }

    /// ��ȡ����� Component������ `(len, modified)` ָ��ʧЧ�ɻ��档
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

    /// ȡ�ÿɸ��õĲ��ʵ������������ļ�������/Ȩ�ޱ仯ʱ�ؽ�����������������ڴ�״̬��
    fn instance(&self, call: &PluginCall<'_>) -> Result<Arc<Mutex<PluginInstance>>, CallError> {
        let plugin_id = call.plugin.id().as_str().to_owned();
        let meta = std::fs::metadata(&call.plugin.entrypoint)
            .map_err(|error| CallError::plugin(error.to_string()))?;
        let len = meta.len();
        let modified = meta.modified().ok();
        let config = format!("{:?}", call.config);
        let permissions = format!("{:?}", call.plugin.permissions);
        {
            let cache = self
                .instances
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = cache.get(&plugin_id)
                && entry.len == len
                && entry.modified == modified
                && entry.config == config
                && entry.permissions == permissions
            {
                return Ok(Arc::clone(&entry.instance));
            }
        }

        let instance = Arc::new(Mutex::new(self.instantiate(call)?));
        let mut cache = self
            .instances
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !cache.contains_key(&plugin_id)
            && cache.len() >= MAX_CACHED_INSTANCES
            && let Some(evicted) = cache.keys().next().cloned()
        {
            cache.remove(&evicted);
        }
        cache.insert(
            plugin_id,
            CachedInstance {
                len,
                modified,
                config,
                permissions,
                instance: Arc::clone(&instance),
            },
        );
        Ok(instance)
    }

    fn evict_instance(&self, plugin_id: &str) {
        self.instances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(plugin_id);
    }
}

/// ���д�� WASM ʵ�����Զ����ֽ�����ȡ������ `read-stream` / `seek-stream` / `close-stream`
/// ���������ԭ�� `Read + Seek`��
struct PluginCustomStream {
    instance: PluginInstance,
    handle: u64,
    total_len: Option<u64>,
    seekable: bool,
    offset: u64,
    buf: Vec<u8>,
    buf_pos: usize,
    closed: bool,
}

impl Drop for PluginCustomStream {
    fn drop(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = self.instance.close_stream(self.handle);
        }
    }
}

impl Read for PluginCustomStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.buf_pos >= self.buf.len() {
            let ask = out.len().clamp(16 * 1024, 256 * 1024) as u32;
            let chunk = self
                .instance
                .read_stream(self.handle, ask)
                .map_err(|error| io::Error::other(error.to_string()))?;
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
        let actual = self
            .instance
            .seek_stream(self.handle, target)
            .map_err(|error| io::Error::other(error.to_string()))?;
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
        };
        self.with_instance(&call, "probe", |_instance| Ok(()))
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
            // ��ҳ����һ����Ԥ�㣬����ÿ�� item �� get_* �������� 18 �롣
            instance.begin_budget();
            let result = (|| {
                let blocks = instance.ui_render(&request).map_err(call_error)?;
                let mut rendered = Vec::with_capacity(blocks.len());
                for block in blocks {
                    if instance.budget_exhausted() {
                        return Err(CallError::new(CallErrorKind::Timeout, "ҳ����Ⱦ������ִ��Ԥ��"));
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
        // `limit == 0` ��ʾ��ȡ�����ϼ������α��ҳ��ҳ���� WASM epoch Ԥ�㡣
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
        let mut instance = self.instantiate(call)?;
        let stream = instance
            .resolve_stream(
                item_id,
                WitQuality {
                    max_bitrate_kbps: None,
                    prefer_lossless,
                },
            )
            .map_err(|error| {
                let error = call_error(error);
                CallError::new(error.kind, format!("open_stream: {error}"))
            })?;
        match api_stream(stream) {
            ApiStream::Http(http) => Ok(OpenedStream::Http(http)),
            ApiStream::Hls(hls) => Ok(OpenedStream::Hls(hls)),
            ApiStream::CustomByteStream(custom) => {
                let reader = PluginCustomStream {
                    instance,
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
        // trap / ��ʱ��� Store ���ܴ��ڲ�һ��״̬���������棬�´ε�������ʵ������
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

fn api_nav_page(page: NavPage) -> ApiNavPage {
    ApiNavPage {
        id: page.id,
        title: page.title,
        icon: page.icon,
    }
}

fn api_source_status(status: WitSourceStatus) -> ApiSourceStatus {
    ApiSourceStatus {
        connected: status.connected,
        supports_auth: status.supports_auth,
        summary: status.summary,
        account_name: status.account_name,
        avatar_url: status.avatar_url,
    }
}

fn api_media_item(item: WitItem) -> Option<ApiItem> {
    let id = capstan_plugin_api::MediaItemId::parse(item.id).ok()?;
    let kind = match item.kind {
        WitKind::Track => ApiKind::Track,
        WitKind::Album => ApiKind::Album,
        WitKind::Artist => ApiKind::Artist,
        WitKind::Playlist => ApiKind::Playlist,
        WitKind::Folder => ApiKind::Folder,
        WitKind::Radio => ApiKind::Radio,
        WitKind::Unknown => ApiKind::Unknown,
    };
    Some(ApiItem {
        id,
        kind,
        title: item.title,
        subtitle: item.subtitle,
        artist: item.artist,
        album: item.album,
        duration_ms: item.duration_ms,
        cover_url: item.cover_url,
        track_no: item.track_no,
        disc_no: item.disc_no,
        year: item.year,
        format_hint: item.format_hint,
        bitrate_kbps: item.bitrate_kbps,
        is_live: item.is_live,
        extra: item.extra.into_iter().collect(),
    })
}

fn api_stream(stream: WitStream) -> ApiStream {
    match stream {
        WitStream::Http(http) => ApiStream::Http(HttpStream {
            url: http.url,
            headers: http.headers,
            format_hint: http.format_hint,
            bitrate_kbps: http.bitrate_kbps,
            duration_ms: http.duration_ms,
            seekable: http.seekable,
            is_live: http.is_live,
            expires_at_unix: http.expires_at_unix,
        }),
        WitStream::Hls(hls) => ApiStream::Hls(HlsStream {
            playlist_url: hls.playlist_url,
            headers: hls.headers,
            is_live: hls.is_live,
        }),
        WitStream::CustomByteStream(custom) => {
            ApiStream::CustomByteStream(capstan_plugin_api::CustomByteStream {
                handle: custom.handle,
                format_hint: custom.format_hint,
                total_len: custom.total_len,
                seekable: custom.seekable,
            })
        }
    }
}

type ItemLookup = fn(&mut PluginInstance, &str) -> Result<Option<WitItem>, RuntimeError>;

fn unsupported_capability(name: &str) -> RuntimeError {
    RuntimeError::Plugin(format!("���δ���� {name} �ӿ�"))
}

fn media_item_from(item: media_bindings::capstan::plugin::types::MediaItem) -> WitItem {
    use media_bindings::capstan::plugin::types::MediaKind;
    WitItem {
        id: item.id,
        kind: match item.kind {
            MediaKind::Track => WitKind::Track,
            MediaKind::Album => WitKind::Album,
            MediaKind::Artist => WitKind::Artist,
            MediaKind::Playlist => WitKind::Playlist,
            MediaKind::Folder => WitKind::Folder,
            MediaKind::Radio => WitKind::Radio,
            MediaKind::Unknown => WitKind::Unknown,
        },
        title: item.title,
        subtitle: item.subtitle,
        artist: item.artist,
        album: item.album,
        duration_ms: item.duration_ms,
        cover_url: item.cover_url,
        track_no: item.track_no,
        disc_no: item.disc_no,
        year: item.year,
        format_hint: item.format_hint,
        bitrate_kbps: item.bitrate_kbps,
        is_live: item.is_live,
        extra: item.extra,
    }
}

fn page_from(page: media_bindings::capstan::plugin::types::Page) -> WitPage {
    WitPage {
        items: page.items.into_iter().map(media_item_from).collect(),
        next_cursor: page.next_cursor,
    }
}

fn stream_from(stream: media_bindings::capstan::plugin::types::StreamSpec) -> WitStream {
    use bindings::capstan::plugin::types::{CustomByteStream, HlsStream, HttpStream};
    use media_bindings::capstan::plugin::types::StreamSpec;
    match stream {
        StreamSpec::Http(http) => WitStream::Http(HttpStream {
            url: http.url,
            headers: http.headers,
            format_hint: http.format_hint,
            bitrate_kbps: http.bitrate_kbps,
            duration_ms: http.duration_ms,
            seekable: http.seekable,
            is_live: http.is_live,
            expires_at_unix: http.expires_at_unix,
        }),
        StreamSpec::Hls(hls) => WitStream::Hls(HlsStream {
            playlist_url: hls.playlist_url,
            headers: hls.headers,
            is_live: hls.is_live,
        }),
        StreamSpec::CustomByteStream(custom) => WitStream::CustomByteStream(CustomByteStream {
            handle: custom.handle,
            format_hint: custom.format_hint,
            total_len: custom.total_len,
            seekable: custom.seekable,
        }),
    }
}

fn nav_page_from(page: ui_bindings::exports::capstan::plugin::ui_contribution::NavPage) -> NavPage {
    NavPage {
        id: page.id,
        title: page.title,
        icon: page.icon,
    }
}

fn source_status_from(
    status: ui_bindings::exports::capstan::plugin::ui_contribution::SourceStatus,
) -> WitSourceStatus {
    WitSourceStatus {
        connected: status.connected,
        supports_auth: status.supports_auth,
        summary: status.summary,
        account_name: status.account_name,
        avatar_url: status.avatar_url,
    }
}

fn page_request_to(
    request: &WitPageRequest,
) -> ui_bindings::exports::capstan::plugin::ui_contribution::PageRequest {
    ui_bindings::exports::capstan::plugin::ui_contribution::PageRequest {
        page_id: request.page_id.clone(),
        cursor: request.cursor.clone(),
        query: request.query.clone(),
    }
}

fn block_from(block: ui_bindings::exports::capstan::plugin::ui_contribution::Block) -> WitBlock {
    use bindings::exports::capstan::plugin::ui_contribution::Action;
    use ui_bindings::exports::capstan::plugin::ui_contribution::BlockKind;
    WitBlock {
        kind: match block.kind {
            BlockKind::Heading => WitBlockKind::Heading,
            BlockKind::Paragraph => WitBlockKind::Paragraph,
            BlockKind::SearchBar => WitBlockKind::SearchBar,
            BlockKind::Shelf => WitBlockKind::Shelf,
            BlockKind::HeroRow => WitBlockKind::HeroRow,
            BlockKind::QuickGrid => WitBlockKind::QuickGrid,
            BlockKind::Tabs => WitBlockKind::Tabs,
            BlockKind::Banner => WitBlockKind::Banner,
            BlockKind::Button => WitBlockKind::Button,
            BlockKind::TrackTable => WitBlockKind::TrackTable,
            BlockKind::CardGrid => WitBlockKind::CardGrid,
            BlockKind::QrCode => WitBlockKind::QrCode,
            BlockKind::Image => WitBlockKind::Image,
        },
        text: block.text,
        item_ids: block.item_ids,
        actions: block
            .actions
            .into_iter()
            .map(|action| Action {
                id: action.id,
                label: action.label,
                primary: action.primary,
            })
            .collect(),
        image_bytes: block.image_bytes,
        poll_interval_ms: block.poll_interval_ms,
    }
}

fn probe_info_from(
    info: decoder_bindings::exports::capstan::plugin::audio_decoder::ProbeInfo,
) -> ProbeInfo {
    ProbeInfo {
        format: info.format,
        sample_rate: info.sample_rate,
        channels: info.channels,
    }
}

fn decoded_chunk_from(
    chunk: decoder_bindings::exports::capstan::plugin::audio_decoder::DecodedChunk,
) -> DecodedChunk {
    DecodedChunk {
        sample_rate: chunk.sample_rate,
        channels: chunk.channels,
        frames: chunk.frames,
        interleaved_f32: chunk.interleaved_f32,
        is_last: chunk.is_last,
    }
}

fn dsp_processor_info_from(
    info: dsp_bindings::exports::capstan::plugin::dsp::ProcessorInfo,
) -> DspProcessorInfo {
    DspProcessorInfo {
        id: info.id,
        name: info.name,
        latency_frames: info.latency_frames,
    }
}

fn dsp_parameter_from(
    parameter: dsp_bindings::exports::capstan::plugin::dsp::Parameter,
) -> DspParameter {
    use bindings::exports::capstan::plugin::dsp::ParameterKind;
    use dsp_bindings::exports::capstan::plugin::dsp::ParameterKind as SourceKind;
    DspParameter {
        key: parameter.key,
        label: parameter.label,
        kind: match parameter.kind {
            SourceKind::Float => ParameterKind::Float,
            SourceKind::Integer => ParameterKind::Integer,
            SourceKind::Boolean => ParameterKind::Boolean,
            SourceKind::Choice => ParameterKind::Choice,
        },
        min: parameter.min,
        max: parameter.max,
        default: parameter.default,
        choices: parameter.choices,
    }
}

fn lyric_document_from(
    document: lyrics_bindings::exports::capstan::plugin::lyrics_provider::LyricDocument,
) -> LyricDocument {
    use bindings::exports::capstan::plugin::lyrics_provider::{LyricLine, LyricWord};
    LyricDocument {
        lines: document
            .lines
            .into_iter()
            .map(|line| LyricLine {
                start_ms: line.start_ms,
                end_ms: line.end_ms,
                words: line
                    .words
                    .into_iter()
                    .map(|word| LyricWord {
                        start_ms: word.start_ms,
                        end_ms: word.end_ms,
                        text: word.text,
                    })
                    .collect(),
                translation: line.translation,
                romaji: line.romaji,
            })
            .collect(),
        offset_ms: document.offset_ms,
        synced: document.synced,
    }
}

fn cover_from(
    cover: metadata_bindings::exports::capstan::plugin::metadata_provider::Cover,
) -> Cover {
    Cover {
        bytes: cover.bytes,
        mime: cover.mime,
    }
}

fn tag_completion_from(
    tags: metadata_bindings::exports::capstan::plugin::metadata_provider::TagCompletion,
) -> TagCompletion {
    TagCompletion {
        title: tags.title,
        artist: tags.artist,
        album: tags.album,
        year: tags.year,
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
            // ��ʱ/��Ԥ��ľ��������������ף����ܱ�����һ���������ԡ��̵���
            Err(error @ (RuntimeError::Timeout(_) | RuntimeError::Trap(_))) => {
                return Err(call_error(error));
            }
            // �ս���� ID ���Ͳ�ƥ�䣺����������һ���ӿڡ�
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

/// һ����ʵ�����Ĳ�������е������þ����� epoch ��ʱ���������ӳ�䡣
/// ������������ʵ�ʵ�����ѡ���أ�ȱʧ�������� unsupported��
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
    /// ���θ��ϲ�������ҳ����Ⱦ�����ܽ�ֹʱ�䣻`None` ʱÿ�ε�������һ������Ԥ�㡣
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

    /// Ϊһ�θ��ϲ���������Ԥ�㣬�ڼ����е������ù���ͬһ��ֹʱ�䡣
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
        .expect("����ʱ")
    }

    #[test]
    fn interrupts_an_infinite_loop_without_hanging_the_host() {
        let runtime = runtime(50);
        let error = runtime
            .probe_core(b"(module (func (export \"run\") (loop br 0)))")
            .expect_err("��ѭ�����뱻 epoch �ж�");
        assert!(matches!(error, RuntimeError::Timeout(_)), "{error}");
    }

    #[test]
    fn runs_a_normal_module_and_rejects_invalid_bytes() {
        let runtime = runtime(100);
        runtime
            .probe_core(b"(module (func (export \"run\")))")
            .expect("����ģ��Ӧִ��");
        assert!(runtime.probe_core(b"not wasm").is_err());
    }

    #[test]
    fn rejects_modules_exceeding_the_memory_limit() {
        let runtime = runtime(100);
        // 8000 ҳ �� 500 MiB��������ʵ�� 256 MiB ���ޣ�ʵ��������ʧ�ܡ�
        let error = runtime
            .probe_core(b"(module (memory 8000) (func (export \"run\")))")
            .expect_err("�����ڴ����޵�ģ�����ܾ�ʵ����");
        assert!(matches!(error, RuntimeError::Instantiate(_)), "{error}");
    }

    #[test]
    fn rejects_oversized_component_files_before_compilation() {
        let temp = tempfile::tempdir().expect("��ʱĿ¼");
        let path = temp.path().join("plugin.wasm");
        std::fs::write(&path, vec![0u8; 2048]).expect("д�ļ�");
        let runtime = PluginRuntime::new(&RuntimeConfig {
            timeout: Duration::from_millis(50),
            max_bytes: 1024,
        })
        .expect("����ʱ");
        assert!(matches!(
            runtime.validate_component(&path),
            Err(RuntimeError::TooLarge(_))
        ));
    }

    /// ����ʽ WIT ����һ������ world �� dummy Component��
    /// ����ʵ�����߸��ӿڣ�������Ϊ `unreachable`��������֤�������ӡ�
    /// ���������� typed call ·����ͬʱ�����󱨳ɹ������
    fn fixture_component(
        runtime: &PluginRuntime,
        world_name: &str,
    ) -> wasmtime::component::Component {
        let wit = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../capstan-plugin-api/wit/capstan-plugin.wit");
        let mut resolve = wit_parser::Resolve::default();
        let (package, _) = resolve.push_path(&wit).expect("���� WIT");
        let world = resolve
            .select_world(&[package], Some(world_name))
            .expect("ѡ�� world");
        let mut module = wit_component::dummy_module(&resolve, world, ManglingAndAbi::Standard32);
        wit_component::embed_component_metadata(
            &mut module,
            &resolve,
            world,
            wit_component::StringEncoding::UTF8,
            true,
        )
        .expect("Ƕ�����Ԫ����");
        let bytes = wit_component::ComponentEncoder::default()
            .module(&module)
            .expect("���غ���ģ��")
            .validate(true)
            .encode()
            .expect("���� Component");
        runtime
            .validate_component_bytes(&bytes)
            .expect("У�� Component")
    }

    #[test]
    fn instantiates_the_full_wit_fixture_and_links_host_imports() {
        let temp = tempfile::tempdir().expect("��ʱĿ¼");
        let runtime = runtime(200);
        let component = fixture_component(&runtime, "plugin");
        let spec = PermissionSpec {
            network: vec!["api.example.com".to_owned()],
            storage: true,
            ..PermissionSpec::default()
        };
        let gate = PermissionGate::new(
            "com.example.fixture",
            PermissionSet::from_spec(&spec).expect("Ȩ��"),
        );
        let state = HostState::new(
            "com.example.fixture",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP ����"),
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("�洢"),
            Arc::new(MemoryVault::default()),
            Some(temp.path().join("logs").join("com.example.fixture.log")),
        );
        let mut instance = runtime
            .instantiate_component(&component, state)
            .expect("���� world Ӧ��ʵ������������������");
        let error = instance
            .list_roots()
            .expect_err("dummy ����������� unreachable������Ӧ trap");
        assert!(matches!(error, RuntimeError::Trap(_)), "{error}");
        assert!(
            matches!(instance.read_stream(1, 1024), Err(RuntimeError::Trap(_))),
            "custom-byte-stream ��д����Ӧ������"
        );
        assert!(instance.logs().is_empty());
    }

    #[test]
    fn lyrics_only_component_needs_no_stubs_for_other_capabilities() {
        let temp = tempfile::tempdir().expect("��ʱĿ¼");
        let runtime = runtime(200);
        let component = fixture_component(&runtime, "lyrics-provider-plugin");
        let gate = PermissionGate::new(
            "com.example.lyrics",
            PermissionSet::from_spec(&PermissionSpec::default()).expect("Ȩ��"),
        );
        let state = HostState::new(
            "com.example.lyrics",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP ����"),
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("�洢"),
            Arc::new(MemoryVault::default()),
            None,
        );
        let mut instance = runtime
            .instantiate_component(&component, state)
            .expect("������������Ҫʵ�� media-source �Ƚӿ�");
        assert!(
            matches!(instance.list_roots(), Err(RuntimeError::Plugin(_))),
            "δ���� media-source ʱӦ���� unsupported��������ʵ����ʧ��"
        );
        assert!(
            matches!(
                instance.fetch_lyrics("candidate"),
                Err(RuntimeError::Trap(_))
            ),
            "lyrics-provider ����Ӧ�ѳɹ�����"
        );
    }

    #[test]
    fn enforces_storage_and_secrets_permissions_and_exposes_settings_and_log_file() {
        let temp = tempfile::tempdir().expect("��ʱĿ¼");
        let log_path = temp.path().join("logs").join("com.example.denied.log");
        let gate = PermissionGate::new(
            "com.example.denied",
            PermissionSet::from_spec(&PermissionSpec::default()).expect("��Ȩ��"),
        );
        let manifest = PluginManifest::parse(
            r#"
schema_version = 1
id = "com.example.denied"
name = "Denied"
version = "1.0.0"

[[settings]]
key = "quality"
label = "����"
type = "text"
default = "lossless"
"#,
        )
        .expect("�嵥");
        let mut config = PluginConfig::new();
        config.apply_defaults(&manifest.settings);
        config
            .set(&manifest.settings[0], SettingValue::Text("high".to_owned()))
            .expect("����");

        let mut state = HostState::new(
            "com.example.denied",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP ����"),
            config,
            PluginStorage::open(temp.path().join("storage")).expect("�洢"),
            Arc::new(MemoryVault::default()),
            Some(log_path.clone()),
        );

        assert!(
            StorageHost::write(&mut state, "k".to_owned(), b"v".to_vec()).is_err(),
            "δ��Ȩ storage ���뱻�ܾ�"
        );
        assert!(
            SecretsHost::set(&mut state, "token".to_owned(), "abc".to_owned()).is_err(),
            "δ��Ȩ secrets ���뱻�ܾ�"
        );
        assert_eq!(
            SettingsHost::get(&mut state, "quality".to_owned()).as_deref(),
            Some("high")
        );
        assert_eq!(SettingsHost::list_keys(&mut state), vec!["quality"]);

        LogHost::log(&mut state, "info".to_owned(), "hello plugin".to_owned());
        let written = std::fs::read_to_string(&log_path).expect("�����־�ļ�Ӧ����");
        assert!(written.contains("[info] hello plugin"));
    }

    #[test]
    fn enforces_plugin_storage_quota() {
        let temp = tempfile::tempdir().expect("��ʱĿ¼");
        let spec = PermissionSpec {
            storage: true,
            ..PermissionSpec::default()
        };
        let gate = PermissionGate::new(
            "com.example.quota",
            PermissionSet::from_spec(&spec).expect("Ȩ��"),
        );
        let http = HttpProxy::new(gate.clone(), HttpLimits::default()).expect("HTTP ����");
        let mut state = HostState::new(
            "com.example.quota",
            gate,
            http,
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("�洢"),
            Arc::new(MemoryVault::default()),
            None,
        );

        let oversized = vec![0u8; 4 * 1024 * 1024 + 1];
        assert!(
            StorageHost::write(&mut state, "big".to_owned(), oversized).is_err(),
            "��ֵ�������ޱ���ܾ�"
        );
        assert!(StorageHost::write(&mut state, "ok".to_owned(), vec![0u8; 1024]).is_ok());
        assert_eq!(StorageHost::list_keys(&mut state).expect("�б�"), vec!["ok"]);
    }

    /// ��ȡ workspace �� `Cargo.toml` �Ĳ�Ʒ�汾�����������Ӳ���������汾����ʵ�����ѽڡ�
    fn product_version() -> String {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
        let text = std::fs::read_to_string(&manifest)
            .unwrap_or_else(|error| panic!("��ȡ {} ʧ�ܣ�{error}", manifest.display()));
        let doc: toml::Value = toml::from_str(&text).expect("���� workspace Cargo.toml");
        doc["workspace"]["metadata"]["product"]["version"]
            .as_str()
            .expect("ȱ�� [workspace.metadata.product] version")
            .to_owned()
    }

    #[test]
    fn loads_local_netease_reference_component_when_built() {
        let unpacked = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/capstan-plugin-netease/dist/unpacked");
        if !unpacked.join("plugin.wasm").is_file() {
            return;
        }
        let temp = tempfile::tempdir().expect("��ʱĿ¼");
        let plugin_dir = temp.path().join("plugins").join("community.netease");
        std::fs::create_dir_all(&plugin_dir).expect("�������Ŀ¼");
        std::fs::copy(
            unpacked.join("manifest.toml"),
            plugin_dir.join("manifest.toml"),
        )
        .expect("�����嵥");
        std::fs::copy(unpacked.join("plugin.wasm"), plugin_dir.join("plugin.wasm"))
            .expect("�������");
        if unpacked.join("icon.png").is_file() {
            std::fs::copy(unpacked.join("icon.png"), plugin_dir.join("icon.png")).expect("����ͼ��");
        }

        let backend =
            Arc::new(super::WasmRuntimeBackend::new(&RuntimeConfig::default()).expect("WASM ���"));
        let manager = capstan_plugin_host::PluginHostManager::open(
            temp.path(),
            capstan_plugin_api::API_VERSION,
            product_version(),
            capstan_plugin_host::SafeMode::default(),
            Some(backend),
        )
        .expect("������������");

        let id = capstan_plugin_api::PluginId::parse("community.netease").expect("ID");
        manager
            .set_enabled(&id, true)
            .expect("��ʵ����������� WASM �������ͨ��������ʵ����̽��");
        manager.refresh_ui_pages().expect("ˢ�²���ҳ��������Դ");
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
            .expect("��Ⱦ��������ҳ");
        assert!(!blocks.is_empty(), "��������ҳӦ��������һ�����ݿ�");
        manager
            .invoke_ui_action("community.netease", "refresh_cache", "")
            .expect("ִ�� UI ����");
    }
}
