//! 根视图的订阅装配。
//!
//! 从 `RootView::new` 拆出，保持构造顺序：实体与视图先就位，再统一挂监听。

use super::*;

use crate::entities::CatalogEvent;

impl RootView {
    /// 注册播放、曲库、视图与生命周期订阅。放在 `Self` 构造之后，
    /// 使构造阶段只负责建立实体与装配字段。
    #[allow(
        clippy::too_many_arguments,
        clippy::needless_pass_by_value,
        clippy::used_underscore_binding
    )]
    pub(super) fn install_subscriptions(
        &mut self,
        transport: Entity<Transport>,
        mini: Entity<MiniNowPlaying>,
        mini_compact: Entity<MiniNowPlaying>,
        mini_plain: Entity<MiniNowPlaying>,
        user_data: Entity<crate::entities::UserDataEntity>,
        queue: Entity<crate::entities::QueueEntity>,
        overrides: Entity<MixOverridesEntity>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let playback = self.playback.clone();
        let library = self.library.clone();
        let album_grid = self.album_grid.clone();
        let search = self.search.clone();
        let shell = self.shell.clone();
        let covers = self.covers.clone();
        let analysis = self.analysis.clone();
        let settings = self.settings.clone();
        let now_playing = self.now_playing.clone();
        let queue_panel = self.queue_panel.clone();
        let mix_editor = self.mix_editor.clone();
        let lyric_picker = self.lyric_picker.clone();
        let track_list = self.track_list.clone();
        let settings_panel = self.settings_panel.clone();
        let plugin_center = self.plugin_center.clone();
        let search_page = self.search_page.clone();

        // 首次渲染前先把播放/外壳/曲库的只读状态推给设置面板。
        self.refresh_settings_snapshot(cx);

        // 拖边与拖标题栏都经由这里。回调本身不立刻落盘，见 `remember_window`。
        let bounds_watch = cx.observe_window_bounds(window, |this, window, cx| {
            this.remember_window(window, cx);
        });
        let appearance_watch = cx.observe_window_appearance(window, |this, window, cx| {
            let system = crate::platform::window_appearance(window);
            this.settings.update(cx, |settings, cx| {
                settings.set_system_appearance(system, cx);
            });
        });

        let on_playback = cx.subscribe(&playback, |this, _, event: &PlaybackEvent, cx| {
            match event {
                PlaybackEvent::Finished => {
                    let payload = this
                        .playback
                        .read(cx)
                        .current()
                        .map(RootView::plugin_track_payload);
                    let step = this.library.update(cx, |library, _| library.step_on_end());
                    this.apply_step(step, cx);
                    if let Some(payload) = payload {
                        this.dispatch_plugin_event("track_finished", payload);
                    }
                    this.sync_resume_watcher(cx);
                    this.sync_taskbar_state(cx);
                }
                // `load` 是唯一的装载口，续播、点歌、队列跳转都会走到这里。
                PlaybackEvent::TrackChanged => {
                    let played = this
                        .playback
                        .read(cx)
                        .current()
                        .filter(|track| !track.is_remote())
                        .map(|track| track.id);
                    if let Some(id) = played {
                        let library = this.library.clone();
                        library.update(cx, |library, cx| library.record_played(id, cx));
                    }
                    this.controller.save_resume(cx);
                    this.sync_resume_watcher(cx);
                    this.sync_preload(cx);
                    this.sync_taskbar_track(cx);
                    this.sync_taskbar_state(cx);
                    let payload = this
                        .playback
                        .read(cx)
                        .current()
                        .map(RootView::plugin_track_payload);
                    if let Some(payload) = payload {
                        this.dispatch_plugin_event("track_changed", payload);
                    }
                }
                PlaybackEvent::StateChanged => {
                    this.controller.save_resume(cx);
                    // 从暂停或停止切入播放时强制重下预载，防止启动续播或链路重建丢失首曲混音计划。
                    let state = this.playback.read(cx).state();
                    if state.is_playing() {
                        this.refresh_preload(cx);
                    } else {
                        this.sync_preload(cx);
                    }
                    this.sync_resume_watcher(cx);
                    this.sync_taskbar_state(cx);
                    let payload = serde_json::json!({
                        "state": format!("{state:?}").to_ascii_lowercase(),
                    })
                    .to_string();
                    this.dispatch_plugin_event("playback_state_changed", payload);
                }
                // 音频已无缝或混音接入下一首。先提交曲库光标与高亮，再由播放实体接管元信息；
                // 这条路径不得走 `load`，否则会重新装载并破坏接缝。
                PlaybackEvent::TrackStarted { path, duration, .. } => {
                    // 远程曲线目没有本地路径：插件自定义流用 `plugin://` 稳定键，HTTP/HLS
                    // 用队列中同 URL 的曲目回查。直接 `from_path` 会让高亮与元信息全部失配。
                    let matched = {
                        let library = this.library.read(cx);
                        let playlist = library.playlist();
                        playlist
                            .order()
                            .iter()
                            .filter_map(|id| playlist.by_id(*id))
                            .find(|track| {
                                track.path.as_path() == path.as_path()
                                    || track.source.url() == Some(path.to_string_lossy().as_ref())
                            })
                            .map(|track| track.id)
                    };
                    let id = matched.unwrap_or_else(|| {
                        let text = path.to_string_lossy();
                        if text.starts_with("plugin://") {
                            TrackId::from_remote(text.as_ref())
                        } else {
                            TrackId::from_path(path)
                        }
                    });
                    let adopted = this
                        .library
                        .update(cx, |library, cx| library.adopt_playing(id, cx));
                    if let Some(track) = adopted {
                        let duration = *duration;
                        this.playback
                            .update(cx, |playback, cx| playback.adopt(track, duration, cx));
                    }
                    this.sync_preload(cx);
                }
                // 跳转或换设备会重建链路并清除预载，即使下一首未变也必须重新下发。
                PlaybackEvent::Sought => {
                    this.controller.save_resume(cx);
                    this.refresh_preload(cx);
                }
                PlaybackEvent::DevicesChanged | PlaybackEvent::OutputModeChanged => {
                    this.refresh_preload(cx);
                    this.refresh_settings_snapshot(cx);
                }
                // 出声失败与降级都得让用户看见。右面板在中等与窄窗口下默认收起，
                // 只把错误挂在那儿等于没声音也没提示。
                PlaybackEvent::Failed(message) | PlaybackEvent::Notice(message) => {
                    let message = message.clone();
                    this.toast
                        .update(cx, |toast, cx| toast.show_plain(message, cx));
                }
                // `Restored` 只是把上次那首装回来，不算一次播放，也不能把还没生效的 0 秒写回存档；
                // 恢复后同样需要预载下一首，用户按下播放即可无缝接上。
                PlaybackEvent::Restored => {
                    this.refresh_preload(cx);
                    this.sync_taskbar_track(cx);
                    this.sync_taskbar_state(cx);
                }
                PlaybackEvent::VolumeChanged
                | PlaybackEvent::MixingChanged
                | PlaybackEvent::MixProgress
                | PlaybackEvent::BufferingChanged => {}
            }
        });

        let on_play = cx.subscribe(&library, |this, _, event: &LibraryEvent, cx| {
            match event {
                LibraryEvent::Play(track) => {
                    this.play_track_or_plugin(track.clone(), cx);
                }
                // 头图是 RootView 内联渲染的（不 observe 曲库），改关注时没有别的重绘来源。
                LibraryEvent::FollowChanged => cx.notify(),
                // 换作用域后遮罩会把新内容整个盖住。
                LibraryEvent::ScopeChanged => {
                    this.close_lyrics_on_scope_change(cx);
                }
                // FocusMoved 由 TrackList 自行处理（滚动跟随）
                LibraryEvent::FocusMoved(_) => {}
                LibraryEvent::Imported {
                    scanned,
                    added,
                    refreshed,
                    quiet,
                } => {
                    // 补扫没有新增时不提示用户，开机时状态未变无需通知。
                    // 放在最前面，空文件夹这类结果也别每次都报一遍。
                    if *quiet && *added == 0 {
                        return;
                    }
                    let message = match (scanned, added, refreshed) {
                        (0, _, _) => "未找到音频文件".to_owned(),
                        // 扫到了、也重读了标签，但没有一首是新的，这次是刷新标签。
                        (_, 0, read) if *read > 0 => format!("已刷新 {read} 首标签"),
                        (found, 0, _) => format!("扫描 {found} 首，均已在曲库"),
                        (_, a, _) => format!("已导入 {a} 首"),
                    };
                    this.toast
                        .update(cx, |toast, cx| toast.show_plain(message, cx));
                    let payload = serde_json::json!({
                        "scanned": scanned,
                        "added": added,
                        "refreshed": refreshed,
                    })
                    .to_string();
                    this.dispatch_plugin_event("library_updated", payload);
                }
                // 用户主动点的「重读全部标签」跑完了。
                LibraryEvent::Refreshed { count, dropped } => {
                    let message = match (*count, *dropped) {
                        (0, 0) => "无可刷新曲目".to_owned(),
                        (count, 0) => format!("已刷新 {count} 首标签"),
                        (0, dropped) => format!("已移除 {dropped} 首已不在磁盘的曲目"),
                        (count, dropped) => {
                            format!("已刷新 {count} 首标签，移除 {dropped} 首已不在磁盘的曲目")
                        }
                    };
                    this.toast
                        .update(cx, |toast, cx| toast.show_plain(message, cx));
                    let payload = serde_json::json!({
                        "refreshed": count,
                        "dropped": dropped,
                    })
                    .to_string();
                    this.dispatch_plugin_event("library_updated", payload);
                }
                // 这些曲目的分析结果过期了：文件被换过，或者行已经被剔出曲库。
                // 内存结果按 id 缓存，不丢掉的话同一首歌会一直显示上一份音频的 BPM 与调性。
                LibraryEvent::AnalysisDropped(ids) => {
                    let ids = ids.clone();
                    this.analysis
                        .update(cx, |analysis, cx| analysis.forget(&ids, cx));
                    this.sync_analysis_demand(cx);
                    // 混音预载里存的是按旧 BPM 与调性算出来的方案，失效之后要重新算。
                    this.refresh_preload(cx);
                }
                LibraryEvent::PluginLikeRequested {
                    id,
                    plugin_id,
                    item_id,
                    liked,
                } => {
                    let id = *id;
                    let plugin_id = plugin_id.clone();
                    let item_id = item_id.clone();
                    let liked = *liked;
                    if let Some(host) = this.plugin_host.clone() {
                        let source_name =
                            crate::components::plugin_page::plugin_display_name(&host, &plugin_id);
                        let library = this.library.clone();
                        let shell = this.shell.clone();
                        let toast = this.toast.clone();
                        let executor = cx.background_executor().clone();
                        cx.spawn(async move |_, cx| {
                            let result = executor
                                .spawn(async move { host.sync_like(&plugin_id, &item_id, liked) })
                                .await;
                            cx.update(|cx| match result {
                                Ok(()) => {
                                    let _ = shell.update(cx, ShellEntity::bump_plugin_catalog);
                                    let msg = if liked {
                                        format!("已同步到{source_name}「我喜欢的音乐」")
                                    } else {
                                        format!("已从{source_name}「我喜欢的音乐」移除")
                                    };
                                    toast.update(cx, |toast, cx| toast.show_plain(msg, cx));
                                }
                                Err(error) => {
                                    library.update(cx, |lib, cx| {
                                        lib.set_remote_like(id, !liked, cx);
                                    });
                                    let reason =
                                        crate::components::plugin_page::format_plugin_host_error(
                                            &error,
                                        );
                                    toast.update(cx, |toast, cx| {
                                        toast.show_plain(
                                            format!("同步到{source_name}喜欢失败：{reason}"),
                                            cx,
                                        );
                                    });
                                }
                            });
                        })
                        .detach();
                    }
                }
                // 导入链路的失败，如对话框开不了、扫描线程起不来。
                LibraryEvent::Failed(message) => {
                    let message = message.clone();
                    this.toast
                        .update(cx, |toast, cx| toast.show_plain(message, cx));
                }
                // 曲库侧的偏好（随机、智能混排、循环、排序、跟随播放）由曲库实体决定何时改，
                // 落盘只在根视图做，设置实体是 `settings.json` 的唯一写者。
                LibraryEvent::PrefsChanged => {
                    this.remember_library_prefs(cx);
                    this.sync_analysis_demand(cx);
                }
                LibraryEvent::SmartMixRequested => {
                    this.arrange_smart_mix(false, cx);
                    this.sync_analysis_demand(cx);
                }
                LibraryEvent::SmartReorderCollection(id) => {
                    this.smart_reorder_collection(*id, cx);
                }
                // 曲库是后台读完的，先零解码恢复已有分析缓存，再恢复插件队列与上次播放位置。
                // 排至本次通知之后，使曲库自身的后续通知先行落地。
                LibraryEvent::Loaded => {
                    let tracks: Vec<_> = this
                        .library
                        .read(cx)
                        .tracks()
                        .iter()
                        .map(|t| (t.id, t.stamp))
                        .collect();
                    this.analysis
                        .update(cx, |analysis, cx| analysis.hydrate_cached(tracks, cx));
                    let root = cx.entity().downgrade();
                    cx.defer(move |cx| {
                        let _ = root.update(cx, |this, cx| {
                            resume::restore_plugin_queue(
                                &this.library,
                                this.plugin_host.as_deref(),
                                cx,
                            );
                            if this.settings.read(cx).settings().resume_position {
                                this.controller
                                    .restore_resume(this.plugin_host.as_deref(), cx);
                            }
                        });
                    });
                }
            }
        });

        let on_transport =
            cx.subscribe(
                &transport,
                |this, _, event: &TransportEvent, cx| match event {
                    TransportEvent::TogglePlay => {
                        this.toggle_play(cx);
                    }
                    TransportEvent::Next => {
                        let step = this.library.update(cx, |library, _| library.step_next());
                        this.apply_step(step, cx);
                    }
                    TransportEvent::Prev => {
                        let step = this.library.update(cx, |library, _| library.step_prev());
                        this.apply_step(step, cx);
                    }
                },
            );

        let on_list_event = cx.subscribe(&track_list, |this, _, event: &TrackListEvent, cx| {
            match event.clone() {
                TrackListEvent::Removed(track, index) => {
                    this.offer_remove_undo(track, index, cx);
                }
                TrackListEvent::Cleared(tracks) => {
                    this.offer_clear_undo(tracks, cx);
                }
                // 必须在列表收窄作用域之前到达，所以列表是在 emit 之后才调 `enter_album`。
                TrackListEvent::RecordFromTrack => {
                    this.record_return_point(cx);
                    // 列表可能出现在搜索页，也可能出现在带顶栏过滤词的曲库页。详情属于另一屏。
                    // 词留着会让落点先被上一次搜索筛一遍，表现为点艺术家仍停在搜索结果里。
                    // 这一支只收窄作用域，因此必须同时切页，否则详情头会叠在搜索页上。
                    this.library.update(cx, LibraryEntity::clear_query);
                    this.shell
                        .update(cx, |shell, cx| shell.set_nav(NavSection::Tracks, cx));
                }
            }
        });

        // 三份迷你信息都可能是当前栏面上那一份，点击语义一致。
        let on_mini = cx.subscribe(&mini, |this, _, event: &MiniPlayerEvent, cx| {
            handle_mini_player_event(this, event, cx);
        });
        let on_mini_compact =
            cx.subscribe(&mini_compact, |this, _, event: &MiniPlayerEvent, cx| {
                handle_mini_player_event(this, event, cx);
            });
        let on_mini_plain = cx.subscribe(&mini_plain, |this, _, event: &MiniPlayerEvent, cx| {
            handle_mini_player_event(this, event, cx);
        });

        // 顺序有意义。历史必须在收窄作用域之前记，否则记下的是「已经进了这张专辑」
        let on_grid = cx.subscribe(&album_grid, |this, _, event: &GridEvent, cx| {
            let from = this.shell.read(cx).nav_section();
            this.shell
                .update(cx, |shell, cx| shell.push_history(from, Scope::All, cx));

            match event.clone() {
                GridEvent::OpenAlbum(title) => {
                    this.library
                        .update(cx, |library, cx| library.enter_album(title, cx));
                }
                GridEvent::OpenArtist(name) => {
                    this.library
                        .update(cx, |library, cx| library.enter_artist(name, cx));
                }
            }
            this.shell
                .update(cx, |shell, cx| shell.set_nav(NavSection::Tracks, cx));
        });

        // 查询与候选都在 `SearchBox` 内决定，这里只负责切页与进入作用域。
        let on_search = cx.subscribe(&search, |this, _, event: &SearchBoxEvent, cx| match event {
            // 点框、`/` 与 `Ctrl+K` 都进入搜索页。
            // 上一次的查询只属于上一屏，进入前先撤掉。否则点一下框就等于重搜旧结果。
            SearchBoxEvent::Focused => {
                if this.shell.read(cx).nav_section() == NavSection::Search {
                    return;
                }
                this.library.update(cx, LibraryEntity::clear_query);
                this.enter_search_page(cx);
            }
            // 回车或选中候选才产生查询，此时切页才有内容可看。
            SearchBoxEvent::Submitted => this.enter_search_page(cx),
            SearchBoxEvent::OpenScope(scope) => {
                crate::shell::enter_scope_from_here(scope.clone(), &this.shell, &this.library, cx);
            }
        });

        // 兜底落盘任务只在播放中运行；暂停/停止由 `sync_resume_watcher` 立即取消。
        self.sync_resume_watcher(cx);

        // 正常关窗走这一支。`Alt+F4` 是 WM_CLOSE，最后一个窗口关闭即 quit。
        // 两个入口共享一个标志，但都走同一套收尾：关窗先到时要先存窗口几何，
        // 退出动作先到时要先停音频/分析线程，旧实现按入口分叉会各漏一半。
        let quit_flushed = Rc::new(Cell::new(false));
        let on_quit = {
            let flushed = Rc::clone(&quit_flushed);
            cx.on_app_quit(move |this, cx| {
                if !flushed.replace(true) {
                    this.shutdown_and_flush(cx);
                }
                async {}
            })
        };

        // 这个 gpui 版本关最后一个窗口不一定触发 `on_app_quit`，窗口关闭回调才是可靠兜底。
        let on_window_closed = {
            let flushed = Rc::clone(&quit_flushed);
            let root = cx.entity().downgrade();
            cx.on_window_closed(move |cx, _| {
                if flushed.replace(true) {
                    return;
                }
                if root.update(cx, Self::shutdown_and_flush).is_err() {
                    // 根视图已销毁时仍要把后台写队列刷完，否则已入队的数据库写会丢失。
                    crate::persist::flush();
                    log::warn!(
                        "关窗时根视图已销毁，已直接刷写持久化队列，但跳过保存续播位置与窗口几何"
                    );
                }
                // 正常路径交给 GPUI 退出；仅保留超时保险丝，避免调试态清理卡死。
                // 音频与分析线程已收到显式停止信号，任务栏也已反注册。
                #[cfg(target_os = "windows")]
                std::thread::Builder::new()
                    .name("quit-fuse".to_owned())
                    .spawn(|| {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        log::warn!("GPUI 未在 2 秒内退出，强制结束进程");
                        std::process::exit(0);
                    })
                    .ok();
                cx.quit();
            })
        };

        let on_shell = cx.observe(&shell, |this, shell, cx| {
            let (panel, panel_overlay, lyrics, nav, active_plugin_page) = {
                let shell = shell.read(cx);
                (
                    shell.right_panel(),
                    shell.right_panel_overlays(),
                    shell.shows_lyrics(),
                    shell.nav_section(),
                    shell.active_plugin_page_key(),
                )
            };
            let persist_source = shell.update(cx, |shell, _| shell.take_source_persist_request());
            if let Some(source) = persist_source {
                this.settings
                    .update(cx, |settings, cx| settings.set_active_source(source, cx));
            }
            if let Some((plugin_id, page_id)) = active_plugin_page {
                this.settings.update(cx, |settings, cx| {
                    settings.set_plugin_last_page(&plugin_id, &page_id, cx);
                });
            }
            this.sync_overlay_closing(panel, panel_overlay, lyrics, cx);
            if nav != this.last_nav {
                this.last_nav = nav;
                if nav == NavSection::Settings {
                    this.settings_panel
                        .update(cx, SettingsPanel::refresh_cache_usage);
                }
            }
            this.refresh_settings_snapshot(cx);
        });

        // 目录元数据、扫描进度与导入结果都由 `CatalogEntity` 发出。`LibraryEntity`
        // 自身已不再 `notify`，观察它只会得到永不触发的死监听。
        // 队列增删与排序由 `QueueEntity` 单独订阅；这里统一刷新设置快照，并在队列下标
        // 变化（如扫描增删曲目）时重下预载。
        let catalog_signal = library.read(cx).catalog_entity();
        let on_catalog_changed = catalog_signal.map(|catalog| {
            cx.subscribe(&catalog, |this, _, _: &CatalogEvent, cx| {
                let revision = this.library.read(cx).playlist().revision();
                if revision != this.last_queue_revision {
                    this.last_queue_revision = revision;
                    this.sync_preload(cx);
                }
                this.refresh_settings_snapshot(cx);
            })
        });

        // 收藏/关注使用独立实体通知，任务栏与根视图只在这里同步。
        let on_user_data = cx.subscribe(
            &user_data,
            |this, _, event: &crate::entities::UserDataEvent, cx| {
                this.sync_taskbar_like(cx);
                if matches!(event, crate::entities::UserDataEvent::LikesChanged) {
                    let current = this.playback.read(cx).current().cloned();
                    if let Some(track) = current {
                        let liked = this.library.read(cx).is_liked(cx, track.id);
                        let payload = serde_json::json!({
                            "title": track.title,
                            "artist": track.artist,
                            "liked": liked,
                        })
                        .to_string();
                        this.dispatch_plugin_event("like_toggled", payload);
                    }
                }
                // 收藏数量与关注状态也进入设置面板快照，变更时一并刷新。
                this.refresh_settings_snapshot(cx);
                cx.notify();
            },
        );
        let on_queue_changed =
            cx.subscribe(&queue, |this, _, _: &crate::entities::QueueEvent, cx| {
                this.sync_preload(cx);
                let len = this.library.read(cx).queue_len();
                let payload = serde_json::json!({ "queue_len": len }).to_string();
                this.dispatch_plugin_event("queue_changed", payload);
            });

        // 任务栏缩略图借用封面缓存；来源浮层打开时同步响应用户头像就绪。
        let on_cover = cx.subscribe(&covers, |this, _, event: &CoverCacheEvent, cx| {
            if let CoverCacheEvent::Ready(key) = event {
                this.on_cover_ready(*key, cx);
            }
            if this.shell.read(cx).source_switcher_open() {
                cx.notify();
            }
        });

        let on_analysis = cx.subscribe(
            &analysis,
            |this, _, event: &AnalysisEvent, cx| match event {
                AnalysisEvent::Ready(id) => this.on_analysis_ready(*id, cx),
                AnalysisEvent::Hydrated(bpms) => this.on_analysis_hydrated(bpms, cx),
                AnalysisEvent::Failed(_) => {}
            },
        );

        // 自动混音与统一缓存上限设置变更后立即生效。
        let on_settings = cx.observe(&settings, |this, _, cx| {
            this.apply_cache_budget(cx);
            this.controller.broadcast_settings(cx);
            this.refresh_settings_snapshot(cx);
        });

        let on_settings_panel = cx.subscribe(
            &settings_panel,
            |this, _, event: &crate::components::settings_panel::SettingsPanelEvent, cx| {
                this.on_settings_panel(event.clone(), cx);
            },
        );

        let on_plugin_center = cx.subscribe(
            &plugin_center,
            |this, _, event: &PluginCenterEvent, cx| match event {
                PluginCenterEvent::PluginsChanged => this.on_plugins_changed(cx),
            },
        );

        let on_search_page = cx.observe(&search_page, |this, _, cx| {
            if this.shell.read(cx).nav_section() == NavSection::Search {
                cx.notify();
            }
        });

        let on_overrides = cx.observe(&overrides, |this, _, cx| {
            this.refresh_preload(cx);
        });

        let on_now_playing = cx.subscribe(&now_playing, |this, _, event: &NowPlayingEvent, cx| {
            let NowPlayingEvent::EditTransition(a, b) = *event;
            this.open_mix_editor(a, b, cx);
        });

        let on_queue = cx.subscribe(&queue_panel, |this, _, event: &QueuePanelEvent, cx| {
            let QueuePanelEvent::EditTransition(a, b) = *event;
            this.open_mix_editor(a, b, cx);
        });

        let on_mix_editor =
            cx.subscribe(
                &mix_editor,
                |this, _, event: &MixEditorEvent, cx| match event {
                    MixEditorEvent::Closed => cx.notify(),
                    MixEditorEvent::Saved => {
                        this.toast.update(cx, |toast, cx| {
                            toast.show_plain("已保存混音设置".to_owned(), cx);
                        });
                        cx.notify();
                    }
                    MixEditorEvent::Reset => {
                        this.toast.update(cx, |toast, cx| {
                            toast.show_plain("已恢复自动混音".to_owned(), cx);
                        });
                        cx.notify();
                    }
                },
            );

        let on_lyric_picker = cx.subscribe(&lyric_picker, |_, _, event: &LyricPickerEvent, cx| {
            if matches!(event, LyricPickerEvent::Opened | LyricPickerEvent::Closed) {
                cx.notify();
            }
        });

        self._bounds_watch = Some(bounds_watch);
        self.sync_resume_watcher(cx);
        let mut subscriptions = vec![
            on_playback,
            on_play,
            on_transport,
            on_list_event,
            on_mini,
            on_mini_compact,
            on_mini_plain,
            on_grid,
            on_search,
            on_shell,
            on_user_data,
            on_queue_changed,
            on_cover,
            on_analysis,
            on_settings,
            on_settings_panel,
            on_plugin_center,
            on_search_page,
            on_overrides,
            on_now_playing,
            on_queue,
            on_mix_editor,
            on_lyric_picker,
            on_quit,
            on_window_closed,
            appearance_watch,
        ];
        subscriptions.extend(on_catalog_changed);
        self._subscriptions = subscriptions;
    }

    /// 退出前的统一收尾：保存续播与窗口几何，停掉音频/分析/任务栏，再刷写持久化队列。
    /// 关窗与退出动作的先后顺序因平台而异，两个入口都只调这里一次，避免各跑一半。
    fn shutdown_and_flush(&mut self, cx: &mut Context<Self>) {
        log::info!("退出中，正在刷写持久化队列");
        resume::save_resume(&self.playback, &self.settings, cx);
        self.library.read(cx).flush_plugin_queue_snapshot();
        // 窗口一直没被拖动过就不会有防抖写入，退出前补记一次。
        if let Some(rect) = self.window_rect {
            let settings = self.settings.clone();
            settings.update(cx, |settings, cx| settings.set_window(Some(rect), cx));
        }
        // 先显式停掉音频与分析线程，再放行进程退出。任务栏对象 drop 会反注册
        // 缩略图按钮，避免窗口已销毁还留着悬空回调。
        self.playback.update(cx, |playback, _| playback.shutdown());
        self.analysis.update(cx, |analysis, _| analysis.shutdown());
        self.taskbar = None;
        // 后台写线程是异步的，退出前同步等它把最后一格落盘。
        crate::persist::flush();
        let (writes, bytes) = crate::persist::write_stats();
        log::info!("持久化写入 {writes} 次（{bytes} B）");
    }

    /// 播放中每 15 秒兜底写一次续播位置；非播放态立即取消，空闲时不留周期定时器。
    #[allow(clippy::used_underscore_binding)]
    fn sync_resume_watcher(&mut self, cx: &mut Context<Self>) {
        if !self.playback.read(cx).is_playing() {
            self._resume_watcher = None;
            self.resume_live = false;
            return;
        }
        if self.resume_live {
            return;
        }
        self.resume_live = true;
        let executor = cx.background_executor().clone();
        self._resume_watcher = Some(cx.spawn(async move |this, cx| {
            loop {
                executor.timer(resume::RESUME_INTERVAL).await;
                let keep_running = this
                    .update(cx, |this, cx| {
                        if !this.playback.read(cx).is_playing() {
                            this.resume_live = false;
                            return false;
                        }
                        this.controller.save_resume(cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        }));
    }
}
