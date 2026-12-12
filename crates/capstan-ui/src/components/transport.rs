//! 播放控制栏，含上一曲、播放暂停与下一曲。
//! 只 `subscribe` 语义事件、不 `observe`。进度每 100ms 变一次，observe 会让按钮每秒重绘十次。

use crate::entities::{PlaybackEntity, PlaybackEvent};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportEvent {
    TogglePlay,
    Prev,
    Next,
}

pub struct Transport {
    playback: Entity<PlaybackEntity>,
    playing: bool,
    has_track: bool,
    _sub: Subscription,
}

impl EventEmitter<TransportEvent> for Transport {}

impl Transport {
    pub fn new(playback: Entity<PlaybackEntity>, cx: &mut Context<Self>) -> Self {
        let (playing, has_track) = {
            let playback = playback.read(cx);
            (playback.is_playing(), playback.current().is_some())
        };

        let subscription = cx.subscribe(
            &playback,
            |this, _, event: &PlaybackEvent, cx| match event {
                PlaybackEvent::StateChanged
                | PlaybackEvent::TrackChanged
                | PlaybackEvent::Restored
                | PlaybackEvent::BufferingChanged => {
                    let playback = this.playback.read(cx);
                    this.playing = playback.is_playing();
                    this.has_track = playback.current().is_some();
                    cx.notify();
                }
                // 队列推进、设备列表与失败提示分别由上层、底栏和 `RootView` 处理。
                PlaybackEvent::Finished
                | PlaybackEvent::TrackStarted { .. }
                | PlaybackEvent::MixingChanged
                | PlaybackEvent::MixProgress
                | PlaybackEvent::Sought
                | PlaybackEvent::VolumeChanged
                | PlaybackEvent::DevicesChanged
                | PlaybackEvent::OutputModeChanged
                | PlaybackEvent::Failed(_)
                | PlaybackEvent::Notice(_) => {}
            },
        );

        Self {
            playback,
            playing,
            has_track,
            _sub: subscription,
        }
    }
}

/// 首页漫游和底栏的播放键共用尺寸、配色和交互反馈，切角露出所在面板的底色。
pub(super) fn play_toggle(
    id: &'static str,
    playing: bool,
    enabled: bool,
    backdrop: Rgba,
) -> Stateful<Div> {
    let mut play = div()
        .id(id)
        .role(Role::Button)
        .when(enabled, |el| {
            el.tab_index(crate::common::button::TAB_STOP)
                .focus_visible(theme::focus_ring)
        })
        .aria_label(if playing { "暂停" } else { "播放" })
        .relative()
        .flex_none()
        .size(px(38.))
        .rounded(px(theme::radius_pill()))
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::accent())
        .text_color(theme::text_on_accent())
        .child(icon_inherit(
            if playing { Glyph::Pause } else { Glyph::Play },
            20.,
        ))
        .when(theme::is_industrial(), |el| {
            el.child(crate::common::ornament::cut_br(theme::CUT_SM, backdrop))
        });
    if enabled {
        play = play
            .cursor_pointer()
            .hover(|style| style.bg(theme::accent_hover()))
            .active(|style| style.top(px(1.)).opacity(0.9));
    } else {
        play = play.opacity(0.4).cursor_default();
    }

    play
}

impl Render for Transport {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.has_track;

        // 次级控件用透明底 + 主题文字色，悬停才浮出一层极淡底色。
        let secondary = |id: &'static str, glyph: Glyph| {
            let mut button = div()
                .id(id)
                .flex_none()
                .size(px(34.))
                .rounded(px(theme::radius_pill()))
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text())
                .child(icon_inherit(glyph, 18.));
            if enabled {
                button = button
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .active(|style| style.top(px(1.)).opacity(0.8));
            } else {
                button = button.opacity(0.4).cursor_default();
            }
            button
        };

        let mut prev = secondary("transport-prev", Glyph::SkipBack);
        let mut next = secondary("transport-next", Glyph::SkipForward);

        let mut play = play_toggle("transport-play", self.playing, enabled, theme::chrome());

        if enabled {
            prev = prev
                .on_click(cx.listener(|_this, _: &ClickEvent, _window, cx| {
                    cx.emit(TransportEvent::Prev);
                }))
                .tooltip(crate::common::tooltip::builder("上一曲"));
            // 播放键的事件只看 `enabled`，不看 `playing`。
            play = play
                .on_click(cx.listener(|_this, _: &ClickEvent, _window, cx| {
                    cx.emit(TransportEvent::TogglePlay);
                }))
                .tooltip(crate::common::tooltip::builder(if self.playing {
                    "暂停"
                } else {
                    "播放"
                }));
            next = next
                .on_click(cx.listener(|_this, _: &ClickEvent, _window, cx| {
                    cx.emit(TransportEvent::Next);
                }))
                .tooltip(crate::common::tooltip::builder("下一曲"));
        } else {
            play = play.tooltip(crate::common::tooltip::builder("先导入音乐才能播放"));
        }

        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(prev)
            .child(play)
            .child(next)
    }
}
