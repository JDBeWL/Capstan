//! 插件宿主管理器的核心状态、生命周期、配置与熔断逻辑。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use capstan_pkg::SourceRecord;
use capstan_plugin_api::{
    Block, PageRequest, Permission, PermissionSet, PluginId, PluginKind, SourceStatus,
};

use crate::config::PluginConfig;
use crate::error::HostError;
use crate::gate::PermissionGate;
use crate::http::HttpLimits;
use crate::plugin::LoadedPlugin;
use crate::registry::PluginRegistry;
use crate::safe_mode::SafeMode;
use crate::secrets::{
    KeyringVault, MAX_SECRET_VALUE_BYTES, SecretVault, record_secret_key, recorded_secret_keys,
    remove_secret_key,
};
use crate::watchdog::{Watchdog, WatchdogConfig};

use super::backend::{CallError, PluginCall, PluginRuntimeBackend};
use super::model::{
    PluginPageEntry, PluginRuntimeState, PluginSourceEntry, PluginStatusOverview, PluginSummary,
    SecretChangeHook, StreamFailureHook,
};
use super::sanitize::{
    default_source_status, normalize_source_status, sanitize_block_covers, sanitize_status_avatar,
};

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

pub(super) struct ManagerState {
    registry: PluginRegistry,
    watchdogs: BTreeMap<PluginId, WatchdogSlot>,
    pages: Vec<PluginPageEntry>,
    sources: Vec<PluginSourceEntry>,
    statuses: BTreeMap<PluginId, SourceStatus>,
    /// 插件配置、登录态与启停变更代次。每当音质、账号或生命周期变化时推进，让会话内流缓存自动失效。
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
    pub(super) data_dir: PathBuf,
    pub(super) logs_dir: PathBuf,
    host_api: String,
    host_capstan: String,
    pub(super) safe_mode: SafeMode,
    pub(super) limits: HttpLimits,
    pub(super) backend: Option<Arc<dyn PluginRuntimeBackend>>,
    /// 与自定义字节流共享同一个状态句柄，解码线程的 trap、超时也要能计入熔断器。
    pub(super) state: Arc<Mutex<ManagerState>>,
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

    /// 唯一真源，插件声明式设置始终持久化在 `plugins-data/<id>/config.json`，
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
        // 旧注册表里消失或入口文件改变的插件，其驻留 WASM 实例已经失去意义；
        // 必须驱逐，否则升级覆盖 plugin.wasm 后仍会复用旧 Store 与旧编译产物。
        let stale: Vec<String> = guard
            .registry
            .list()
            .into_iter()
            .filter(|old| {
                registry
                    .get(old.id())
                    .is_none_or(|new| new.entrypoint != old.entrypoint)
            })
            .map(|old| old.id().to_string())
            .collect();
        guard.registry = registry;
        guard.global_stream_epoch = guard.global_stream_epoch.wrapping_add(1);
        drop(guard);
        if let Some(backend) = &self.backend {
            for plugin_id in stale {
                backend.evict(&plugin_id);
            }
        }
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

    /// 汇总所有「已启用 + 声明 `audio.decoder` 权限 + 未熔断」插件支持的解码格式。
    ///
    /// 未安装解码插件（或处于安全模式）时返回空集合，`.tak` 因此在列表里置灰；
    /// 装上插件后立刻出现在这里，曲库刷新即变为可播。
    #[must_use]
    pub fn active_decoder_formats(&self) -> std::collections::HashSet<String> {
        if self.safe_mode.enabled || self.backend.is_none() {
            return std::collections::HashSet::new();
        }
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let mut formats = std::collections::HashSet::new();
        for plugin in guard.registry.list() {
            let id = &plugin.manifest.id;
            if !guard.registry.is_enabled(id) {
                continue;
            }
            if guard
                .watchdogs
                .get(id)
                .is_some_and(|slot| !slot.watchdog.allows(now))
            {
                continue;
            }
            if !plugin
                .permissions
                .contains(capstan_plugin_api::permission::Permission::AudioDecoder)
            {
                continue;
            }
            for format in &plugin.manifest.contributions.decoder_formats {
                formats.insert(format.to_ascii_lowercase());
            }
        }
        formats
    }

    /// 把当前可用的插件解码格式同步到 `capstan-core` 的进程级可播性判定。
    /// 插件启停、安装、安全模式切换后都要调用一次。
    pub fn sync_decoder_formats(&self) {
        capstan_core::scanner::install_plugin_decodable(self.active_decoder_formats());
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
                on_stream_failure: Some(stream_failure_hook(&self.state, plugin.id().clone())),
                on_secret_changed: Some(secret_change_hook(&self.state, plugin.id().clone())),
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
            let mut runtime_failure = false;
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
                        runtime_failure = true;
                        failures.push((plugin.id().clone(), reason));
                    }
                    default_source_status(&plugin)
                }
            };
            if !runtime_failure {
                self.record_success(plugin.id());
            }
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
            } else {
                self.release_probe(&id);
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

    /// 读取处于可运行状态的插件权限快照。锁内一次性完成安全模式、启用状态与
    /// 熔断态检查，避免检查与取权限之间被停用或熔断穿插。
    pub(super) fn runnable_plugin_permissions(
        &self,
        plugin_id: &str,
    ) -> Result<(PluginId, String, PermissionSet), HostError> {
        if self.safe_mode.enabled {
            return Err(HostError::SafeModeActive(
                self.safe_mode
                    .reason
                    .clone()
                    .unwrap_or_else(|| "安全模式".to_owned()),
            ));
        }
        let id =
            PluginId::parse(plugin_id).map_err(|error| HostError::Runtime(error.to_string()))?;
        if self.backend.is_none() {
            return Err(HostError::Runtime("WASM 运行时未启用".to_owned()));
        }
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.registry.is_enabled(&id) {
            return Err(guard.registry.missing_error(&id));
        }
        if let Some(slot) = guard.watchdogs.get(&id)
            && !slot.watchdog.allows(Instant::now())
        {
            return Err(HostError::CircuitOpen {
                plugin: plugin_id.to_owned(),
            });
        }
        let plugin = guard
            .registry
            .get(&id)
            .ok_or_else(|| guard.registry.missing_error(&id))?;
        Ok((
            id,
            plugin.id().as_str().to_owned(),
            plugin.permissions.clone(),
        ))
    }

    /// 返回给顶栏与底栏状态徽章消费的轻量运行摘要。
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

    /// 列出所有已启用且声明 `lyrics.provider` 权限的插件（`(plugin_id, plugin_name)`）。
    #[must_use]
    pub fn lyrics_providers(&self) -> Vec<(String, String)> {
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
                guard.registry.is_enabled(plugin.id())
                    && plugin.permissions.contains(Permission::LyricsProvider)
                    && guard
                        .watchdogs
                        .get(plugin.id())
                        .is_none_or(|slot| slot.watchdog.allows(now))
            })
            .map(|plugin| (plugin.id().to_string(), plugin.manifest.name.clone()))
            .collect()
    }

    pub(super) fn enabled_plugins_matching(
        &self,
        predicate: impl Fn(&LoadedPlugin) -> bool,
    ) -> Vec<(LoadedPlugin, PluginConfig)> {
        // 先复制候选插件，释放注册表借用，再逐个尝试获取半开探测租约。
        let candidates: Vec<LoadedPlugin> = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let matched: Vec<LoadedPlugin> = guard
                .registry
                .list()
                .into_iter()
                .filter(|plugin| guard.registry.is_enabled(plugin.id()) && predicate(plugin))
                .cloned()
                .collect();
            matched
                .into_iter()
                .filter(|plugin| {
                    guard
                        .watchdogs
                        .get_mut(plugin.id())
                        .is_none_or(|slot| slot.watchdog.try_acquire_probe(now))
                })
                .collect()
        };
        candidates
            .into_iter()
            .filter_map(|plugin| {
                let mut config =
                    PluginConfig::load(&self.config_path_for(plugin.id().as_str())).ok()?;
                config.apply_defaults(&plugin.manifest.settings);
                Some((plugin, config))
            })
            .collect()
    }

    pub(super) fn with_plugin_call<T>(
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
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            // 冷却到期后只有第一个调用能拿到半开探测租约，其余调用继续按熔断拒绝，
            // 避免恢复瞬间所有 UI 与后台线程一起冲击刚恢复的插件。
            let admitted = guard
                .watchdogs
                .get_mut(&id)
                .is_none_or(|slot| slot.watchdog.try_acquire_probe(now));
            (guard.registry.is_enabled(&id), !admitted)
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
            self.release_probe(&id);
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
            on_secret_changed: Some(secret_change_hook(&self.state, id.clone())),
        };
        match invoke(&call) {
            Ok(value) => {
                self.record_success(&id);
                Ok(value)
            }
            Err(reason) => {
                // 只有宿主可隔离的异常才进入熔断计数；断网、HTTP 401 等业务错误直接返回。
                // 业务错误不计入熔断时提前释放半开探测租约，别让其他调用白等 30s。
                if reason.kind.counts_toward_circuit() {
                    let tripped = self.record_failure(&id, &reason.message);
                    if tripped {
                        return Err(HostError::CircuitOpen {
                            plugin: plugin_id.to_owned(),
                        });
                    }
                } else {
                    self.release_probe(&id);
                }
                Err(HostError::Runtime(format!("{operation}: {reason}")))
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

    /// UI 侧写入插件凭据，先记录键索引（受单插件配额限制），再写系统凭据库，
    /// 成功后推进流缓存代次，避免登录态变化后仍命中旧会话流缓存。
    pub fn set_secret(&self, id: &PluginId, key: &str, value: &str) -> Result<(), String> {
        if value.len() > MAX_SECRET_VALUE_BYTES {
            return Err(format!("凭据值超过 {MAX_SECRET_VALUE_BYTES} 字节上限"));
        }
        let data_dir = self.data_dir.join(id.as_str());
        let newly_recorded = !recorded_secret_keys(&data_dir)
            .iter()
            .any(|recorded| recorded == key);
        record_secret_key(&data_dir, key)?;
        if let Err(error) = KeyringVault::for_plugin(id.as_str()).set(key, value) {
            // 系统凭据写入失败时回滚索引，避免该键永久占用 64 个凭据键配额。
            if newly_recorded && let Err(rollback) = remove_secret_key(&data_dir, key) {
                log::warn!("回滚凭据索引 {key} 失败：{rollback}");
            }
            return Err(error);
        }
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
            self.sync_decoder_formats();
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
        if result.is_ok() {
            if let Some(backend) = &self.backend {
                backend.evict(id.as_str());
            }
            self.sync_decoder_formats();
        }
        result
    }

    /// 卸载插件，同时清理 `plugins-data/<id>/` 与清单声明的系统凭据项。
    pub fn uninstall(&self, id: &PluginId, clear_secrets: bool) -> Result<PathBuf, HostError> {
        // 先驱逐驻留实例，避免目录删掉后后台代理线程与解码线程仍持有旧的 WASM Store。
        if let Some(backend) = &self.backend {
            backend.evict(id.as_str());
        }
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
        if result.is_ok() {
            // 日志文件不在插件目录内，单独清理，避免卸载后留下 `logs/plugins/<id>.log`。
            let log_path = self.log_path_for(id.as_str());
            match std::fs::remove_file(&log_path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => log::warn!("删除插件日志 {} 失败：{error}", log_path.display()),
            }
            self.sync_decoder_formats();
        }
        let _ = self.refresh_ui_pages();
        result
    }

    /// 记录一次运行期失败；达到阈值时打开熔断冷却并返回 `true`。
    /// 这里只打开熔断器，不改写用户在注册表里的启停意图，冷却结束后即可半开探测自动恢复。
    pub fn record_failure(&self, id: &PluginId, reason: &str) -> bool {
        let tripped = record_failure_in(self.state.as_ref(), id, reason);
        if tripped {
            self.sync_decoder_formats();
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

    /// 释放半开探测租约。调用拿到的是不计入熔断的业务错误时使用，
    /// 避免其他并发调用在整个租约窗口内都被当成熔断拒绝。
    pub(super) fn release_probe(&self, id: &PluginId) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = guard.watchdogs.get_mut(id) {
            slot.watchdog.release_probe();
        }
    }
}

/// 生成供解码线程使用的失败回调，把自定义字节流的 trap、超时计入熔断器。
pub(super) fn stream_failure_hook(
    state: &Arc<Mutex<ManagerState>>,
    id: PluginId,
) -> StreamFailureHook {
    let state = Arc::clone(state);
    Arc::new(move |reason| {
        record_failure_in(&state, &id, reason);
    })
}

/// 生成凭据变更回调，插件登录态写入后立刻推进流缓存代次，让旧音质与试听缓存失效。
pub(super) fn secret_change_hook(
    state: &Arc<Mutex<ManagerState>>,
    id: PluginId,
) -> SecretChangeHook {
    let state = Arc::clone(state);
    Arc::new(move |_plugin_id| {
        let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.bump_stream_epoch(&id);
    })
}

fn record_failure_in(state: &Mutex<ManagerState>, id: &PluginId, reason: &str) -> bool {
    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    let slot = guard.watchdogs.entry(id.clone()).or_default();
    slot.last_error = Some(reason.to_owned());
    slot.watchdog.record_failure(Instant::now())
}
