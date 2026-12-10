//! 插件页的状态同步、装载、轮询与动作分发。
//! 从 `plugin_page.rs` 抽出，视图文件只保留布局与块渲染入口。

use super::*;

impl PluginPageView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host: Option<Arc<PluginHostManager>>,
        playback: Entity<PlaybackEntity>,
        library: Entity<LibraryEntity>,
        shell: Entity<ShellEntity>,
        covers: Entity<CoverCache>,
        toast: Entity<ToastEntity>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索歌曲、歌手或专辑…"));
        let shell_sub = cx.observe(&shell, |this, shell, cx| {
            let still_here = shell.read(cx).nav_section() == NavSection::PluginPage;
            if !still_here {
                this.poll_task = None;
            }
            cx.notify();
        });
        let cover_sub = cx.subscribe(&covers, |_, _, _: &CoverCacheEvent, cx| cx.notify());
        // 曲库自身不再 `notify`；目录、队列变化走 `change_subscriptions`，
        // 红心状态走 `UserDataEntity`，两者都要订阅才能让插件曲目行保持新鲜。
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        let user_sub = library
            .read(cx)
            .user_data()
            .map(|signal| cx.subscribe(&signal, |_, _, _: &UserDataEvent, cx| cx.notify()));
        let input_sub = cx.subscribe(&search_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_search(cx);
            }
        });
        let last_catalog_revision = shell.read(cx).plugin_catalog_revision();
        Self {
            host,
            playback,
            library,
            shell,
            covers,
            toast,
            search_input,
            search_query: None,
            search_action_id: String::new(),
            blocks: Arc::from([]),
            page_cache: HashMap::new(),
            last_catalog_revision,
            loaded_key: None,
            loading: false,
            error: None,
            task: None,
            poll_task: None,
            qr_cache: HashMap::new(),
            image_cache: HashMap::new(),
            scroll: ScrollHandle::new(),
            self_ref: cx.entity().downgrade(),
            _subs: {
                let mut subs = vec![shell_sub, cover_sub, input_sub];
                subs.extend(user_sub);
                subs.extend(change_subs);
                subs
            },
        }
    }

    pub(super) fn current(&self, cx: &App) -> Option<PluginPageRef> {
        self.shell.read(cx).plugin_page().cloned()
    }

    /// 当前页变化或插件目录代次推进时同步渲染；已有内存缓存时秒开不闪烁。
    pub(super) fn sync(&mut self, cx: &mut Context<Self>) {
        let revision = self.shell.read(cx).plugin_catalog_revision();
        if revision != self.last_catalog_revision {
            self.last_catalog_revision = revision;
            self.page_cache.clear();
            if let Some(page) = self.current(cx) {
                let key = (page.plugin_id.clone(), page.page_id.clone());
                let show_loading = self.loaded_key.as_ref() != Some(&key) || self.blocks.is_empty();
                self.loaded_key = Some(key);
                let query = self.search_query.clone();
                self.fetch_page(page.plugin_id, page.page_id, query, show_loading, false, cx);
                return;
            }
        }
        let Some(page) = self.current(cx) else {
            self.poll_task = None;
            return;
        };
        let key = (page.plugin_id.clone(), page.page_id.clone());
        if self.loaded_key.as_ref() == Some(&key) {
            return;
        }
        self.loaded_key = Some(key.clone());
        self.search_query = None;
        self.search_action_id.clear();
        self.clear_image_caches(cx);
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.poll_task = None;
        if let Some(cached) = self.page_cache.get(&key).cloned() {
            self.loading = false;
            self.error = None;
            self.update_search_action(&cached);
            self.blocks = Arc::from(cached);
            self.schedule_poll_if_needed(cx);
            return;
        }
        self.fetch_page(page.plugin_id, page.page_id, None, true, false, cx);
    }

    pub(super) fn fetch_page(
        &mut self,
        plugin_id: String,
        page_id: String,
        query: Option<String>,
        show_loading: bool,
        force_refresh: bool,
        cx: &mut Context<Self>,
    ) {
        if show_loading {
            self.loading = true;
            self.error = None;
        }
        let Some(host) = self.host.clone() else {
            self.loading = false;
            self.poll_task = None;
            self.error = Some("插件运行时未启用".to_owned());
            cx.notify();
            return;
        };
        let expected_key = (plugin_id.clone(), page_id.clone());
        let cacheable = query.is_none();
        let executor = cx.background_executor().clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    if force_refresh {
                        let _ = host.invoke_ui_action(&plugin_id, "refresh_cache", "");
                    }
                    host.render_page(&plugin_id, &page_id, None, query.as_deref())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.loaded_key.as_ref() != Some(&expected_key) {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(blocks) => {
                        this.update_search_action(&blocks);
                        for block in &blocks {
                            if let Block::TrackTable { items } = block {
                                sync_likes_from_plugin_items(
                                    &expected_key.0,
                                    items,
                                    &this.library,
                                    cx,
                                );
                            }
                        }
                        if cacheable && active_poll_interval_ms(&blocks).is_none() {
                            this.page_cache.insert(expected_key.clone(), blocks.clone());
                        }
                        this.blocks = Arc::from(blocks);
                        this.error = None;
                        this.schedule_poll_if_needed(cx);
                        if force_refresh {
                            let rev = this.shell.update(cx, ShellEntity::bump_plugin_catalog);
                            this.last_catalog_revision = rev;
                        }
                    }
                    Err(error) => {
                        if show_loading {
                            this.blocks = Arc::from([]);
                        }
                        this.poll_task = None;
                        this.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        }));
        if show_loading {
            cx.notify();
        }
    }

    pub(super) fn update_search_action(&mut self, blocks: &[Block]) {
        self.search_action_id = blocks
            .iter()
            .find_map(|block| match block {
                Block::SearchBar { action_id, .. } => Some(action_id.clone()),
                _ => None,
            })
            .unwrap_or_default();
    }

    /// 检测到任意 `QrCode` / `Image` 区块声明 `poll_interval_ms` 时，挂上静默定时刷新任务；
    /// 切走页面或区块不再要求轮询（例如扫码登录完成）时自动撤销。
    pub(super) fn schedule_poll_if_needed(&mut self, cx: &mut Context<Self>) {
        let Some(interval_ms) = active_poll_interval_ms(&self.blocks) else {
            self.poll_task = None;
            return;
        };
        if self.shell.read(cx).nav_section() != NavSection::PluginPage {
            self.poll_task = None;
            return;
        }
        let Some(expected_key) = self.loaded_key.clone() else {
            self.poll_task = None;
            return;
        };
        let executor = cx.background_executor().clone();
        self.poll_task = Some(cx.spawn(async move |this, cx| {
            executor.timer(Duration::from_millis(interval_ms)).await;
            let _ = this.update(cx, |this, cx| {
                if this.shell.read(cx).nav_section() != NavSection::PluginPage
                    || this.loaded_key.as_ref() != Some(&expected_key)
                {
                    this.poll_task = None;
                    return;
                }
                let query = this.search_query.clone();
                this.fetch_page(expected_key.0, expected_key.1, query, false, false, cx);
            });
        }));
    }

    /// 清空二维码、图片缓存并把位图归还 GPUI 图集。只 `clear()` 不够：
    /// `RenderImage` 上传到图集后必须显式 `drop_image` 才会释放显存。
    pub(super) fn clear_image_caches(&mut self, cx: &mut Context<Self>) {
        let dropped: Vec<Arc<RenderImage>> = self
            .qr_cache
            .drain()
            .map(|(_, (image, _))| image)
            .chain(self.image_cache.drain().map(|(_, (image, _, _))| image))
            .collect();
        for image in dropped {
            cx.drop_image(image, None);
        }
    }

    /// 插件启停、登录或退出账号后作废页面缓存，下次进入或仍在页内时自动重新拉取。
    pub fn invalidate_cache(&mut self, cx: &mut Context<Self>) {
        self.loaded_key = None;
        self.page_cache.clear();
        self.clear_image_caches(cx);
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.poll_task = None;
        if self.shell.read(cx).nav_section() == NavSection::PluginPage {
            self.sync(cx);
        }
        cx.notify();
    }

    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.current(cx) else {
            return;
        };
        let key = (page.plugin_id.clone(), page.page_id.clone());
        self.page_cache.clear();
        self.loaded_key = Some(key);
        let query = self.search_query.clone();
        self.fetch_page(page.plugin_id, page.page_id, query, true, true, cx);
    }

    pub(super) fn refresh_after_action(&mut self, action_id: &str, cx: &mut Context<Self>) {
        let Some(page) = self.current(cx) else {
            return;
        };
        let key = (page.plugin_id.clone(), page.page_id.clone());
        self.page_cache.remove(&key);
        self.loaded_key = Some(key);
        let query = self.search_query.clone();
        let show_loading = self.blocks.is_empty();
        self.fetch_page(page.plugin_id, page.page_id, query, show_loading, false, cx);
        if matches!(action_id, "refresh_cache" | "logout") {
            self.page_cache.clear();
            let rev = self.shell.update(cx, ShellEntity::bump_plugin_catalog);
            self.last_catalog_revision = rev;
        }
    }

    pub(super) fn submit_search(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.current(cx) else {
            return;
        };
        let text = self.search_input.read(cx).value().trim().to_owned();
        self.search_query = (!text.is_empty()).then_some(text.clone());
        if self.search_action_id.is_empty() {
            let query = self.search_query.clone();
            self.fetch_page(page.plugin_id, page.page_id, query, true, false, cx);
        } else {
            let action_id = self.search_action_id.clone();
            self.action(page.plugin_id, action_id, text, cx);
        }
    }

    pub(super) fn play_in_queue(
        &mut self,
        plugin_id: String,
        item: &MediaItem,
        queue_items: &[MediaItem],
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        play_plugin_item_in_queue(
            host,
            plugin_id,
            item,
            queue_items,
            &self.library,
            self.playback.clone(),
            self.toast.clone(),
            cx,
        );
    }

    pub(super) fn sync_like(
        &mut self,
        plugin_id: String,
        item_id: String,
        liked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let track_id =
            Track::remote_plugin(&plugin_id, &item_id, String::new(), String::new(), false).id;
        self.library
            .update(cx, |lib, cx| lib.set_remote_like(track_id, liked, cx));
        sync_plugin_like(
            host,
            plugin_id,
            item_id,
            liked,
            track_id,
            self.library.clone(),
            self.shell.clone(),
            self.toast.clone(),
            cx,
        );
    }

    pub(super) fn play_collection(
        &mut self,
        plugin_id: String,
        node_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        // 拉取合集也要先占票据，期间用户切到别的曲目，迟到的列表不得把播放劫持回来。
        // 同时放弃在途的延迟续播解析，避免旧曲目的缓冲态一直挂着。
        let ticket = self.playback.update(cx, |playback, cx| {
            playback.abort_plugin_resolve(cx);
            playback.begin_async_load()
        });
        let executor = cx.background_executor().clone();
        let library = self.library.clone();
        let playback = self.playback.clone();
        let toast = self.toast.clone();
        let plugin_for_browse = plugin_id.clone();
        let node_for_browse = node_id.to_owned();
        let host_for_browse = Arc::clone(&host);
        cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    host_for_browse.browse_items(&plugin_for_browse, &node_for_browse, 0)
                })
                .await;
            let _ = this.update(cx, |_, cx| {
                if !playback.read(cx).is_current_async_load(ticket) {
                    return;
                }
                match result {
                    Ok(items) if !items.is_empty() => {
                        let first = items[0].clone();
                        play_plugin_item_in_queue(
                            host, plugin_id, &first, &items, &library, playback, toast, cx,
                        );
                    }
                    Ok(_) => {
                        toast.update(cx, |toast, cx| {
                            toast.show_plain("该合集暂时没有可播放的曲目", cx);
                        });
                    }
                    Err(error) => {
                        toast.update(cx, |toast, cx| {
                            toast.show_plain(format!("加载播放队列失败：{error}"), cx);
                        });
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn play_first_table(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        let first_table = self.blocks.iter().find_map(|block| match block {
            Block::TrackTable { items } if !items.is_empty() => Some(items.clone()),
            _ => None,
        });
        if let Some(items) = first_table {
            let first = items[0].clone();
            self.play_in_queue(plugin_id, &first, &items, cx);
        }
    }

    pub(super) fn open_card_detail(
        &mut self,
        plugin_id: &str,
        card: &Card,
        kind_label: &str,
        cx: &mut Context<Self>,
    ) {
        let plugin_name = self
            .current(cx)
            .map_or_else(|| plugin_id.to_owned(), |page| page.plugin_name);
        let detail = crate::shell::PluginDetailRef {
            plugin_id: plugin_id.to_owned(),
            plugin_name,
            node_id: card.id.clone(),
            title: card.title.clone(),
            subtitle: card.subtitle.clone(),
            cover_url: card.cover_url.clone(),
            kind_label: kind_label.to_owned(),
        };
        self.shell
            .update(cx, |shell, cx| shell.open_plugin_detail(detail, cx));
    }

    pub(super) fn action(
        &mut self,
        plugin_id: String,
        action_id: String,
        payload: String,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            action_id.as_str(),
            "open_settings" | "open_plugin_settings" | "open_account"
        ) {
            self.shell.update(cx, |shell, cx| {
                shell.open_plugin_settings(Some(plugin_id.clone()), cx);
            });
            return;
        }
        if action_id == "play_first_table" {
            self.play_first_table(plugin_id, cx);
            return;
        }
        if action_id == "play_collection" {
            self.play_collection(plugin_id, &payload, cx);
            return;
        }
        if let Some(node_id) = action_id.strip_prefix("play_collection:") {
            self.play_collection(plugin_id, node_id, cx);
            return;
        }
        let Some(host) = self.host.clone() else {
            return;
        };
        let executor = cx.background_executor().clone();
        let toast = self.toast.clone();
        let refresh = cx.entity().downgrade();
        let action_for_refresh = action_id.clone();
        cx.spawn(async move |_, cx| {
            let result = executor
                .spawn(async move { host.invoke_ui_action(&plugin_id, &action_id, &payload) })
                .await;
            cx.update(|cx| {
                if let Err(error) = result {
                    toast.update(cx, |toast, cx| {
                        toast.show_plain(format!("插件动作失败：{error}"), cx);
                    });
                }
                if let Some(view) = refresh.upgrade() {
                    view.update(cx, |this, cx| {
                        this.refresh_after_action(&action_for_refresh, cx);
                    });
                }
            });
        })
        .detach();
    }

    pub(super) fn cached_qr(
        &mut self,
        data: &str,
        cx: &mut Context<Self>,
    ) -> Option<(Arc<RenderImage>, u32)> {
        let key = fnv1a_bytes(data.as_bytes());
        if let Some(entry) = self.qr_cache.get(&key) {
            return Some((Arc::clone(&entry.0), entry.1));
        }
        let rendered = crate::common::qrcode::render_qr_image(data, QR_DISPLAY_PX as u32)?;
        let evicted: Vec<_> = if self.qr_cache.len() >= QR_CACHE_CAP {
            self.qr_cache
                .keys()
                .next()
                .copied()
                .and_then(|key| self.qr_cache.remove(&key))
                .map(|(image, _)| image)
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        self.qr_cache
            .insert(key, (Arc::clone(&rendered.0), rendered.1));
        for image in evicted {
            cx.drop_image(image, None);
        }
        Some(rendered)
    }

    pub(super) fn cached_image(
        &mut self,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) -> Option<(Arc<RenderImage>, u32, u32)> {
        if bytes.is_empty() {
            return None;
        }
        let key = fnv1a_bytes(bytes);
        if let Some(entry) = self.image_cache.get(&key) {
            return Some((Arc::clone(&entry.0), entry.1, entry.2));
        }
        let decoded = decode_plugin_image(bytes)?;
        let evicted: Vec<_> = if self.image_cache.len() >= IMAGE_CACHE_CAP {
            self.image_cache
                .keys()
                .next()
                .copied()
                .and_then(|key| self.image_cache.remove(&key))
                .map(|(image, _, _)| image)
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        self.image_cache
            .insert(key, (Arc::clone(&decoded.0), decoded.1, decoded.2));
        for image in evicted {
            cx.drop_image(image, None);
        }
        Some(decoded)
    }
}
