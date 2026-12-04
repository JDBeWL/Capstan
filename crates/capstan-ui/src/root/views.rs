//! 根视图的组件与协调器装配。
//!
//! `RootView::new` 只负责构造顺序，这里集中创建交互视图。

use super::*;

/// 根视图的交互组件与协调器。
pub(super) struct ViewEntities {
    pub(super) volume: Entity<VolumeControl>,
    pub(super) transport: Entity<Transport>,
    pub(super) now_playing: Entity<NowPlaying>,
    pub(super) mini: Entity<MiniNowPlaying>,
    pub(super) mini_compact: Entity<MiniNowPlaying>,
    pub(super) mini_plain: Entity<MiniNowPlaying>,
    pub(super) search: Entity<SearchBox>,
    pub(super) search_page: Entity<SearchPage>,
    pub(super) track_list: Entity<TrackList>,
    pub(super) album_grid: Entity<AlbumGrid>,
    pub(super) sidebar: Entity<Sidebar>,
    pub(super) home: Entity<HomeView>,
    pub(super) library_hub: Entity<LibraryHub>,
    pub(super) lyrics: Entity<LyricsView>,
    pub(super) queue_panel: Entity<QueuePanel>,
    pub(super) mix_editor: Entity<MixEditor>,
    pub(super) settings_panel: Entity<SettingsPanel>,
    pub(super) plugin_center: Entity<PluginCenterView>,
    pub(super) plugin_page: Entity<PluginPageView>,
    pub(super) plugin_detail: Entity<PluginDetailView>,
    pub(super) bottom_bar: Entity<BottomBar>,
    pub(super) top_bar: Entity<TopBar>,
    pub(super) toast: Entity<ToastEntity>,
    pub(super) controller: AppController,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_views(
    window: &mut Window,
    playback: &Entity<PlaybackEntity>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    covers: &Entity<CoverCache>,
    settings: &Entity<SettingsEntity>,
    analysis: &Entity<AnalysisEntity>,
    lyrics_entity: &Entity<LyricsEntity>,
    lyric_picker: &Entity<LyricPicker>,
    overrides: &Entity<MixOverridesEntity>,
    plugin_host: Option<&Arc<capstan_plugin_host::PluginHostManager>>,
    cx: &mut App,
) -> ViewEntities {
    let playback = playback.clone();
    let library = library.clone();
    let shell = shell.clone();
    let covers = covers.clone();
    let settings = settings.clone();
    let analysis = analysis.clone();
    let lyrics_entity = lyrics_entity.clone();
    let lyric_picker = lyric_picker.clone();
    let overrides = overrides.clone();

    let seek_bar = cx.new(|cx| SeekBar::new(playback.clone(), cx));
    let volume = cx.new(|cx| VolumeControl::new(playback.clone(), settings.clone(), cx));

    let toast = cx.new(ToastEntity::new);
    let transport = cx.new(|cx| Transport::new(playback.clone(), cx));
    let now_playing = cx.new(|cx| {
        NowPlaying::new(
            playback.clone(),
            covers.clone(),
            library.clone(),
            shell.clone(),
            analysis.clone(),
            toast.clone(),
            plugin_host.cloned(),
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
    let search = cx.new(|cx| SearchBox::new(window, library.clone(), shell.clone(), cx));
    let search_page = cx.new(|cx| {
        SearchPage::new(
            library.clone(),
            shell.clone(),
            covers.clone(),
            search.clone(),
            playback.clone(),
            toast.clone(),
            plugin_host.cloned(),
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
            playback.clone(),
            covers.clone(),
            toast.clone(),
            settings.clone(),
            plugin_host.cloned(),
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
            toast.clone(),
            plugin_host.cloned(),
            cx,
        )
    });
    let queue_panel = cx.new(|cx| {
        QueuePanel::new(
            library.clone(),
            shell.clone(),
            covers.clone(),
            analysis.clone(),
            toast.clone(),
            plugin_host.cloned(),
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
        let snapshot =
            settings_data::collect(&library, &playback, shell.read(cx).center_width(), cx);
        SettingsPanel::new(settings.clone(), snapshot, plugin_host.cloned(), window, cx)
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
    let top_bar = cx.new(|cx| {
        TopBar::new(
            shell.clone(),
            library.clone(),
            search.clone(),
            plugin_host.cloned(),
            cx,
        )
    });
    let plugin_center = cx.new(|cx| {
        PluginCenterView::new(
            plugin_host.cloned(),
            shell.clone(),
            library.clone(),
            settings.clone(),
            toast.clone(),
            window,
            cx,
        )
    });
    let plugin_page = cx.new(|cx| {
        PluginPageView::new(
            plugin_host.cloned(),
            playback.clone(),
            library.clone(),
            shell.clone(),
            covers.clone(),
            toast.clone(),
            window,
            cx,
        )
    });
    let plugin_detail = cx.new(|cx| {
        PluginDetailView::new(
            plugin_host.cloned(),
            playback.clone(),
            library.clone(),
            shell.clone(),
            covers.clone(),
            toast.clone(),
            cx,
        )
    });
    let controller = AppController::new(
        playback.clone(),
        library.clone(),
        settings.clone(),
        shell.clone(),
        analysis.clone(),
        overrides.clone(),
        toast.clone(),
    );

    ViewEntities {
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
        plugin_center,
        plugin_page,
        plugin_detail,
        bottom_bar,
        top_bar,
        toast,
        controller,
    }
}
