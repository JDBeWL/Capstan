//! 底部控制栏分为曲目身份、播控与进度、模式与队列三列。
//! 左右两栏为等宽弹性区，播控保持居中；窄于 `COMPACT_BOTTOM_MIN` 时使用精简布局。
//! 两种布局高度均为 64，进度条贴顶，低频操作收进「更多」。

use crate::components::mini_now_playing::MiniNowPlaying;
use crate::components::seek_bar::SeekBar;
use crate::components::settings_panel::SettingsEntity;
use crate::components::transport::Transport;
use crate::components::volume::VolumeControl;
use crate::entities::{LibraryEntity, PlaybackEntity, PlaybackEvent};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{MEDIUM_MIN, PanelTab, ShellEntity};
use crate::theme;

pub struct BottomBar {
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    playback: Entity<PlaybackEntity>,
    settings: Entity<SettingsEntity>,
    mini: Entity<MiniNowPlaying>,
    /// 单行布局在 760–860 这段用的小尺寸副本。
    mini_compact: Entity<MiniNowPlaying>,
    /// 精简底栏使用小尺寸信息区，收藏操作仅保留在「更多」菜单中。
    mini_plain: Entity<MiniNowPlaying>,
    transport: Entity<Transport>,
    seek: Entity<SeekBar>,
    volume: Entity<VolumeControl>,
    _subs: Vec<Subscription>,
}

impl BottomBar {
    pub fn new(
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        playback: Entity<PlaybackEntity>,
        settings: Entity<SettingsEntity>,
        mini: Entity<MiniNowPlaying>,
        mini_compact: Entity<MiniNowPlaying>,
        mini_plain: Entity<MiniNowPlaying>,
        transport: Entity<Transport>,
        seek: Entity<SeekBar>,
        volume: Entity<VolumeControl>,
        cx: &mut Context<Self>,
    ) -> Self {
        // 模式按钮、播放模式与队列状态都由 `change_subscriptions` 里的目录、队列、浏览
        // 子实体通知；曲库自身不再 `notify`，无需再观察它。
        let shell_sub = cx.observe(&shell, |_, _, cx| cx.notify());
        // 设备变化、换曲与缓冲状态变化时刷新底栏（驱动 LIVE 与缓冲状态徽章），仍避开 10Hz 进度通知。
        let device_sub = cx.subscribe(&playback, |_, _, event: &PlaybackEvent, cx| {
            if matches!(
                event,
                PlaybackEvent::DevicesChanged
                    | PlaybackEvent::TrackChanged
                    | PlaybackEvent::Restored
                    | PlaybackEvent::BufferingChanged
            ) {
                cx.notify();
            }
        });
        // 收藏与关注走独立信号，避免扫描或队列通知牵连底栏。
        let user_sub = library
            .read(cx)
            .user_data()
            .map(|signal| cx.subscribe(&signal, |_, _, _, cx| cx.notify()));
        let mut subs = vec![shell_sub, device_sub];
        subs.extend(user_sub);
        subs.extend(LibraryEntity::change_subscriptions(&library, cx));

        Self {
            shell,
            library,
            playback,
            settings,
            mini,
            mini_compact,
            mini_plain,
            transport,
            seek,
            volume,
            _subs: subs,
        }
    }
}

/// 设备菜单里的选中标记。竖条而非勾号，见 [`crate::common::mark`]。
fn mark_if(selected: bool, text: &str) -> PopupMenuItem {
    crate::common::menu::long_item_marked(text.to_owned(), selected)
}

/// 设备菜单。列表在展开这一刻才读。插拔随时会改它，预造一份只会显示过期数据。
fn device_menu(
    mut menu: PopupMenu,
    playback: &Entity<PlaybackEntity>,
    settings: &Entity<SettingsEntity>,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    playback.read(cx).refresh_devices();
    let devices = playback.read(cx).device_list().to_vec();
    let current = playback.read(cx).current_device().map(str::to_owned);

    {
        let playback = playback.clone();
        let settings = settings.clone();
        menu = menu.item(
            mark_if(current.is_none(), "跟随系统默认").on_click(move |_, _, cx| {
                playback.update(cx, |playback, cx| playback.set_device(None, cx));
                settings.update(cx, |settings, cx| settings.set_preferred_device(None, cx));
            }),
        );
    }

    if !devices.is_empty() {
        menu = menu.item(PopupMenuItem::separator());
    }

    for device in devices {
        // 跟随系统默认时勾选默认设备；显式指定设备时仅勾选指定项。
        let selected = match &current {
            Some(id) => *id == device.id,
            None => device.is_default,
        };
        let playback = playback.clone();
        let settings = settings.clone();
        let id = device.id.clone();
        menu = menu.item(mark_if(selected, &device.name).on_click(move |_, _, cx| {
            let chosen = id.clone();
            playback.update(cx, |playback, cx| {
                playback.set_device(Some(chosen.clone()), cx);
            });
            settings.update(cx, |settings, cx| {
                settings.set_preferred_device(Some(chosen), cx);
            });
        }));
    }

    menu
}

impl Render for BottomBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (compact, width, lyrics_open, panel) = {
            let shell = self.shell.read(cx);
            (
                shell.compact_bottom_bar(),
                shell.width(),
                shell.shows_lyrics(),
                shell.right_panel(),
            )
        };
        let (shuffle, smart_mix, repeat, count, remote_queue) = {
            let library = self.library.read(cx);
            (
                library.is_shuffle(),
                library.is_smart_mix(),
                library.repeat_state(),
                library.len(),
                library.is_remote_queue_active(),
            )
        };
        let (live, buffering, buffered_ratio, has_current, is_remote) = {
            let playback = self.playback.read(cx);
            let current = playback.current();
            (
                playback.is_live(),
                playback.is_buffering(),
                playback.buffered_ratio(),
                current.is_some(),
                current.is_some_and(capstan_core::Track::is_remote) || remote_queue,
            )
        };

        let shittim = theme::is_textured();
        let bar = div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(theme::BOTTOM_BAR_H))
            .bg(if shittim {
                theme::topbar_bg()
            } else if theme::is_plain() {
                theme::sidebar_bg()
            } else {
                theme::chrome()
            })
            .when(theme::is_industrial(), |bar| {
                // 用绝对定位的细线，不用 `border_t_1`，因为边框占掉的是 64px 高度里的 1px，
                // 底栏内容（进度条、封面、播控）会整体下移，和另外两套风格对不齐。
                bar.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(theme::RULE_W))
                        .bg(theme::border()),
                )
            });

        let enabled = count > 0 || has_current;
        let now_playing_open = panel == Some(PanelTab::NowPlaying);
        let queue_open = panel == Some(PanelTab::Queue);
        let show_smart_mix = width >= 960.0;
        let modes = ModeState {
            shuffle,
            smart_mix,
            repeat,
            enabled,
            remote: is_remote,
        };

        // 视图类操作包括歌词、队列、正在播放、设备。单行与两行布局都摆在右端。
        let actions = |window: &mut Window, cx: &mut App| {
            let lyrics = crate::common::button::IconButton::new("bar-lyrics", Glyph::Lyrics)
                .label(if lyrics_open {
                    "关闭歌词"
                } else {
                    "歌词"
                })
                .box_size(28.)
                .glyph_size(15.)
                .active(lyrics_open)
                .enabled(enabled)
                .on_click({
                    let shell = self.shell.clone();
                    move |_, _, cx| {
                        shell.update(cx, ShellEntity::toggle_lyrics);
                    }
                })
                .hover_progress(window, cx)
                .render();

            let queue = queue_button(self.shell.clone(), enabled, queue_open, window, cx);

            let now_playing =
                crate::common::button::IconButton::new("bar-now-playing", Glyph::PanelRight)
                    .label(if enabled {
                        "正在播放视图"
                    } else {
                        "先导入音乐才能查看"
                    })
                    .box_size(28.)
                    .glyph_size(15.)
                    .active(now_playing_open)
                    .enabled(enabled)
                    .on_click({
                        let shell = self.shell.clone();
                        move |_, _, cx| {
                            shell.update(cx, |shell, cx| {
                                shell.toggle_panel(PanelTab::NowPlaying, cx);
                            });
                        }
                    })
                    .hover_progress(window, cx)
                    .render();

            let devices = crate::common::menu::dropdown(
                crate::common::button::IconButton::new("bar-devices", Glyph::Devices)
                    .label("播放设备")
                    .box_size(28.)
                    .glyph_size(15.)
                    .hover_progress(window, cx)
                    .render(),
                Anchor::TopRight,
                {
                    let playback = self.playback.clone();
                    let settings = self.settings.clone();
                    move |menu, _window, cx| device_menu(menu, &playback, &settings, cx)
                },
            );

            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(4.))
                .children(status_badges(buffering, buffered_ratio, live))
                .child(lyrics)
                .child(queue)
                .child(now_playing)
                .child(devices)
                .into_any_element()
        };

        let top_seek = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .child(self.seek.clone());

        if compact {
            // 精简版左侧放曲目身份（点一下进歌词页），中间三个播控，右侧音量、队列与「更多」。
            // 左右两侧都是等宽的弹性区，播控因此严格居中；低频开关仍在「更多」里。
            let right = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(theme::GAP_XS))
                // 精简布局同样要显示缓冲进度与 LIVE，否则窄窗下看不出播放状态。
                .children(status_badges(buffering, buffered_ratio, live))
                .child(self.volume.clone())
                .child(queue_button(
                    self.shell.clone(),
                    enabled,
                    queue_open,
                    window,
                    cx,
                ))
                .child(more_button(
                    self.playback.clone(),
                    self.library.clone(),
                    self.settings.clone(),
                    window,
                    cx,
                ));

            // 歌词页上方已经有歌名与歌手，这里只撤掉信息，播控仍然居中。
            let row = div()
                .flex_1()
                .w_full()
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .px(px(theme::GAP_LG))
                .pt(px(2.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .when(!lyrics_open, |slot| slot.child(self.mini_plain.clone())),
                )
                .child(div().flex_none().child(self.transport.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_end()
                        .child(right),
                );

            return div()
                .relative()
                .flex_none()
                .w_full()
                .h(px(theme::BOTTOM_BAR_H))
                .child(bar.flex().flex_col().child(row))
                .child(top_seek)
                .into_any_element();
        }

        let center_transport =
            center_transport_group(self.transport.clone(), &self.library, modes, show_smart_mix);

        // 歌词页已显示歌名，底栏无需重复；其余布局按宽度显示完整版或紧凑版信息。
        let mini: Option<AnyElement> = if lyrics_open {
            None
        } else if width >= MEDIUM_MIN {
            Some(self.mini.clone().into_any_element())
        } else {
            Some(self.mini_compact.clone().into_any_element())
        };

        div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(theme::BOTTOM_BAR_H))
            .child(
                bar.flex().flex_col().child(
                    div()
                        .flex_1()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_MD))
                        .px(px(theme::GAP_XL))
                        .pt(px(2.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .children(mini),
                        )
                        .child(div().flex_none().child(center_transport))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap(px(theme::GAP_SM))
                                .child(actions(window, cx))
                                .child(self.volume.clone()),
                        ),
                ),
            )
            .child(top_seek)
            .into_any_element()
    }
}

fn transport_mode_button(
    id: &'static str,
    glyph: Glyph,
    label: &'static str,
    enabled: bool,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    // 开启态用 trace 而不是 accent。终末地浅色下 accent 是纯信号黄，压在近白底栏上看不清；
    // trace 在浅色取墨、深色取黄，另外两套主题与 accent 同色。
    let active_color = theme::trace();
    let mut button = div()
        .id(id)
        .relative()
        .flex_none()
        .size(px(30.))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .text_color(if active {
            active_color
        } else {
            theme::text_muted()
        })
        .child(icon_inherit(glyph, 16.));
    if active {
        // 开启态只让图标吃状态色，底部一点小圆灯提醒这是个开关，不再铺整块彩底。
        button = button.child(
            div()
                .absolute()
                .bottom(px(3.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .size(px(3.))
                        .rounded(px(theme::radius_pill()))
                        .bg(active_color),
                ),
        );
    }
    if enabled {
        button = button
            .cursor_pointer()
            .hover(move |style| {
                style.bg(theme::hover()).text_color(if active {
                    active_color
                } else {
                    theme::text()
                })
            })
            .active(|style| style.top(px(1.)).opacity(0.82))
            .tab_index(crate::common::button::TAB_STOP)
            .focus_visible(theme::focus_ring)
            .role(Role::Button)
            .on_click(on_click);
    } else {
        button = button.opacity(0.35).cursor_default();
    }
    button
        .aria_label(label)
        .tooltip(crate::common::tooltip::builder(label))
        .into_any_element()
}

/// 缓冲进度与 LIVE 徽标。完整布局与精简布局共用，窄窗下也必须能看出正在缓冲
/// 还是直播。两者都不显示时返回 `None`，避免空元素在 flex 间距里占位。
fn status_badges(buffering: bool, buffered_ratio: Option<f32>, live: bool) -> Option<AnyElement> {
    if !buffering && !live {
        return None;
    }
    let label = match buffered_ratio.map(|ratio| (ratio.clamp(0.0, 1.0) * 100.0).round() as u32) {
        Some(pct) if pct > 0 => format!("缓冲 {pct}%"),
        _ => "缓冲中".to_owned(),
    };
    Some(
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .when(buffering, |row| {
                row.child(
                    div()
                        .flex_none()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(theme::radius_sm()))
                        .bg(theme::elevated())
                        .border_1()
                        .border_color(theme::border())
                        .text_color(theme::text_muted())
                        .text_size(px(theme::FONT_CAPTION - 1.0))
                        .child(label),
                )
            })
            .when(live, |row| {
                row.child(
                    div()
                        .flex_none()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(theme::radius_sm()))
                        .bg(theme::accent())
                        .text_color(theme::text_on_accent())
                        .text_size(px(theme::FONT_CAPTION - 1.0))
                        .font_weight(theme::WEIGHT_BUTTON)
                        .child("LIVE"),
                )
            })
            .into_any_element(),
    )
}

/// 底栏模式键的当前状态。
#[derive(Clone, Copy)]
struct ModeState {
    shuffle: bool,
    smart_mix: bool,
    repeat: crate::entities::RepeatState,
    enabled: bool,
    remote: bool,
}

fn shuffle_button(library: &Entity<LibraryEntity>, enabled: bool, active: bool) -> AnyElement {
    transport_mode_button(
        "bar-shuffle",
        Glyph::Shuffle,
        if active {
            "随机播放：开"
        } else {
            "随机播放：关"
        },
        enabled,
        active,
        {
            let library = library.clone();
            move |_, _, cx| library.update(cx, LibraryEntity::toggle_shuffle)
        },
    )
}

fn repeat_button(
    library: &Entity<LibraryEntity>,
    enabled: bool,
    repeat: crate::entities::RepeatState,
) -> AnyElement {
    let active = repeat != crate::entities::RepeatState::Off;
    transport_mode_button(
        "bar-repeat",
        if repeat == crate::entities::RepeatState::One {
            Glyph::RepeatOne
        } else {
            Glyph::RepeatAll
        },
        if active {
            repeat.label()
        } else {
            "循环：关"
        },
        enabled,
        active,
        {
            let library = library.clone();
            move |_, _, cx| library.update(cx, LibraryEntity::cycle_repeat)
        },
    )
}

fn smart_mix_button(
    library: &Entity<LibraryEntity>,
    enabled: bool,
    active: bool,
    remote: bool,
) -> AnyElement {
    let tip = if remote {
        "Auto-Mix 暂不支持流媒体或插件曲目"
    } else if active {
        "智能混排：开（按 BPM、调性与能量主动编排队列）"
    } else {
        "智能混排：关（按 BPM、调性与能量主动编排队列）"
    };
    transport_mode_button("bar-smart-mix", Glyph::SmartMix, tip, enabled, active, {
        let library = library.clone();
        move |_, _, cx| library.update(cx, LibraryEntity::toggle_smart_mix)
    })
}

/// 单行布局的居中播控组，模式键分列播控两侧，整组左右对称，播放键落在正中。
fn center_transport_group(
    transport: Entity<Transport>,
    library: &Entity<LibraryEntity>,
    modes: ModeState,
    show_smart_mix: bool,
) -> AnyElement {
    let ModeState {
        shuffle,
        smart_mix,
        repeat,
        enabled,
        remote,
    } = modes;

    let smart_btn = show_smart_mix
        .then(|| smart_mix_button(library, enabled && !remote, smart_mix && !remote, remote));

    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(theme::GAP_MD))
        .children(smart_btn)
        .child(shuffle_button(library, enabled, shuffle))
        .child(transport)
        .child(repeat_button(library, enabled, repeat))
        .into_any_element()
}

fn queue_button(
    shell: Entity<ShellEntity>,
    enabled: bool,
    active: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    crate::common::button::IconButton::new("bar-queue", Glyph::Queue)
        .label(if enabled {
            "播放队列"
        } else {
            "先导入音乐才能查看队列"
        })
        .box_size(28.)
        .glyph_size(15.)
        .active(active)
        .enabled(enabled)
        .on_click(move |_, _, cx| {
            shell.update(cx, |shell, cx| shell.toggle_panel(PanelTab::Queue, cx));
        })
        .hover_progress(window, cx)
        .render()
        .into_any_element()
}

/// 精简底栏的「更多」入口。低频控件全部收进这个菜单，栏面上只留最高频的五个键。
fn more_button(
    playback: Entity<PlaybackEntity>,
    library: Entity<LibraryEntity>,
    settings: Entity<SettingsEntity>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let trigger = crate::common::button::IconButton::new("bar-more", Glyph::More)
        .label("更多")
        .box_size(28.)
        .glyph_size(15.)
        .hover_progress(window, cx)
        .render();

    // `BottomRight` 让面板整个落在按钮上方；用 `TopRight` 会盖住按钮，
    // 光标恰好停在最下面一项上，子菜单一展开就被误触。
    crate::common::menu::dropdown(trigger, Anchor::BottomRight, move |menu, window, cx| {
        more_menu(menu, window, &playback, &library, &settings, cx)
    })
}

/// 「更多」面板包含随机、循环、智能混排、收藏、音量与输出设备。
/// 音量不拆成几个档位，直接把底栏那份滑杆搬进来，手感与宽屏一致。
fn more_menu(
    menu: PopupMenu,
    window: &mut Window,
    playback: &Entity<PlaybackEntity>,
    library: &Entity<LibraryEntity>,
    settings: &Entity<SettingsEntity>,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let (shuffle, smart_mix, repeat, remote_queue) = {
        let library = library.read(cx);
        (
            library.is_shuffle(),
            library.is_smart_mix(),
            library.repeat_state(),
            library.is_remote_queue_active(),
        )
    };
    let (current, is_remote) = {
        let playback = playback.read(cx);
        let cur = playback.current();
        (
            cur.map(|t| t.id),
            cur.is_some_and(capstan_core::Track::is_remote) || remote_queue,
        )
    };
    let liked = current.is_some_and(|id| library.read(cx).is_liked(cx, id));
    let repeat_active = repeat != crate::entities::RepeatState::Off;

    // 勾选图标在本项目的图标主题里没有对应资源，状态直接写进文字，读起来更快。
    let menu = menu
        .min_w(px(240.))
        .item(
            PopupMenuItem::new(if shuffle {
                "随机播放：开"
            } else {
                "随机播放：关"
            })
            .on_click({
                let library = library.clone();
                move |_, _, cx| library.update(cx, LibraryEntity::toggle_shuffle)
            }),
        )
        .item(
            PopupMenuItem::new(if repeat_active {
                repeat.label()
            } else {
                "循环：关"
            })
            .on_click({
                let library = library.clone();
                move |_, _, cx| library.update(cx, LibraryEntity::cycle_repeat)
            }),
        )
        .item(
            PopupMenuItem::new(if is_remote {
                "Auto-Mix：插件曲目不可用"
            } else if smart_mix {
                "智能混排：开"
            } else {
                "智能混排：关"
            })
            .disabled(is_remote)
            .on_click({
                let library = library.clone();
                move |_, _, cx| library.update(cx, LibraryEntity::toggle_smart_mix)
            }),
        )
        .item(
            PopupMenuItem::new(if liked { "取消收藏" } else { "收藏" })
                .disabled(current.is_none())
                .on_click({
                    let library = library.clone();
                    move |_, _, cx| {
                        if let Some(id) = current {
                            library.update(cx, |library, cx| library.toggle_like(id, cx));
                        }
                    }
                }),
        )
        .item(PopupMenuItem::separator());

    // 输出设备复用设备菜单，插拔后列表随之更新。
    let devices = PopupMenu::build(window, cx, |menu, _window, cx| {
        device_menu(menu, playback, settings, cx)
    });
    menu.item(PopupMenuItem::submenu("播放设备", devices))
}
