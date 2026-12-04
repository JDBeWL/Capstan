//! WASM 插件运行时边界。
//!
//! 提供 Component Model 编译/校验、完整 WIT 绑定调用与 epoch 超时中断：所有实例共享一个
//! epoch ticker，实例化与每次导出调用前都会设置 deadline，死循环或长时间占用会被 trap，
//! 不会卡住 UI 或音频线程。本 crate 刻意不依赖 GPUI。

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use capstan_plugin_host::{
    CustomByteStreamReader, HttpLimits, HttpProxy, KeyringVault, LoadedPlugin, OpenedCustomStream,
    OpenedStream, PermissionGate, PluginCall, PluginConfig, PluginLyricDocument, PluginLyricLine,
    PluginLyricWord, PluginRuntimeBackend, PluginStorage, SecretVault,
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

#[derive(Clone)]
struct CachedComponent {
    len: u64,
    modified: Option<SystemTime>,
    component: Component,
}

/// 面向 [`capstan_plugin_host::PluginHostManager`] 的 WASM 后端适配器，由 `capstan-app` 注入。
/// 内部按文件指纹缓存已编译 [`Component`]，避免每次 UI 渲染、搜索或事件派发重复触发 Cranelift 编译。
pub struct WasmRuntimeBackend {
    runtime: PluginRuntime,
    cache: Mutex<HashMap<PathBuf, CachedComponent>>,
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

    fn instantiate(&self, call: &PluginCall<'_>) -> Result<PluginInstance, String> {
        let component = self
            .load_component(&call.plugin.entrypoint)
            .map_err(|error| error.to_string())?;
        let plugin_id = call.plugin.id().as_str();
        let gate = PermissionGate::new(plugin_id, call.plugin.permissions.clone());
        let http = HttpProxy::new(gate.clone(), call.limits.clone()).map_err(|e| e.to_string())?;
        let storage = PluginStorage::open(call.data_root.join(plugin_id).join("storage"))
            .map_err(|e| e.to_string())?;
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
            .map_err(|error| error.to_string())
    }
}

/// 持有存活 WASM 实例的自定义字节流读取器，把 `read-stream` / `seek-stream` / `close-stream`
/// 适配成宿主原生 `Read + Seek`。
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
    ) -> Result<(), String> {
        let call = PluginCall {
            plugin,
            data_root,
            logs_root,
            config,
            limits,
        };
        self.with_instance(&call, "probe", |_instance| Ok(()))
    }

    fn ui_pages(&self, call: &PluginCall<'_>) -> Result<Vec<ApiNavPage>, String> {
        self.with_instance(call, "ui_pages", |instance| {
            instance
                .ui_pages()
                .map(|pages| pages.into_iter().map(api_nav_page).collect())
                .map_err(|error| error.to_string())
        })
    }

    fn ui_status(&self, call: &PluginCall<'_>) -> Result<ApiSourceStatus, String> {
        self.with_instance(call, "ui_status", |instance| {
            instance
                .ui_status()
                .map(api_source_status)
                .map_err(|error| error.to_string())
        })
    }

    fn list_roots(&self, call: &PluginCall<'_>) -> Result<Vec<ApiItem>, String> {
        self.with_instance(call, "list_roots", |instance| {
            instance
                .list_roots()
                .map(|items| items.into_iter().filter_map(api_media_item).collect())
                .map_err(|error| error.to_string())
        })
    }

    fn get_item(&self, call: &PluginCall<'_>, item_id: &str) -> Result<Option<ApiItem>, String> {
        self.with_instance(call, "get_item", |instance| {
            Ok(resolve_media_item(instance, item_id))
        })
    }

    fn ui_render(
        &self,
        call: &PluginCall<'_>,
        request: &capstan_plugin_api::PageRequest,
    ) -> Result<Vec<Block>, String> {
        let request = WitPageRequest {
            page_id: request.page_id.clone(),
            cursor: request.cursor.clone(),
            query: request.query.clone(),
        };
        self.with_instance(call, "ui_render", |instance| {
            let blocks = instance
                .ui_render(&request)
                .map_err(|error| error.to_string())?;
            Ok(blocks
                .into_iter()
                .map(|block| block_to_api(instance, block))
                .collect::<Vec<_>>())
        })
    }

    fn ui_action(
        &self,
        call: &PluginCall<'_>,
        action_id: &str,
        payload: &str,
    ) -> Result<(), String> {
        self.with_instance(call, "ui_action", |instance| {
            instance
                .ui_on_action(action_id, payload)
                .map_err(|error| error.to_string())
        })
    }

    fn search(
        &self,
        call: &PluginCall<'_>,
        query: &str,
        limit: u32,
    ) -> Result<Vec<ApiItem>, String> {
        self.with_instance(call, "search", |instance| {
            instance
                .search(query, "all", None, limit)
                .map(|page| page.items.into_iter().filter_map(api_media_item).collect())
                .map_err(|error| error.to_string())
        })
    }

    fn browse(
        &self,
        call: &PluginCall<'_>,
        node_id: &str,
        limit: u32,
    ) -> Result<Vec<ApiItem>, String> {
        if limit > 0 {
            return self.with_instance(call, "browse", |instance| {
                instance
                    .browse(node_id, None, limit)
                    .map(|page| page.items.into_iter().filter_map(api_media_item).collect())
                    .map_err(|error| error.to_string())
            });
        }
        // `limit == 0` 表示拉取完整合集，按游标分页逐页重置 WASM epoch 预算。
        self.with_instance(call, "browse", |instance| {
            let mut collected = Vec::new();
            let mut cursor: Option<String> = None;
            for _ in 0..100 {
                let page = instance
                    .browse(node_id, cursor.as_deref(), 1000)
                    .map_err(|error| error.to_string())?;
                collected.extend(page.items.into_iter().filter_map(api_media_item));
                match page.next_cursor {
                    Some(next) if !next.is_empty() && cursor.as_deref() != Some(next.as_str()) => {
                        cursor = Some(next);
                    }
                    _ => break,
                }
            }
            Ok(collected)
        })
    }

    fn resolve_stream(
        &self,
        call: &PluginCall<'_>,
        item_id: &str,
        prefer_lossless: bool,
    ) -> Result<ApiStream, String> {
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
                .map_err(|error| error.to_string())
        })
    }

    fn open_stream(
        &self,
        call: &PluginCall<'_>,
        item_id: &str,
        prefer_lossless: bool,
    ) -> Result<OpenedStream, String> {
        let mut instance = self.instantiate(call)?;
        let stream = instance
            .resolve_stream(
                item_id,
                WitQuality {
                    max_bitrate_kbps: None,
                    prefer_lossless,
                },
            )
            .map_err(|error| format!("open_stream: {error}"))?;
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

    fn sync_like(&self, call: &PluginCall<'_>, item_id: &str, liked: bool) -> Result<(), String> {
        self.with_instance(call, "sync_like", |instance| {
            instance
                .sync_like(item_id, liked)
                .map_err(|error| error.to_string())
        })
    }

    fn lyrics_search(
        &self,
        call: &PluginCall<'_>,
        title: &str,
        artist: &str,
        album: Option<&str>,
        duration_ms: Option<u64>,
    ) -> Result<Vec<String>, String> {
        self.with_instance(call, "lyrics_search", |instance| {
            instance
                .search_lyrics(title, artist, album, duration_ms)
                .map_err(|error| error.to_string())
        })
    }

    fn lyrics_fetch(
        &self,
        call: &PluginCall<'_>,
        candidate_id: &str,
    ) -> Result<PluginLyricDocument, String> {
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
                .map_err(|error| error.to_string())
        })
    }

    fn deliver_event(
        &self,
        call: &PluginCall<'_>,
        kind: &str,
        payload_json: &str,
    ) -> Result<(), String> {
        self.with_instance(call, "deliver_event", |instance| {
            instance
                .deliver_event(&WitHostEvent {
                    kind: kind.to_owned(),
                    payload_json: payload_json.to_owned(),
                })
                .map_err(|error| error.to_string())
        })
    }
}

impl WasmRuntimeBackend {
    fn with_instance<T>(
        &self,
        call: &PluginCall<'_>,
        _operation: &str,
        invoke: impl FnOnce(&mut PluginInstance) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut instance = self.instantiate(call)?;
        invoke(&mut instance)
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

fn resolve_media_item(instance: &mut PluginInstance, item_id: &str) -> Option<ApiItem> {
    let wit = instance
        .get_track(item_id)
        .ok()
        .flatten()
        .or_else(|| instance.get_collection(item_id).ok().flatten())
        .or_else(|| instance.get_album(item_id).ok().flatten())
        .or_else(|| instance.get_artist(item_id).ok().flatten())?;
    api_media_item(wit)
}

fn block_to_api(instance: &mut PluginInstance, block: WitBlock) -> Block {
    let mut items = Vec::new();
    for item_id in &block.item_ids {
        if let Some(item) = resolve_media_item(instance, item_id) {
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

    match block.kind {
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
        WitBlockKind::Image => Block::Image {
            bytes: block.image_bytes.unwrap_or_default(),
            mime: "image/png".to_owned(),
            alt: (!block.text.trim().is_empty()).then_some(block.text),
            poll_interval_ms: block.poll_interval_ms,
        },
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

    pub fn list_roots(&mut self) -> Result<Vec<WitItem>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_list_roots(&mut self.store)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn browse(
        &mut self,
        node_id: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<WitPage, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_browse(&mut self.store, node_id, cursor, limit)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn search(
        &mut self,
        query: &str,
        scope: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<WitPage, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_search(&mut self.store, query, scope, cursor, limit)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_track(&mut self, item_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_get_track(&mut self.store, item_id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_collection(&mut self, collection_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_get_collection(&mut self.store, collection_id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_album(&mut self, album_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_get_album(&mut self.store, album_id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_artist(&mut self, artist_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_get_artist(&mut self.store, artist_id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn resolve_stream(
        &mut self,
        item_id: &str,
        quality: WitQuality,
    ) -> Result<WitStream, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_resolve_stream(&mut self.store, item_id, quality)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn read_stream(&mut self, handle: u64, max_bytes: u32) -> Result<Vec<u8>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_read_stream(&mut self.store, handle, max_bytes)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn seek_stream(&mut self, handle: u64, offset: u64) -> Result<u64, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_seek_stream(&mut self.store, handle, offset)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn close_stream(&mut self, handle: u64) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_close_stream(&mut self.store, handle)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn sync_like(&mut self, item_id: &str, liked: bool) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_media_source()
            .call_sync_like(&mut self.store, item_id, liked)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn report_play(&mut self, item_id: &str, played_ms: u64) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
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
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_audio_decoder()
            .call_probe(&mut self.store, header, file_name)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn open_decoder(&mut self, total_len: Option<u64>) -> Result<u64, RuntimeError> {
        self.arm();
        let result = self
            .bindings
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
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_audio_decoder()
            .call_decode(&mut self.store, handle, max_frames)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn seek_decoder(&mut self, handle: u64, frame: u64) -> Result<u64, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_audio_decoder()
            .call_seek(&mut self.store, handle, frame)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn close_decoder(&mut self, handle: u64) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_audio_decoder()
            .call_close(&mut self.store, handle)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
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
        result.map_err(RuntimeError::Plugin)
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
        result.map_err(RuntimeError::Plugin)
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
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_lyrics_provider()
            .call_search(&mut self.store, title, artist, album, duration_ms)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
    }

    pub fn fetch_lyrics(&mut self, candidate_id: &str) -> Result<LyricDocument, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_lyrics_provider()
            .call_fetch(&mut self.store, candidate_id)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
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
        result.map_err(RuntimeError::Plugin)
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
        result.map_err(RuntimeError::Plugin)
    }

    // --- ui-contribution ---

    pub fn ui_status(&mut self) -> Result<WitSourceStatus, RuntimeError> {
        self.arm();
        self.bindings
            .capstan_plugin_ui_contribution()
            .call_status(&mut self.store)
            .map_err(|error| self.call_error(&error))
    }

    pub fn ui_pages(&mut self) -> Result<Vec<NavPage>, RuntimeError> {
        self.arm();
        self.bindings
            .capstan_plugin_ui_contribution()
            .call_pages(&mut self.store)
            .map_err(|error| self.call_error(&error))
    }

    pub fn ui_render(&mut self, request: &WitPageRequest) -> Result<Vec<WitBlock>, RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_ui_contribution()
            .call_render(&mut self.store, request)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
    }

    pub fn ui_on_action(&mut self, action_id: &str, payload: &str) -> Result<(), RuntimeError> {
        self.arm();
        let result = self
            .bindings
            .capstan_plugin_ui_contribution()
            .call_on_action(&mut self.store, action_id, payload)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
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
            "0.8.3",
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
}
