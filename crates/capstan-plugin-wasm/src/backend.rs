//! 面向宿主 [`PluginHostManager`](capstan_plugin_host::PluginHostManager) 的 WASM 后端适配器。

use super::*;

/// 面向 [`capstan_plugin_host::PluginHostManager`] 的 WASM 后端适配器，由 `capstan-app` 注入。
/// 内部缓存已编译 [`Component`] 与已实例化的插件 `Store`，避免重复编译、实例化并保留插件内存状态。
pub struct WasmRuntimeBackend {
    runtime: PluginRuntime,
    cache: Mutex<HashMap<PathBuf, CachedComponent>>,
    /// 与 [`PluginCustomStream`] 共享，流式调用 trap、超时后能从解码线程直接驱逐损坏实例。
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
        let state = match &call.on_secret_changed {
            Some(hook) => state.with_secret_change_hook(Arc::clone(hook)),
            None => state,
        };
        self.runtime
            .instantiate_component(&component, state)
            .map_err(call_error)
    }

    /// 取得可复用的插件实例。仅在组件文件、配置或权限变化时重建，保留插件的线性内存状态。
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

    /// 丢弃单个插件的驻留实例（trap、超时后 Store 可能不一致，下次重新实例化）。
    fn evict_instance(&self, plugin_id: &str) {
        let mut cache = self
            .instances
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.remove(plugin_id);
        cache.remove(&format!("{plugin_id}{STREAM_INSTANCE_SUFFIX}"));
    }

    /// 释放指定插件的驻留实例与编译产物。停用或卸载后不再调用，但内存（最高 256 MiB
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
            on_secret_changed: None,
        };
        let is_decoder_v3 = !plugin.manifest.contributions.decoder_formats.is_empty();
        if is_decoder_v3 {
            let component = self
                .load_component(&plugin.entrypoint)
                .map_err(call_error)?;
            let plugin_id = plugin.id().as_str();
            let log_path = logs_root.join(format!("{plugin_id}.log"));
            if self
                .runtime
                .probe_decoder_v3(&component, plugin_id, Some(log_path))
                .is_ok()
            {
                return Ok(());
            }
        }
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
            let items = instance.list_roots().map_err(call_error)?;
            ensure_returned_items(items.len(), "list_roots")?;
            Ok(items.into_iter().filter_map(api_media_item).collect())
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
                if blocks.len() > MAX_RENDER_BLOCKS {
                    return Err(CallError::plugin(format!(
                        "ui_render 返回 {} 个块，超过 {MAX_RENDER_BLOCKS} 上限",
                        blocks.len()
                    )));
                }
                let mut rendered = Vec::with_capacity(blocks.len());
                let mut image_bytes = 0usize;
                for block in blocks {
                    if instance.budget_exhausted() {
                        return Err(CallError::new(
                            CallErrorKind::Timeout,
                            "页面渲染超过总执行预算",
                        ));
                    }
                    if let Some(bytes) = &block.image_bytes {
                        image_bytes = image_bytes.saturating_add(bytes.len());
                        if image_bytes > MAX_RENDER_IMAGE_BYTES {
                            return Err(CallError::plugin(format!(
                                "ui_render 图片总字节超过 {MAX_RENDER_IMAGE_BYTES} 上限"
                            )));
                        }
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
            let page = instance
                .search(query, "all", None, limit)
                .map_err(call_error)?;
            ensure_returned_items(page.items.len(), "search")?;
            Ok(page.items.into_iter().filter_map(api_media_item).collect())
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
                let page = instance.browse(node_id, None, limit).map_err(call_error)?;
                ensure_returned_items(page.items.len(), "browse")?;
                Ok(page.items.into_iter().filter_map(api_media_item).collect())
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
        // 先用控制面实例解析，绝大多数插件直接返回 Http/Hls，不需要再常驻第二份
        // 256 MiB 的 WASM 实例；这样也不会割裂主实例里的登录态与临时令牌。
        let instance = self.instance(call)?;
        let resolved = {
            let mut guard = instance.lock().unwrap_or_else(PoisonError::into_inner);
            guard.resolve_stream(item_id, quality)
        };
        let stream = match resolved {
            Ok(stream) => api_stream(stream),
            Err(error) => {
                // 与 with_instance 同一口径，trap、超时、实例化失败后 Store 可能不一致，丢弃缓存实例。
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
            let doc = instance.fetch_lyrics(candidate_id).map_err(call_error)?;
            if doc.lines.len() > MAX_LYRIC_LINES {
                return Err(CallError::plugin(format!(
                    "lyrics_fetch 返回 {} 行歌词，超过 {MAX_LYRIC_LINES} 上限",
                    doc.lines.len()
                )));
            }
            Ok(PluginLyricDocument {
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

    fn open_audio_decoder(
        &self,
        call: &PluginCall<'_>,
        path: &Path,
    ) -> Result<Box<dyn PluginAudioDecoder>, CallError> {
        let component = self
            .load_component(&call.plugin.entrypoint)
            .map_err(call_error)?;
        let plugin_id = call.plugin.id().as_str();
        let log_path = call.logs_root.join(format!("{plugin_id}.log"));
        let session = self
            .runtime
            .open_decoder_v3(
                &component,
                plugin_id,
                Some(log_path),
                path,
                call.on_stream_failure.clone(),
            )
            .map_err(call_error)?;
        Ok(Box::new(session))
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
        // trap 或超时后的 Store 可能处于不一致状态，丢弃缓存，下次调用重新实例化。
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

pub(super) fn resolve_media_item(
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
            // 超时或总预算耗尽必须立刻向上抛，不能被「换一种类型再试」掩盖。
            Err(error @ (RuntimeError::Timeout(_) | RuntimeError::Trap(_))) => {
                return Err(call_error(error));
            }
            // 空结果或 ID 类型不匹配时，继续尝试下一个接口。
            Ok(None) | Err(_) => {}
        }
    }
    Ok(None)
}

pub(super) fn ensure_returned_items(count: usize, operation: &str) -> Result<(), CallError> {
    if count > MAX_RETURNED_ITEMS {
        return Err(CallError::plugin(format!(
            "{operation} 返回 {count} 条，超过 {MAX_RETURNED_ITEMS} 上限"
        )));
    }
    Ok(())
}
