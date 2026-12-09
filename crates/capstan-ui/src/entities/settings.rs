//! 设置实体：偏好、主题目录与主题应用的唯一持有者。
//! 从 `settings_panel` 抽出后，面板只负责收集意图，不再把业务状态埋在视图文件底部。

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::platform::Context;

use crate::components::sidebar::Listing;
use crate::entities::RepeatState;
use crate::settings::{
    CacheBudget, CachedPluginSource, LyricSize, Settings, TrackColumns, WindowRect,
};
use crate::shell::{Density, NavSection, PanelTab, SidebarState};
use crate::theme;
use capstan_analysis::AutoMixPrefs;
use capstan_core::SortKey;
use capstan_lyrics::LyricProvider;

/// 设置的持有者。改动一律经 `update_and_save` 落盘，绕过它就等于改了不保存。
pub struct SettingsEntity {
    settings: Settings,
    /// 启动时扫描一次已安装主题包；安装/卸载后由 `refresh_themes` 重建。
    catalog: crate::theme::catalog::ThemeCatalog,
    /// 最近一次观测到的系统明暗档，用于「跟随系统」模式。
    system_appearance: theme::Appearance,
}

impl SettingsEntity {
    pub fn new(settings: Settings, cx: &mut Context<Self>) -> Self {
        let _ = cx;
        let catalog =
            crate::theme::catalog::ThemeCatalog::scan_many(&crate::theme::runtime::theme_roots());
        Self {
            settings,
            catalog,
            system_appearance: theme::Appearance::Light,
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.clone()
    }

    pub fn theme_catalog(&self) -> &crate::theme::catalog::ThemeCatalog {
        &self.catalog
    }

    pub fn refresh_theme_catalog(&mut self, cx: &mut Context<Self>) {
        self.catalog =
            crate::theme::catalog::ThemeCatalog::scan_many(&crate::theme::runtime::theme_roots());
        cx.notify();
    }

    /// 卸载主题包。若删的是当前主题，自动回退 Default。
    pub fn uninstall_theme(&mut self, id: &str, cx: &mut Context<Self>) {
        match crate::theme::runtime::uninstall(id) {
            Ok(was_active) => {
                if was_active {
                    self.update_and_save(cx, |settings| {
                        settings.theme_id = crate::theme::runtime::BUILTIN_ID.into();
                        settings.theme_variant = None;
                    });
                }
                self.refresh_theme_catalog(cx);
                if was_active {
                    self.apply_and_refresh(cx);
                }
            }
            Err(error) => log::warn!("{error}"),
        }
    }

    /// 歌词字号。换档时只取一个枚举，不必为此把整份设置克隆一遍。
    pub fn lyric_size(&self) -> LyricSize {
        self.settings.lyric_size
    }

    fn update_and_save(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Settings)) {
        edit(&mut self.settings);
        self.settings.save();
        cx.notify();
    }

    #[must_use]
    pub fn effective_appearance(&self) -> theme::Appearance {
        let raw = self.settings.effective_appearance(self.system_appearance);
        if let Some(installed) = self.catalog.find(&self.settings.theme_id) {
            let mode = if raw.is_dark() {
                capstan_theme::Appearance::Dark
            } else {
                capstan_theme::Appearance::Light
            };
            if !crate::theme::catalog::theme_supports_mode(&installed.package.manifest, mode) {
                return if raw.is_dark() {
                    theme::Appearance::Light
                } else {
                    theme::Appearance::Dark
                };
            }
        }
        raw
    }

    pub fn set_system_appearance_silent(&mut self, system: theme::Appearance) {
        self.system_appearance = system;
    }

    pub fn set_system_appearance(&mut self, system: theme::Appearance, cx: &mut Context<Self>) {
        if self.system_appearance == system {
            return;
        }
        self.system_appearance = system;
        if self.settings.follow_system {
            self.apply_and_refresh(cx);
            cx.notify();
        }
    }

    pub fn set_appearance(&mut self, appearance: theme::Appearance, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| {
            settings.follow_system = false;
            settings.appearance = appearance;
        });
        self.apply_and_refresh(cx);
    }

    pub fn set_follow_system(&mut self, follow: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.follow_system = follow);
        self.apply_and_refresh(cx);
    }

    /// 选择主题包。`variant` 为空时使用包内第一个变体（若有）。
    pub fn set_theme(&mut self, theme_id: String, variant: Option<String>, cx: &mut Context<Self>) {
        let installed = self.catalog.find(&theme_id).cloned();
        let variant = variant.or_else(|| {
            let theme = installed.as_ref()?;
            let manifest = &theme.package.manifest;
            // 重新点选当前主题时保留用户已选变体；只有该变体已被主题更新删除，
            // 才退回包内第一个变体。
            if self.settings.theme_id == theme_id
                && let Some(current) = self.settings.theme_variant.as_deref()
                && manifest
                    .variants
                    .iter()
                    .any(|variant| variant.id == current)
            {
                return Some(current.to_owned());
            }
            manifest.variants.first().map(|variant| variant.id.clone())
        });
        self.update_and_save(cx, |settings| {
            settings.theme_id = theme_id;
            settings.theme_variant = variant;
            if !settings.follow_system
                && let Some(theme) = &installed
            {
                let mode = if settings.appearance.is_dark() {
                    capstan_theme::Appearance::Dark
                } else {
                    capstan_theme::Appearance::Light
                };
                if !crate::theme::catalog::theme_supports_mode(&theme.package.manifest, mode) {
                    settings.appearance = if settings.appearance.is_dark() {
                        theme::Appearance::Light
                    } else {
                        theme::Appearance::Dark
                    };
                }
            }
        });
        self.apply_and_refresh(cx);
    }

    pub fn set_theme_variant(&mut self, variant: String, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.theme_variant = Some(variant));
        self.apply_and_refresh(cx);
    }

    /// 主题任一维度改动后立即同步本应用色板与组件库主题，并触发全窗重绘。
    fn apply_and_refresh(&self, cx: &mut Context<Self>) {
        crate::platform::apply_theme(
            &self.settings.theme_id,
            self.settings.theme_variant.as_deref(),
            self.effective_appearance(),
            cx,
        );
        cx.refresh_windows();
    }

    pub fn set_density(&mut self, density: Density, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.density = density);
    }

    /// 歌词字号。歌词页 observe 本实体，改完立即按新基准重排，不需要额外的事件。
    pub fn set_lyric_size(&mut self, size: LyricSize, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.lyric_size = size);
    }

    pub const fn lyrics_auto_fetch(&self) -> bool {
        self.settings.lyrics_auto_fetch
    }

    pub fn lyrics_providers(&self) -> Vec<LyricProvider> {
        self.settings.lyrics_providers.clone()
    }

    pub const fn lyrics_save_to_disk(&self) -> bool {
        self.settings.lyrics_save_to_disk
    }

    pub const fn lyrics_show_romaji(&self) -> bool {
        self.settings.lyrics_show_romaji
    }

    pub fn set_lyrics_auto_fetch(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| {
            settings.lyrics_auto_fetch = enabled;
            settings.normalize_lyrics();
        });
    }

    pub fn set_lyric_providers(&mut self, providers: Vec<LyricProvider>, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.set_lyric_providers(providers));
    }

    pub fn toggle_lyric_provider(&mut self, provider: LyricProvider, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| {
            if settings.lyrics_providers.contains(&provider) {
                settings.lyrics_providers.retain(|item| *item != provider);
            } else {
                settings.lyrics_providers.push(provider);
            }
            settings.normalize_lyrics();
        });
    }

    pub fn move_lyric_provider(
        &mut self,
        provider: LyricProvider,
        up: bool,
        cx: &mut Context<Self>,
    ) {
        self.update_and_save(cx, |settings| settings.rotate_lyric_provider(provider, up));
    }

    pub fn set_lyrics_save_to_disk(&mut self, save: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.lyrics_save_to_disk = save);
    }

    pub fn set_lyrics_show_romaji(&mut self, show: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.lyrics_show_romaji = show);
    }

    pub fn set_default_view(&mut self, view: NavSection, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.default_view = view);
    }

    pub fn set_active_source(&mut self, source: crate::shell::MusicSource, cx: &mut Context<Self>) {
        if self.settings.active_source != source {
            self.update_and_save(cx, |settings| settings.active_source = source);
        }
    }

    /// 记住某个插件来源上次停留的子页 ID；未变化时不触发写盘。
    pub fn set_plugin_last_page(&mut self, plugin_id: &str, page_id: &str, cx: &mut Context<Self>) {
        if plugin_id.trim().is_empty() || page_id.trim().is_empty() {
            return;
        }
        if self
            .settings
            .plugin_last_pages
            .get(plugin_id)
            .map(String::as_str)
            == Some(page_id)
        {
            return;
        }
        let plugin_id = plugin_id.to_owned();
        let page_id = page_id.to_owned();
        self.update_and_save(cx, |settings| {
            settings.plugin_last_pages.insert(plugin_id, page_id);
        });
    }

    /// 同步最新探测到的插件音源启动缓存，并清理已卸载插件残留的子页记录；无变化时不落盘。
    pub fn sync_plugin_source_cache(
        &mut self,
        cache: BTreeMap<String, CachedPluginSource>,
        keep_last_page: impl Fn(&str) -> bool,
        cx: &mut Context<Self>,
    ) {
        let pruned_pages: BTreeMap<String, String> = self
            .settings
            .plugin_last_pages
            .iter()
            .filter(|(plugin_id, _)| keep_last_page(plugin_id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if self.settings.plugin_source_cache == cache
            && self.settings.plugin_last_pages == pruned_pages
        {
            return;
        }
        self.update_and_save(cx, |settings| {
            settings.plugin_source_cache = cache;
            settings.plugin_last_pages = pruned_pages;
        });
    }

    pub fn set_recursive_import(&mut self, recursive: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.recursive_import = recursive);
    }

    /// 是否跟随系统代理。客户端在构建时读取，写入后提示用户重启生效。
    pub fn set_follow_system_proxy(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.follow_system_proxy = enabled);
    }

    pub fn set_cache_budget(&mut self, budget: CacheBudget, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.cache_budget = budget);
    }

    /// 缓存根目录。`None` 表示跟随数据目录。落盘后由根视图负责把旧缓存搬过去。
    pub fn set_cache_dir(&mut self, dir: Option<PathBuf>, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.cache_dir = dir);
    }

    /// 侧栏「你的音乐库」卡片的列表粒度。`None` 表示跟随主区区段。
    pub fn set_library_listing(&mut self, listing: Option<Listing>, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.library_listing = listing);
    }

    /// 曲库侧的偏好。随机、智能混排、循环、排序键、跟随播放。五项一次写入，一次操作只落一遍盘。
    pub fn set_library_prefs(
        &mut self,
        shuffle: bool,
        smart_mix: bool,
        repeat: RepeatState,
        sort_key: SortKey,
        follow_playback: bool,
        cx: &mut Context<Self>,
    ) {
        self.update_and_save(cx, |settings| {
            settings.shuffle = shuffle;
            settings.smart_mix = smart_mix;
            settings.repeat = repeat;
            settings.sort_key = sort_key;
            settings.follow_playback = follow_playback;
        });
    }

    /// 窗口位置与尺寸。只在窗口态下写，见 `RootView::remember_window`。
    pub fn set_window(&mut self, rect: Option<WindowRect>, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.window = rect);
    }

    pub fn set_default_panel(&mut self, panel: Option<PanelTab>, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.default_panel = panel);
    }

    pub fn set_default_sidebar(&mut self, sidebar: Option<SidebarState>, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.default_sidebar = sidebar);
    }

    pub fn set_resume_position(&mut self, resume: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.resume_position = resume);
        // 关掉就把文件删了，否则重新打开会跳回一个几个月前的位置。
        if !resume {
            crate::resume::Resume::clear();
        }
    }

    /// 音量与静音必须一起写。静音时 `volume` 存的仍是静音前的值，分开写会留下「取消静音回到 0」的存档。
    pub fn set_volume(&mut self, volume: f32, muted: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| {
            settings.volume = volume;
            settings.muted = muted;
        });
    }

    /// 记住输出设备。`None` 表示跟随系统默认。
    pub fn set_preferred_device(&mut self, device: Option<String>, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.preferred_device = device);
    }

    pub fn set_smooth_device_switch(&mut self, smooth: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.smooth_device_switch = smooth);
    }

    pub fn set_exclusive_output(&mut self, exclusive: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.exclusive_output = exclusive);
    }

    pub fn edit_auto_mix(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut AutoMixPrefs)) {
        self.update_and_save(cx, |settings| edit(&mut settings.auto_mix));
    }

    /// 列宽拖动时列表只在停手后调一次，这里落盘的也就是最终值。
    pub fn set_track_columns(&mut self, columns: TrackColumns, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.track_columns = columns.clamped());
    }
}
