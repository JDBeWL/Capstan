//! 管理器的媒体、歌词与事件投递方法，统一经后端调用并做权限与脱敏处理。

use std::path::Path;

use capstan_plugin_api::{MediaItem, Permission, StreamSpec};

use crate::error::HostError;
use crate::gate::PermissionGate;

use super::backend::{CallError, PluginCall};
use super::manager::{PluginHostManager, secret_change_hook, stream_failure_hook};
use super::media::{
    OpenedStream, PluginAudioDecoder, authorize_opened_stream, authorize_stream_spec,
};
use super::model::{PluginLyricDocument, PluginSearchGroup};
use super::sanitize::sanitize_item_cover;

impl PluginHostManager {
    /// 按扩展名查找已启用且拥有 `audio.decoder` 权限的插件，打开一份独立本地文件解码会话。
    /// 无匹配插件或安全模式激活时返回 `Ok(None)`；有匹配插件但打开失败时返回 `Err(...)`，
    /// 运行期 trap、超时与实例化失败计入熔断器。
    pub fn open_audio_decoder(
        &self,
        path: &Path,
        ext: &str,
    ) -> Result<Option<Box<dyn PluginAudioDecoder>>, HostError> {
        if self.safe_mode.enabled || self.backend.is_none() {
            return Ok(None);
        }
        let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if ext.is_empty() {
            return Ok(None);
        }
        let plugin_id = self
            .enabled_plugins_matching(|plugin| {
                plugin.permissions.contains(Permission::AudioDecoder)
                    && plugin
                        .manifest
                        .contributions
                        .decoder_formats
                        .iter()
                        .any(|fmt| fmt.eq_ignore_ascii_case(&ext))
            })
            .into_iter()
            .next()
            .map(|(plugin, _)| plugin.id().as_str().to_owned());
        let Some(plugin_id) = plugin_id else {
            return Ok(None);
        };
        let decoder = self.with_plugin_call(
            &plugin_id,
            "open_audio_decoder",
            Permission::AudioDecoder,
            |plugin| plugin.permissions.contains(Permission::AudioDecoder),
            |call| {
                self.backend
                    .as_ref()
                    .ok_or_else(|| CallError::unsupported("WASM 运行时未启用"))?
                    .open_audio_decoder(call, path)
            },
        )?;
        Ok(Some(decoder))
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

    /// 浏览指定插件的合集、歌单、每日推荐节点，并过滤越权封面 URL。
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
                on_stream_failure: Some(stream_failure_hook(&self.state, plugin.id().clone())),
                on_secret_changed: Some(secret_change_hook(&self.state, plugin.id().clone())),
            };
            match backend.search(&call, query, limit) {
                Ok(mut items) => {
                    self.record_success(plugin.id());
                    if !items.is_empty() {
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
                }
                Err(reason) => failures.push((plugin.id().clone(), reason)),
            }
        }
        for (id, reason) in failures {
            if reason.kind.counts_toward_circuit() {
                let _ = self.record_failure(&id, &reason.message);
            } else {
                self.release_probe(&id);
            }
        }
        groups
    }

    /// 复核插件派生出的媒体地址（HLS 变体与分片、403 续签短链），供宿主音频引擎在播放线程调用。
    pub fn authorize_plugin_media_url(&self, plugin_id: &str, url: &str) -> Result<(), HostError> {
        // 媒体地址授权与真实插件调用走同一套运行态检查，安全模式、停用、加载失败
        // 与看门狗熔断都必须拒绝，否则已解析的旧 URL 会绕过插件的生命周期状态。
        let (_, plugin_key, permissions) = self.runnable_plugin_permissions(plugin_id)?;
        PermissionGate::new(plugin_key, permissions)
            .authorize_media_url(url)
            .map(|_| ())
    }

    /// 插件是否显式获得 `network.private`。媒体抓取据此决定是否启用仅公网 DNS 解析器，
    /// 否则拿到局域网授权的插件仍会在建连解析期被拦截。安全模式、停用、熔断时视为未授权。
    #[must_use]
    pub fn plugin_allows_private_network(&self, plugin_id: &str) -> bool {
        self.runnable_plugin_permissions(plugin_id)
            .is_ok_and(|(_, _, permissions)| permissions.allows_private_network())
    }

    /// 解析远程流，并在放行给宿主音频引擎前强制执行 `authorize_media_url`（防 SSRF）。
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
                on_stream_failure: Some(stream_failure_hook(&self.state, plugin.id().clone())),
                on_secret_changed: Some(secret_change_hook(&self.state, plugin.id().clone())),
            };
            match backend.deliver_event(&call, kind, payload_json) {
                Ok(()) => self.record_success(plugin.id()),
                Err(reason) if reason.kind.counts_toward_circuit() => {
                    let _ = self.record_failure(plugin.id(), &reason.message);
                }
                Err(_) => self.release_probe(plugin.id()),
            }
        }
    }
}
