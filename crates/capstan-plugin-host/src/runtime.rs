//! 插件运行时管理器，把注册表、安全模式、熔断看门狗、事件总线与可注入的 WASM 后端
//! 串成闭环。本模块不依赖 `wasmtime`；WASM 后端实现 [`PluginRuntimeBackend`]，由
//! `capstan-app` 在装配层注入，`capstan-ui` 只面对 [`PluginHostManager`]。

use std::collections::BTreeMap;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use capstan_pkg::SourceRecord;
use capstan_plugin_api::{
    Block, HlsStream, HttpStream, MediaItem, NavPage, PageRequest, Permission, PermissionSet,
    PluginId, PluginKind, SourceStatus, StreamSpec,
};

use crate::config::PluginConfig;
use crate::error::HostError;
use crate::gate::PermissionGate;
use crate::http::HttpLimits;
use crate::plugin::LoadedPlugin;
use crate::registry::PluginRegistry;
use crate::safe_mode::SafeMode;
use crate::watchdog::{Watchdog, WatchdogConfig};

/// 插件自定义字节流（`custom-byte-stream`）的宿主侧读取抽象。
/// 实现者通常持有对应插件的存活实例，并在 `Drop` 时调用 `close-stream` 释放句柄。
pub trait CustomByteStreamReader: Read + Seek + Send {
    fn is_seekable(&self) -> bool;

    fn byte_len(&self) -> Option<u64>;
}

/// 打开后的自定义字节流，附带容器提示与直播标记。
pub struct OpenedCustomStream {
    pub format_hint: Option<String>,
    pub live: bool,
    pub reader: Box<dyn CustomByteStreamReader>,
}

/// 解析并校验权限后的可播放媒体流。
pub enum OpenedStream {
    Http(HttpStream),
    Hls(HlsStream),
    Custom(OpenedCustomStream),
}

/// 插件返回的逐字歌词词元。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginLyricWord {
    pub start_ms: u32,
    pub end_ms: u32,
    pub text: String,
}

/// 插件返回的歌词行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginLyricLine {
    pub start_ms: u32,
    pub end_ms: u32,
    pub words: Vec<PluginLyricWord>,
    pub translation: Option<String>,
    pub romaji: Option<String>,
}

/// 插件返回的歌词文档。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginLyricDocument {
    pub lines: Vec<PluginLyricLine>,
    pub offset_ms: i32,
    pub synced: bool,
}

/// 顶栏/底栏状态徽章用的轻量插件运行总览。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PluginStatusOverview {
    pub enabled: usize,
    pub tripped: usize,
    pub load_errors: usize,
    pub safe_mode: bool,
}

/// 自定义字节流在解码阶段失败时的回调。
pub type StreamFailureHook = Arc<dyn Fn(&str) + Send + Sync>;

/// 一次插件调用的宿主侧上下文。后端据此打开隔离 Store、挂载权限门控与配置。
pub struct PluginCall<'a> {
    pub plugin: &'a LoadedPlugin,
    pub data_root: &'a Path,
    pub logs_root: &'a Path,
    pub config: &'a PluginConfig,
    pub limits: &'a HttpLimits,
    /// 自定义字节流在解码阶段发生 trap/超时时回调，用于计入宿主熔断器。
    pub on_stream_failure: Option<StreamFailureHook>,
}

/// 插件调用失败的分类。熔断器只把宿主可隔离的异常（trap、超时、实例化失败）计入失败；
/// 断网、HTTP 401 等业务/网络错误不应导致插件被自动停用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallErrorKind {
    Trap,
    Timeout,
    Instantiate,
    Plugin,
    Unsupported,
    Other,
}

impl CallErrorKind {
    #[must_use]
    pub fn counts_toward_circuit(self) -> bool {
        matches!(self, Self::Trap | Self::Timeout | Self::Instantiate)
    }
}

/// 后端返回的结构化调用错误。`message` 供日志与 UI 展示，`kind` 供熔断策略判断。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallError {
    pub kind: CallErrorKind,
    pub message: String,
}

impl CallError {
    pub fn new(kind: CallErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn plugin(message: impl Into<String>) -> Self {
        Self::new(CallErrorKind::Plugin, message)
    }

    #[must_use]
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(CallErrorKind::Unsupported, message)
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CallError {}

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
    ) -> Result<(), CallError>;

    /// 释放指定插件的驻留实例与编译产物。停用、卸载或仅标记停用时必须调用，
    /// 否则 WASM `Store`（最高 256 MiB 线性内存）与后台代理线程会一直留在内存里。
    /// 默认空实现，便于只做校验的测试后端。
    fn evict(&self, _plugin_id: &str) {}

    /// 声明式导航页。默认返回空列表，便于只实现校验的测试后端。
    fn ui_pages(&self, _call: &PluginCall<'_>) -> Result<Vec<NavPage>, CallError> {
        Ok(Vec::new())
    }

    /// 插件账号与连接状态摘要，展示在来源切换器与设置插件页。
    fn ui_status(&self, _call: &PluginCall<'_>) -> Result<SourceStatus, CallError> {
        Ok(SourceStatus::default())
    }

    /// 渲染一个插件页面。返回宿主可直接消费的块模型。
    fn ui_render(
        &self,
        _call: &PluginCall<'_>,
        _request: &PageRequest,
    ) -> Result<Vec<Block>, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持声明式 UI"))
    }

    /// 执行页面按钮、搜索栏或表单动作。
    fn ui_action(
        &self,
        _call: &PluginCall<'_>,
        _action_id: &str,
        _payload: &str,
    ) -> Result<(), CallError> {
        Err(CallError::unsupported("当前运行时后端不支持 UI 动作"))
    }

    /// 音乐来源的顶层目录（如个人歌单、每日推荐或收藏夹），供侧栏展示。
    fn list_roots(&self, _call: &PluginCall<'_>) -> Result<Vec<MediaItem>, CallError> {
        Ok(Vec::new())
    }

    /// 按条目 ID 读取单个合集、专辑、艺术家或曲目元信息。
    fn get_item(
        &self,
        _call: &PluginCall<'_>,
        _item_id: &str,
    ) -> Result<Option<MediaItem>, CallError> {
        Ok(None)
    }

    /// 多源搜索。
    fn search(
        &self,
        _call: &PluginCall<'_>,
        _query: &str,
        _limit: u32,
    ) -> Result<Vec<MediaItem>, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持媒体搜索"))
    }

    /// 浏览指定合集/歌单/推荐节点下的曲目列表。
    fn browse(
        &self,
        _call: &PluginCall<'_>,
        _node_id: &str,
        _limit: u32,
    ) -> Result<Vec<MediaItem>, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持合集浏览"))
    }

    /// 解析远端播放地址；数据面仍由宿主原生音频引擎完成。
    fn resolve_stream(
        &self,
        _call: &PluginCall<'_>,
        _item_id: &str,
        _prefer_lossless: bool,
    ) -> Result<StreamSpec, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持流解析"))
    }

    /// 解析并打开播放流；若插件返回 `custom-byte-stream`，由后端保持对应实例存活以供分块读取。
    fn open_stream(
        &self,
        call: &PluginCall<'_>,
        item_id: &str,
        prefer_lossless: bool,
    ) -> Result<OpenedStream, CallError> {
        match self.resolve_stream(call, item_id, prefer_lossless)? {
            StreamSpec::Http(http) => Ok(OpenedStream::Http(http)),
            StreamSpec::Hls(hls) => Ok(OpenedStream::Hls(hls)),
            StreamSpec::CustomByteStream(_) => {
                Err(CallError::unsupported("当前运行时后端不支持自定义字节流"))
            }
        }
    }

    /// 把收藏状态同步回来源站。
    fn sync_like(
        &self,
        _call: &PluginCall<'_>,
        _item_id: &str,
        _liked: bool,
    ) -> Result<(), CallError> {
        Err(CallError::unsupported("当前运行时后端不支持收藏同步"))
    }

    /// 搜索歌词候选 ID 列表。
    fn lyrics_search(
        &self,
        _call: &PluginCall<'_>,
        _title: &str,
        _artist: &str,
        _album: Option<&str>,
        _duration_ms: Option<u64>,
    ) -> Result<Vec<String>, CallError> {
        Ok(Vec::new())
    }

    /// 拉取指定候选的逐字歌词文档。
    fn lyrics_fetch(
        &self,
        _call: &PluginCall<'_>,
        _candidate_id: &str,
    ) -> Result<PluginLyricDocument, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持插件歌词拉取"))
    }

    /// 投递播放/曲库生命周期事件。
    fn deliver_event(
        &self,
        _call: &PluginCall<'_>,
        _kind: &str,
        _payload_json: &str,
    ) -> Result<(), CallError> {
        Ok(())
    }
}

/// 侧栏或顶栏插件页快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginPageEntry {
    pub plugin_id: String,
    pub plugin_name: String,
    pub page: NavPage,
}

/// 顶栏「音乐来源」切换器消费的已启用音源插件快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginSourceEntry {
    pub plugin_id: String,
    pub name: String,
    pub description: Option<String>,
    pub icon_path: Option<PathBuf>,
    pub accent_color: Option<String>,
    pub status: SourceStatus,
    pub pages: Vec<NavPage>,
}

/// 一次多源搜索中某个插件返回的命中。
#[derive(Clone, Debug, PartialEq)]
pub struct PluginSearchGroup {
    pub plugin_id: String,
    pub plugin_name: String,
    pub items: Vec<MediaItem>,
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

/// 设置插件列表项快照。
#[derive(Clone, Debug)]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: PluginKind,
    pub is_music_source: bool,
    pub description: Option<String>,
    pub author: Option<String>,
    pub icon_path: Option<PathBuf>,
    pub accent_color: Option<String>,
    pub status: Option<SourceStatus>,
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
    pages: Vec<PluginPageEntry>,
    sources: Vec<PluginSourceEntry>,
    statuses: BTreeMap<PluginId, SourceStatus>,
    /// 插件配置/登录态/启停变更代次：每当音质、账号或生命周期变化时推进，让会话内流缓存自动失效。
    stream_cache_epochs: BTreeMap<PluginId, u64>,
    global_stream_epoch: u64,
}

impl ManagerState {
    fn bump_stream_epoch(&mut self, id: &PluginId) {
        let entry = self.stream_cache_epochs.entry(id.clone()).or_insert(0);
        *entry = entry.wrapping_add(1);
    }

    fn stream_epoch(&self, id: &PluginId) -> u64 {
        self.global_stream_epoch
            .wrapping_add(self.stream_cache_epochs.get(id).copied().unwrap_or(0))
    }
}

/// 跨 UI 与后台任务共享的插件宿主管理器。
pub struct PluginHostManager {
    plugins_dir: PathBuf,
    data_dir: PathBuf,
    logs_dir: PathBuf,
    host_api: String,
    host_capstan: String,
    safe_mode: SafeMode,
    limits: HttpLimits,
    backend: Option<Arc<dyn PluginRuntimeBackend>>,
    /// 与自定义字节流共享同一个状态句柄：解码线程的 trap/超时也要能计入熔断器。
    state: Arc<Mutex<ManagerState>>,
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
            limits: HttpLimits::default(),
            backend,
            state: Arc::new(Mutex::new(ManagerState {
                registry,
                watchdogs: BTreeMap::new(),
                pages: Vec::new(),
                sources: Vec::new(),
                statuses: BTreeMap::new(),
                stream_cache_epochs: BTreeMap::new(),
                global_stream_epoch: 0,
            })),
        })
    }

    #[must_use]
    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    /// 返回指定插件当前的流缓存代次。每当插件配置、登录态、启停或目录刷新发生变化时递增，
    /// 供 UI 层安全复用会话内已落盘的音频流缓存而不会串用旧音质或旧试听片段。
    #[must_use]
    pub fn stream_cache_epoch(&self, plugin_id: &str) -> u64 {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        PluginId::parse(plugin_id).map_or(guard.global_stream_epoch, |id| guard.stream_epoch(&id))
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
        guard.global_stream_epoch = guard.global_stream_epoch.wrapping_add(1);
        Ok(())
    }

    /// 读取当前缓存的插件导航页。缓存由 [`Self::refresh_ui_pages`] 在后台刷新。
    #[must_use]
    pub fn ui_pages(&self) -> Vec<PluginPageEntry> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pages
            .clone()
    }

    /// 读取当前缓存的已启用音乐来源插件列表。缓存由 [`Self::refresh_ui_pages`] 在后台刷新。
    #[must_use]
    pub fn music_sources(&self) -> Vec<PluginSourceEntry> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sources
            .clone()
    }

    /// 磁盘注册表中是否存在该插件（含清单加载失败的目录，便于区分「已卸载」与「临时停用」）。
    #[must_use]
    pub fn has_plugin(&self, plugin_id: &str) -> bool {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.registry.load_errors().contains_key(plugin_id) {
            return true;
        }
        PluginId::parse(plugin_id).is_ok_and(|id| guard.registry.get(&id).is_some())
    }

    /// 插件当前是否处于可运行状态（未进安全模式、WASM 后端已注入、注册表启用且未熔断）。
    #[must_use]
    pub fn is_plugin_enabled(&self, plugin_id: &str) -> bool {
        if self.safe_mode.enabled || self.backend.is_none() {
            return false;
        }
        let Ok(id) = PluginId::parse(plugin_id) else {
            return false;
        };
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        guard.registry.is_enabled(&id)
            && guard
                .watchdogs
                .get(&id)
                .is_none_or(|slot| slot.watchdog.allows(now))
    }

    /// 不触碰 WASM 运行时，直接从内存注册表构造已启用音乐来源的基础元数据，
    /// 供 UI 启动首帧零闪烁播种侧栏与上次页面；真实页面列表与账号状态仍由后台 [`Self::refresh_ui_pages`] 补齐。
    #[must_use]
    pub fn seed_music_sources(&self) -> Vec<PluginSourceEntry> {
        if self.safe_mode.enabled || self.backend.is_none() {
            return Vec::new();
        }
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        guard
            .registry
            .list()
            .into_iter()
            .filter(|plugin| {
                plugin.is_music_source()
                    && guard.registry.is_enabled(plugin.id())
                    && guard
                        .watchdogs
                        .get(plugin.id())
                        .is_none_or(|slot| slot.watchdog.allows(now))
            })
            .map(|plugin| PluginSourceEntry {
                plugin_id: plugin.id().to_string(),
                name: plugin.manifest.name.clone(),
                description: plugin.manifest.description.clone(),
                icon_path: plugin.icon_path.clone(),
                accent_color: plugin.manifest.accent_color.clone(),
                status: guard
                    .statuses
                    .get(plugin.id())
                    .cloned()
                    .unwrap_or_else(|| default_source_status(plugin)),
                pages: Vec::new(),
            })
            .collect()
    }

    /// 重新查询所有已启用插件的导航页、音乐来源列表与实时账号状态。
    /// 调用方应放在后台线程，避免组件编译或网络探测阻塞 UI。
    pub fn refresh_ui_pages(&self) -> Result<(), HostError> {
        if self.safe_mode.enabled {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pages.clear();
            guard.sources.clear();
            guard.statuses.clear();
            return Ok(());
        }
        let plugins = self.enabled_plugins_matching(|plugin| {
            plugin.permissions.contains(Permission::UiNav)
                || plugin.is_music_source()
                || (plugin.permissions.contains(Permission::UiSettings)
                    && plugin.permissions.contains(Permission::Secrets))
        });

        let Some(backend) = &self.backend else {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pages.clear();
            guard.sources.clear();
            guard.statuses.clear();
            return Ok(());
        };

        let mut pages = Vec::new();
        let mut sources = Vec::new();
        let mut statuses = BTreeMap::new();
        let mut failures = Vec::new();
        for (plugin, config) in plugins {
            let call = PluginCall {
                plugin: &plugin,
                data_root: &self.data_dir,
                logs_root: &self.logs_dir,
                config: &config,
                limits: &self.limits,
                on_stream_failure: None,
            };
            let mut plugin_pages = Vec::new();
            if plugin.permissions.contains(Permission::UiNav) {
                match backend.ui_pages(&call) {
                    Ok(found) => {
                        for page in &found {
                            pages.push(PluginPageEntry {
                                plugin_id: plugin.id().to_string(),
                                plugin_name: plugin.manifest.name.clone(),
                                page: page.clone(),
                            });
                        }
                        plugin_pages = found;
                    }
                    Err(reason) => {
                        failures.push((plugin.id().clone(), reason));
                        continue;
                    }
                }
            }
            let status = match backend.ui_status(&call) {
                Ok(mut status) => {
                    let gate =
                        PermissionGate::new(plugin.id().as_str(), plugin.permissions.clone());
                    sanitize_status_avatar(&gate, &mut status);
                    normalize_source_status(&mut status);
                    status
                }
                Err(reason) => {
                    if reason.kind.counts_toward_circuit() {
                        failures.push((plugin.id().clone(), reason));
                    }
                    default_source_status(&plugin)
                }
            };
            statuses.insert(plugin.id().clone(), status.clone());
            if plugin.is_music_source() {
                sources.push(PluginSourceEntry {
                    plugin_id: plugin.id().to_string(),
                    name: plugin.manifest.name.clone(),
                    description: plugin.manifest.description.clone(),
                    icon_path: plugin.icon_path.clone(),
                    accent_color: plugin.manifest.accent_color.clone(),
                    status,
                    pages: plugin_pages,
                });
            }
        }
        for (id, reason) in failures {
            if reason.kind.counts_toward_circuit() {
                let _ = self.record_failure(&id, &reason.message);
            }
        }
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut changed_auth_plugins = Vec::new();
        for (id, next_status) in &statuses {
            let changed = guard.statuses.get(id).is_some_and(|prev| {
                prev.connected != next_status.connected
                    || prev.account_name != next_status.account_name
            });
            if changed {
                changed_auth_plugins.push(id.clone());
            }
        }
        for id in guard.statuses.keys() {
            if !statuses.contains_key(id) {
                changed_auth_plugins.push(id.clone());
            }
        }
        for id in changed_auth_plugins {
            guard.bump_stream_epoch(&id);
        }
        guard.pages = pages;
        guard.sources = sources;
        guard.statuses = statuses;
        Ok(())
    }

    /// 刷新单个插件的账号与连接状态并同步更新缓存，适合扫码登录或退出后立即调用。
    pub fn refresh_plugin_status(&self, plugin_id: &str) -> Result<SourceStatus, HostError> {
        let status = self.with_plugin_call(
            plugin_id,
            "ui_status",
            Permission::UiNav,
            |plugin| {
                plugin.permissions.contains(Permission::UiNav)
                    || plugin.permissions.contains(Permission::UiSettings)
                    || plugin.is_music_source()
            },
            |call| {
                let mut status = self
                    .backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .ui_status(call)?;
                let gate =
                    PermissionGate::new(call.plugin.id().as_str(), call.plugin.permissions.clone());
                sanitize_status_avatar(&gate, &mut status);
                normalize_source_status(&mut status);
                Ok(status)
            },
        )?;
        if let Ok(id) = PluginId::parse(plugin_id) {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let auth_changed = guard.statuses.get(&id).is_none_or(|prev| {
                prev.connected != status.connected || prev.account_name != status.account_name
            });
            if auth_changed {
                guard.bump_stream_epoch(&id);
            }
            guard.statuses.insert(id, status.clone());
            if let Some(entry) = guard
                .sources
                .iter_mut()
                .find(|entry| entry.plugin_id == plugin_id)
            {
                entry.status = status.clone();
            }
        }
        Ok(status)
    }

    /// 读取音乐来源插件的顶层目录（歌单、收藏夹等），供侧栏展示。
    pub fn list_roots(&self, plugin_id: &str) -> Result<Vec<MediaItem>, HostError> {
        self.with_plugin_call(
            plugin_id,
            "list_roots",
            Permission::AudioSource,
            |plugin| plugin.permissions.contains(Permission::AudioSource),
            |call| {
                let mut items = self
                    .backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .list_roots(call)?;
                let gate =
                    PermissionGate::new(call.plugin.id().as_str(), call.plugin.permissions.clone());
                for item in &mut items {
                    sanitize_item_cover(&gate, item);
                }
                Ok(items)
            },
        )
    }

    /// 按条目 ID 读取单个合集、专辑、艺术家或曲目元信息。
    pub fn get_item(&self, plugin_id: &str, item_id: &str) -> Result<Option<MediaItem>, HostError> {
        self.with_plugin_call(
            plugin_id,
            "get_item",
            Permission::AudioSource,
            |plugin| plugin.permissions.contains(Permission::AudioSource),
            |call| {
                let mut item = self
                    .backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .get_item(call, item_id)?;
                if let Some(entry) = &mut item {
                    let gate = PermissionGate::new(
                        call.plugin.id().as_str(),
                        call.plugin.permissions.clone(),
                    );
                    sanitize_item_cover(&gate, entry);
                }
                Ok(item)
            },
        )
    }

    /// 在单个指定音乐来源插件中执行搜索，并过滤越权封面 URL。
    pub fn search_plugin(
        &self,
        plugin_id: &str,
        query: &str,
        limit: u32,
    ) -> Result<Vec<MediaItem>, HostError> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        self.with_plugin_call(
            plugin_id,
            "search",
            Permission::AudioSource,
            |plugin| plugin.permissions.contains(Permission::AudioSource),
            |call| {
                let mut items = self
                    .backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .search(call, query, limit)?;
                let gate =
                    PermissionGate::new(call.plugin.id().as_str(), call.plugin.permissions.clone());
                for item in &mut items {
                    sanitize_item_cover(&gate, item);
                }
                Ok(items)
            },
        )
    }

    /// 渲染一个插件页，并按插件媒体权限过滤所有返回的封面 URL（防 SSRF）。
    pub fn render_page(
        &self,
        plugin_id: &str,
        page_id: &str,
        cursor: Option<&str>,
        query: Option<&str>,
    ) -> Result<Vec<Block>, HostError> {
        let request = PageRequest {
            page_id: page_id.to_owned(),
            cursor: cursor.map(str::to_owned),
            query: query.map(str::to_owned),
        };
        self.with_plugin_call(
            plugin_id,
            "render_page",
            Permission::UiNav,
            |plugin| plugin.permissions.contains(Permission::UiNav),
            |call| {
                let mut blocks = self
                    .backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .ui_render(call, &request)?;
                let gate =
                    PermissionGate::new(call.plugin.id().as_str(), call.plugin.permissions.clone());
                for block in &mut blocks {
                    sanitize_block_covers(&gate, block);
                }
                Ok(blocks)
            },
        )
    }

    /// 执行插件页面或设置面板里的声明式动作。
    pub fn invoke_ui_action(
        &self,
        plugin_id: &str,
        action_id: &str,
        payload: &str,
    ) -> Result<(), HostError> {
        let result = self.with_plugin_call(
            plugin_id,
            "ui_action",
            Permission::UiNav,
            |plugin| {
                plugin.permissions.contains(Permission::UiNav)
                    || plugin.permissions.contains(Permission::UiSettings)
            },
            |call| {
                self.backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .ui_action(call, action_id, payload)
            },
        );
        if result.is_ok()
            && !matches!(action_id, "refresh_node" | "refresh_cache")
            && let Ok(id) = PluginId::parse(plugin_id)
        {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.bump_stream_epoch(&id);
        }
        result
    }

    /// 浏览指定插件的合集/歌单/每日推荐节点，并过滤越权封面 URL。
    pub fn browse_items(
        &self,
        plugin_id: &str,
        node_id: &str,
        limit: u32,
    ) -> Result<Vec<MediaItem>, HostError> {
        self.with_plugin_call(
            plugin_id,
            "browse",
            Permission::AudioSource,
            |plugin| plugin.permissions.contains(Permission::AudioSource),
            |call| {
                let mut items = self
                    .backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .browse(call, node_id, limit)?;
                let gate =
                    PermissionGate::new(call.plugin.id().as_str(), call.plugin.permissions.clone());
                for item in &mut items {
                    sanitize_item_cover(&gate, item);
                }
                Ok(items)
            },
        )
    }

    /// 向所有具备 `audio.source` 权限的已启用插件聚合搜索结果，并过滤越权封面 URL。
    #[must_use]
    pub fn search_all(&self, query: &str, limit: u32) -> Vec<PluginSearchGroup> {
        if self.safe_mode.enabled || query.trim().is_empty() {
            return Vec::new();
        }
        let plugins = self.enabled_plugins_matching(|plugin| {
            plugin.permissions.contains(Permission::AudioSource)
        });
        let Some(backend) = &self.backend else {
            return Vec::new();
        };
        let mut groups = Vec::new();
        let mut failures = Vec::new();
        for (plugin, config) in plugins {
            let call = PluginCall {
                plugin: &plugin,
                data_root: &self.data_dir,
                logs_root: &self.logs_dir,
                config: &config,
                limits: &self.limits,
                on_stream_failure: None,
            };
            match backend.search(&call, query, limit) {
                Ok(mut items) if !items.is_empty() => {
                    let gate =
                        PermissionGate::new(plugin.id().as_str(), plugin.permissions.clone());
                    for item in &mut items {
                        sanitize_item_cover(&gate, item);
                    }
                    groups.push(PluginSearchGroup {
                        plugin_id: plugin.id().to_string(),
                        plugin_name: plugin.manifest.name.clone(),
                        items,
                    });
                }
                Ok(_) => {}
                Err(reason) => failures.push((plugin.id().clone(), reason)),
            }
        }
        for (id, reason) in failures {
            if reason.kind.counts_toward_circuit() {
                let _ = self.record_failure(&id, &reason.message);
            }
        }
        groups
    }

    /// 复核插件派生出的媒体地址（HLS 变体/分片、403 续签短链），供宿主音频引擎在播放线程调用。
    pub fn authorize_plugin_media_url(&self, plugin_id: &str, url: &str) -> Result<(), HostError> {
        let id =
            PluginId::parse(plugin_id).map_err(|error| HostError::Runtime(error.to_string()))?;
        // 锁内只拷贝权限快照并立即释放，避免同步 DNS 查询阻塞 UI 线程读取插件页与状态。
        let (plugin_key, permissions) = {
            let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let plugin = guard
                .registry
                .get(&id)
                .ok_or_else(|| HostError::NotFound(plugin_id.to_owned()))?;
            (plugin.id().as_str().to_owned(), plugin.permissions.clone())
        };
        PermissionGate::new(plugin_key, permissions)
            .authorize_media_url(url)
            .map(|_| ())
    }

    /// 插件是否显式获得 `network.private`。媒体抓取据此决定是否启用仅公网 DNS 解析器，
    /// 否则拿到局域网授权的插件仍会在建连解析期被拦下。
    #[must_use]
    pub fn plugin_allows_private_network(&self, plugin_id: &str) -> bool {
        let Ok(id) = PluginId::parse(plugin_id) else {
            return false;
        };
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .registry
            .get(&id)
            .is_some_and(|plugin| plugin.permissions.allows_private_network())
    }

    /// 解析远端流，并在放行给宿主音频引擎前强制执行 `authorize_media_url`（防 SSRF）。
    pub fn resolve_stream(
        &self,
        plugin_id: &str,
        item_id: &str,
        prefer_lossless: bool,
    ) -> Result<StreamSpec, HostError> {
        self.with_plugin_call(
            plugin_id,
            "resolve_stream",
            Permission::AudioSource,
            |plugin| plugin.permissions.contains(Permission::AudioSource),
            |call| {
                let stream = self
                    .backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .resolve_stream(call, item_id, prefer_lossless)?;
                authorize_stream_spec(call.plugin, &stream)?;
                Ok(stream)
            },
        )
    }

    /// 解析并打开播放流（同时支持 HTTP、HLS 与 `custom-byte-stream`），强制防 SSRF。
    pub fn open_stream(
        &self,
        plugin_id: &str,
        item_id: &str,
        prefer_lossless: bool,
    ) -> Result<OpenedStream, HostError> {
        self.with_plugin_call(
            plugin_id,
            "open_stream",
            Permission::AudioSource,
            |plugin| plugin.permissions.contains(Permission::AudioSource),
            |call| {
                let stream = self
                    .backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .open_stream(call, item_id, prefer_lossless)?;
                authorize_opened_stream(call.plugin, &stream)?;
                Ok(stream)
            },
        )
    }

    /// 同步收藏状态。
    pub fn sync_like(&self, plugin_id: &str, item_id: &str, liked: bool) -> Result<(), HostError> {
        self.with_plugin_call(
            plugin_id,
            "sync_like",
            Permission::AudioSource,
            |plugin| plugin.permissions.contains(Permission::AudioSource),
            |call| {
                self.backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .sync_like(call, item_id, liked)
            },
        )
    }

    /// 列出所有已启用且声明 `lyrics.provider` 权限的插件（`(plugin_id, plugin_name)`）。
    #[must_use]
    pub fn lyrics_providers(&self) -> Vec<(String, String)> {
        if self.safe_mode.enabled || self.backend.is_none() {
            return Vec::new();
        }
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .registry
            .list()
            .into_iter()
            .filter(|plugin| {
                guard.registry.is_enabled(plugin.id())
                    && plugin.permissions.contains(Permission::LyricsProvider)
            })
            .map(|plugin| (plugin.id().to_string(), plugin.manifest.name.clone()))
            .collect()
    }

    /// 查询单个歌词插件的候选列表。
    pub fn search_lyrics(
        &self,
        plugin_id: &str,
        title: &str,
        artist: &str,
        album: Option<&str>,
        duration_ms: Option<u64>,
    ) -> Result<Vec<String>, HostError> {
        self.with_plugin_call(
            plugin_id,
            "search_lyrics",
            Permission::LyricsProvider,
            |plugin| plugin.permissions.contains(Permission::LyricsProvider),
            |call| {
                self.backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .lyrics_search(call, title, artist, album, duration_ms)
            },
        )
    }

    /// 拉取单个歌词插件的逐字歌词文档。
    pub fn fetch_lyrics(
        &self,
        plugin_id: &str,
        candidate_id: &str,
    ) -> Result<PluginLyricDocument, HostError> {
        self.with_plugin_call(
            plugin_id,
            "fetch_lyrics",
            Permission::LyricsProvider,
            |plugin| plugin.permissions.contains(Permission::LyricsProvider),
            |call| {
                self.backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .lyrics_fetch(call, candidate_id)
            },
        )
    }

    /// 广播生命周期事件给声明了 `events` 权限的已启用插件；单个插件失败不影响其他插件。
    pub fn dispatch_event(&self, kind: &str, payload_json: &str) {
        if self.safe_mode.enabled {
            return;
        }
        let plugins =
            self.enabled_plugins_matching(|plugin| plugin.permissions.contains(Permission::Events));
        let Some(backend) = &self.backend else {
            return;
        };
        for (plugin, config) in plugins {
            let call = PluginCall {
                plugin: &plugin,
                data_root: &self.data_dir,
                logs_root: &self.logs_dir,
                config: &config,
                limits: &self.limits,
                on_stream_failure: None,
            };
            if let Err(reason) = backend.deliver_event(&call, kind, payload_json)
                && reason.kind.counts_toward_circuit()
            {
                let _ = self.record_failure(plugin.id(), &reason.message);
            }
        }
    }

    /// 返回给顶栏/底栏状态徽章消费的轻量运行摘要。
    #[must_use]
    pub fn status_overview(&self) -> PluginStatusOverview {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let mut enabled = 0usize;
        let mut tripped = 0usize;
        for plugin in guard.registry.list() {
            if let Some(slot) = guard.watchdogs.get(plugin.id())
                && !slot.watchdog.allows(now)
            {
                tripped += 1;
            } else if !self.safe_mode.enabled && guard.registry.is_enabled(plugin.id()) {
                enabled += 1;
            }
        }
        PluginStatusOverview {
            enabled,
            tripped,
            load_errors: guard.registry.load_errors().len(),
            safe_mode: self.safe_mode.enabled,
        }
    }

    fn enabled_plugins_matching(
        &self,
        predicate: impl Fn(&LoadedPlugin) -> bool,
    ) -> Vec<(LoadedPlugin, PluginConfig)> {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        guard
            .registry
            .list()
            .into_iter()
            .filter(|plugin| {
                guard.registry.is_enabled(plugin.id())
                    && predicate(plugin)
                    && guard
                        .watchdogs
                        .get(plugin.id())
                        .is_none_or(|slot| slot.watchdog.allows(now))
            })
            .filter_map(|plugin| {
                let mut config =
                    PluginConfig::load(&self.config_path_for(plugin.id().as_str())).ok()?;
                config.apply_defaults(&plugin.manifest.settings);
                Some((plugin.clone(), config))
            })
            .collect()
    }

    fn with_plugin_call<T>(
        &self,
        plugin_id: &str,
        operation: &str,
        required_permission: Permission,
        check_permission: impl FnOnce(&LoadedPlugin) -> bool,
        invoke: impl FnOnce(&PluginCall<'_>) -> Result<T, CallError>,
    ) -> Result<T, HostError> {
        if self.safe_mode.enabled {
            return Err(HostError::SafeModeActive("安全模式".to_owned()));
        }
        let id =
            PluginId::parse(plugin_id).map_err(|error| HostError::Runtime(error.to_string()))?;
        let (plugin, config) = self.load_config(&id)?;
        let (enabled, circuit_open) = {
            let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let open = guard
                .watchdogs
                .get(&id)
                .is_some_and(|slot| !slot.watchdog.allows(now));
            (guard.registry.is_enabled(&id), open)
        };
        if circuit_open {
            return Err(HostError::CircuitOpen {
                plugin: plugin_id.to_owned(),
            });
        }
        if !enabled {
            return Err(HostError::NotFound(plugin_id.to_owned()));
        }
        if !check_permission(&plugin) {
            return Err(HostError::PermissionDenied {
                plugin: plugin_id.to_owned(),
                permission: required_permission,
            });
        }
        let call = PluginCall {
            plugin: &plugin,
            data_root: &self.data_dir,
            logs_root: &self.logs_dir,
            config: &config,
            limits: &self.limits,
            on_stream_failure: Some(stream_failure_hook(&self.state, id.clone())),
        };
        match invoke(&call) {
            Ok(value) => {
                self.record_success(&id);
                Ok(value)
            }
            Err(reason) => {
                // 只有宿主可隔离的异常才进入熔断计数；断网、HTTP 401 等业务错误直接返回。
                let tripped = reason.kind.counts_toward_circuit()
                    && self.record_failure(&id, &reason.message);
                if tripped {
                    Err(HostError::CircuitOpen {
                        plugin: plugin_id.to_owned(),
                    })
                } else {
                    Err(HostError::Runtime(format!("{operation}: {reason}")))
                }
            }
        }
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
                    kind: plugin.manifest.kind,
                    is_music_source: plugin.is_music_source(),
                    description: plugin.manifest.description.clone(),
                    author: plugin.manifest.author.clone(),
                    icon_path: plugin.icon_path.clone(),
                    accent_color: plugin.manifest.accent_color.clone(),
                    status: guard.statuses.get(plugin.id()).cloned(),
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
            // 目录名与清单 ID 不一致的副本会以插件 ID 作为错误键；若同 ID 插件已成功加载，
            // 再追加一条同 ID 的错误行会让 UI 出现重复 ID（元素 ID 也会撞名）。
            if rows.iter().any(|row| row.id == *dir_name) {
                continue;
            }
            rows.push(PluginSummary {
                id: dir_name.clone(),
                name: format!("{dir_name}（加载失败）"),
                version: "-".to_owned(),
                kind: PluginKind::Extension,
                is_music_source: false,
                description: None,
                author: None,
                icon_path: None,
                accent_color: None,
                status: None,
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
                .ok_or_else(|| guard.registry.missing_error(id))?
        };
        let path = self.config_path_for(id.as_str());
        let mut config = PluginConfig::load(&path)?;
        config.apply_defaults(&plugin.manifest.settings);
        Ok((plugin, config))
    }

    pub fn save_config(&self, id: &PluginId, config: &PluginConfig) -> Result<(), HostError> {
        let path = self.config_path_for(id.as_str());
        config.save(&path)?;
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.bump_stream_epoch(id);
        Ok(())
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
                .ok_or_else(|| guard.registry.missing_error(id))?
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
                if reason.kind.counts_toward_circuit() {
                    let tripped = self.record_failure(id, &reason.message);
                    if tripped {
                        return Err(HostError::CircuitOpen {
                            plugin: id.to_string(),
                        });
                    }
                }
                return Err(HostError::Runtime(reason.message));
            }
            self.record_success(id);
        }

        let result = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let outcome = guard.registry.set_enabled(id, enabled);
            if outcome.is_ok() {
                guard.bump_stream_epoch(id);
            }
            outcome
        };
        if result.is_ok() {
            // 停用后立即释放驻留实例与编译产物，别让 256 MiB 的 WASM 内存长期占着。
            if !enabled && let Some(backend) = &self.backend {
                backend.evict(id.as_str());
            }
            let _ = self.refresh_ui_pages();
        }
        result
    }

    /// 仅把插件标为停用（例如刚安装完成等待用户授权时调用）。
    pub fn mark_disabled(&self, id: &PluginId) -> Result<(), HostError> {
        let result = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = guard.registry.reload(id);
            let outcome = guard.registry.set_enabled(id, false);
            if outcome.is_ok() {
                guard.bump_stream_epoch(id);
            }
            outcome
        };
        if result.is_ok()
            && let Some(backend) = &self.backend
        {
            backend.evict(id.as_str());
        }
        result
    }

    /// 卸载插件，同时清理 `plugins-data/<id>/` 与清单声明的系统凭据项。
    pub fn uninstall(&self, id: &PluginId, clear_secrets: bool) -> Result<PathBuf, HostError> {
        let result = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.watchdogs.remove(id);
            let outcome =
                guard
                    .registry
                    .uninstall_with_cleanup(id, Some(&self.data_dir), clear_secrets);
            if outcome.is_ok() {
                guard.bump_stream_epoch(id);
            }
            outcome
        };
        if result.is_ok()
            && let Some(backend) = &self.backend
        {
            backend.evict(id.as_str());
        }
        let _ = self.refresh_ui_pages();
        result
    }

    /// 记录一次运行期失败；达到阈值时打开熔断冷却并返回 `true`。
    /// 这里只打开熔断器，不改写用户在注册表里的启停意图，冷却结束后即可半开探测自动恢复。
    pub fn record_failure(&self, id: &PluginId, reason: &str) -> bool {
        record_failure_in(self.state.as_ref(), id, reason)
    }

    pub fn record_success(&self, id: &PluginId) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = guard.watchdogs.get_mut(id) {
            slot.watchdog.record_success();
            slot.last_error = None;
        }
    }
}

/// 生成供解码线程使用的失败回调：把自定义字节流的 trap/超时计入熔断器。
fn stream_failure_hook(state: &Arc<Mutex<ManagerState>>, id: PluginId) -> StreamFailureHook {
    let state = Arc::clone(state);
    Arc::new(move |reason| {
        record_failure_in(&state, &id, reason);
    })
}

fn record_failure_in(state: &Mutex<ManagerState>, id: &PluginId, reason: &str) -> bool {
    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    let slot = guard.watchdogs.entry(id.clone()).or_default();
    slot.last_error = Some(reason.to_owned());
    slot.watchdog.record_failure(Instant::now())
}

fn authorize_stream_spec(plugin: &LoadedPlugin, stream: &StreamSpec) -> Result<(), CallError> {
    let gate = PermissionGate::new(plugin.id().as_str(), plugin.permissions.clone());
    match stream {
        StreamSpec::Http(http) => gate
            .authorize_media_url(&http.url)
            .map(|_| ())
            .map_err(|error| CallError::plugin(error.to_string())),
        StreamSpec::Hls(hls) => gate
            .authorize_media_url(&hls.playlist_url)
            .map(|_| ())
            .map_err(|error| CallError::plugin(error.to_string())),
        StreamSpec::CustomByteStream(_) => Ok(()),
    }
}

fn authorize_opened_stream(plugin: &LoadedPlugin, stream: &OpenedStream) -> Result<(), CallError> {
    let gate = PermissionGate::new(plugin.id().as_str(), plugin.permissions.clone());
    match stream {
        OpenedStream::Http(http) => gate
            .authorize_media_url(&http.url)
            .map(|_| ())
            .map_err(|error| CallError::plugin(error.to_string())),
        OpenedStream::Hls(hls) => gate
            .authorize_media_url(&hls.playlist_url)
            .map(|_| ())
            .map_err(|error| CallError::plugin(error.to_string())),
        OpenedStream::Custom(_) => Ok(()),
    }
}

fn sanitize_status_avatar(gate: &PermissionGate, status: &mut SourceStatus) {
    if let Some(url) = status.avatar_url.as_deref()
        && gate.authorize_media_url(url).is_err()
    {
        status.avatar_url = None;
    }
}

fn normalize_source_status(status: &mut SourceStatus) {
    if status.summary.trim().is_empty() {
        status.summary = if status.connected {
            if let Some(name) = &status.account_name {
                format!("已登录 {name}")
            } else {
                "已连接".to_owned()
            }
        } else if status.supports_auth {
            "未登录".to_owned()
        } else {
            "已就绪".to_owned()
        };
    }
}

fn default_source_status(plugin: &LoadedPlugin) -> SourceStatus {
    let supports_auth = plugin.permissions.contains(Permission::Secrets);
    SourceStatus {
        connected: !supports_auth,
        supports_auth,
        summary: if supports_auth {
            "未登录".to_owned()
        } else {
            "已就绪".to_owned()
        },
        account_name: None,
        avatar_url: None,
    }
}

fn sanitize_item_cover(gate: &PermissionGate, item: &mut MediaItem) {
    if let Some(url) = item.cover_url.as_deref()
        && gate.authorize_media_url(url).is_err()
    {
        item.cover_url = None;
    }
}

fn sanitize_block_covers(gate: &PermissionGate, block: &mut Block) {
    match block {
        Block::TrackTable { items } => {
            for item in items {
                sanitize_item_cover(gate, item);
            }
        }
        Block::Shelf { cards, .. }
        | Block::HeroRow { cards }
        | Block::QuickGrid { cards }
        | Block::CardGrid { cards } => {
            for card in cards {
                if let Some(url) = card.cover_url.as_deref()
                    && gate.authorize_media_url(url).is_err()
                {
                    card.cover_url = None;
                }
            }
        }
        Block::Heading { .. }
        | Block::Paragraph { .. }
        | Block::SearchBar { .. }
        | Block::Tabs { .. }
        | Block::Banner { .. }
        | Block::Button { .. }
        | Block::QrCode { .. }
        | Block::Image { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;

    use capstan_plugin_api::{
        Block, HttpStream, MediaItem, MediaItemId, MediaKind, NavPage, PageRequest, PluginId,
        StreamSpec,
    };

    use super::{
        CallError, CallErrorKind, PluginCall, PluginHostManager, PluginRuntimeBackend,
        PluginRuntimeState,
    };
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

[permissions]
media_cdn = true
events = true

[permissions.audio]
source = true

[permissions.ui]
nav = true
settings = true

[permissions.lyrics]
provider = true
"#;

    struct FailingBackend;

    struct UiBackend;

    impl PluginRuntimeBackend for UiBackend {
        fn validate_and_probe(
            &self,
            _plugin: &LoadedPlugin,
            _data_root: &Path,
            _logs_root: &Path,
            _config: &PluginConfig,
            _limits: &HttpLimits,
        ) -> Result<(), CallError> {
            Ok(())
        }

        fn ui_pages(&self, _call: &PluginCall<'_>) -> Result<Vec<NavPage>, CallError> {
            Ok(vec![NavPage {
                id: "home".to_owned(),
                title: "演示".to_owned(),
                icon: Some("music".to_owned()),
            }])
        }

        fn ui_status(
            &self,
            _call: &PluginCall<'_>,
        ) -> Result<capstan_plugin_api::SourceStatus, CallError> {
            Ok(capstan_plugin_api::SourceStatus {
                connected: true,
                supports_auth: true,
                summary: "已登录 DemoUser".to_owned(),
                account_name: Some("DemoUser".to_owned()),
                avatar_url: None,
            })
        }

        fn list_roots(&self, _call: &PluginCall<'_>) -> Result<Vec<MediaItem>, CallError> {
            Ok(vec![MediaItem {
                id: MediaItemId::parse("pl:1").expect("ID"),
                kind: MediaKind::Playlist,
                title: "我喜欢的音乐".to_owned(),
                subtitle: Some("歌单 │ 12 首".to_owned()),
                artist: None,
                album: None,
                duration_ms: None,
                cover_url: None,
                track_no: None,
                disc_no: None,
                year: None,
                format_hint: None,
                bitrate_kbps: None,
                is_live: false,
                extra: std::collections::BTreeMap::new(),
            }])
        }

        fn ui_render(
            &self,
            _call: &PluginCall<'_>,
            request: &PageRequest,
        ) -> Result<Vec<Block>, CallError> {
            Ok(vec![Block::Paragraph {
                text: format!("page={}", request.page_id),
            }])
        }

        fn search(
            &self,
            _call: &PluginCall<'_>,
            query: &str,
            _limit: u32,
        ) -> Result<Vec<MediaItem>, CallError> {
            Ok(vec![MediaItem {
                id: MediaItemId::parse("track-1").expect("ID"),
                kind: MediaKind::Track,
                title: query.to_owned(),
                subtitle: None,
                artist: None,
                album: None,
                duration_ms: None,
                cover_url: None,
                track_no: None,
                disc_no: None,
                year: None,
                format_hint: None,
                bitrate_kbps: None,
                is_live: false,
                extra: std::collections::BTreeMap::new(),
            }])
        }

        fn resolve_stream(
            &self,
            _call: &PluginCall<'_>,
            item_id: &str,
            _prefer_lossless: bool,
        ) -> Result<StreamSpec, CallError> {
            Ok(StreamSpec::Http(HttpStream {
                url: format!("https://example.test/{item_id}.flac"),
                headers: Vec::new(),
                format_hint: Some("flac".to_owned()),
                bitrate_kbps: Some(1411),
                duration_ms: Some(180_000),
                seekable: true,
                is_live: false,
                expires_at_unix: None,
            }))
        }
    }

    impl PluginRuntimeBackend for FailingBackend {
        fn validate_and_probe(
            &self,
            _plugin: &LoadedPlugin,
            _data_root: &Path,
            _logs_root: &Path,
            _config: &PluginConfig,
            _limits: &HttpLimits,
        ) -> Result<(), CallError> {
            Err(CallError::new(CallErrorKind::Trap, "simulated wasm trap"))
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
        assert!(
            rows[0].enabled,
            "熔断只应打开冷却窗口，不应把插件持久化停用"
        );
    }

    #[test]
    fn enabling_a_plugin_that_failed_to_load_reports_the_load_error() {
        // 目录在、清单与宿主不兼容：管理器不能把它简化成 NotFound，否则界面只会说「插件不存在」。
        let temp = tempfile::tempdir().expect("临时目录");
        let dir = temp.path().join("plugins").join("com.example.future");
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

        let manager =
            PluginHostManager::open(temp.path(), "0.1.0", "0.9.0", SafeMode::default(), None)
                .expect("管理器");
        let id = PluginId::parse("com.example.future").expect("ID");
        match manager.set_enabled(&id, true) {
            Err(HostError::LoadFailed { plugin, reason }) => {
                assert_eq!(plugin, "com.example.future");
                assert!(reason.contains("9.0.0"), "应保留真实原因：{reason}");
            }
            other => panic!("应返回加载失败而非 NotFound：{other:?}"),
        }
    }

    #[test]
    fn business_errors_do_not_trip_the_circuit_breaker() {
        struct NetworkErrorBackend;

        impl PluginRuntimeBackend for NetworkErrorBackend {
            fn validate_and_probe(
                &self,
                _plugin: &LoadedPlugin,
                _data_root: &Path,
                _logs_root: &Path,
                _config: &PluginConfig,
                _limits: &HttpLimits,
            ) -> Result<(), CallError> {
                Ok(())
            }

            fn search(
                &self,
                _call: &PluginCall<'_>,
                _query: &str,
                _limit: u32,
            ) -> Result<Vec<MediaItem>, CallError> {
                Err(CallError::plugin("HTTP 401 Unauthorized"))
            }
        }

        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(NetworkErrorBackend)),
        )
        .expect("管理器");

        for _ in 0..5 {
            assert!(manager.search_all("probe", 5).is_empty());
        }
        let rows = manager.list_summaries();
        assert!(
            !matches!(rows[0].runtime_state, PluginRuntimeState::Tripped { .. }),
            "断网/HTTP 401 不应触发熔断：{:?}",
            rows[0].runtime_state
        );
        assert!(rows[0].enabled);
        let overview = manager.status_overview();
        assert_eq!(overview.tripped, 0);
        assert_eq!(overview.enabled, 1);
    }

    #[test]
    fn caches_nav_pages_and_routes_render_search_and_stream_calls() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(UiBackend)),
        )
        .expect("管理器");
        manager.refresh_ui_pages().expect("刷新页面");
        let pages = manager.ui_pages();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].page.id, "home");
        assert_eq!(pages[0].plugin_name, "Demo");

        let sources = manager.music_sources();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "Demo");
        assert_eq!(sources[0].status.summary, "已登录 DemoUser");

        let roots = manager.list_roots("com.example.demo").expect("根目录");
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].title, "我喜欢的音乐");

        let single = manager
            .search_plugin("com.example.demo", "夜航", 12)
            .expect("单源搜索");
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].title, "夜航");

        let blocks = manager
            .render_page("com.example.demo", "home", None, None)
            .expect("渲染");
        assert!(matches!(&blocks[0], Block::Paragraph { text } if text == "page=home"));

        let groups = manager.search_all("夜航", 12);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].items[0].title, "夜航");

        let stream = manager
            .resolve_stream("com.example.demo", "track-1", true)
            .expect("解析");
        assert!(matches!(stream, StreamSpec::Http(http) if http.seekable));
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
                auto: false,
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
        assert!(manager.has_plugin("com.example.demo"));
        assert!(!manager.is_plugin_enabled("com.example.demo"));
        assert!(manager.seed_music_sources().is_empty());
    }

    #[test]
    fn seed_music_sources_returns_enabled_sources_without_invoking_wasm() {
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
        assert!(manager.has_plugin("com.example.demo"));
        assert!(manager.is_plugin_enabled("com.example.demo"));
        let seeded = manager.seed_music_sources();
        assert_eq!(seeded.len(), 1);
        assert_eq!(seeded[0].plugin_id, "com.example.demo");
        assert_eq!(seeded[0].name, "Demo");
    }

    #[test]
    fn blocks_ssrf_stream_urls_and_strips_private_cover_urls() {
        struct SsrfBackend;
        impl PluginRuntimeBackend for SsrfBackend {
            fn validate_and_probe(
                &self,
                _plugin: &LoadedPlugin,
                _data_root: &Path,
                _logs_root: &Path,
                _config: &PluginConfig,
                _limits: &HttpLimits,
            ) -> Result<(), CallError> {
                Ok(())
            }

            fn search(
                &self,
                _call: &PluginCall<'_>,
                query: &str,
                _limit: u32,
            ) -> Result<Vec<MediaItem>, CallError> {
                Ok(vec![MediaItem {
                    id: MediaItemId::parse("ssrf-1").expect("ID"),
                    kind: MediaKind::Track,
                    title: query.to_owned(),
                    subtitle: None,
                    artist: None,
                    album: None,
                    duration_ms: None,
                    cover_url: Some("http://127.0.0.1:8080/internal.png".to_owned()),
                    track_no: None,
                    disc_no: None,
                    year: None,
                    format_hint: None,
                    bitrate_kbps: None,
                    is_live: false,
                    extra: std::collections::BTreeMap::new(),
                }])
            }

            fn resolve_stream(
                &self,
                _call: &PluginCall<'_>,
                _item_id: &str,
                _prefer_lossless: bool,
            ) -> Result<StreamSpec, CallError> {
                Ok(StreamSpec::Http(HttpStream {
                    url: "http://169.254.169.254/latest/meta-data/".to_owned(),
                    headers: Vec::new(),
                    format_hint: None,
                    bitrate_kbps: None,
                    duration_ms: None,
                    seekable: true,
                    is_live: false,
                    expires_at_unix: None,
                }))
            }
        }

        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(SsrfBackend)),
        )
        .expect("管理器");
        let groups = manager.search_all("probe", 5);
        assert_eq!(groups.len(), 1);
        assert!(
            groups[0].items[0].cover_url.is_none(),
            "回环封面地址必须被脱敏移除"
        );
        assert!(
            manager
                .resolve_stream("com.example.demo", "ssrf-1", true)
                .is_err(),
            "链路本地元数据地址必须被防 SSRF 拦截"
        );
    }

    #[test]
    fn refresh_ui_pages_trips_watchdog_on_ui_status_timeout_but_not_unsupported() {
        struct TimeoutStatusBackend;
        impl PluginRuntimeBackend for TimeoutStatusBackend {
            fn validate_and_probe(
                &self,
                _plugin: &LoadedPlugin,
                _data_root: &Path,
                _logs_root: &Path,
                _config: &PluginConfig,
                _limits: &HttpLimits,
            ) -> Result<(), CallError> {
                Ok(())
            }

            fn ui_status(
                &self,
                _call: &PluginCall<'_>,
            ) -> Result<capstan_plugin_api::SourceStatus, CallError> {
                Err(CallError::new(
                    CallErrorKind::Timeout,
                    "ui_status exceeded budget",
                ))
            }
        }

        struct UnsupportedStatusBackend;
        impl PluginRuntimeBackend for UnsupportedStatusBackend {
            fn validate_and_probe(
                &self,
                _plugin: &LoadedPlugin,
                _data_root: &Path,
                _logs_root: &Path,
                _config: &PluginConfig,
                _limits: &HttpLimits,
            ) -> Result<(), CallError> {
                Ok(())
            }

            fn ui_status(
                &self,
                _call: &PluginCall<'_>,
            ) -> Result<capstan_plugin_api::SourceStatus, CallError> {
                Err(CallError::unsupported("plugin does not export ui_status"))
            }
        }

        let temp_timeout = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp_timeout.path());
        let timeout_manager = PluginHostManager::open(
            temp_timeout.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(TimeoutStatusBackend)),
        )
        .expect("管理器");
        for _ in 0..3 {
            timeout_manager.refresh_ui_pages().expect("刷新页面");
        }
        let rows = timeout_manager.list_summaries();
        assert!(
            matches!(
                rows[0].runtime_state,
                PluginRuntimeState::Tripped { failures: 3, .. }
            ),
            "ui_status 连续超时必须计入熔断：{:?}",
            rows[0].runtime_state
        );

        let temp_unsupported = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp_unsupported.path());
        let unsupported_manager = PluginHostManager::open(
            temp_unsupported.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(UnsupportedStatusBackend)),
        )
        .expect("管理器");
        for _ in 0..5 {
            unsupported_manager.refresh_ui_pages().expect("刷新页面");
        }
        let rows = unsupported_manager.list_summaries();
        assert!(
            !matches!(rows[0].runtime_state, PluginRuntimeState::Tripped { .. }),
            "未实现 ui_status 不应触发熔断：{:?}",
            rows[0].runtime_state
        );
    }

    #[test]
    fn stream_cache_epoch_advances_on_config_and_lifecycle_changes() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager =
            PluginHostManager::open(temp.path(), "0.1.0", "0.9.0", SafeMode::default(), None)
                .expect("管理器");
        let id = PluginId::parse("com.example.demo").expect("插件 ID");

        let e0 = manager.stream_cache_epoch(id.as_str());
        let (_, config) = manager.load_config(&id).expect("读配置");
        manager.save_config(&id, &config).expect("存配置");
        let e1 = manager.stream_cache_epoch(id.as_str());
        assert!(e1 > e0, "修改插件配置应推进流缓存代次");

        manager.set_enabled(&id, false).expect("停用插件");
        let e2 = manager.stream_cache_epoch(id.as_str());
        assert!(e2 > e1, "停用插件应推进流缓存代次");

        manager.refresh().expect("刷新注册表");
        let e3 = manager.stream_cache_epoch(id.as_str());
        assert!(e3 > e2, "刷新注册表应推进流缓存代次");
    }
}
