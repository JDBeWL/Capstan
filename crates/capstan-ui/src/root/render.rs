//! 根视图的 `Render` 实现与元素树装配。
//! `read(cx)` 集中在 [`Frame::read`] 一次做完，其余函数只读取那份快照。

use std::time::Duration;

use crate::actions::*;
use crate::common::toast::ToastEntity;
use crate::components::VolumeControl;
use crate::entities::LibraryEntity;
use crate::icon::{Glyph, icon};
use crate::platform::*;
use crate::shell::{NavSection, PanelTab, ShellEntity, SidebarState};
use crate::theme;

use super::RootView;
use super::actions::control_has_focus;
use super::nav::toggle_settings;

// 步进量的权威在 `shortcuts.rs`，设置页的键位表显示的是同一批数字。
const SEEK_STEP: Duration = Duration::from_secs(crate::shortcuts::SEEK_SECONDS);
const SEEK_STEP_LONG: Duration = Duration::from_secs(crate::shortcuts::SEEK_LONG_SECONDS);
const VOLUME_STEP: f32 = crate::shortcuts::VOLUME_STEP;
const DROP_FADE: Duration = Duration::from_millis(120);

// 元素 id 与键位上下文是命中测试与键位绑定的键，写错不会报错。
/// 键位上下文名。权威在 `shortcuts.rs`，`capstan-app` 的 `keymap.rs` 读的是同一个常量。
const KEY_CONTEXT: &str = crate::shortcuts::CONTEXT;
/// 拖拽导入遮罩。
const DROP_HINT_ID: &str = "drop-hint";
/// 遮罩淡入动画的 id。与 [`DROP_HINT_ID`] 属两套 id 空间，字符串相同只是巧合。
const DROP_HINT_ANIM: &str = "drop-hint";

/// 一帧渲染要从各实体读出的快照。
struct Frame {
    /// 右面板当前页签；`None` = 整块收起。
    right_panel: Option<PanelTab>,
    /// 右面板是否以浮层盖在主区上。浮层不占同级列，改由 [`RootView::overlays`] 画。
    panel_overlay: bool,
    narrow: bool,
    /// 歌词遮罩是否正盖在主区上。
    lyrics_open: bool,
    lyrics_right_inset: f32,
    sidebar: SidebarState,
    nav: NavSection,
    /// 底部提示条距窗口底的距离，按当前底栏高度算（窄窗口下底栏是两行、更高）。
    toast_bottom: f32,
    /// 底栏高度。浮层右面板要停在底栏上沿。
    bottom_bar_h: f32,
    toast: Entity<ToastEntity>,
}

impl Frame {
    fn read(view: &RootView, cx: &App) -> Self {
        let shell = view.shell.read(cx);
        let right_panel = shell.right_panel();
        let panel_overlay = shell.right_panel_overlays();
        let narrow = shell.breakpoint().right_panel_overlays();
        let lyrics_open = shell.shows_lyrics();
        let lyrics_right_inset = shell.lyrics_right_inset();
        let sidebar = shell.sidebar();
        let nav = shell.nav_section();
        let bottom_bar_h = theme::BOTTOM_BAR_H;
        let toast_bottom = bottom_bar_h + theme::GAP_LG;

        Self {
            right_panel,
            panel_overlay,
            narrow,
            lyrics_open,
            lyrics_right_inset,
            sidebar,
            nav,
            toast_bottom,
            bottom_bar_h,
            toast: view.toast.clone(),
        }
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 插件图标缓存在渲染线程里淘汰或覆盖时无法直接归还图集，攒到这里统一释放。
        for image in crate::components::source_switcher::drain_plugin_icon_evictions() {
            cx.drop_image(image, None);
        }
        // 封面按真实缩放因子取档，100% 缩放下不再按 1.5 倍预留，位图与显存都小一档。
        // 只写缓存里的一个 Cell，不触发重绘，子视图随后读到的是本帧的值。
        let scale = window.scale_factor();
        self.covers.read(cx).set_scale(scale);
        // 任务栏头部与 tooltip 的名字由窗口标题决定；这里一并把无障碍标题跟上。
        let title = self.taskbar_title(cx);
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
        let frame = Frame::read(self, cx);

        div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &TogglePlay, window, cx| {
                // gpui 内建会把 Enter 或 Space 转成聚焦控件的 click，这里再放一次就是一次按键干两件事。
                if control_has_focus(window, cx) {
                    return;
                }
                this.toggle_play(cx);
            }))
            .on_action(cx.listener(|_this, _: &FocusNextControl, window, cx| {
                window.focus_next(cx);
            }))
            .on_action(cx.listener(|_this, _: &FocusPrevControl, window, cx| {
                window.focus_prev(cx);
            }))
            .on_action(cx.listener(|this, _: &NextTrack, _window, cx| {
                let step = this.library.update(cx, |library, _| library.step_next());
                this.apply_step(step, cx);
            }))
            .on_action(cx.listener(|this, _: &PrevTrack, _window, cx| {
                let step = this.library.update(cx, |library, _| library.step_prev());
                this.apply_step(step, cx);
            }))
            .on_action(cx.listener(|this, _: &SeekForward, _window, cx| {
                this.nudge_seek(SEEK_STEP.as_millis() as i64, cx);
            }))
            .on_action(cx.listener(|this, _: &SeekBackward, _window, cx| {
                this.nudge_seek(-(SEEK_STEP.as_millis() as i64), cx);
            }))
            .on_action(cx.listener(|this, _: &SeekForwardLong, _window, cx| {
                this.nudge_seek(SEEK_STEP_LONG.as_millis() as i64, cx);
            }))
            .on_action(cx.listener(|this, _: &SeekBackwardLong, _window, cx| {
                this.nudge_seek(-(SEEK_STEP_LONG.as_millis() as i64), cx);
            }))
            .on_action(cx.listener(|this, _: &VolumeUp, _window, cx| {
                this.volume
                    .update(cx, |volume, cx| volume.nudge(VOLUME_STEP, cx));
            }))
            .on_action(cx.listener(|this, _: &VolumeDown, _window, cx| {
                this.volume
                    .update(cx, |volume, cx| volume.nudge(-VOLUME_STEP, cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleMute, _window, cx| {
                this.volume.update(cx, VolumeControl::toggle_mute);
            }))
            .on_action(cx.listener(|this, _: &CyclePlayMode, _window, cx| {
                this.library.update(cx, LibraryEntity::cycle_mode);
            }))
            .on_action(cx.listener(|this, _: &SelectNext, _window, cx| {
                this.library.update(cx, LibraryEntity::focus_next);
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, _window, cx| {
                this.library.update(cx, LibraryEntity::focus_prev);
            }))
            .on_action(cx.listener(|this, _: &FocusFirst, _window, cx| {
                this.library.update(cx, LibraryEntity::focus_first);
            }))
            .on_action(cx.listener(|this, _: &FocusLast, _window, cx| {
                this.library.update(cx, LibraryEntity::focus_last);
            }))
            .on_action(cx.listener(|this, _: &PlayFocused, window, cx| {
                if control_has_focus(window, cx) {
                    return;
                }
                // play_focused 只发 Play 事件，装载由 on_play 订阅完成。
                this.library.update(cx, |library, cx| {
                    let _ = library.play_focused(cx);
                });
            }))
            .on_action(cx.listener(|this, _: &RemoveFocused, _window, cx| {
                this.remove_focused(cx);
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                // 极窄窗口下顶栏隐藏居中搜索胶囊，先切到搜索页再聚焦内联输入框。
                if !crate::components::top_bar::top_bar_shows_search(this.shell.read(cx).width())
                    && this.shell.read(cx).nav_section() != NavSection::Search
                {
                    this.library.update(cx, LibraryEntity::clear_query);
                    this.enter_search_page(cx);
                }
                this.search
                    .update(cx, |search, cx| search.focus(window, cx));
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.escape(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSettings, _window, cx| {
                let (shell, library) = (this.shell.clone(), this.library.clone());
                toggle_settings(&shell, &library, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleLyrics, _window, cx| {
                this.toggle_lyrics(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleShuffle, _window, cx| {
                this.library.update(cx, LibraryEntity::toggle_shuffle);
            }))
            // 按载荷类型筛。列表内拖拽排序也会置起 `active_drag`，
            // 用 `has_active_drag()` 判就会在重排曲目顺序时弹出导入遮罩。
            .on_drag_move::<ExternalPaths>(cx.listener(
                |this, _: &DragMoveEvent<ExternalPaths>, _window, cx| {
                    if !this.drop_active {
                        this.drop_active = true;
                        cx.notify();
                    }
                },
            ))
            .on_file_drop_exit(cx.listener(|this, _event: &FileDropEvent, _window, cx| {
                if this.drop_active {
                    this.drop_active = false;
                    cx.notify();
                }
            }))
            // Submit 之前不一定出现 Exited，此处自行清除标志位，否则提示会一直悬挂。
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.drop_active = false;
                let paths = paths.paths().to_vec();
                this.library
                    .update(cx, |library, cx| library.import(paths, cx));
                cx.notify();
            }))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::sidebar_bg())
            .font(theme::ui_font())
            .text_color(theme::text())
            // 顶栏不能按视图缓存。gpui 复用上一帧子树时会拷回 hitbox 与 dispatch 子树，
            // 但不拷 `window_control_hitboxes`；拖拽区与最小化、最大化、关闭按钮依赖它，
            // 命中缓存后 `WM_NCHITTEST` 落回 HTCLIENT，窗口无法拖动。
            .child(self.top_bar.clone())
            .child(self.main_content(&frame, cx))
            // 歌词层排在底栏之前，盖住顶栏与侧栏，同时让底栏上沿探出的进度条滑柄不被削平。
            .children(self.lyrics_layers(&frame, window, cx))
            // 底栏不含窗口控制区，缓存安全；尺寸固定，内容只在自身通知时变化。
            .child(
                self.bottom_bar.clone().cached(
                    StyleRefinement::default()
                        .w_full()
                        .h(px(frame.bottom_bar_h)),
                ),
            )
            // 浮层排在最后，后画的在上面。
            .children(self.overlays(&frame, cx))
    }
}

/// 主区低频视图的缓存嵌入。缓存只在视图自身 notify 或 bounds 与文本样式变化时失效，
/// 进度泵的通知沿 `SeekBar` → `BottomBar` → `RootView` 祖先链标脏，不会波及兄弟子树。
/// 尺寸以百分比交给父级 flex 解析，写死像素会与 1px 分区线错开，且窗口缩放即失效。
fn cached_fill<T: Render>(view: Entity<T>) -> AnyElement {
    view.cached(StyleRefinement::default().w_full().h_full())
        .into_any_element()
}

impl RootView {
    /// 顶栏之下、底栏之上的主区，侧栏 + 主画布 +（可选）右面板。
    /// 默认主题采用一体化外壳 + 内嵌圆角画布；工业与贴图主题保持通铺与 1px 细线分区。
    fn main_content(&self, frame: &Frame, cx: &mut Context<Self>) -> impl IntoElement {
        let plain = theme::is_plain();
        let has_docked_panel = frame.right_panel.is_some() && !frame.panel_overlay;
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .when(frame.sidebar != SidebarState::Hidden, |row| {
                row.child(
                    self.sidebar.clone().cached(
                        StyleRefinement::default()
                            .w(px(frame.sidebar.width()))
                            .h_full(),
                    ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .when(plain, |area| {
                        area.pr(px(theme::GUTTER))
                            .pb(px(theme::GUTTER))
                            .when(frame.sidebar == SidebarState::Hidden, |a| {
                                a.pl(px(theme::GUTTER))
                            })
                            .when(has_docked_panel, |a| a.gap(px(theme::GUTTER)))
                    })
                    .child(self.center_card(frame, cx))
                    .when_some(
                        frame.right_panel.filter(|_| !frame.panel_overlay),
                        |main, tab| main.child(self.right_panel(tab)),
                    ),
            )
    }

    /// 中间主画布，页面背景 + 三色条 + 当前区段内容；默认主题以圆角卡片内嵌在统一外壳内。
    fn center_card(&self, frame: &Frame, cx: &mut Context<Self>) -> impl IntoElement {
        let plain = theme::is_plain();
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(theme::bg())
            .when(plain, |card| {
                card.rounded(px(theme::radius_md()))
                    .border_1()
                    .border_color(theme::sidebar_edge())
                    .overflow_hidden()
            })
            .relative()
            // 排在最前面所以画在最底层，内容叠上去。
            .child(crate::common::ornament::page_backdrop())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(if frame.lyrics_open {
                        div().into_any_element()
                    } else {
                        self.nav_content(frame, cx).into_any_element()
                    }),
            )
            // 屏幕开始的三色条。绝对定位，不占页头留白。
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .child(crate::common::ornament::tri_strip_sweep()),
            )
            .when(plain, |card| {
                card.child(crate::common::ornament::rounded_corners_mask(
                    theme::radius_md(),
                    theme::RULE_W,
                    theme::sidebar_bg(),
                ))
            })
    }

    /// 歌词全屏遮罩，覆盖顶栏与侧栏区域，底边停在底栏上沿，右缘避让停靠中的右面板。
    fn lyrics_overlay(&self, frame: &Frame, right_inset: f32, cx: &App) -> AnyElement {
        // 歌词屏与当前句是两棵互不包含的子树。逐字节拍只通知当前句，它不在歌词屏的
        // 祖先链上，故歌词屏的缓存不受影响；若把当前句并入歌词屏，gpui 重绘一个视图
        // 会连带整棵子树重排，拆分的收益即消失。行悬停由 `group_hover` 驱动，不会漏高亮。
        let layer = StyleRefinement::default()
            .absolute()
            .top_0()
            .left_0()
            .size_full();
        let closing = self.lyrics_closing && !frame.lyrics_open;
        // 退场期间整块重绘、不挂当前句，外层透明度只在每帧绘制时生效，缓存子树
        // （逐字层还走 canvas）会沿用旧画面，表现为整屏淡出而当前句留在最上层。
        // 当前句由歌词屏静态画回列内，见 `lyrics_body`。
        let lyrics = if closing {
            self.lyrics.clone().into_any_element()
        } else {
            self.lyrics.clone().cached(layer.clone()).into_any_element()
        };
        let mut overlay = div()
            .absolute()
            .top_0()
            .left_0()
            .right(px(right_inset))
            .bottom(px(frame.bottom_bar_h))
            .child(lyrics);
        if !closing {
            overlay = overlay.child(self.lyrics.read(cx).active_row().clone().cached(layer));
        }
        if closing {
            overlay
                .with_animation(
                    SharedString::from(format!("lyrics-out-{}", self.lyrics_close_seq)),
                    Animation::new(Duration::from_millis(theme::MOTION_OVERLAY_OUT_MS))
                        .with_easing(theme::ease_std()),
                    |el, delta| el.opacity(1.0 - delta),
                )
                .into_any_element()
        } else {
            overlay.into_any_element()
        }
    }

    /// 主区内容按当前区段分派。首页按块错开入场，其余页面采用一次换页入场。
    fn nav_content(&self, frame: &Frame, cx: &mut Context<Self>) -> AnyElement {
        let content = match frame.nav {
            NavSection::Home => div()
                .flex_1()
                .min_h_0()
                .child(cached_fill(self.home.clone()))
                .into_any_element(),
            NavSection::Search => {
                // 本地来源下有曲目命中时整页交给 TrackList，其余模式（流媒体来源、全部来源或探索页）由 SearchPage 自带滚动容器呈现。
                if self.search_page.read(cx).prefers_local_track_list(cx) {
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(cached_fill(self.track_list.clone()))
                        .into_any_element()
                } else {
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(cached_fill(self.search_page.clone()))
                        .into_any_element()
                }
            }
            NavSection::Tracks => div()
                .flex_1()
                .min_h_0()
                .child(cached_fill(self.track_list.clone()))
                .into_any_element(),
            NavSection::Albums | NavSection::Artists => div()
                .flex_1()
                .min_h_0()
                .child(cached_fill(self.album_grid.clone()))
                .into_any_element(),
            NavSection::Library => div()
                .flex_1()
                .min_h_0()
                .child(cached_fill(self.library_hub.clone()))
                .into_any_element(),
            NavSection::Settings => div()
                .flex_1()
                .min_h_0()
                .child(cached_fill(self.settings_panel.clone()))
                .into_any_element(),
            NavSection::PluginPage => div()
                .flex_1()
                .min_h_0()
                .child(cached_fill(self.plugin_page.clone()))
                .into_any_element(),
            NavSection::PluginDetail => div()
                .flex_1()
                .min_h_0()
                .child(cached_fill(self.plugin_detail.clone()))
                .into_any_element(),
        };

        if frame.nav == NavSection::Home {
            return content;
        }
        // 作用域、插件页、合集详情与设置内插件子页都进 key，切换子页时获得独立入场动画。
        let scope = self.library.read(cx).scope().clone();
        let extra_key = {
            let shell = self.shell.read(cx);
            match frame.nav {
                NavSection::PluginPage => shell
                    .plugin_page()
                    .map_or_default(|p| format!("{}-{}", p.plugin_id, p.page_id)),
                NavSection::PluginDetail => shell
                    .plugin_detail()
                    .map_or_default(|d| format!("{}-{}", d.plugin_id, d.node_id)),
                NavSection::Settings => shell
                    .settings_plugin_target()
                    .unwrap_or("overview")
                    .to_owned(),
                _ => String::new(),
            }
        };
        crate::common::anim::page_enter(
            SharedString::from(format!("page-{:?}-{scope:?}-{extra_key}", frame.nav)),
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .flex()
                .flex_col()
                .child(content),
        )
        .into_any_element()
    }

    /// 右侧面板那张卡片，按列停靠时用。
    fn right_panel(&self, tab: PanelTab) -> AnyElement {
        let plain = theme::is_plain();
        let panel = match tab {
            PanelTab::NowPlaying => cached_fill(self.now_playing.clone()),
            PanelTab::Queue => cached_fill(self.queue_panel.clone()),
        };
        // id 带页签名。切页签会重播，只改内容不重播。
        let id = SharedString::from(format!("panel-{}", panel_id(tab)));
        crate::common::anim::enter(
            id,
            0,
            theme::motion_panel_in_ms(),
            8.0,
            div()
                .relative()
                .flex_none()
                .h_full()
                .w(px(theme::RIGHT_PANEL_W))
                .when(plain, |card| {
                    card.rounded(px(theme::radius_md()))
                        .border_1()
                        .border_color(theme::sidebar_edge())
                        .overflow_hidden()
                })
                .when(!plain, |card| {
                    card.border_l_1().border_color(theme::border())
                })
                .bg(theme::bg())
                .child(panel)
                .when(plain, |card| {
                    card.child(crate::common::ornament::rounded_corners_mask(
                        theme::radius_md(),
                        theme::RULE_W,
                        theme::sidebar_bg(),
                    ))
                }),
        )
        .into_any_element()
    }

    /// 停靠面板收起时浮在右侧播放退出动画后退出。曲目区域已按「面板已移除」重排，
    /// 不能再让旧面板占着 flex 列，否则网格列数会先变宽、内容被挤一下。
    fn closing_docked_panel(&self, tab: PanelTab, frame: &Frame) -> AnyElement {
        let plain = theme::is_plain();
        let panel = match tab {
            PanelTab::NowPlaying => cached_fill(self.now_playing.clone()),
            PanelTab::Queue => cached_fill(self.queue_panel.clone()),
        };
        let inset = if plain { theme::GUTTER } else { 0.0 };
        div()
            .absolute()
            .top(px(theme::TOP_BAR_H))
            .bottom(px(frame.bottom_bar_h + inset))
            .right(px(inset))
            .w(px(theme::RIGHT_PANEL_W))
            .when(plain, |card| {
                card.rounded(px(theme::radius_md()))
                    .border_1()
                    .border_color(theme::sidebar_edge())
                    .overflow_hidden()
            })
            .when(!plain, |card| {
                card.border_l_1().border_color(theme::border())
            })
            .bg(theme::bg())
            // 退出动画期间不得再让点击穿透到已展开的内容上。
            .occlude()
            .child(panel)
            .when(plain, |card| {
                card.child(crate::common::ornament::rounded_corners_mask(
                    theme::radius_md(),
                    theme::RULE_W,
                    theme::sidebar_bg(),
                ))
            })
            .with_animation(
                SharedString::from(format!("panel-dock-out-{}", panel_id(tab))),
                Animation::new(Duration::from_millis(theme::motion_panel_out_ms()))
                    .with_easing(theme::ease_mech()),
                move |el, delta| el.opacity(1.0 - delta).right(px(inset - 24.0 * delta)),
            )
            .into_any_element()
    }

    /// 浮层面板贴右显示。较宽的歌词页保留面板外的歌词交互。
    fn right_panel_overlay(&self, tab: PanelTab, frame: &Frame, closing: bool) -> AnyElement {
        let panel = match tab {
            PanelTab::NowPlaying => cached_fill(self.now_playing.clone()),
            PanelTab::Queue => cached_fill(self.queue_panel.clone()),
        };
        let id = SharedString::from(format!("panel-overlay-{}", panel_id(tab)));
        let floating_over_lyrics = frame.lyrics_open && !frame.narrow;
        let inset = if floating_over_lyrics {
            theme::GUTTER
        } else {
            0.0
        };

        let backdrop = (!floating_over_lyrics).then(|| {
            let shell = self.shell.clone();
            let backdrop = div()
                .id("panel-overlay-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(theme::scrim())
                // 命中测试默认会包含下层元素；若不拦截，点击遮罩会同时命中底层卡片。
                .occlude()
                .on_click(move |_, _, cx| {
                    shell.update(cx, ShellEntity::close_panel);
                });

            if closing {
                backdrop
                    .with_animation(
                        "panel-overlay-backdrop-out",
                        Animation::new(Duration::from_millis(theme::MOTION_OVERLAY_OUT_MS))
                            .with_easing(theme::ease_std()),
                        |el, delta| el.opacity(1.0 - delta),
                    )
                    .into_any_element()
            } else {
                backdrop
                    .with_animation(
                        "panel-overlay-backdrop-in",
                        Animation::new(Duration::from_millis(200)).with_easing(theme::ease_std()),
                        Styled::opacity,
                    )
                    .into_any_element()
            }
        });

        let card = div()
            .id(id.clone())
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(theme::RIGHT_PANEL_W))
            .border_l_1()
            .border_color(theme::sidebar_edge())
            .bg(theme::bg())
            .when(floating_over_lyrics, |card| {
                card.occlude()
                    .border_1()
                    .overflow_hidden()
                    .when(theme::is_plain(), |el| el.rounded(px(theme::radius_md())))
            })
            .child(panel);

        let card: AnyElement = if closing {
            card.with_animation(
                SharedString::from(format!("panel-overlay-out-{}", panel_id(tab))),
                Animation::new(Duration::from_millis(theme::motion_panel_out_ms()))
                    .with_easing(theme::ease_mech()),
                |el, delta| el.opacity(1.0 - delta).right(px(-24.0 * delta)),
            )
            .into_any_element()
        } else {
            // 从右侧推入。右侧内缩量从 -24 回到 0，透明度同时亮起。
            card.with_animation(
                id,
                Animation::new(Duration::from_millis(theme::motion_page_ms()))
                    .with_easing(theme::ease_mech()),
                |el, delta| el.opacity(delta).right(px(-24.0 * (1.0 - delta))),
            )
            .into_any_element()
        };

        div()
            .absolute()
            .top(px(theme::TOP_BAR_H))
            .bottom(px(frame.bottom_bar_h + inset))
            .left_0()
            .right(px(inset))
            .children(backdrop)
            .child(card)
            .into_any_element()
    }

    /// 全屏歌词遮罩及顶部窗口控件，置于底栏之前，避免遮挡底栏进度条上探滑柄。
    fn lyrics_layers(&self, frame: &Frame, window: &Window, cx: &App) -> Vec<AnyElement> {
        if !(frame.lyrics_open || self.lyrics_closing) {
            return Vec::new();
        }
        let right_inset = frame.lyrics_right_inset;
        vec![
            self.lyrics_overlay(frame, right_inset, cx),
            // 歌词层盖住顶栏时单独挂载无缓存的拖拽条与右上角窗口控件，保持可拖动与三键可达。
            lyrics_window_chrome(window, right_inset),
        ]
    }

    /// 浮在整棵树与底栏之上的浮层，含悬浮右面板、过渡编辑器、歌词选择器、来源浮层与提示条。
    /// 返回 `Vec` 而不是包一层 `div()`，多一个 flex 子项会把根布局挤歪。
    fn overlays(&self, frame: &Frame, cx: &App) -> Vec<AnyElement> {
        let mut layers = Vec::new();
        let overlay_panel = frame
            .right_panel
            .filter(|_| frame.panel_overlay)
            .map(|tab| (tab, false))
            .or_else(|| {
                self.panel_closing
                    .filter(|_| self.panel_closing_overlay)
                    .map(|tab| (tab, true))
            });
        if let Some(tab) = self.panel_closing.filter(|_| !self.panel_closing_overlay) {
            layers.push(self.closing_docked_panel(tab, frame));
        }
        if let Some((tab, closing)) = overlay_panel {
            layers.push(self.right_panel_overlay(tab, frame, closing));
        }
        let editor = self.mix_editor.read(cx);
        if editor.is_open() {
            // 播放头单独标脏，编辑器可复用波形、曲线和交互热区的布局与绘制。
            layers.push(
                self.mix_editor
                    .clone()
                    .cached(StyleRefinement::default().absolute().inset_0())
                    .into_any_element(),
            );
            layers.push(editor.playhead_layer());
        }
        if self.lyric_picker.read(cx).is_open() {
            layers.push(self.lyric_picker.clone().into_any_element());
        }
        if self.shell.read(cx).source_switcher_open() {
            layers.push(crate::components::source_switcher::render_overlay(
                &self.shell,
                &self.library,
                &self.settings,
                &self.covers,
                cx,
            ));
        }
        // 拖拽导入提示要盖在浮层之上。
        if self.drop_active {
            layers.push(drop_hint().into_any_element());
        }
        layers.push(
            div()
                .absolute()
                .bottom(px(frame.toast_bottom))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(frame.toast.clone())
                .into_any_element(),
        );
        layers
    }
}

/// 歌词遮罩覆盖顶栏时的透明窗口拖拽区与右上角三键。
/// 不可包裹 `.cached()`，否则 `window_control_hitboxes` 不会写回，导致无法拖动窗口。
fn lyrics_window_chrome(window: &Window, right_inset: f32) -> AnyElement {
    let mut bar = div()
        .absolute()
        .top_0()
        .left_0()
        .right(px(right_inset))
        .h(px(theme::TOP_BAR_H))
        .flex()
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .window_control_area(WindowControlArea::Drag),
        );
    // 停靠右面板展开时，顶栏右段未被歌词遮罩覆盖，窗口控件仍由顶栏绘制，避免重复叠画。
    if right_inset <= 0.0 {
        bar = bar.child(
            div()
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .pr(px(theme::GAP_MD))
                .child(crate::components::window_controls::window_controls(window)),
        );
    }
    bar.into_any_element()
}

/// 面板的元素 id 后缀。动画 id 靠它区分「换了页签」和「同一页签内容变了」。
fn panel_id(tab: PanelTab) -> &'static str {
    match tab {
        PanelTab::NowPlaying => "now-playing",
        PanelTab::Queue => "queue",
    }
}

/// 只在拖拽期间存在于元素树；常驻但靠透明度隐藏的遮罩仍会拦截整个窗口的点击（透明度不参与命中测试）。
fn drop_hint() -> impl IntoElement {
    div()
        .id(DROP_HINT_ID)
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::scrim_heavy())
        .child({
            let shittim = crate::common::shittim_assets::available(
                crate::common::shittim_assets::AssetId::DialogBg,
            );
            let dark = theme::mode().is_dark();
            div()
                .relative()
                .flex_none()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::GAP_MD))
                .w(px(420.))
                .h(px(240.))
                .when(!shittim, |el| el.bg(theme::panel()))
                .when(shittim, |el| {
                    el.child(crate::common::shittim_assets::slice9(
                        crate::common::shittim_assets::AssetId::DialogBg,
                        crate::common::shittim_assets::BakeMode::SurfaceAdaptive { dark },
                        0.45,
                    ))
                })
                .child(crate::common::ornament::cut_br(
                    theme::CUT_LG,
                    theme::scrim_heavy(),
                ))
                .when(!shittim, |el| {
                    el.child(div().absolute().size_full().child(
                        crate::common::ornament::hatch_fill(theme::text().opacity(0.04)),
                    ))
                })
                .child(icon(Glyph::Import, 40., theme::text()))
                .child(
                    div()
                        .text_size(px(theme::FONT_SUBTITLE))
                        .font_weight(theme::WEIGHT_TITLE)
                        .text_color(theme::text())
                        .child("松手导入音频文件或文件夹"),
                )
                .child(
                    div()
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child("支持 MP3 / FLAC / M4A / WAV / OGG / Opus 等"),
                )
        })
        .with_animation(
            DROP_HINT_ANIM,
            Animation::new(DROP_FADE).with_easing(theme::ease_mech()),
            Styled::opacity,
        )
}
