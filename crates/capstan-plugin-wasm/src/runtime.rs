//! 运行时核心，包含错误类型、实例限制与共享 `Engine`/`Linker` 的 [`PluginRuntime`]。

use super::*;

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

/// 把 WASM 运行期错误映射成宿主熔断器可识别的分类，只有 trap、超时、实例化失败计入熔断，
/// 插件业务错误（包含网络与 HTTP 状态失败）不触发自动停用。
#[allow(clippy::needless_pass_by_value)] // `?`/`map_err` 直接持有错误值，按值接收避免额外克隆调用点。
pub(super) fn call_error(error: RuntimeError) -> CallError {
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
pub(super) const MAX_BROWSE_ITEMS: usize = 10_000;
/// 单次 `search` / `list_roots` / `browse(limit > 0)` 返回条目上限。正常情况下 UI 只取
/// 几十到几百条，2000 足够覆盖合法插件，又能挡住恶意插件把返回值当内存放大器。
pub(super) const MAX_RETURNED_ITEMS: usize = 2_000;
/// 单次 `ui_render` 返回的块数上限。
pub(super) const MAX_RENDER_BLOCKS: usize = 512;
/// 单次 `ui_render` 所有图片块的累计原始字节上限，避免一页塞进大量图片撑爆宿主。
pub(super) const MAX_RENDER_IMAGE_BYTES: usize = 64 * 1024 * 1024;
/// 单次 `lyrics_fetch` 返回的歌词行数上限。
pub(super) const MAX_LYRIC_LINES: usize = 2_000;
/// 单个图片块的原始字节上限（解码前的第一道门）。
pub(super) const MAX_BLOCK_IMAGE_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn instance_limits() -> wasmtime::StoreLimits {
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
            // 与 `HttpLimits::default().timeout`（15s）对齐并留出解密与解析余量；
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
    decoder_v3_linker: Linker<DecoderHostState>,
    timeout: Duration,
    max_bytes: u64,
    /// 活跃调用门闩，ticker 只在有调用时推进 epoch。
    epoch_gate: Arc<EpochGate>,
    /// ticker 累计推进的 epoch 数，用于确认空闲时确实不再唤醒。
    epoch_ticks: Arc<AtomicU64>,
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
        self.epoch_gate.stop.store(true, Ordering::Release);
        self.epoch_gate.wake.notify_all();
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
        enable_compilation_cache(&mut engine_config, &compilation_cache_dir());
        let engine = Engine::new(&engine_config)
            .map_err(|error| RuntimeError::Compile(error.to_string()))?;
        // Linker 只依赖 Engine 与宿主导入实现，可全局复用；每个 Store 实例化时直接借用。
        let mut linker = Linker::new(&engine);
        PluginBindings::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
            .map_err(|error| RuntimeError::Instantiate(error.to_string()))?;
        let mut decoder_v3_linker = Linker::new(&engine);
        decoder_v3_bindings::AudioDecoderPlugin::add_to_linker::<_, HasSelf<_>>(
            &mut decoder_v3_linker,
            |state| state,
        )
        .map_err(|error| RuntimeError::Instantiate(error.to_string()))?;
        let epoch_gate = Arc::new(EpochGate::new());
        let epoch_ticks = Arc::new(AtomicU64::new(0));
        let ticker_gate = Arc::clone(&epoch_gate);
        let ticker_engine = engine.clone();
        let ticker_ticks = Arc::clone(&epoch_ticks);
        let ticker = std::thread::Builder::new()
            .name("capstan-plugin-epoch".to_owned())
            .spawn(move || run_epoch_ticker(ticker_gate, ticker_engine, ticker_ticks))
            .map_err(RuntimeError::Io)?;
        Ok(Self {
            engine,
            linker,
            decoder_v3_linker,
            timeout: config.timeout,
            max_bytes: config.max_bytes,
            epoch_gate,
            epoch_ticks,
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
        let _active = self.epoch_gate.begin();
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

    pub(super) fn engine(&self) -> &Engine {
        &self.engine
    }

    pub(super) fn decoder_v3_linker(&self) -> &Linker<DecoderHostState> {
        &self.decoder_v3_linker
    }

    pub(super) fn epoch_gate(&self) -> Arc<EpochGate> {
        Arc::clone(&self.epoch_gate)
    }

    /// 打开一份 `capstan:decoder@0.3.0` 独立解码会话。
    pub fn open_decoder_v3(
        &self,
        component: &Component,
        plugin_id: &str,
        log_path: Option<PathBuf>,
        path: &Path,
        on_failure: Option<StreamFailureHook>,
    ) -> Result<WasmDecoderSession, RuntimeError> {
        WasmDecoderSession::open(self, component, plugin_id, log_path, path, on_failure)
    }

    /// 校验一个 `capstan:decoder@0.3.0` 组件是否可链接并实例化。
    pub fn probe_decoder_v3(
        &self,
        component: &Component,
        plugin_id: &str,
        log_path: Option<PathBuf>,
    ) -> Result<(), RuntimeError> {
        WasmDecoderSession::probe(self, component, plugin_id, log_path)
    }

    /// ticker 累计推进的 epoch 数，可用于诊断运行时空闲时是否仍在唤醒。
    #[must_use]
    pub fn epoch_ticks(&self) -> u64 {
        self.epoch_ticks.load(Ordering::Relaxed)
    }

    /// 用 WIT 绑定实例化一个 Component，并挂上宿主 HTTP、设置、存储、凭据、日志。
    pub fn instantiate_component(
        &self,
        component: &Component,
        state: HostState,
    ) -> Result<PluginInstance, RuntimeError> {
        let _active = self.epoch_gate.begin();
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
        // 每个能力独立加载，组件未导出该接口时对应句柄为 None，不再要求导出全部 7 个接口。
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
            epoch_gate: Arc::clone(&self.epoch_gate),
        })
    }

    fn arm(&self, store: &mut Store<HostState>) {
        let ticks = (self.timeout.as_millis() / 5).max(1) as u64;
        store.epoch_deadline_callback(|_| Err(wasmtime::Error::msg("capstan-epoch-timeout")));
        store.set_epoch_deadline(ticks);
    }
}
