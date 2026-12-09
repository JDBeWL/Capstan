//! 根视图只做布局与装配。gpui 的脏标记打到所有祖先，进度通知会连带重绘整棵树。
//! 不 `observe` 播放实体仅省去根视图自身那份重算，高频组件各自订阅 `PlaybackEntity`。

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::common::toast::ToastEntity;
use crate::components::{
    AlbumGrid, BottomBar, GridEvent, HomeView, LibraryHub, LyricPicker, LyricPickerEvent,
    LyricsView, MiniNowPlaying, MiniPlayerEvent, MixEditor, MixEditorEvent, NowPlaying,
    NowPlayingEvent, PluginDetailView, PluginPageView, QueuePanel, QueuePanelEvent, SearchBox,
    SearchBoxEvent, SearchPage, SeekBar, SettingsEntity, SettingsPanel, Sidebar, TopBar, TrackList,
    TrackListEvent, Transport, TransportEvent, VolumeControl,
};
use crate::cover::{CoverCache, CoverCacheEvent};
// `Scope` 必须显式导入。`platform::*` 里带着 `gpui::Scope<'_>`，靠 glob 引进来会撞名。
use crate::entities::{
    AnalysisEntity, AnalysisEvent, LibraryEntity, LibraryEvent, LyricsEntity, PlaybackEntity,
    PlaybackEvent, Scope,
};
use crate::mix_overrides::{MixOverrides, MixOverridesEntity};
use crate::platform::*;
use crate::settings::Settings;
use crate::shell::{NavSection, PanelTab, ShellEntity};
use capstan_core::{Track, TrackId};

mod actions;
mod controller;
mod nav;
mod render;
mod resume;
mod settings_data;
mod subscriptions;
mod taskbar;
mod views;

use views::{ViewEntities, build_views};

use controller::AppController;

pub use nav::{
    BACK_INSET_TOP, NavDirection, back_btn, back_hint_for, header_back_inset, inline_back_button,
    nav_click, toggle_settings,
};

/// 一条在途的插件红心同步任务。`desired` 是用户最新意图：
/// 等待期间再点同一首只更新它，请求完成后再补发一次，避免同曲并发与乱序回滚。
struct PluginLikeJob {
    plugin_id: String,
    item_id: String,
    desired: bool,
}

pub struct RootView {
    playback: Entity<PlaybackEntity>,
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    volume: Entity<VolumeControl>,
    search: Entity<SearchBox>,
    now_playing: Entity<NowPlaying>,
    /// 与 `now_playing` 二选一，由外壳决定。
    queue_panel: Entity<QueuePanel>,
    track_list: Entity<TrackList>,
    album_grid: Entity<AlbumGrid>,
    home: Entity<HomeView>,
    library_hub: Entity<LibraryHub>,
    /// 歌词遮罩。自行 observe 播放实体，根视图仅负责在打开时挂载。
    lyrics: Entity<LyricsView>,
    /// 输入状态是 `search` 另建的一份，两者内容同步。
    search_page: Entity<SearchPage>,
    sidebar: Entity<Sidebar>,
    bottom_bar: Entity<BottomBar>,
    top_bar: Entity<TopBar>,
    settings_panel: Entity<SettingsPanel>,
    plugin_page: Entity<PluginPageView>,
    plugin_detail: Entity<PluginDetailView>,
    /// 只在落盘前读「恢复播放位置」开关，不 observe。
    settings: Entity<SettingsEntity>,
    /// 歌词加载、搜索与写盘任务的唯一所有者。
    lyrics_entity: Entity<LyricsEntity>,
    lyric_picker: Entity<LyricPicker>,
    analysis: Entity<AnalysisEntity>,
    mix_editor: Entity<MixEditor>,
    toast: Entity<ToastEntity>,
    /// 仅用于每帧写入窗口缩放因子，供封面按真实 DPI 取档。
    covers: Entity<CoverCache>,
    /// 换缓存位置后要重建封面索引，得留着句柄。
    persistence: crate::persist::PersistenceHandle,
    focus: FocusHandle,
    /// 由 `render` 的拖拽回调读写。gpui 会把外部拖拽的 `Entered/Pending` 翻译成一次 `MouseMove`。
    drop_active: bool,
    /// 刚收起、还在播退出动画的面板。外壳说 `None`，这里再留 240ms 把它画完。
    panel_closing: Option<PanelTab>,
    panel_closing_overlay: bool,
    /// 外壳上一次的页签与遮罩状态，用来识别「刚关上」。
    last_panel: Option<PanelTab>,
    last_panel_overlay: bool,
    lyrics_closing: bool,
    last_lyrics: bool,
    /// 上一次观察到的主导航区段，切入设置页时触发刷新缓存占用统计。
    last_nav: NavSection,
    /// 主动清理缓存的后台任务，持有它才不会被提前回收。
    cache_clear_task: Option<Task<()>>,
    /// 歌词退场动画的代次。每次重新关闭都换一个新 id，反复开关不会沿用上一次的动画进度。
    lyrics_close_seq: u64,
    _panel_close: Option<Task<()>>,
    _lyrics_close: Option<Task<()>>,
    /// 窗口几何的防抖写入。拖拽改尺寸会连续回调，只留最后一次。
    _window_save: Option<Task<()>>,
    /// 最近一次的窗口几何。关窗时没有窗口句柄可用，只能先记在这里再补写。
    window_rect: Option<crate::settings::WindowRect>,
    /// 窗口几何变化订阅。拖边与拖标题栏都经由它，见 [`Self::remember_window`]。
    _bounds_watch: Option<Subscription>,
    /// 任务栏缩略图与按钮。Windows 之外或挂载失败时为 `None`。
    taskbar: Option<capstan_taskbar::Taskbar>,
    /// 任务栏按钮点击泵。持有它任务才不会被提前中断。
    _taskbar_pump: Option<Task<()>>,
    /// 上次写进窗口标题的文本，避免每帧 `SetWindowText`。
    window_title: String,
    /// 播放中兜底写 `resume.json` 的节拍任务，持有它才不会被提前回收。
    _resume_watcher: Option<Task<()>>,
    /// 续播任务是否已启动。暂停或停止时必须立即取消，空闲态不留定时器。
    resume_live: bool,
    /// 分析结果先攒在这里，由 `bpm_flush` 合并成一次曲库通知。
    pending_bpms: Vec<(TrackId, f32)>,
    /// 合并分析结果的短防抖任务。
    bpm_flush: Option<Task<()>>,
    /// BPM 排序下批量分析完成时的防抖重排任务，避免列表频繁跳动。
    _bpm_sort_task: Option<Task<()>>,
    /// 智能混排下待播曲目分析完成时的防抖重排任务。
    _smart_mix_task: Option<Task<()>>,
    /// 预载键、当前曲与下一曲判断、混音计划下发收在无视图协调层。
    controller: AppController,
    /// 插件宿主管理器（由二进制装配层注入 WASM 后端；安全模式或降级时仍可用于查看与管理）。
    plugin_host: Option<Arc<capstan_plugin_host::PluginHostManager>>,
    /// 有界、串行的插件生命周期事件队列；UI 线程只投递，不直接进入 WASM。
    plugin_events: Option<capstan_plugin_host::EventDispatcher>,
    /// 启动或安装后刷新插件导航页的后台任务。
    plugin_pages_task: Option<Task<()>>,
    /// 上次触发预载的播放队列代次。收藏或关注等通知不再无条件重算预载。
    last_queue_revision: u64,
    /// 插件红心同步时，按曲目去重并串行，连点只保留最新意图。
    plugin_like_jobs: HashMap<TrackId, PluginLikeJob>,
    _subscriptions: Vec<Subscription>,
}

impl RootView {
    pub fn new(
        window: &mut Window,
        exclusive_factory: capstan_audio::ExclusiveOpenFn,
        persistence: &crate::persist::PersistenceHandle,
        plugin_host: Option<Arc<capstan_plugin_host::PluginHostManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        // 先读盘，下面的实体按它初始化。
        let stored = Settings::load();
        // 网络客户端是进程级缓存，必须先于任何请求把代理策略写入 net-guard。
        capstan_net_guard::set_follow_system_proxy(stored.follow_system_proxy);
        // 缓存根目录必须先落定，封面缓存与流媒体缓存都按它取路径。
        crate::persist::set_cache_root(stored.cache_dir.clone());
        let sys_appearance = crate::platform::window_appearance(window);
        // 主题风格与明暗必须在建控件之前确定，组件库浮层按创建时的主题取色。
        crate::platform::apply_theme(
            &stored.theme_id,
            stored.theme_variant.as_deref(),
            stored.effective_appearance(sys_appearance),
            cx,
        );

        let playback = cx.new(|cx| {
            PlaybackEntity::new(
                stored.preferred_device.clone(),
                exclusive_factory,
                plugin_host.clone(),
                cx,
            )
        });
        let user_data = cx.new(|_| {
            crate::entities::UserDataEntity::new(
                persistence.clone(),
                crate::likes::Likes::default(),
                crate::follows::Follows::default(),
            )
        });
        let queue = cx.new(|_| crate::entities::QueueEntity::new());
        let catalog = cx.new(|_| crate::entities::CatalogEntity::new());
        let browse = cx.new(|_| crate::entities::BrowseEntity::new());
        let library = cx.new(|cx| {
            LibraryEntity::new(
                persistence,
                user_data.clone(),
                queue.clone(),
                catalog.clone(),
                browse.clone(),
                cx,
            )
        });
        let shell = cx.new(|cx| ShellEntity::new(window, cx));
        // 封面 L2 放在独立目录，与用户自建歌单封面（covers/）隔离，可随时清空重建。
        let cover_dir = crate::persist::cover_dir();
        let covers =
            cx.new(|_| CoverCache::new(cover_dir, Some(persistence.clone()), plugin_host.clone()));
        let settings = cx.new(|cx| {
            let mut entity = SettingsEntity::new(stored.clone(), cx);
            entity.set_system_appearance_silent(sys_appearance);
            entity
        });
        let lyrics_entity = cx.new(|cx| {
            let mut entity = LyricsEntity::new(playback.clone(), settings.clone(), cx);
            entity.set_plugin_host(plugin_host.clone());
            entity
        });
        let lyric_picker =
            cx.new(|cx| LyricPicker::new(lyrics_entity.clone(), settings.clone(), window, cx));
        let analysis = cx.new(|cx| AnalysisEntity::new(persistence.clone(), cx));
        analysis
            .read(cx)
            .set_background_enabled(stored.auto_mix.background_analyze);
        let overrides = cx.new(|_| MixOverridesEntity::new(MixOverrides::load()));
        // 偏好要在启动时显式应用进 shell / library，只存着不会生效。
        // 音源插件结合注册表与轻量缓存直接播种，首帧即可落到上次插件来源与子页，避免先闪本地页再动画切换。
        let (seeded_pages, seeded_sources, seeded_avatars) =
            seed_plugin_catalog(plugin_host.as_deref(), &stored.plugin_source_cache);
        shell.update(cx, |shell, cx| {
            shell.apply_settings_with_seed(&stored, seeded_pages, seeded_sources, cx);
        });
        if !seeded_avatars.is_empty() {
            covers.update(cx, |covers, cx| {
                for (plugin_id, url) in seeded_avatars {
                    covers.request_remote(Some(plugin_id.as_str()), url, 36.0, cx);
                }
            });
        }
        library.update(cx, |library, cx| library.apply_settings(&stored, cx));
        // 静音退出时以 0 起播，但存档里留的是静音前的值（见 `VolumeControl::persist`）
        playback.update(cx, |playback, cx| {
            // 输出模式先定，它决定后面第一次开流走哪条后端。
            playback.set_exclusive_output(stored.exclusive_output);
            playback.set_volume(if stored.muted { 0.0 } else { stored.volume }, cx);
            playback.set_smooth_switch(stored.smooth_device_switch);
            playback.set_auto_mix(stored.auto_mix.enabled);
        });

        // 系统文件对话框属另一个进程，自动化脚本无法操作；设置该环境变量时直接从该目录导入。
        if let Some(dir) = std::env::var_os("CAPSTAN_DEBUG_IMPORT") {
            let dir = std::path::PathBuf::from(dir);
            if dir.is_dir() {
                library.update(cx, |library, cx| library.import(vec![dir], cx));
            } else {
                // `PathBuf` 本身未实现 `Display`，用 `Path::display()` 获取人类可读路径。
                log::debug!(
                    "CAPSTAN_DEBUG_IMPORT 指向的不是目录，已忽略：{}",
                    dir.display()
                );
            }
        }

        let views = build_views(
            window,
            &playback,
            &library,
            &shell,
            &covers,
            &settings,
            &analysis,
            &lyrics_entity,
            &lyric_picker,
            &overrides,
            plugin_host.as_ref(),
            cx,
        );
        let ViewEntities {
            volume,
            transport,
            now_playing,
            mini,
            mini_compact,
            mini_plain,
            search,
            search_page,
            track_list,
            album_grid,
            sidebar,
            home,
            library_hub,
            lyrics,
            queue_panel,
            mix_editor,
            settings_panel,
            plugin_page,
            plugin_detail,
            bottom_bar,
            top_bar,
            toast,
            controller,
        } = views;

        let focus = cx.focus_handle();
        // 根视图拿到焦点，绑在 "Capstan" 上下文上的快捷键才会触发。
        focus.focus(window, cx);

        let last_panel = shell.read(cx).right_panel();
        let last_panel_overlay = shell.read(cx).right_panel_overlays();
        let last_lyrics = shell.read(cx).shows_lyrics();
        let last_nav = shell.read(cx).nav_section();
        let plugin_events = plugin_host
            .as_ref()
            .map(|host| capstan_plugin_host::EventDispatcher::new(Arc::clone(host)));
        let mut view = Self {
            playback,
            library,
            shell,
            volume,
            search,
            now_playing,
            queue_panel,
            track_list,
            album_grid,
            home,
            library_hub,
            lyrics,
            search_page,
            sidebar,
            bottom_bar,
            toast,
            top_bar,
            settings_panel,
            plugin_page,
            plugin_detail,
            settings,
            lyrics_entity,
            lyric_picker,
            analysis,
            mix_editor,
            covers,
            persistence: persistence.clone(),
            focus,
            drop_active: false,
            panel_closing: None,
            panel_closing_overlay: false,
            last_panel,
            last_panel_overlay,
            lyrics_closing: false,
            last_lyrics,
            last_nav,
            cache_clear_task: None,
            lyrics_close_seq: 0,
            _panel_close: None,
            _lyrics_close: None,
            _window_save: None,
            window_rect: windowed_rect(window),
            _resume_watcher: None,
            resume_live: false,
            pending_bpms: Vec::new(),
            bpm_flush: None,
            _bpm_sort_task: None,
            _smart_mix_task: None,
            _bounds_watch: None,
            taskbar: None,
            _taskbar_pump: None,
            window_title: String::new(),
            controller,
            plugin_host,
            plugin_events,
            plugin_pages_task: None,
            last_queue_revision: 0,
            plugin_like_jobs: HashMap::new(),
            _subscriptions: Vec::new(),
        };

        if let Some(host) = &view.plugin_host
            && host.safe_mode().enabled
        {
            let reason = host.safe_mode().reason.as_deref().unwrap_or("安全模式");
            view.toast.update(cx, |toast, cx| {
                toast.show_plain(format!("已进入安全模式（{reason}），第三方插件已暂停"), cx);
            });
        }

        view.install_subscriptions(
            transport,
            mini,
            mini_compact,
            mini_plain,
            user_data,
            queue,
            overrides,
            window,
            cx,
        );
        view.attach_taskbar(window, cx);
        view.apply_cache_budget(cx);
        view.refresh_plugin_pages(cx);
        if view.last_nav == NavSection::Settings {
            view.settings_panel
                .update(cx, SettingsPanel::refresh_cache_usage);
        }
        view
    }

    /// 把用户选择的统一缓存上限同步到封面内存、磁盘缓存与流媒体磁盘缓存。
    fn apply_cache_budget(&self, cx: &mut Context<Self>) {
        let budget = self.settings.read(cx).settings_ref().cache_budget;
        capstan_audio::set_stream_cache_budget(budget.stream_disk_bytes());
        // 启动或调整预算时顺带清理超出预算的旧缓存与崩溃留下的过期 `.tmp`。
        // 目录扫描不能放 UI 线程，丢到后台执行。
        if let Some(dir) = crate::persist::stream_dir() {
            let limit = capstan_audio::stream_cache_budget();
            let executor = cx.background_executor().clone();
            cx.spawn(async move |_, _| {
                executor
                    .spawn(async move { capstan_audio::prune_stream_cache(&dir, limit) })
                    .await;
            })
            .detach();
        }
        self.covers.update(cx, |covers, cx| {
            covers.set_budget(budget.cover_memory_bytes(), budget.cover_disk_bytes(), cx);
        });
    }

    /// 在后台读取已启用插件的导航页与音乐来源，再把结果写回外壳并刷新设置面板插件列表。
    fn refresh_plugin_pages(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host.clone() else {
            return;
        };
        let host_for_cache = Arc::clone(&host);
        let shell = self.shell.clone();
        let covers = self.covers.clone();
        let settings = self.settings.clone();
        let settings_panel = self.settings_panel.clone();
        let executor = cx.background_executor().clone();
        self.plugin_pages_task = Some(cx.spawn(async move |_, cx| {
            let (entries, source_entries) = executor
                .spawn(async move {
                    let _ = host.refresh_ui_pages();
                    (host.ui_pages(), host.music_sources())
                })
                .await;
            let pages: Vec<crate::shell::PluginPageRef> = entries
                .into_iter()
                .map(|entry| crate::shell::PluginPageRef {
                    plugin_id: entry.plugin_id,
                    plugin_name: entry.plugin_name,
                    page_id: entry.page.id,
                    title: entry.page.title,
                    icon: entry.page.icon,
                })
                .collect();
            let sources: Vec<crate::shell::MusicSourceInfo> = source_entries
                .into_iter()
                .map(|source| {
                    let source_pages = source
                        .pages
                        .into_iter()
                        .map(|page| crate::shell::PluginPageRef {
                            plugin_id: source.plugin_id.clone(),
                            plugin_name: source.name.clone(),
                            page_id: page.id,
                            title: page.title,
                            icon: page.icon,
                        })
                        .collect();
                    crate::shell::MusicSourceInfo {
                        plugin_id: source.plugin_id,
                        name: source.name,
                        description: source.description,
                        icon_path: source.icon_path,
                        accent_color: source.accent_color,
                        connected: source.status.connected,
                        supports_auth: source.status.supports_auth,
                        status_summary: source.status.summary,
                        account_name: source.status.account_name,
                        avatar_url: source.status.avatar_url,
                        pages: source_pages,
                    }
                })
                .collect();
            let source_cache =
                (!host_for_cache.safe_mode().enabled).then(|| build_plugin_source_cache(&sources));
            let avatar_urls: Vec<(String, String)> = sources
                .iter()
                .filter(|source| source.connected)
                .filter_map(|source| {
                    source
                        .avatar_url
                        .clone()
                        .map(|url| (source.plugin_id.clone(), url))
                })
                .collect();
            shell.update(cx, |shell, cx| {
                shell.set_plugin_catalog(pages, sources, cx);
            });
            if let Some(cache) = source_cache {
                settings.update(cx, |settings, cx| {
                    settings.sync_plugin_source_cache(
                        cache,
                        |plugin_id| host_for_cache.has_plugin(plugin_id),
                        cx,
                    );
                });
            }
            if !avatar_urls.is_empty() {
                covers.update(cx, |covers, cx| {
                    for (plugin_id, url) in avatar_urls {
                        covers.request_remote(Some(plugin_id.as_str()), url, 36.0, cx);
                    }
                });
            }
            settings_panel.update(cx, SettingsPanel::refresh_plugin_rows);
        }));
    }

    /// 插件安装、启停、登录或客制化变更后的统一刷新入口。
    fn on_plugins_changed(&mut self, cx: &mut Context<Self>) {
        // 插件包可能换了图标；旧图先交还 GPUI 图集，再清空缓存。
        for image in crate::components::source_switcher::take_plugin_icon_cache() {
            cx.drop_image(image, None);
        }
        self.refresh_plugin_pages(cx);
        self.plugin_page
            .update(cx, PluginPageView::invalidate_cache);
        self.plugin_detail
            .update(cx, PluginDetailView::invalidate_cache);
        self.lyrics_entity
            .update(cx, |lyrics, _| lyrics.sync_plugin_providers());
    }

    /// 把播放生命周期事件投递到有界串行队列。队列满时丢弃最新一条，绝不阻塞 UI 帧。
    fn dispatch_plugin_event(&self, kind: &str, payload: String) {
        let Some(events) = &self.plugin_events else {
            return;
        };
        let _ = events.publish(kind, payload);
    }

    /// 插件事件里的曲目摘要。
    fn plugin_track_payload(track: &Track) -> String {
        serde_json::json!({
            "title": track.title,
            "artist": track.artist,
            "album": track.album,
            "duration_ms": track.duration.map(|duration| duration.as_millis() as u64),
            "is_live": track.is_live(),
        })
        .to_string()
    }

    /// 把播放、外壳与曲库的只读状态压成快照交给设置面板。
    fn refresh_settings_snapshot(&mut self, cx: &mut Context<Self>) {
        let snapshot = settings_data::collect(&self.library, &self.playback, &self.shell, cx);
        self.settings_panel
            .update(cx, |panel, cx| panel.set_snapshot(snapshot, cx));
    }

    /// 设置面板只收集意图，曲库命令与导航由根视图执行。
    fn on_settings_panel(
        &mut self,
        event: crate::components::settings_panel::SettingsPanelEvent,
        cx: &mut Context<Self>,
    ) {
        use crate::components::settings_panel::SettingsPanelEvent;
        match event {
            SettingsPanelEvent::Close => {
                nav::close_settings(&self.shell, &self.library, cx);
            }
            SettingsPanelEvent::ForgetRoot(path) => {
                self.library
                    .update(cx, |library, cx| library.forget_root(&path, cx));
            }
            SettingsPanelEvent::ImportFolder => {
                self.library.update(cx, LibraryEntity::open_dialog);
            }
            SettingsPanelEvent::Rescan => {
                self.library.update(cx, LibraryEntity::rescan);
            }
            SettingsPanelEvent::RefreshTags => {
                self.library.update(cx, LibraryEntity::refresh_tags);
            }
            SettingsPanelEvent::SelectPlugin(Some(plugin_id)) => {
                self.shell.update(cx, |shell, cx| {
                    shell.set_settings_plugin_target(Some(plugin_id), cx);
                });
            }
            SettingsPanelEvent::SelectPlugin(None) => {
                nav::leave_plugin_settings(&self.shell, &self.library, cx);
            }
            SettingsPanelEvent::PluginUninstalled(plugin_id) => {
                self.shell.update(cx, |shell, cx| {
                    shell.forget_plugin_settings_target(&plugin_id, cx);
                });
            }
            SettingsPanelEvent::PluginsChanged => {
                self.on_plugins_changed(cx);
            }
            SettingsPanelEvent::ShowToast(message) => {
                self.toast.update(cx, |toast, cx| {
                    toast.show_plain(message, cx);
                });
            }
            SettingsPanelEvent::CacheDirChanged => {
                // 迁移已由面板做完，这里把封面缓存改指新位置，并丢弃指向旧目录的会话流缓存条目。
                crate::components::plugin_page::clear_session_stream_cache();
                let dir = crate::persist::cover_dir();
                let persistence = self.persistence.clone();
                self.covers.update(cx, |covers, cx| {
                    covers.set_cache_dir(dir, Some(persistence), cx);
                });
            }
            SettingsPanelEvent::ClearCache(scope) => {
                self.clear_cache(scope, cx);
            }
        }
    }

    /// 后台清理指定范围的磁盘缓存与索引，完成后在主线程释放封面显存并同步可见视图。
    fn clear_cache(&mut self, scope: crate::persist::CacheScope, cx: &mut Context<Self>) {
        let Some(root) = crate::persist::cache_root() else {
            self.settings_panel.update(cx, |panel, cx| {
                panel.finish_cache_clear(None, "找不到当前的缓存目录，未做改动".to_owned(), cx);
            });
            return;
        };
        let persistence = self.persistence.clone();
        let executor = cx.background_executor().clone();
        self.cache_clear_task = Some(cx.spawn(async move |this, cx| {
            let (report, usage) = executor
                .spawn(async move {
                    let report = crate::persist::clear_cache(&root, scope);
                    if scope.includes_covers() {
                        persistence.clear_cover_index();
                    }
                    let usage = crate::persist::cache_usage(&root);
                    (report, usage)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if scope.includes_streams() {
                    // 磁盘流缓存已清空，会话缓存里的条目与缓存键全部失效。
                    crate::components::plugin_page::clear_session_stream_cache();
                }
                if scope.includes_covers() {
                    let dir = crate::persist::cover_dir();
                    let persistence = this.persistence.clone();
                    this.covers.update(cx, |covers, cx| {
                        covers.clear(dir, Some(persistence), cx);
                    });
                    this.plugin_page
                        .update(cx, PluginPageView::invalidate_cache);
                    this.plugin_detail
                        .update(cx, PluginDetailView::invalidate_cache);
                    this.sync_taskbar_track(cx);
                }
                let summary =
                    crate::components::settings_panel::format_clear_summary(scope, report);
                this.settings_panel.update(cx, |panel, cx| {
                    panel.finish_cache_clear(Some(usage), summary.clone(), cx);
                });
                this.toast
                    .update(cx, |toast, cx| toast.show_plain(summary, cx));
                cx.notify();
            });
        }));
    }

    /// 换作用域只收起已经可见的歌词，不能像切换开关那样把隐藏的歌词打开。
    fn close_lyrics_on_scope_change(&mut self, cx: &mut Context<Self>) {
        let action = scope_close_action(
            self.lyric_picker.read(cx).is_open(),
            self.shell.read(cx).shows_lyrics(),
            self.lyrics_entity.read(cx).is_applying(),
        );
        if matches!(
            action,
            RootLyricsAction::ClosePicker | RootLyricsAction::ClosePickerAndLyrics
        ) {
            self.lyric_picker.update(cx, LyricPicker::close);
        }
        if action == RootLyricsAction::ClosePickerAndLyrics {
            self.shell.update(cx, ShellEntity::close_lyrics);
        }
    }

    /// 全局歌词快捷键先关闭选择器；持久写完成前不能切换歌词外壳。
    fn toggle_lyrics(&mut self, cx: &mut Context<Self>) {
        match toggle_lyrics_action(
            self.lyric_picker.read(cx).is_open(),
            self.lyrics_entity.read(cx).is_applying(),
        ) {
            RootLyricsAction::ClosePicker => {
                self.lyric_picker.update(cx, LyricPicker::close);
            }
            RootLyricsAction::ToggleLyrics => {
                self.shell.update(cx, ShellEntity::toggle_lyrics);
            }
            RootLyricsAction::None
            | RootLyricsAction::CloseLyrics
            | RootLyricsAction::ClosePickerAndLyrics => {}
        }
    }

    /// 歌词页的关闭必须先处理手动选择器；持久写完成前两层都不关闭。
    fn close_lyrics(&mut self, cx: &mut Context<Self>) {
        crate::components::lyrics::close_lyrics_or_picker(
            &self.shell,
            &self.lyric_picker,
            &self.lyrics_entity,
            cx,
        );
    }

    /// 关面板与关歌词时外壳会立刻把状态置空，退出动画需由根视图把旧内容多保留一段时间。
    #[allow(clippy::used_underscore_binding)]
    fn sync_overlay_closing(
        &mut self,
        panel: Option<PanelTab>,
        panel_overlay: bool,
        lyrics: bool,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;

        if panel != self.last_panel {
            match (self.last_panel, panel) {
                (Some(previous), None) => {
                    self.panel_closing = Some(previous);
                    self.panel_closing_overlay = self.last_panel_overlay;
                    self.spawn_panel_close(cx);
                }
                (_, Some(_)) => {
                    self.panel_closing = None;
                    self.panel_closing_overlay = false;
                    self._panel_close = None;
                }
                _ => {}
            }
            self.last_panel = panel;
            changed = true;
        }
        self.last_panel_overlay = panel_overlay;

        if lyrics != self.last_lyrics {
            self.last_lyrics = lyrics;
            if lyrics {
                self.lyrics_closing = false;
                self._lyrics_close = None;
            } else {
                self.lyrics_closing = true;
                self.lyrics_close_seq = self.lyrics_close_seq.wrapping_add(1);
                let executor = cx.background_executor().clone();
                self._lyrics_close = Some(cx.spawn(async move |this, cx| {
                    executor
                        .timer(Duration::from_millis(crate::theme::MOTION_OVERLAY_OUT_MS))
                        .await;
                    this.update(cx, |this, cx| {
                        if this.lyrics_closing {
                            this.lyrics_closing = false;
                            cx.notify();
                        }
                    })
                    .ok();
                }));
            }
            changed = true;
        }

        if changed {
            cx.notify();
        }
    }

    #[allow(clippy::used_underscore_binding)]
    fn spawn_panel_close(&mut self, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        self._panel_close = Some(cx.spawn(async move |this, cx| {
            executor
                .timer(Duration::from_millis(crate::theme::motion_panel_out_ms()))
                .await;
            this.update(cx, |this, cx| {
                if this.panel_closing.is_some() {
                    this.panel_closing = None;
                    this.panel_closing_overlay = false;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// 记住窗口位置与尺寸。拖拽期间回调会连续触发数十次，等拖动结束后再落盘。
    #[allow(clippy::used_underscore_binding)]
    fn remember_window(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(rect) = windowed_rect(window) else {
            return;
        };
        self.window_rect = Some(rect);
        let executor = cx.background_executor().clone();
        self._window_save = Some(cx.spawn(async move |this, cx| {
            executor
                .timer(Duration::from_millis(WINDOW_SAVE_DELAY_MS))
                .await;
            this.update(cx, |this, cx| {
                this.settings
                    .update(cx, |settings, cx| settings.set_window(Some(rect), cx));
            })
            .ok();
        }));
    }

    /// 曲库侧的偏好落盘。一次性读齐五项，设置实体只写一遍。
    fn remember_library_prefs(&mut self, cx: &mut Context<Self>) {
        let (shuffle, smart_mix, repeat, sort_key, follow) = {
            let library = self.library.read(cx);
            (
                library.is_shuffle(),
                library.is_smart_mix(),
                library.repeat_state(),
                library.sort_key(),
                library.list_follows_playback(),
            )
        };
        self.settings.update(cx, |settings, cx| {
            settings.set_library_prefs(shuffle, smart_mix, repeat, sort_key, follow, cx);
        });
    }

    /// 命令行导入（`capstan.exe <文件或文件夹>...`），「关联文件类型」依赖它。
    pub fn import(&mut self, paths: Vec<std::path::PathBuf>, cx: &mut Context<Self>) {
        self.library
            .update(cx, |library, cx| library.import(paths, cx));
    }
}

/// 窗口几何的落盘延迟。拖边一次会产生几十帧 bounds 回调，全部合并成一次写入。
const WINDOW_SAVE_DELAY_MS: u64 = 600;

/// 窗口在窗口态下的位置与尺寸。最大化与全屏时 gpui 报的是还原尺寸，存下来会让下次
/// 以窗口态开局，与用户关窗时的状态不符，因此只认窗口态。
/// 副标题里的一份迷你信息被点了一下，封面与歌名进歌词，艺术家名与专辑名按来源进对应详情。
fn handle_mini_player_event(this: &mut RootView, event: &MiniPlayerEvent, cx: &mut App) {
    match event {
        MiniPlayerEvent::OpenNowPlaying => open_lyrics(this, cx),
        MiniPlayerEvent::OpenArtist(name) => {
            let current = this.playback.read(cx).current().cloned();
            this.shell.update(cx, ShellEntity::close_lyrics);
            crate::components::plugin_page::open_track_artist(
                current.as_ref(),
                name,
                this.plugin_host.clone(),
                &this.shell,
                &this.library,
                Some(&this.toast),
                cx,
            );
        }
        MiniPlayerEvent::OpenAlbum(title) => {
            let current = this.playback.read(cx).current().cloned();
            this.shell.update(cx, ShellEntity::close_lyrics);
            crate::components::plugin_page::open_track_album(
                current.as_ref(),
                title,
                this.plugin_host.clone(),
                &this.shell,
                &this.library,
                Some(&this.toast),
                cx,
            );
        }
    }
}

fn open_lyrics(this: &mut RootView, cx: &mut App) {
    this.shell.update(cx, ShellEntity::toggle_lyrics);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RootLyricsAction {
    None,
    ClosePicker,
    CloseLyrics,
    ClosePickerAndLyrics,
    ToggleLyrics,
}

fn toggle_lyrics_action(picker_open: bool, applying: bool) -> RootLyricsAction {
    if picker_open {
        RootLyricsAction::ClosePicker
    } else if applying {
        RootLyricsAction::None
    } else {
        RootLyricsAction::ToggleLyrics
    }
}

fn scope_close_action(picker_open: bool, lyrics_open: bool, applying: bool) -> RootLyricsAction {
    match (picker_open, lyrics_open, applying) {
        (true, true, false) => RootLyricsAction::ClosePickerAndLyrics,
        (true, _, _) => RootLyricsAction::ClosePicker,
        (false, true, false) => RootLyricsAction::CloseLyrics,
        _ => RootLyricsAction::None,
    }
}

fn windowed_rect(window: &Window) -> Option<crate::settings::WindowRect> {
    let WindowBounds::Windowed(bounds) = window.window_bounds() else {
        return None;
    };
    let rect = crate::settings::WindowRect {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
    };
    // 最小化期间报 0 尺寸，这种值进了存档下次就没有窗口了。
    (rect.width >= crate::settings::MIN_WINDOW_W && rect.height >= crate::settings::MIN_WINDOW_H)
        .then_some(rect)
}

type SeededPluginCatalog = (
    Vec<crate::shell::PluginPageRef>,
    Vec<crate::shell::MusicSourceInfo>,
    Vec<(String, String)>,
);

/// 结合插件宿主内存注册表与上次落盘的轻量音源缓存，生成首帧可直接渲染的页面与音乐来源快照。
fn seed_plugin_catalog(
    host: Option<&capstan_plugin_host::PluginHostManager>,
    cache: &std::collections::BTreeMap<String, crate::settings::CachedPluginSource>,
) -> SeededPluginCatalog {
    let Some(host) = host else {
        return (Vec::new(), Vec::new(), Vec::new());
    };
    let mut pages = Vec::new();
    let mut sources = Vec::new();
    let mut avatars = Vec::new();
    for entry in host.seed_music_sources() {
        let cached = cache.get(&entry.plugin_id);
        let source_pages: Vec<crate::shell::PluginPageRef> = cached
            .map(|item| {
                item.pages
                    .iter()
                    .map(|page| crate::shell::PluginPageRef {
                        plugin_id: entry.plugin_id.clone(),
                        plugin_name: entry.name.clone(),
                        page_id: page.id.clone(),
                        title: page.title.clone(),
                        icon: page.icon.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        pages.extend(source_pages.clone());
        let (connected, supports_auth, status_summary, account_name, avatar_url) = match cached {
            Some(item) => (
                item.connected,
                item.supports_auth || entry.status.supports_auth,
                if item.status_summary.trim().is_empty() {
                    entry.status.summary
                } else {
                    item.status_summary.clone()
                },
                item.account_name.clone(),
                item.avatar_url.clone(),
            ),
            None => (
                entry.status.connected,
                entry.status.supports_auth,
                entry.status.summary,
                entry.status.account_name,
                entry.status.avatar_url,
            ),
        };
        if connected && let Some(url) = &avatar_url {
            avatars.push((entry.plugin_id.clone(), url.clone()));
        }
        sources.push(crate::shell::MusicSourceInfo {
            plugin_id: entry.plugin_id,
            name: entry.name,
            description: entry.description,
            icon_path: entry.icon_path,
            accent_color: entry.accent_color,
            connected,
            supports_auth,
            status_summary,
            account_name,
            avatar_url,
            pages: source_pages,
        });
    }
    (pages, sources, avatars)
}

/// 从实时探测到的音源列表提取轻量缓存快照写入 `settings.json`，不含任何敏感凭据。
fn build_plugin_source_cache(
    sources: &[crate::shell::MusicSourceInfo],
) -> std::collections::BTreeMap<String, crate::settings::CachedPluginSource> {
    sources
        .iter()
        .map(|source| {
            let cached = crate::settings::CachedPluginSource {
                pages: source
                    .pages
                    .iter()
                    .map(|page| crate::settings::CachedPluginPage {
                        id: page.page_id.clone(),
                        title: page.title.clone(),
                        icon: page.icon.clone(),
                    })
                    .collect(),
                connected: source.connected,
                supports_auth: source.supports_auth,
                status_summary: source.status_summary.clone(),
                account_name: source.account_name.clone(),
                avatar_url: source.avatar_url.clone(),
            };
            (source.plugin_id.clone(), cached)
        })
        .collect()
}

#[cfg(test)]
mod tests;
