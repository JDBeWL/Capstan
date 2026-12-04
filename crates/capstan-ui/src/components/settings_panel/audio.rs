use super::appearance::*;
use super::*;

/// 一行「名字 + 长值」（数据目录那种路径）。与 [`info_row`] 相反。值必须能截断，
/// 否则一条 `/Users/…/Library/Application Support/…` 会把整张卡撑宽。
pub(super) fn path_row(label: &str, value: String) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(theme::GAP_MD))
        .text_size(px(theme::FONT_CAPTION))
        .child(
            div()
                .flex_none()
                .text_color(theme::text_muted())
                .child(label.to_owned()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme::text())
                .text_right()
                .child(value),
        )
}

pub(super) fn stat_cell(label: &str, value: String) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .text_size(px(theme::FONT_SUBTITLE))
                .font_weight(theme::WEIGHT_TITLE)
                .text_color(theme::text())
                .child(value),
        )
        .child(
            // 数字下面那行说明也用 `FONT_CAPTION` + `text_muted`，10px 的淡灰在纸色底上
            // 几乎不可见，无法辨认统计内容。
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .truncate()
                .child(label.to_owned()),
        )
}

pub(super) fn shortcuts_section(
    two_columns: bool,
    open: bool,
    cx: &mut Context<SettingsPanel>,
) -> Div {
    let chevron = if open {
        Glyph::ChevronDown
    } else {
        Glyph::ChevronRight
    };
    let total: usize = crate::shortcuts::GROUPS
        .iter()
        .map(|(_, entries)| entries.len())
        .sum();

    let head = div()
        .id("shortcuts-toggle")
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::GAP_MD))
        .pb(px(theme::GAP_MD))
        .cursor_pointer()
        .tab_index(TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .aria_selected(open)
        .on_click(cx.listener(|this, _, _, cx| {
            this.shortcuts_open = !this.shortcuts_open;
            cx.notify();
        }))
        .tooltip(crate::common::tooltip::builder(if open {
            "收起快捷键"
        } else {
            "展开快捷键"
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(crate::common::section::eyebrow("Shortcuts"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(icon(chevron, 14., theme::text_muted()))
                        .child(
                            div()
                                .text_size(px(theme::FONT_SUBTITLE))
                                .font_weight(theme::WEIGHT_SUBTITLE)
                                .text_color(theme::text())
                                .child("快捷键"),
                        ),
                ),
        )
        .child(crate::common::section::field(format!("{total} 条")));

    let mut block = div().w_full().flex().flex_col().child(head);

    if !open {
        return block;
    }

    let mut groups = div().w_full().flex().gap(px(theme::GAP_LG));
    if !two_columns {
        groups = groups.flex_col();
    }

    for (group, entries) in crate::shortcuts::GROUPS {
        let mut col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XS));
        col = col.child(sub_title(group));
        for entry in *entries {
            col = col.child(info_row(entry.label, pretty_keys(entry.keys)));
        }
        groups = groups.child(col);
    }

    block = block.child(groups);
    block
}

pub(super) fn data_section(
    library: &LibrarySnapshot,
    cache_budget: CacheBudget,
    on_cache_budget: &Picker,
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
) -> Div {
    let counts = [
        ("曲目", library.tracks),
        ("专辑", library.albums),
        ("艺术家", library.artists),
        ("已收藏", library.liked),
        ("已关注", library.followed),
        ("最近播放", library.recent),
        ("歌单", library.collections),
    ];

    // 七个数并成一行，每格等宽。不排成两列的大数字看板。
    let mut stats = div().w_full().flex().gap(px(theme::GAP_MD));
    for (label, count) in counts {
        stats = stats.child(stat_cell(label, thousands(count)));
    }

    let shittim = theme::is_textured();
    let dark = theme::mode().is_dark();
    let mut content = div()
        .relative()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_MD))
        .when(shittim, |el| {
            el.p(px(theme::GAP_LG))
                .child(crate::common::shittim_assets::slice9(
                    crate::common::shittim_assets::AssetId::DialogPlainBg,
                    crate::common::shittim_assets::BakeMode::SurfaceAdaptive { dark },
                    0.45,
                ))
        })
        .child(stats);
    if let Some(dir) = data_dir() {
        content = content.child(path_row("数据目录", dir.display().to_string()));
    }

    let cache_choices: Vec<(&'static str, bool)> = CacheBudget::ALL
        .iter()
        .map(|budget| (budget.label(), *budget == cache_budget))
        .collect();

    section("Data", "数据")
        .child(choice_row(
            window,
            cx,
            Glyph::Folder,
            "缓存上限（封面与流媒体）",
            &cache_choices,
            on_cache_budget,
        ))
        .child(block_row(content))
}

/// 音乐文件夹。把「记住哪些目录」摆出来，并且能加、能重扫、能移除。
/// 曲库只存曲目，不存「这首是从哪个文件夹扫来的」，所以这层关系只能显式记一份根。
pub(super) fn roots_block(
    library: &LibrarySnapshot,
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
) -> Div {
    let scanning = library.scanning;
    let has_tracks = library.has_tracks();
    let mut list = div().flex().flex_col().gap(px(theme::GAP_SM));
    let panel = cx.entity();
    if library.roots.is_empty() {
        list = list.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("还没有音乐文件夹。添加之后，里面新加的歌下次启动会自动补进来。"),
        );
    }
    for (index, root) in library.roots.iter().enumerate() {
        let path = root.path.clone();
        let count = root.count;
        let remove = text_button_animated(
            ("root-remove", index),
            "移除",
            ButtonKind::Ghost,
            window,
            cx,
            {
                let panel = panel.clone();
                let path = path.clone();
                move |_, _, cx| {
                    panel.update(cx, |_, cx| {
                        cx.emit(SettingsPanelEvent::ForgetRoot(path.clone()));
                    });
                }
            },
        );

        list = list.child(
            div()
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text())
                                .child(path.display().to_string()),
                        )
                        // 移动硬盘未连接或共享盘未挂载时目录不可用，此状态不视为错误。
                        .when(!path.is_dir(), |column| {
                            column.child(
                                div()
                                    .text_size(px(theme::FONT_MICRO))
                                    .text_color(theme::text_muted())
                                    .child("这个文件夹现在不在，接上之后重新扫描即可"),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .font(theme::field_font())
                        .text_size(px(theme::FONT_FIELD_SIZE))
                        .text_color(theme::text_faint())
                        .child(format!("{} 首", thousands(count))),
                )
                .child(remove),
        );
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_MD))
        .child(sub_title("音乐文件夹"))
        .child(list)
        .child(
            div()
                .flex()
                .gap(px(theme::GAP_SM))
                .child(text_button_animated(
                    "root-add",
                    "添加文件夹",
                    ButtonKind::Secondary,
                    window,
                    cx,
                    {
                        let panel = panel.clone();
                        move |_, _, cx| {
                            panel.update(cx, |_, cx| cx.emit(SettingsPanelEvent::ImportFolder));
                        }
                    },
                ))
                .child(text_button_animated(
                    "root-rescan",
                    if scanning {
                        "正在扫描"
                    } else {
                        "重新扫描"
                    },
                    ButtonKind::Primary,
                    window,
                    cx,
                    {
                        let panel = panel.clone();
                        move |_, _, cx| {
                            panel.update(cx, |_, cx| cx.emit(SettingsPanelEvent::Rescan));
                        }
                    },
                )),
        )
        // 两个按钮分别处理「文件夹里多了什么」与「文件里写了什么」。
        // 混在一行里容易被当成同一动作的强弱版。曲库空着时重读标签没有意义，因此不画。
        .when(has_tracks, |block| {
            block.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_MD))
                    .child(text_button_animated(
                        "root-refresh-tags",
                        "重读全部标签",
                        ButtonKind::Secondary,
                        window,
                        cx,
                        {
                            let panel = panel.clone();
                            move |_, _, cx| {
                                panel.update(cx, |_, cx| cx.emit(SettingsPanelEvent::RefreshTags));
                            }
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(theme::FONT_MICRO))
                            .text_color(theme::text_muted())
                            .child("标签如果修改了没有显示使用这个按钮"),
                    ),
            )
        })
}

/// 把内部写法 `ctrl-up` 翻成界面上的 `Ctrl + ↑`，只翻展示层。
/// `keymap.rs` 绑定的仍是原始串，两边都从 `crate::shortcuts::keys` 取值。
pub(super) fn pretty_keys(raw: &str) -> String {
    raw.split('-')
        .map(|part| match part {
            "ctrl" => "Ctrl".to_owned(),
            "alt" => "Alt".to_owned(),
            "shift" => "Shift".to_owned(),
            "up" => "↑".to_owned(),
            "down" => "↓".to_owned(),
            "left" => "←".to_owned(),
            "right" => "→".to_owned(),
            "space" => "Space".to_owned(),
            "escape" => "Esc".to_owned(),
            "enter" => "Enter".to_owned(),
            "delete" => "Delete".to_owned(),
            "home" => "Home".to_owned(),
            "end" => "End".to_owned(),
            other if other.len() == 1 => other.to_uppercase(),
            other => other.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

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
            installed.as_ref().and_then(|theme| {
                theme
                    .package
                    .manifest
                    .variants
                    .first()
                    .map(|variant| variant.id.clone())
            })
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

    pub fn set_recursive_import(&mut self, recursive: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.recursive_import = recursive);
    }

    pub fn set_cache_budget(&mut self, budget: CacheBudget, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.cache_budget = budget);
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
