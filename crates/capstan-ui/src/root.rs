//! 根视图只做布局与装配。gpui 的脏标记打到所有祖先，进度通知会连带重绘整棵树。
//! 不 `observe` 播放实体仅省去根视图自身那份重算，高频组件各自订阅 `PlaybackEntity`。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::common::toast::ToastEntity;
use crate::components::{
    AlbumGrid, BottomBar, GridEvent, HomeView, LibraryHub, LyricPicker, LyricPickerEvent,
    LyricsView, MiniNowPlaying, MiniPlayerEvent, MixEditor, MixEditorEvent, NowPlaying,
    NowPlayingEvent, QueuePanel, QueuePanelEvent, SearchBox, SearchBoxEvent, SearchPage, SeekBar,
    SettingsEntity, SettingsPanel, Sidebar, TopBar, TrackList, TrackListEvent, Transport,
    TransportEvent, VolumeControl,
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
use capstan_core::TrackId;

mod actions;
mod nav;
mod render;
mod resume;
mod taskbar;

pub use nav::{
    BACK_INSET_TOP, NavDirection, back_btn, header_back_inset, nav_click, toggle_settings,
};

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
    /// 只在落盘前读「恢复播放位置」开关，不 observe。
    settings: Entity<SettingsEntity>,
    /// 歌词加载、搜索与写盘任务的唯一所有者。
    lyrics_entity: Entity<LyricsEntity>,
    lyric_picker: Entity<LyricPicker>,
    analysis: Entity<AnalysisEntity>,
    overrides: Entity<MixOverridesEntity>,
    mix_editor: Entity<MixEditor>,
    toast: Entity<ToastEntity>,
    /// 仅用于每帧写入窗口缩放因子，供封面按真实 DPI 取档。
    covers: Entity<CoverCache>,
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
    /// 歌词退场动画的代次。每次重新关闭都换一个新 id，反复开关不会沿用上一次的动画进度。
    lyrics_close_seq: u64,
    _panel_close: Option<Task<()>>,
    _lyrics_close: Option<Task<()>>,
    /// 窗口几何的防抖写入。拖拽改尺寸会连续回调，只留最后一次。
    _window_save: Option<Task<()>>,
    /// 最近一次的窗口几何。关窗时没有窗口句柄可用，只能先记在这里再补写。
    window_rect: Option<crate::settings::WindowRect>,
    /// 窗口几何变化订阅。拖边与拖标题栏都经由它，见 [`Self::remember_window`]。
    _bounds_watch: Subscription,
    /// 任务栏缩略图与按钮。Windows 之外或挂载失败时为 `None`。
    taskbar: Option<capstan_taskbar::Taskbar>,
    /// 任务栏按钮点击泵。持有它任务才不会被提前中断。
    _taskbar_pump: Option<Task<()>>,
    /// 上次写进窗口标题的文本，避免每帧 `SetWindowText`。
    window_title: String,
    /// 播放中兜底写 `resume.json` 的节拍任务，持有它才不会被提前回收。
    _resume_watcher: Task<()>,
    /// 分析结果先攒在这里，由 `bpm_flush` 合并成一次曲库通知。
    pending_bpms: Vec<(TrackId, f32)>,
    /// 合并分析结果的短防抖任务。
    bpm_flush: Option<Task<()>>,
    /// BPM 排序下批量分析完成时的防抖重排任务，避免列表频繁跳动。
    _bpm_sort_task: Option<Task<()>>,
    /// 智能混排下待播曲目分析完成时的防抖重排任务。
    _smart_mix_task: Option<Task<()>>,
    /// 最近一次下发的预载，即 `(当前曲, 下一曲, 混音计划指纹)`。相同则不必再命令音频线程重建。
    preload: Option<(TrackId, Option<TrackId>, Option<u64>)>,
    _subscriptions: Vec<Subscription>,
}

impl RootView {
    pub fn new(
        window: &mut Window,
        exclusive_factory: capstan_audio::ExclusiveOpenFn,
        persistence: &crate::persist::PersistenceHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        // 先读盘，下面的实体按它初始化。
        let stored = Settings::load();
        // 主题风格与明暗必须在建控件之前确定，组件库浮层按创建时的主题取色。
        crate::platform::apply_theme(
            stored.ui_style,
            stored.appearance,
            stored.shittim_school,
            cx,
        );

        let playback = cx
            .new(|cx| PlaybackEntity::new(stored.preferred_device.clone(), exclusive_factory, cx));
        let library = cx.new(|cx| LibraryEntity::new(persistence, cx));
        let shell = cx.new(|cx| ShellEntity::new(window, cx));
        // 封面 L2 放在独立目录，与用户自建歌单封面（covers/）隔离，可随时清空重建。
        let cover_dir = Some(persistence.data_dir().join("cover-cache"));
        let covers = cx.new(|_| CoverCache::new(cover_dir, Some(persistence.clone())));
        let settings = cx.new(|cx| SettingsEntity::new(stored.clone(), cx));
        let lyrics_entity = cx.new(|cx| LyricsEntity::new(playback.clone(), settings.clone(), cx));
        let lyric_picker =
            cx.new(|cx| LyricPicker::new(lyrics_entity.clone(), settings.clone(), window, cx));
        let analysis = cx.new(|cx| AnalysisEntity::new(persistence.clone(), cx));
        analysis
            .read(cx)
            .set_background_enabled(stored.auto_mix.background_analyze);
        let overrides = cx.new(|_| MixOverridesEntity::new(MixOverrides::load()));

        // 偏好要在启动时显式应用进 shell / library，只存着不会生效。
        shell.update(cx, |shell, cx| shell.apply_settings(&stored, cx));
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

        let seek_bar = cx.new(|cx| SeekBar::new(playback.clone(), cx));
        let volume = cx.new(|cx| VolumeControl::new(playback.clone(), settings.clone(), cx));

        let transport = cx.new(|cx| Transport::new(playback.clone(), cx));
        let now_playing = cx.new(|cx| {
            NowPlaying::new(
                playback.clone(),
                covers.clone(),
                library.clone(),
                shell.clone(),
                analysis.clone(),
                cx,
            )
        });
        let mini = cx.new(|cx| {
            MiniNowPlaying::new(
                playback.clone(),
                covers.clone(),
                library.clone(),
                analysis.clone(),
                cx,
            )
        });
        // 窄窗口的堆叠底栏另用一份紧凑实例：同一个视图换尺寸会牵动封面缓存与切换动画。
        let mini_compact = cx.new(|cx| {
            MiniNowPlaying::compact(
                playback.clone(),
                covers.clone(),
                library.clone(),
                analysis.clone(),
                cx,
            )
        });
        // 精简底栏用：小尺寸且不画爱心，收藏收在「更多」菜单里。
        let mini_plain = cx.new(|cx| {
            MiniNowPlaying::compact_plain(
                playback.clone(),
                covers.clone(),
                library.clone(),
                analysis.clone(),
                cx,
            )
        });
        let search = cx.new(|cx| SearchBox::new(window, library.clone(), cx));
        let search_page = cx.new(|cx| {
            SearchPage::new(
                library.clone(),
                shell.clone(),
                covers.clone(),
                search.clone(),
                cx,
            )
        });
        let track_list = cx.new(|cx| {
            TrackList::new(
                library.clone(),
                shell.clone(),
                covers.clone(),
                search_page.clone(),
                settings.clone(),
                analysis.clone(),
                cx,
            )
        });
        let album_grid =
            cx.new(|cx| AlbumGrid::new(library.clone(), shell.clone(), covers.clone(), cx));
        let sidebar = cx.new(|cx| {
            Sidebar::new(
                shell.clone(),
                library.clone(),
                covers.clone(),
                settings.clone(),
                cx,
            )
        });
        let home = cx.new(|cx| {
            HomeView::new(
                shell.clone(),
                library.clone(),
                playback.clone(),
                covers.clone(),
                cx,
            )
        });
        let library_hub =
            cx.new(|cx| LibraryHub::new(shell.clone(), library.clone(), covers.clone(), cx));
        let lyrics = cx.new(|cx| {
            LyricsView::new(
                playback.clone(),
                shell.clone(),
                covers.clone(),
                library.clone(),
                analysis.clone(),
                lyrics_entity.clone(),
                lyric_picker.clone(),
                &settings,
                cx,
            )
        });
        let queue_panel = cx.new(|cx| {
            QueuePanel::new(
                library.clone(),
                shell.clone(),
                covers.clone(),
                analysis.clone(),
                cx,
            )
        });
        let mix_editor = cx.new(|cx| {
            MixEditor::new(
                analysis.clone(),
                settings.clone(),
                overrides.clone(),
                playback.clone(),
                cx,
            )
        });
        let settings_panel = cx.new(|cx| {
            SettingsPanel::new(
                settings.clone(),
                shell.clone(),
                library.clone(),
                playback.clone(),
                cx,
            )
        });
        let bottom_bar = cx.new(|cx| {
            BottomBar::new(
                shell.clone(),
                library.clone(),
                playback.clone(),
                settings.clone(),
                mini.clone(),
                mini_compact.clone(),
                mini_plain.clone(),
                transport.clone(),
                seek_bar.clone(),
                volume.clone(),
                cx,
            )
        });
        let top_bar = cx.new(|cx| TopBar::new(shell.clone(), library.clone(), search.clone(), cx));
        let toast = cx.new(ToastEntity::new);

        // 拖边与拖标题栏都经由这里。回调本身不立刻落盘，见 `remember_window`。
        let bounds_watch = cx.observe_window_bounds(window, |this, window, cx| {
            this.remember_window(window, cx);
        });

        let on_playback = cx.subscribe(&playback, |this, _, event: &PlaybackEvent, cx| {
            match event {
                PlaybackEvent::Finished => {
                    let step = this.library.update(cx, |library, _| library.step_on_end());
                    this.apply_step(step, cx);
                    this.sync_taskbar_state(cx);
                }
                // `load` 是唯一的装载口，续播、点歌、队列跳转都会走到这里。
                PlaybackEvent::TrackChanged => {
                    let played = this.playback.read(cx).current().map(|track| track.id);
                    if let Some(id) = played {
                        let library = this.library.clone();
                        library.update(cx, |library, cx| library.record_played(id, cx));
                    }
                    resume::save_resume(&this.playback, &this.settings, cx);
                    this.sync_preload(cx);
                    this.sync_taskbar_track(cx);
                    this.sync_taskbar_state(cx);
                }
                PlaybackEvent::StateChanged => {
                    resume::save_resume(&this.playback, &this.settings, cx);
                    // 从暂停或停止切入播放时强制重下预载，防止启动续播或链路重建丢失首曲混音计划。
                    if this.playback.read(cx).is_playing() {
                        this.refresh_preload(cx);
                    } else {
                        this.sync_preload(cx);
                    }
                    this.sync_taskbar_state(cx);
                }
                // 音频已无缝或混音接入下一首。先提交曲库光标与高亮，再由播放实体接管元信息；
                // 这条路径不得走 `load`，否则会重新装载并破坏接缝。
                PlaybackEvent::TrackStarted { path, duration, .. } => {
                    let id = TrackId::from_path(path);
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
                PlaybackEvent::Sought
                | PlaybackEvent::DevicesChanged
                | PlaybackEvent::OutputModeChanged => this.refresh_preload(cx),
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
                | PlaybackEvent::MixProgress => {}
            }
        });

        let on_play = cx.subscribe(&library, |this, _, event: &LibraryEvent, cx| {
            match event {
                LibraryEvent::Play(track) => {
                    this.playback
                        .update(cx, |playback, cx| playback.load(track.clone(), true, cx));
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
                // 曲库是后台读完的，先零解码恢复已有分析缓存，再装回上次播放位置。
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
                    let stored = this.settings.read(cx).settings();
                    if stored.resume_position {
                        let playback = this.playback.clone();
                        let library = this.library.clone();
                        cx.defer(move |cx| {
                            resume::restore_resume(&playback, &library, cx);
                        });
                    }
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

        let focus = cx.focus_handle();
        // 根视图拿到焦点，绑在 "Capstan" 上下文上的快捷键才会触发。
        focus.focus(window, cx);

        // 兜底落盘。强杀与崩溃拿不到退出回调，播放中每 15 秒写一次，最多丢一格
        // 暂停时不写，那时 `StateChanged` 已经写过同一秒。
        let resume_executor = cx.background_executor().clone();
        let resume_watcher = cx.spawn_in(window, async move |this, cx| {
            loop {
                resume_executor.timer(resume::RESUME_INTERVAL).await;
                if this
                    .update(cx, |this, cx| {
                        if this.playback.read(cx).is_playing() {
                            resume::save_resume(&this.playback, &this.settings, cx);
                        }
                    })
                    .is_err()
                {
                    // 实体已销毁，结束任务，否则造成任务泄漏。
                    break;
                }
            }
        });

        // 正常关窗走这一支。`Alt+F4` 是 WM_CLOSE，最后一个窗口关闭即 quit。
        let quit_flushed = Rc::new(Cell::new(false));
        let on_quit = {
            let flushed = Rc::clone(&quit_flushed);
            cx.on_app_quit(move |this, cx| {
                if !flushed.replace(true) {
                    log::info!("退出中，正在刷写持久化队列");
                    resume::save_resume(&this.playback, &this.settings, cx);
                    // 窗口一直没被拖动过就不会有防抖写入，关窗前补记一次。
                    if let Some(rect) = this.window_rect {
                        let settings = this.settings.clone();
                        settings.update(cx, |settings, cx| settings.set_window(Some(rect), cx));
                    }
                    // 后台写线程是异步的，关窗前同步等它把最后一格落盘。
                    crate::persist::flush();
                    let (writes, bytes) = crate::persist::write_stats();
                    log::info!("持久化写入 {writes} 次（{bytes} B）");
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
                if root
                    .update(cx, |this, cx| {
                        resume::save_resume(&this.playback, &this.settings, cx);
                    })
                    .is_err()
                {
                    log::warn!("关窗时根视图已销毁，跳过保存续播位置");
                }
                crate::persist::flush();
                let (writes, bytes) = crate::persist::write_stats();
                log::info!("关窗持久化写入 {writes} 次（{bytes} B）");
                // GPUI 的调试态关窗清理可能卡住；续播与设置已刷盘。
                #[cfg(target_os = "windows")]
                std::process::exit(0);
                #[cfg(not(target_os = "windows"))]
                cx.quit();
            })
        };

        let last_panel = shell.read(cx).right_panel();
        let last_panel_overlay = shell.read(cx).right_panel_overlays();
        let last_lyrics = shell.read(cx).shows_lyrics();
        let on_shell = cx.observe(&shell, |this, shell, cx| {
            let (panel, panel_overlay, lyrics) = {
                let shell = shell.read(cx);
                (
                    shell.right_panel(),
                    shell.right_panel_overlays(),
                    shell.shows_lyrics(),
                )
            };
            this.sync_overlay_closing(panel, panel_overlay, lyrics, cx);
        });

        // 队列增删、排序与随机、循环模式切换都会 notify 曲库。下一首变化即重下预载，
        // 槽位可替换，不会打断正在播放的段。收藏状态也在同一次通知里同步给任务栏。
        let on_library_changed = cx.observe(&library, |this, _, cx| {
            this.sync_preload(cx);
            this.sync_taskbar_like(cx);
        });

        // 任务栏缩略图借用封面缓存的最高档；解码完成后拷贝一份 BGRA 过去。
        let on_cover = cx.subscribe(&covers, |this, _, event: &CoverCacheEvent, cx| {
            if let CoverCacheEvent::Ready(key) = event {
                this.on_cover_ready(*key, cx);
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

        // 自动混音设置变更后立即同步后台分析需求并重算预载。
        let on_settings = cx.observe(&settings, |this, _, cx| {
            this.sync_analysis_demand(cx);
            this.refresh_preload(cx);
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
            settings,
            lyrics_entity,
            lyric_picker,
            analysis,
            overrides,
            mix_editor,
            covers,
            focus,
            drop_active: false,
            panel_closing: None,
            panel_closing_overlay: false,
            last_panel,
            last_panel_overlay,
            lyrics_closing: false,
            last_lyrics,
            lyrics_close_seq: 0,
            _panel_close: None,
            _lyrics_close: None,
            _window_save: None,
            window_rect: windowed_rect(window),
            _resume_watcher: resume_watcher,
            pending_bpms: Vec::new(),
            bpm_flush: None,
            _bpm_sort_task: None,
            _smart_mix_task: None,
            _bounds_watch: bounds_watch,
            taskbar: None,
            _taskbar_pump: None,
            window_title: String::new(),
            preload: None,
            _subscriptions: vec![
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
                on_library_changed,
                on_cover,
                on_analysis,
                on_settings,
                on_overrides,
                on_now_playing,
                on_queue,
                on_mix_editor,
                on_lyric_picker,
                on_quit,
                on_window_closed,
            ],
        };

        view.attach_taskbar(window, cx);
        view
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
                .timer(Duration::from_millis(crate::theme::MOTION_PANEL_OUT_MS))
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
/// 副标题里的一份迷你信息被点了一下：封面与歌名进歌词，艺术家名进对应详情。
fn handle_mini_player_event(this: &mut RootView, event: &MiniPlayerEvent, cx: &mut App) {
    match event {
        MiniPlayerEvent::OpenNowPlaying => open_lyrics(this, cx),
        MiniPlayerEvent::OpenArtist(name) => {
            this.shell.update(cx, ShellEntity::close_lyrics);
            crate::shell::enter_scope_from_here(
                Scope::Artist(name.clone()),
                &this.shell,
                &this.library,
                cx,
            );
        }
    }
}

fn open_lyrics(this: &mut RootView, cx: &mut App) {
    this.shell.update(cx, ShellEntity::toggle_lyrics);
}

#[cfg(test)]
mod tests {
    use super::{RootLyricsAction, scope_close_action, toggle_lyrics_action};

    #[test]
    fn global_toggle_lyrics_is_picker_and_apply_aware() {
        assert_eq!(
            toggle_lyrics_action(true, false),
            RootLyricsAction::ClosePicker
        );
        assert_eq!(
            toggle_lyrics_action(true, true),
            RootLyricsAction::ClosePicker
        );
        assert_eq!(toggle_lyrics_action(false, true), RootLyricsAction::None);
        assert_eq!(
            toggle_lyrics_action(false, false),
            RootLyricsAction::ToggleLyrics
        );
    }

    #[test]
    fn scope_changes_force_close_without_opening_hidden_lyrics() {
        assert_eq!(
            scope_close_action(false, false, false),
            RootLyricsAction::None
        );
        assert_eq!(
            scope_close_action(false, true, false),
            RootLyricsAction::CloseLyrics
        );
        assert_eq!(
            scope_close_action(false, true, true),
            RootLyricsAction::None
        );
        assert_eq!(
            scope_close_action(true, false, false),
            RootLyricsAction::ClosePicker
        );
        assert_eq!(
            scope_close_action(true, true, false),
            RootLyricsAction::ClosePickerAndLyrics
        );
        assert_eq!(
            scope_close_action(true, true, true),
            RootLyricsAction::ClosePicker
        );
    }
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
