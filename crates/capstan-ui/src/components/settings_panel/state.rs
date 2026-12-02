use super::appearance::*;
use super::audio::*;
use super::*;

pub struct SettingsPanel {
    pub(super) settings: Entity<SettingsEntity>,
    /// 根视图推入的只读快照：输出格式、窗口宽度与曲库统计。
    pub(super) snapshot: SettingsSnapshot,
    /// 快捷键卡的展开态，本地状态、不落盘。
    pub(super) shortcuts_open: bool,
    /// 面板整块可纵向滚动，矮窗口下「导入」以下会被裁掉。
    /// gpui 不绘制滚动条，需自行叠加一条（见 `common::scroll::scrollbar`）；句柄必须常驻，每帧新建等于归零。
    pub(super) scroll: ScrollHandle,
    pub(super) _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsPanelEvent> for SettingsPanel {}

impl SettingsPanel {
    pub fn new(
        settings: Entity<SettingsEntity>,
        snapshot: SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.observe(&settings, |_, _, cx| cx.notify());
        Self {
            settings,
            snapshot,
            shortcuts_open: false,
            scroll: ScrollHandle::new(),
            _subs: vec![sub],
        }
    }

    /// 根视图在播放、外壳或曲库变化时推入新快照；内容不变则不重绘。
    pub fn set_snapshot(&mut self, snapshot: SettingsSnapshot, cx: &mut Context<Self>) {
        if self.snapshot == snapshot {
            return;
        }
        self.snapshot = snapshot;
        cx.notify();
    }

    /// 独占协商到的口径。非独占或还没协商到时没有可显示的东西。
    fn output_detail(&self) -> Option<impl IntoElement> {
        if !self.snapshot.exclusive_output {
            return None;
        }
        let text = if self.snapshot.output_detail.is_empty() {
            "正在协商独占格式…".to_owned()
        } else {
            format!("当前独占格式：{}", self.snapshot.output_detail)
        };
        Some(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(text),
        )
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = self.settings.read(cx).settings();

        // `on_pick` 要求 `'static`，每个闭包各捕获一份句柄克隆，不能共用外层变量。
        let (for_ui_style, for_appearance, for_density, for_view, for_recursive) = (
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
        );
        let (for_panel, for_resume) = (self.settings.clone(), self.settings.clone());
        let (for_smooth, for_output) = (self.settings.clone(), self.settings.clone());
        let for_lyric_size = self.settings.clone();
        let (for_lyrics_auto, for_lyrics_save, for_lyrics_romaji) = (
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
        );
        let (
            for_mix_enable,
            for_mix_style,
            for_mix_trim,
            for_mix_len,
            for_mix_curve,
            for_mix_beat,
            for_mix_tempo,
            for_mix_low,
            for_mix_loud,
            for_mix_album,
            for_mix_bg,
        ) = (
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
        );

        let ui_style: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = match index {
                1 => theme::UiStyle::Endfield,
                2 => theme::UiStyle::Shittim,
                _ => theme::UiStyle::Default,
            };
            for_ui_style.update(cx, |this, cx| this.set_ui_style(value, cx));
        });

        let appearance: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = if index == 0 {
                theme::Appearance::Light
            } else {
                theme::Appearance::Dark
            };
            for_appearance.update(cx, |this, cx| this.set_appearance(value, cx));
        });

        let density: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = if index == 0 {
                Density::Compact
            } else {
                Density::Comfortable
            };
            // 只写设置实体；RootView 统一广播到 shell。
            for_density.update(cx, |this, cx| this.set_density(value, cx));
        });

        // 歌词字号仅持久化；歌词页观察设置实体，并在变更后按新基准重排。
        let lyric_size: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = LyricSize::ALL.get(index).copied().unwrap_or_default();
            for_lyric_size.update(cx, |this, cx| this.set_lyric_size(value, cx));
        });
        let lyrics_auto: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_lyrics_auto.update(cx, |this, cx| this.set_lyrics_auto_fetch(index == 0, cx));
        });
        let lyrics_save: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_lyrics_save.update(cx, |this, cx| this.set_lyrics_save_to_disk(index == 0, cx));
        });
        let lyrics_romaji: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_lyrics_romaji.update(cx, |this, cx| this.set_lyrics_show_romaji(index == 0, cx));
        });

        let view: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = NavSection::DEFAULT_VIEWS
                .get(index)
                .copied()
                .unwrap_or(NavSection::Tracks);
            for_view.update(cx, |this, cx| this.set_default_view(value, cx));
        });

        let recursive: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = index == 0;
            for_recursive.update(cx, |this, cx| this.set_recursive_import(value, cx));
        });

        // 下面三项是启动时的偏好。改完不动当前界面，否则「收起右面板」会变成一条关不掉的设置。
        let panel: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = match index {
                1 => Some(PanelTab::NowPlaying),
                2 => Some(PanelTab::Queue),
                _ => None,
            };
            for_panel.update(cx, |this, cx| this.set_default_panel(value, cx));
        });

        let resume: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_resume.update(cx, |this, cx| this.set_resume_position(index == 0, cx));
        });

        // 音频线程是另一条线程，落盘之外还需立即把新值发送过去。
        let smooth: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = index == 0;
            for_smooth.update(cx, |this, cx| this.set_smooth_device_switch(value, cx));
        });

        let output: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let exclusive = index == 0;
            for_output.update(cx, |this, cx| this.set_exclusive_output(exclusive, cx));
        });

        let mix_enable: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let enabled = index == 0;
            for_mix_enable.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.enabled = enabled);
            });
        });
        let mix_style: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let style = StylePreference::ALL
                .get(index)
                .copied()
                .unwrap_or(StylePreference::Auto);
            for_mix_style.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.style = style);
            });
        });
        let mix_trim: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let level = TrimLevel::ALL
                .get(index)
                .copied()
                .unwrap_or(TrimLevel::Light);
            for_mix_trim.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.trim = level);
            });
        });
        let mix_len: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let length = TransitionLength::ALL
                .get(index)
                .copied()
                .unwrap_or(TransitionLength::Medium);
            for_mix_len.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.length = length);
            });
        });
        let mix_curve: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let preset = CurvePreset::BUILTINS
                .get(index)
                .copied()
                .unwrap_or(CurvePreset::EqualPower);
            for_mix_curve.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.curve = preset);
            });
        });
        let mix_beat: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_beat.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.beat_match = index == 0);
            });
        });
        let mix_tempo: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_tempo.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.tempo_sync = index == 0);
            });
        });
        let mix_low: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_low.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.low_swap = index == 0);
            });
        });
        let mix_loud: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_loud.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.loudness_match = index == 0);
            });
        });
        let mix_album: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_album.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.respect_album_continuity = index == 0);
            });
        });
        let mix_bg: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_bg.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.background_analyze = index == 0);
            });
        });

        // 根视图已经把「中心区是否够宽」算进快照，面板不接触外壳实体。
        let wide = self.snapshot.wide;

        let theme_labels = if settings.ui_style == theme::UiStyle::Shittim {
            ("阿罗娜 · 浅", "普拉娜 · 深")
        } else {
            ("浅色", "深色")
        };

        let mut appearance_section = section("Appearance", "外观")
            .child(choice_row(
                window,
                cx,
                Glyph::Appearance,
                "界面风格",
                &[
                    ("默认", settings.ui_style == theme::UiStyle::Default),
                    ("终末地", settings.ui_style == theme::UiStyle::Endfield),
                    ("蔚蓝档案", settings.ui_style == theme::UiStyle::Shittim),
                ],
                &ui_style,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::Appearance,
                "主题",
                &[
                    (
                        theme_labels.0,
                        settings.appearance == theme::Appearance::Light,
                    ),
                    (
                        theme_labels.1,
                        settings.appearance == theme::Appearance::Dark,
                    ),
                ],
                &appearance,
            ));
        if settings.ui_style == theme::UiStyle::Shittim {
            appearance_section = appearance_section.child(block_row(school_picker(
                settings.shittim_school,
                settings.appearance,
                wide,
                &self.settings,
                cx,
            )));
        }
        let list_section = section("List", "列表").child(choice_row(
            window,
            cx,
            Glyph::List,
            "行密度",
            &[
                ("紧凑", settings.density == Density::Compact),
                ("舒适", settings.density == Density::Comfortable),
            ],
            &density,
        ));
        // 字号只影响歌词页。整列不再按窗口宽度自动降档，窄窗口靠折行消化。
        let mut lyrics_section = section("Lyrics", "歌词").child(choice_row(
            window,
            cx,
            Glyph::Lyrics,
            "字号",
            &LyricSize::ALL.map(|size| (size.label(), settings.lyric_size == size)),
            &lyric_size,
        ));
        lyrics_section = lyrics_section
            .child(choice_row(
                window,
                cx,
                Glyph::Search,
                "自动获取歌词",
                &[("开启", settings.lyrics_auto_fetch), ("关闭", !settings.lyrics_auto_fetch)],
                &lyrics_auto,
            ))
            .child(lyrics_providers_row(
                window,
                cx,
                &self.settings,
                &settings.lyrics_providers,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::Folder,
                "保存到音频旁",
                &[("开启", settings.lyrics_save_to_disk), ("关闭", !settings.lyrics_save_to_disk)],
                &lyrics_save,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::Lyrics,
                "显示罗马音",
                &[("开启", settings.lyrics_show_romaji), ("关闭", !settings.lyrics_show_romaji)],
                &lyrics_romaji,
            ))
            .child(block_row(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child("仅在本地没有歌词时联网搜索。搜索只发送曲名、艺术家、专辑和时长，不会上传音频文件或本地路径。"),
            ));
        let startup_section = section("Startup", "启动")
            .child(choice_row(
                window,
                cx,
                Glyph::Home,
                "默认视图",
                &NavSection::DEFAULT_VIEWS
                    .map(|section| (section.label(), settings.default_view == section)),
                &view,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::PanelRight,
                "右面板",
                &[
                    ("收起", settings.default_panel.is_none()),
                    (
                        "现在播放",
                        settings.default_panel == Some(PanelTab::NowPlaying),
                    ),
                    ("播放队列", settings.default_panel == Some(PanelTab::Queue)),
                ],
                &panel,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::Clock,
                "上次播放",
                &[
                    ("接着播", settings.resume_position),
                    ("每次从头", !settings.resume_position),
                ],
                &resume,
            ));
        let audio_section = section("Audio", "音频")
            .child(choice_row(
                window,
                cx,
                Glyph::VolumeHigh,
                "输出模式",
                &[
                    ("独占", settings.exclusive_output),
                    ("共享", !settings.exclusive_output),
                ],
                &output,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::Devices,
                "切换输出设备",
                &[
                    ("平滑过渡", settings.smooth_device_switch),
                    ("直接切换", !settings.smooth_device_switch),
                ],
                &smooth,
            ))
            .children(self.output_detail().map(block_row));
        let mix = &settings.auto_mix;
        let mut automix_section = section("Auto-Mix", "自动混音").child(choice_row(
            window,
            cx,
            Glyph::Shuffle,
            "启用自动混音",
            &[("开启", mix.enabled), ("关闭", !mix.enabled)],
            &mix_enable,
        ));
        if mix.enabled {
            automix_section = automix_section
                .child(choice_row(
                    window,
                    cx,
                    Glyph::SmartMix,
                    "混音风格",
                    &StylePreference::ALL.map(|s| (s.label(), mix.style == s)),
                    &mix_style,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::SkipForward,
                    "裁剪尾奏程度",
                    &TrimLevel::ALL.map(|lvl| (lvl.label(), mix.trim == lvl)),
                    &mix_trim,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::Clock,
                    "过渡长度",
                    &[
                        ("短", mix.length == TransitionLength::Short),
                        ("中", mix.length == TransitionLength::Medium),
                        ("长", mix.length == TransitionLength::Long),
                    ],
                    &mix_len,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::Music,
                    "默认曲线",
                    &CurvePreset::BUILTINS.map(|p| (p.label(), mix.curve == p)),
                    &mix_curve,
                ))
                .child(block_row(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(theme::GAP_MD))
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child("曲线预览（黑/白为前曲淡出，青色为后曲淡入）"),
                        )
                        .child(crate::components::mix_editor::curve_preview(mix.curve)),
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::Play,
                    "对拍混音",
                    &[("开启", mix.beat_match), ("关闭", !mix.beat_match)],
                    &mix_beat,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::SmartMix,
                    "变速对拍",
                    &[("开启", mix.tempo_sync), ("关闭", !mix.tempo_sync)],
                    &mix_tempo,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::VolumeLow,
                    "低频交换",
                    &[("开启", mix.low_swap), ("关闭", !mix.low_swap)],
                    &mix_low,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::VolumeHigh,
                    "响度匹配",
                    &[("开启", mix.loudness_match), ("关闭", !mix.loudness_match)],
                    &mix_loud,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::Album,
                    "尊重专辑连续性",
                    &[
                        ("开启", mix.respect_album_continuity),
                        ("关闭", !mix.respect_album_continuity),
                    ],
                    &mix_album,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::Folder,
                    "后台分析整库",
                    &[
                        ("开启", mix.background_analyze),
                        ("关闭", !mix.background_analyze),
                    ],
                    &mix_bg,
                ));
        }
        let import_section = section("Import", "导入")
            .child(choice_row(
                window,
                cx,
                Glyph::Folder,
                "文件夹",
                &[
                    ("含子目录", settings.recursive_import),
                    ("仅顶层", !settings.recursive_import),
                ],
                &recursive,
            ))
            .child(block_row(roots_block(&self.snapshot.library, window, cx)));

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XL + theme::GAP_SM))
            // 右边多留一档。滚动条叠在滚动区上，不避让会压在数字和路径上。
            .p(px(theme::PAGE_PAD))
            .child(appearance_section)
            .child(list_section)
            .child(lyrics_section)
            .child(startup_section)
            .child(audio_section)
            .child(automix_section)
            .child(import_section)
            .child(data_section(&self.snapshot.library))
            .child(shortcuts_section(wide, self.shortcuts_open, cx));

        // 内容比窗口高时会被裁掉且够不着，所以整块可滚；`track_scroll` 同时是滚动条读偏移量的来源。
        // 左轨与曲库、首页对齐（都从 `PAGE_PAD` 起），但整行不铺到右边缘：
        // 设置是「标签 + 控件」的行，拉满一屏之后中间会空出七八百像素，阅读负担比收窄更大。
        let scroll_area = div()
            .id("settings-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .child(body),
            );

        div()
            .flex_1()
            .min_w_0()
            .w_full()
            .h_full()
            .relative()
            .flex()
            .flex_col()
            .child(header(&cx.entity()))
            .child(scroll_area)
            .child(crate::common::scroll::scrollbar(
                &self.scroll,
                "settings-scrollbar",
            ))
    }
}
