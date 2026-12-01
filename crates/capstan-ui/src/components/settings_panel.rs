//! 设置面板。每项平铺成「标题 + 一组互斥选项」，最多三个选项；另有只读的快捷键一览与数据统计。

use std::rc::Rc;

use crate::common::anim;
use crate::common::button::{ButtonKind, TAB_STOP, button_shell, text_button_animated};
use crate::common::thousands;
use crate::components::sidebar::Listing;
use crate::entities::{LibraryEntity, PlaybackEntity, PlaybackEvent, RepeatState};
use crate::icon::{Glyph, icon};
use crate::persist::data_dir;
use crate::platform::*;
use crate::settings::{LyricSize, Settings, TrackColumns, WindowRect};
use crate::shell::{Density, NavSection, PanelTab, ShellEntity, SidebarState};
use crate::theme;
use capstan_analysis::{AutoMixPrefs, StylePreference, TransitionLength, TrimLevel};
use capstan_audio::{CurvePreset, OutputMode};
use capstan_core::SortKey;
use capstan_lyrics::LyricProvider;

pub struct SettingsPanel {
    settings: Entity<SettingsEntity>,
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    /// 音频相关的偏好改完要立刻下发，不能只等下次启动。
    playback: Entity<PlaybackEntity>,
    /// 快捷键卡的展开态，本地状态、不落盘。
    shortcuts_open: bool,
    /// 面板整块可纵向滚动，矮窗口下「导入」以下会被裁掉。
    /// gpui 不绘制滚动条，需自行叠加一条（见 `common::scroll::scrollbar`）；句柄必须常驻，每帧新建等于归零。
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl SettingsPanel {
    pub fn new(
        settings: Entity<SettingsEntity>,
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        playback: Entity<PlaybackEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.observe(&settings, |_, _, cx| cx.notify());
        // 数据卡写着各项计数，所以要 observe 曲库；曲库仅在扫描时每 80ms notify 一批。
        let library_sub = cx.observe(&library, |_, _, cx| cx.notify());
        // 只关心输出模式，observe 播放实体会跟随进度的 10Hz 通知一起无效重绘。
        let mode_sub = cx.subscribe(&playback, |_, _, event: &PlaybackEvent, cx| {
            if matches!(event, PlaybackEvent::OutputModeChanged) {
                cx.notify();
            }
        });
        Self {
            settings,
            shell,
            library,
            playback,
            shortcuts_open: false,
            scroll: ScrollHandle::new(),
            _subs: vec![sub, library_sub, mode_sub],
        }
    }

    /// 独占协商到的口径。非独占或还没协商到时没有可显示的东西。
    fn output_detail(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let playback = self.playback.read(cx);
        if playback.output_mode() != OutputMode::Exclusive {
            return None;
        }
        let detail = playback.output_detail();
        let text = if detail.is_empty() {
            "正在协商独占格式…".to_owned()
        } else {
            format!("当前独占格式：{detail}")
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
        let (smooth_player, output_player) = (self.playback.clone(), self.playback.clone());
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
        let mix_player = self.playback.clone();
        let shell = self.shell.clone();
        let library = self.library.clone();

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
            // 既落盘供下次启动，也立即应用于 shell，否则修改后无可见变化。
            for_density.update(cx, |this, cx| this.set_density(value, cx));
            shell.update(cx, |shell, cx| shell.set_density(value, cx));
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
            library.update(cx, |library, cx| library.set_recursive(value, cx));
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
            smooth_player.update(cx, |playback, _cx| playback.set_smooth_switch(value));
        });

        let output: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let exclusive = index == 0;
            for_output.update(cx, |this, cx| this.set_exclusive_output(exclusive, cx));
            output_player.update(cx, |playback, _cx| playback.set_exclusive_output(exclusive));
        });

        let mix_enable: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let enabled = index == 0;
            for_mix_enable.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.enabled = enabled);
            });
            mix_player.update(cx, |playback, _cx| playback.set_auto_mix(enabled));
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

        // `center_width()` 已扣掉侧栏与右面板，一栏够不够宽排并排的快捷键表只看它。
        let wide = self.shell.read(cx).center_width() >= WIDE_MIN;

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
            .children(self.output_detail(cx).map(block_row));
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
            .child(block_row(roots_block(&self.library, window, cx)));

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
            .child(data_section(&self.library, cx))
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
            .child(header(&self.shell, &self.library))
            .child(scroll_area)
            .child(crate::common::scroll::scrollbar(
                &self.scroll,
                "settings-scrollbar",
            ))
    }
}

const CONTENT_MAX_W: f32 = 860.0;
/// 版本号相对「关闭」按钮的基线下沉量。
/// 前者是 12px 的字段字，后者是 14px 的半粗正文，两者都按盒子中心对齐；但中文的字面
/// 压在基线之下（约 2px），数字正好坐在基线上，看上去就是「关闭」往下掉了半格。
/// 把版本号压下去 1px 之后，两处的字面视觉中心才对得上。
const VERSION_DROP: f32 = 1.0;
/// 一栏宽过这个数才把快捷键表分成三栏并排。
const WIDE_MIN: f32 = 700.0;

/// 一节设置。小字眉标 + 中文标题，下面直接接行。不铺底色、不加边框、不画页签。
/// 分区只交给行间的 1px 细线，页面上没有第二层容器。
fn section(english: &str, title: &str) -> Div {
    div().w_full().flex().flex_col().child(
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .pb(px(theme::GAP_MD))
            .child(crate::common::section::eyebrow(english))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::FONT_SUBTITLE))
                    .font_weight(theme::WEIGHT_SUBTITLE)
                    .text_color(theme::text())
                    .child(title.to_owned()),
            ),
    )
}

/// 细线列表的一行，上下留白 + 一条下细线。行是高是矮由内容决定。
fn row() -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::GAP_LG))
        .py(px(theme::GAP_MD))
        .border_b_1()
        .border_color(theme::border())
}

/// 不是「标签 + 控件」而是一整块内容（音乐文件夹、统计、独占格式）的行。
fn block_row(body: impl IntoElement) -> Div {
    row().child(div().w_full().min_w_0().flex().flex_col().child(body))
}

/// 页头。左上角不再有浮动返回钮，眉标直接从左边距起排；版本号旁挂一个轻量关闭入口。
fn header(shell: &Entity<ShellEntity>, library: &Entity<LibraryEntity>) -> impl IntoElement {
    let nav_shell = shell.clone();
    let nav_library = library.clone();
    let close = button_shell("settings-close", ButtonKind::Ghost)
        // 按钮壳现在三套风格同一套几何，这里不再需要单独钉尺寸。
        .on_click(move |_, _, cx| {
            // 栈里没有上一步（例如启动即停在设置页）时，退回曲目列表而不是静默无响应。
            if nav_shell.read(cx).can_go_back() {
                crate::root::toggle_settings(&nav_shell, &nav_library, cx);
            } else {
                nav_shell.update(cx, |shell, cx| shell.set_nav(NavSection::Tracks, cx));
            }
        })
        .child("关闭");

    div()
        .flex_none()
        .w_full()
        .max_w(px(CONTENT_MAX_W))
        .mx_auto()
        .flex()
        .flex_col()
        .pt(px(theme::GAP_XL))
        .pb(px(theme::GAP_LG))
        .px(px(theme::PAGE_PAD))
        .child(div().h(px(theme::GAP_LG)).flex().items_center().child(
            crate::common::section::eyebrow(if theme::is_shittim() {
                "Schale / Config"
            } else {
                "Config / 设置"
            }),
        ))
        .child(
            div()
                .w_full()
                .flex()
                .items_end()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(crate::common::section::page_title("设置"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_MD))
                        .child(
                            crate::common::section::field(concat!("v", env!("CARGO_PKG_VERSION")))
                                // 只动位置，不跟着按钮一起改字号：版本号仍是页头里最轻的一档。
                                .relative()
                                .top(px(VERSION_DROP)),
                        )
                        .child(close),
                ),
        )
}

/// 快捷键表里每组的小标题。用 `text_muted` 而非 `text_faint`；它是一组行的抬头，
/// 比行文字更淡会失去层次。
fn sub_title(text: &str) -> impl IntoElement {
    div()
        .font(theme::label_font())
        .text_size(px(theme::FONT_CAPTION))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(theme::text_muted())
        .child(text.to_owned())
}

/// 一行设置。左边名字，右边一组互斥选项。同一行里解决，不占两行高度。
/// `on_pick` 收到选项下标，由调用方映射成枚举。回调签名压成 `Picker`，
/// 到处写全 `Rc<dyn Fn…>` 已跨过 clippy 的类型复杂度上限。
type Picker = Rc<dyn Fn(usize, &mut App)>;

fn choice_row(
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
    glyph: Glyph,
    title: &str,
    options: &[(&str, bool)],
    on_pick: &Picker,
) -> impl IntoElement {
    row()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .child(icon(glyph, 15., theme::text_muted()))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text())
                        .child(title.to_owned()),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .child(segmented(window, cx, title, options, on_pick)),
        )
}

fn provider_chip_colors(active: bool, shittim: bool) -> (Rgba, Rgba, Rgba) {
    if active {
        if shittim {
            (theme::raised(), theme::accent(), theme::border())
        } else {
            (theme::control(), theme::text_on_control(), theme::border())
        }
    } else {
        (theme::raised(), theme::text_muted(), theme::border())
    }
}

fn provider_display_order(selected: &[LyricProvider]) -> Vec<LyricProvider> {
    selected
        .iter()
        .copied()
        .chain(
            LyricProvider::all()
                .into_iter()
                .filter(|provider| !selected.contains(provider)),
        )
        .collect()
}

/// 来源选择与优先级同处一行。勾选和上下移动都直接落盘，最后一项移除会自动关闭自动获取。
fn lyrics_providers_row(
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
    settings: &Entity<SettingsEntity>,
    selected: &[LyricProvider],
) -> impl IntoElement {
    let mut controls = div()
        .flex_none()
        .flex()
        .flex_wrap()
        .justify_end()
        .gap(px(theme::GAP_SM));
    for provider in provider_display_order(selected) {
        let active = selected.contains(&provider);
        let (background, foreground, border) = provider_chip_colors(active, theme::is_shittim());
        let for_toggle = settings.clone();
        let chip = div()
            .id(SharedString::from(format!("lyrics-provider-{provider:?}")))
            .relative()
            .h(px(30.))
            .px(px(theme::GAP_MD))
            .flex()
            .items_center()
            .gap(px(4.))
            .rounded(px(theme::radius_controls()))
            .border_1()
            .border_color(border)
            .bg(background)
            .text_color(foreground)
            .text_size(px(theme::FONT_CAPTION))
            .cursor_pointer()
            .tab_index(TAB_STOP)
            .focus_visible(theme::focus_ring)
            .role(Role::Button)
            .aria_selected(active)
            .tooltip(crate::common::tooltip::builder(format!(
                "{}歌词来源",
                if active { "取消" } else { "选择" }
            )))
            .when(active, |el| el.child(crate::common::mark::edge(6., 7.)))
            .child(provider.label())
            .on_click(move |_, _, cx| {
                for_toggle.update(cx, |this, cx| this.toggle_lyric_provider(provider, cx));
            });
        let mut group = div().flex().items_center().gap(px(1.)).child(chip);
        if active {
            group = group
                .child(
                    crate::common::button::IconButton::new(
                        ("lyrics-provider-up", provider as usize),
                        Glyph::ChevronRight,
                    )
                    .box_size(20.)
                    .glyph_size(12.)
                    .label("提高来源优先级")
                    .enabled(selected.first() != Some(&provider))
                    .on_click({
                        let settings = settings.clone();
                        move |_, _, cx| {
                            cx.stop_propagation();
                            settings.update(cx, |this, cx| {
                                this.move_lyric_provider(provider, true, cx);
                            });
                        }
                    })
                    .hover_progress(window, cx)
                    .render(),
                )
                .child(
                    crate::common::button::IconButton::new(
                        ("lyrics-provider-down", provider as usize),
                        Glyph::ChevronDown,
                    )
                    .box_size(20.)
                    .glyph_size(12.)
                    .label("降低来源优先级")
                    .enabled(selected.last() != Some(&provider))
                    .on_click({
                        let settings = settings.clone();
                        move |_, _, cx| {
                            cx.stop_propagation();
                            settings.update(cx, |this, cx| {
                                this.move_lyric_provider(provider, false, cx);
                            });
                        }
                    })
                    .hover_progress(window, cx)
                    .render(),
                );
        }
        controls = controls.child(group);
    }
    row()
        .flex_wrap()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .child(icon(Glyph::Music, 15., theme::text_muted()))
                .child(
                    div()
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text())
                        .child("歌词来源"),
                ),
        )
        .child(controls)
        .children(selected.is_empty().then(|| {
            div()
                .w_full()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("请选择至少一个来源")
        }))
}

/// 无障碍状态由 `aria_selected` 与提示里的「（已选中）」表达。
/// 当前段用一块墨底在等宽分段之间滑动，文字层再盖在上面。
fn segmented(
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
    title: &str,
    options: &[(&str, bool)],
    on_pick: &Picker,
) -> Div {
    let gap = 2.0;
    let pad = 3.0;
    let active = options.iter().position(|(_, on)| *on).unwrap_or(0);
    // 中文字宽约等于字号；按最长一项定等宽，选项少时也不会忽宽忽窄。
    let max_chars = options
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or(1);
    let seg_w = max_chars as f32 * theme::FONT_CAPTION + 2.0 * theme::GAP_MD;
    let slide = anim::segment_slide(
        SharedString::from(format!("settings-seg-{title}")),
        active,
        window,
        cx,
    );

    let shittim = theme::is_shittim();
    let radius = theme::radius_controls();
    let inner_radius = (radius - 2.0).max(0.0);

    let mut track = div()
        .relative()
        .flex()
        .gap(px(gap))
        .p(px(pad))
        .h(px(32.))
        .rounded(px(radius))
        .bg(theme::sunken())
        .border_1()
        .border_color(theme::border())
        .child(
            div()
                .absolute()
                .top(px(pad))
                .bottom(px(pad))
                .left(px(pad + slide * (seg_w + gap)))
                .w(px(seg_w))
                .rounded(px(inner_radius))
                .when(shittim, |el| {
                    el.bg(theme::raised()).shadow(vec![BoxShadow {
                        color: rgba(0x0000_0022).into(),
                        offset: point(px(0.0), px(1.0)),
                        blur_radius: px(3.0),
                        spread_radius: px(0.0),
                        inset: false,
                    }])
                })
                .when(!shittim, |el| el.bg(theme::control())),
        );

    let active_fg = if shittim {
        theme::accent()
    } else {
        theme::text_on_control()
    };

    for (index, (label, active)) in options.iter().enumerate() {
        let label = (*label).to_owned();
        let active = *active;
        // 字色跟着滑块走。滑到哪一段，哪一段反白；只按逻辑选中切换会有一半时间字压白底。
        let under = (slide - index as f32).abs() < 0.5;
        let on_pick = Rc::clone(on_pick);
        let a11y = format!("{title}：{label}{}", if active { "（已选中）" } else { "" });

        track = track.child(
            div()
                .id(SharedString::from(format!("choice-{title}-{index}")))
                .w(px(seg_w))
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .tab_index(TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Button)
                .aria_selected(active)
                .text_size(px(theme::FONT_CAPTION))
                .font_weight(if active && shittim {
                    theme::WEIGHT_TITLE
                } else {
                    theme::WEIGHT_BUTTON
                })
                .text_color(if under {
                    active_fg
                } else {
                    theme::text_muted()
                })
                .cursor_pointer()
                // 悬停只改字色，再铺一层底色会盖住滑过来的墨块。
                .when(!under, |seg| {
                    seg.hover(|style| style.text_color(theme::text()))
                })
                .on_click(cx.listener(move |_, _, _, cx| on_pick(index, cx)))
                .tooltip(crate::common::tooltip::builder(a11y))
                .child(label),
        );
    }

    track
}

/// 蔚蓝档案风格下的 11 所学院配色选择器。按窗口宽度在两行与三行间折行。
fn school_picker(
    current: theme::ShittimSchool,
    appearance: theme::Appearance,
    wide: bool,
    settings: &Entity<SettingsEntity>,
    cx: &App,
) -> Div {
    let _ = cx;
    let cols = if wide { 6 } else { 4 };
    let mut grid = div().w_full().flex().flex_col().gap(px(theme::GAP_SM));

    for chunk in theme::ShittimSchool::ALL.chunks(cols) {
        let mut row = div().w_full().flex().gap(px(theme::GAP_SM));
        for &school in chunk {
            let active = school == current;
            let tokens = school.tokens();
            let raw_hex = if appearance.is_dark() {
                tokens.plana_primary
            } else {
                tokens.primary
            };
            let accent = rgb(raw_hex);
            let soft = accent.opacity(if appearance.is_dark() { 0.20 } else { 0.12 });
            let tip = format!(
                "{} · {} / {}",
                school.label_zh(),
                school.label_en(),
                school.label_ja()
            );
            let settings = settings.clone();
            row = row.child(
                div()
                    .id(("school-pick", usize::from(school.as_u8())))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h(px(34.))
                    .px(px(theme::GAP_MD))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(theme::radius_controls()))
                    .border_1()
                    .border_color(if active { accent } else { theme::border() })
                    .bg(if active { soft } else { theme::raised() })
                    .cursor_pointer()
                    .tab_index(TAB_STOP)
                    .focus_visible(theme::focus_ring)
                    .role(Role::Button)
                    .aria_selected(active)
                    // 悬停时把边框点亮成该学院自己的颜色，底色极轻地染一点。
                    .hover(move |style| {
                        style.border_1().border_color(accent).bg(if active {
                            soft
                        } else {
                            accent.opacity(0.06)
                        })
                    })
                    .tooltip(crate::common::tooltip::builder(tip))
                    .on_click(move |_, _, cx| {
                        settings.update(cx, |this, cx| this.set_shittim_school(school, cx));
                    })
                    // 左侧色点 + 极淡同色光晕。
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .size(px(14.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .absolute()
                                    .size(px(14.))
                                    .rounded_full()
                                    .bg(accent.opacity(0.18)),
                            )
                            .child(div().size(px(10.)).rounded_full().bg(accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::FONT_CAPTION))
                            .font_weight(if active {
                                theme::WEIGHT_TITLE
                            } else {
                                theme::WEIGHT_TRACK
                            })
                            .text_color(if active { accent } else { theme::text() })
                            .child(school.label_zh()),
                    )
                    .when(active, |el| el.child(crate::common::mark::edge(5., 9.))),
            );
        }
        // 末行不足一整行时补空白占位，保证所有学院胶囊等宽对齐。
        for _ in chunk.len()..cols {
            row = row.child(div().flex_1().min_w_0());
        }
        grid = grid.child(row);
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_MD))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(sub_title("学院配色"))
                .child(crate::common::section::field(format!(
                    "{} · {}",
                    current.label_en(),
                    current.label_ja()
                ))),
        )
        .child(grid)
}

/// 一行「名字 + 值」的只读信息（快捷键表、独占格式那类短值）。
/// 名字占剩余宽度，放不下就折行；值固定不收缩、靠右。反过来会让长名字把按键挤成省略号；
/// 字号用 `FONT_CAPTION` 而非 `FONT_MICRO`，10px 中文在浅色底上难以辨认。
fn info_row(label: &str, value: impl Into<String>) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(theme::GAP_MD))
        .text_size(px(theme::FONT_CAPTION))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(theme::text_muted())
                .child(label.to_owned()),
        )
        .child(
            div()
                .flex_none()
                .text_color(theme::text())
                .text_right()
                .child(value.into()),
        )
}

/// 一行「名字 + 长值」（数据目录那种路径）。与 [`info_row`] 相反。值必须能截断，
/// 否则一条 `/Users/…/Library/Application Support/…` 会把整张卡撑宽。
fn path_row(label: &str, value: String) -> impl IntoElement {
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

fn stat_cell(label: &str, value: String) -> Div {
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

fn shortcuts_section(two_columns: bool, open: bool, cx: &mut Context<SettingsPanel>) -> Div {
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

fn data_section(library: &Entity<LibraryEntity>, cx: &App) -> Div {
    let library = library.read(cx);
    let counts = [
        ("曲目", library.len()),
        ("专辑", library.album_count()),
        ("艺术家", library.artist_count()),
        ("已收藏", library.liked_count()),
        ("已关注", library.followed_count()),
        ("最近播放", library.recent_count()),
        ("歌单", library.collections().len()),
    ];

    // 七个数并成一行，每格等宽。不排成两列的大数字看板。
    let mut stats = div().w_full().flex().gap(px(theme::GAP_MD));
    for (label, count) in counts {
        stats = stats.child(stat_cell(label, thousands(count)));
    }

    let shittim = theme::is_shittim();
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

    section("Data", "数据").child(block_row(content))
}

/// 音乐文件夹。把「记住哪些目录」摆出来，并且能加、能重扫、能移除。
/// 曲库只存曲目，不存「这首是从哪个文件夹扫来的」，所以这层关系只能显式记一份根。
fn roots_block(
    library: &Entity<LibraryEntity>,
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
) -> Div {
    let (roots, counts, scanning, has_tracks) = {
        let state = library.read(cx);
        let roots = state.roots().to_vec();
        let mut counts = vec![0usize; roots.len()];
        for track in state.tracks() {
            if let Some(index) = roots.iter().position(|root| track.path.starts_with(root)) {
                counts[index] += 1;
            }
        }
        (
            roots,
            counts,
            state.scanning().is_some(),
            !state.tracks().is_empty(),
        )
    };

    let mut list = div().flex().flex_col().gap(px(theme::GAP_SM));
    if roots.is_empty() {
        list = list.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("还没有音乐文件夹。添加之后，里面新加的歌下次启动会自动补进来。"),
        );
    }
    for (index, root) in roots.iter().enumerate() {
        let path = root.clone();
        let remove = text_button_animated(
            ("root-remove", index),
            "移除",
            ButtonKind::Ghost,
            window,
            cx,
            {
                let library = library.clone();
                move |_, _, cx| {
                    library.update(cx, |library, cx| library.forget_root(&path, cx));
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
                                .child(root.display().to_string()),
                        )
                        // 移动硬盘未连接或共享盘未挂载时目录不可用，此状态不视为错误。
                        .when(!root.is_dir(), |column| {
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
                        .child(format!("{} 首", thousands(counts[index]))),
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
                        let library = library.clone();
                        move |_, _, cx| {
                            library.update(cx, LibraryEntity::open_dialog);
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
                        let library = library.clone();
                        move |_, _, cx| {
                            library.update(cx, LibraryEntity::rescan);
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
                            let library = library.clone();
                            move |_, _, cx| {
                                library.update(cx, LibraryEntity::refresh_tags);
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
fn pretty_keys(raw: &str) -> String {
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
}

impl SettingsEntity {
    pub fn new(settings: Settings, cx: &mut Context<Self>) -> Self {
        let _ = cx;
        Self { settings }
    }

    pub fn settings(&self) -> Settings {
        self.settings.clone()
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

    pub fn set_appearance(&mut self, appearance: theme::Appearance, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.appearance = appearance);
        self.apply_and_refresh(cx);
    }

    pub fn set_ui_style(&mut self, style: theme::UiStyle, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.ui_style = style);
        self.apply_and_refresh(cx);
    }

    pub fn set_shittim_school(&mut self, school: theme::ShittimSchool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.shittim_school = school);
        self.apply_and_refresh(cx);
    }

    /// 主题任一维度改动后立即同步本应用色板与组件库主题，并触发全窗重绘。
    fn apply_and_refresh(&self, cx: &mut Context<Self>) {
        crate::platform::apply_theme(
            self.settings.ui_style,
            self.settings.appearance,
            self.settings.shittim_school,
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

    pub fn set_recursive_import(&mut self, recursive: bool, cx: &mut Context<Self>) {
        self.update_and_save(cx, |settings| settings.recursive_import = recursive);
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

#[cfg(test)]
mod tests {
    use super::{pretty_keys, provider_chip_colors, provider_display_order};
    use crate::theme;
    use capstan_lyrics::LyricProvider;

    #[test]
    fn modifier_and_arrow_keys_read_as_ui_text() {
        assert_eq!(pretty_keys("ctrl-up"), "Ctrl + ↑");
        assert_eq!(pretty_keys("shift-left"), "Shift + ←");
        assert_eq!(pretty_keys("alt-right"), "Alt + →");
        assert_eq!(pretty_keys("space"), "Space");
        assert_eq!(pretty_keys("escape"), "Esc");
    }

    #[test]
    fn single_character_keys_survive_their_own_hyphen() {
        // `ctrl-,` 切出来是 ["ctrl", ","]，单字符要变大写而不是当键名查表。
        assert_eq!(pretty_keys("ctrl-,"), "Ctrl + ,");
        assert_eq!(pretty_keys("/"), "/");
        assert_eq!(pretty_keys("m"), "M");
    }

    #[test]
    fn lyric_source_chip_colors_match_the_settings_control_language() {
        let (selected_bg, selected_ink, selected_line) = provider_chip_colors(true, true);
        assert_eq!(selected_bg, theme::raised());
        assert_eq!(selected_ink, theme::accent());
        assert_eq!(selected_line, theme::border());

        let (filled_bg, filled_ink, filled_line) = provider_chip_colors(true, false);
        assert_eq!(filled_bg, theme::control());
        assert_eq!(filled_ink, theme::text_on_control());
        assert_eq!(filled_line, theme::border());

        let (idle_bg, idle_ink, idle_line) = provider_chip_colors(false, true);
        assert_eq!(idle_bg, theme::raised());
        assert_eq!(idle_ink, theme::text_muted());
        assert_eq!(idle_line, theme::border());
    }

    #[test]
    fn source_row_displays_configured_priority_then_unselected_sources() {
        use LyricProvider::{Kugou, Netease, QqMusic};
        assert_eq!(
            provider_display_order(&[QqMusic, Netease, Kugou]),
            [QqMusic, Netease, Kugou]
        );
        assert_eq!(
            provider_display_order(&[Kugou, QqMusic, Netease]),
            [Kugou, QqMusic, Netease]
        );
        assert_eq!(
            provider_display_order(&[Netease, Kugou]),
            [Netease, Kugou, QqMusic]
        );
    }
}
