//! 底栏左侧的迷你曲目信息。底栏是唯一常驻的区域，右面板收起后靠它显示当前曲目。

use std::sync::Arc;
use std::time::Duration;

use capstan_analysis::TrackAnalysis;
use capstan_core::{AudioInfo, Quality, Track, TrackId};

use crate::common::anim::{CoverSwap, MetaHandoff, MixPresence};
use crate::common::menu::MenuTrigger;
use crate::cover::CoverCache;
use crate::entities::{
    AnalysisEntity, AnalysisEvent, LibraryEntity, PlaybackEntity, PlaybackEvent,
};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::theme;

const COVER_SIZE: f32 = theme::MINI_COVER;
/// 紧凑模式（窄窗口底栏）的封面边长。整条信息只占一行，高度由它决定。
const COMPACT_COVER: f32 = 32.0;

/// 用户点了迷你信息区，想去看完整信息。
pub enum MiniPlayerEvent {
    OpenNowPlaying,
    OpenArtist(String),
    OpenAlbum(String),
}

#[derive(Debug, PartialEq, Eq)]
struct MiniMeta {
    artists: Vec<String>,
    album: Option<String>,
}

fn mini_meta(track: Option<&Track>) -> MiniMeta {
    MiniMeta {
        artists: crate::components::artist_links::clickable_artists(
            track.and_then(|track| track.artist.as_deref()),
        )
        .into_iter()
        .map(str::to_owned)
        .collect(),
        album: track
            .and_then(|track| track.album.as_deref())
            .map(str::trim)
            .filter(|album| !album.is_empty())
            .map(str::to_owned),
    }
}

pub struct MiniNowPlaying {
    playback: Entity<PlaybackEntity>,
    covers: Entity<CoverCache>,
    library: Entity<LibraryEntity>,
    analysis: Entity<AnalysisEntity>,
    /// 封面边长。紧凑模式用小图，整条信息压到一行高。
    cover_px: f32,
    /// 紧凑模式不显示音质徽章，间距收紧。窄窗口底栏没有多余宽度。
    compact: bool,
    /// 是否画爱心。精简底栏把收藏收进了「更多」菜单，不再重复放一颗心。
    show_like: bool,
    /// 本帧展示的曲目。混音前半段仍是退场曲，与歌词页同一拍换人。
    shown: Option<TrackId>,
    /// 展示曲目是否已收藏。爱心按钮据此画实心与空心。
    liked: bool,
    /// 屏上那张封面，只用来察觉缓存里的图换了或被淘汰。
    cover: Option<Arc<RenderImage>>,
    /// 换曲过渡的序号、方向与旧封面。
    swap: CoverSwap,
    /// 展示曲目的换题序号。混音跨过一半时推进，与歌词页同拍翻页。
    meta: MetaHandoff,
    /// 混音胶囊的显隐窗口。
    mix_capsule: MixPresence,
    /// 混音结束后等淡出播完再通知一帧，把胶囊从树里摘掉。
    #[allow(dead_code)]
    mix_hide: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<MiniPlayerEvent> for MiniNowPlaying {}

impl MiniNowPlaying {
    pub fn new(
        playback: Entity<PlaybackEntity>,
        covers: Entity<CoverCache>,
        library: Entity<LibraryEntity>,
        analysis: Entity<AnalysisEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(false, true, playback, covers, library, analysis, cx)
    }

    /// 窄窗口底栏用的紧凑版本，小封面、单行信息、不要音质徽章。
    pub fn compact(
        playback: Entity<PlaybackEntity>,
        covers: Entity<CoverCache>,
        library: Entity<LibraryEntity>,
        analysis: Entity<AnalysisEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(true, true, playback, covers, library, analysis, cx)
    }

    /// 精简底栏使用小封面与单行文案，收藏操作仅保留在「更多」菜单中。
    pub fn compact_plain(
        playback: Entity<PlaybackEntity>,
        covers: Entity<CoverCache>,
        library: Entity<LibraryEntity>,
        analysis: Entity<AnalysisEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(true, false, playback, covers, library, analysis, cx)
    }

    fn build(
        compact: bool,
        show_like: bool,
        playback: Entity<PlaybackEntity>,
        covers: Entity<CoverCache>,
        library: Entity<LibraryEntity>,
        analysis: Entity<AnalysisEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        // 只订阅语义事件，不用 `observe`。播放期间进度通知是 10Hz，而 gpui 的一次 `notify` 让整棵树失效。
        let track_sub = cx.subscribe(&playback, |this, _, event: &PlaybackEvent, cx| {
            match event {
                PlaybackEvent::TrackChanged => {
                    let dir = this.library.read(cx).switch_dir();
                    this.swap.on_track(dir, this.cover.clone());
                    this.sync(cx);
                }
                // 续播不是换曲，直接落到目标画面。
                PlaybackEvent::Restored => {
                    this.swap.clear();
                    let restored = this.playback.read(cx).current().map(|track| track.id);
                    this.meta.accept(restored);
                    this.sync(cx);
                }
                PlaybackEvent::MixingChanged => {
                    if this.playback.read(cx).is_mixing() {
                        this.mix_hide = None;
                    } else {
                        // 淡出动画本身不会触发视图重绘，因此补一次通知将胶囊完全移除，同时停止音柱动画。
                        let executor = cx.background_executor().clone();
                        this.mix_hide = Some(cx.spawn(async move |this, cx| {
                            executor.timer(Duration::from_millis(220)).await;
                            this.update(cx, |_, cx| cx.notify()).ok();
                        }));
                    }
                    cx.notify();
                }
                PlaybackEvent::MixProgress => cx.notify(),
                _ => {}
            }
        });

        // 封面是 LRU 淘汰的，正在播放这首可能被淘汰，由这里重新请求，而不是永久停在占位图。
        let cover_sub = cx.observe(&covers, |this, _, cx| {
            this.refresh_cover(cx);
        });

        // 收藏态走独立用户数据信号；扫描或队列通知不再触发这里的重绘。
        let user_signal = library.read(cx).user_data();
        let mut user_subs: Vec<Subscription> = Vec::new();
        if let Some(signal) = user_signal {
            user_subs.push(cx.subscribe(
                &signal,
                |this, _, _: &crate::entities::UserDataEvent, cx| {
                    let liked = this
                        .shown
                        .is_some_and(|id| this.library.read(cx).is_liked(cx, id));
                    if liked != this.liked {
                        this.liked = liked;
                        cx.notify();
                    }
                },
            ));
        }
        let analysis_sub = cx.subscribe(&analysis, |this, _, event: &AnalysisEvent, cx| {
            if let AnalysisEvent::Ready(id) = event
                && this.shown == Some(*id)
            {
                cx.notify();
            }
        });

        let mut this = Self {
            playback,
            covers,
            library,
            analysis,
            cover_px: if compact { COMPACT_COVER } else { COVER_SIZE },
            compact,
            show_like,
            shown: None,
            liked: false,
            cover: None,
            swap: CoverSwap::new(),
            meta: MetaHandoff::default(),
            mix_capsule: MixPresence::new(),
            mix_hide: None,
            _subs: {
                let mut subs = vec![track_sub, cover_sub, analysis_sub];
                subs.extend(user_subs);
                subs
            },
        };
        this.sync(cx);
        this
    }

    /// 缓存里任何一张图解码完都会 notify，所以这里只问「正在展示这首的图换了没有」，
    /// 没换就不重绘；否则滚动曲库时底栏每一张封面落地都要重排一次。
    fn refresh_cover(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.playback.read(cx).display_track().cloned() else {
            return;
        };
        let fresh = self.covers.read(cx).ready(track.id, self.cover_px);
        let changed = match (&self.cover, &fresh) {
            (Some(current), Some(candidate)) => !Arc::ptr_eq(current, candidate),
            (current, fresh) => current.is_some() != fresh.is_some(),
        };
        if !changed {
            return;
        }
        if fresh.is_none()
            && (track.has_any_cover() || track.cover_url().is_some())
            && !self.covers.read(cx).is_missing(track.id, self.cover_px)
        {
            // 已被淘汰或首次拉取远程封面。重新发一次请求，等解码完成后的 notify 更新图像。
            let covers = self.covers.clone();
            covers.update(cx, |cache, cx| {
                cache.request_track(&track, self.cover_px, cx);
            });
        }
        self.cover = fresh;
        cx.notify();
    }

    /// 音频层换了曲目。展示用的曲目另由 `display_track` 决定，这里只负责预取它的封面。
    fn sync(&mut self, cx: &mut Context<Self>) {
        let track = self.playback.read(cx).current().cloned();
        if let Some(track) = &track
            && (track.has_any_cover() || track.cover_url().is_some())
        {
            let covers = self.covers.clone();
            covers.update(cx, |cache, cx| {
                cache.request_track(track, self.cover_px, cx);
            });
        }
        cx.notify();
    }
}

impl Render for MiniNowPlaying {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reduce = cx.reduce_motion();
        // 暂停时不展示双轨融合，合成画面会停在半透明中间态，读作「卡住了」。
        // 曲目信息不受此约束；混音暂停时，展示曲目保持为前曲。
        let (display, current, mixing, prev_track) = {
            let playback = self.playback.read(cx);
            (
                // 混音前半段仍显示退场曲，和歌词页在同一个进度点换人。
                playback.display_track().cloned(),
                playback.current().cloned(),
                playback.is_mixing() && playback.is_playing(),
                playback.previous_track().cloned(),
            )
        };
        let shown_id = display.as_ref().map(|track| track.id);
        // 展示曲目换了，封面与标题必须同一拍翻。旧图留作交叉淡化的底层。
        if self.shown != shown_id {
            self.shown = shown_id;
            let dir = self.library.read(cx).switch_dir();
            self.swap.on_track(dir, self.cover.clone());
        }
        let meta_seq = self.meta.key(shown_id);

        let cover = shown_id.and_then(|id| self.covers.read(cx).ready(id, self.cover_px));
        self.cover.clone_from(&cover);
        self.liked = shown_id.is_some_and(|id| self.library.read(cx).is_liked(cx, id));

        let has_track = shown_id.is_some();
        let title = display
            .as_ref()
            .map_or("未在播放".to_owned(), |track| track.title.clone());
        let subtitle = display.as_ref().map_or_else(String::new, Track::subtitle);
        let quality = display.as_ref().map_or(Quality::Lossy, Track::quality);
        let audio = display
            .as_ref()
            .map_or(AudioInfo::default(), |track| track.audio);
        let format = display.as_ref().and_then(Track::format);
        let has_cover = display
            .as_ref()
            .is_some_and(|track| track.has_any_cover() || track.cover_url().is_some());

        let cur_bpm = current
            .as_ref()
            .and_then(|track| self.analysis.read(cx).get(track.id))
            .map(|analysis| analysis.bpm);
        let prev_bpm = prev_track
            .as_ref()
            .and_then(|track| self.analysis.read(cx).get(track.id))
            .map(|analysis| analysis.bpm);
        let capsule_visible = self.mix_capsule.visible(mixing, 200);

        // 还在解码的曲目不能落到首字块，否则换曲会先闪一下字母再换成封面。
        let pending = has_cover
            && cover.is_none()
            && shown_id.is_some_and(|id| !self.covers.read(cx).is_missing(id, self.cover_px));
        let placeholder = if pending {
            crate::common::cover::skeleton(self.cover_px, theme::radius_sm()).into_any_element()
        } else {
            crate::common::cover::monogram(
                display
                    .as_ref()
                    .and_then(|track| crate::common::cover::initial_of(&track.title)),
                self.cover_px,
                theme::radius_sm(),
            )
        };
        // 底栏不做图片级混音过渡，封面照常随换曲切换，混音只由 MIX 胶囊提示。
        let cover_layer = crate::common::anim::cover_crossfade(
            "mini-cover",
            &mut self.swap,
            cover,
            placeholder,
            pending,
            theme::radius_sm(),
            reduce,
        );
        let mut art = div()
            .relative()
            .flex_none()
            .size(px(self.cover_px))
            .rounded(px(theme::radius_sm()))
            .overflow_hidden()
            .bg(theme::elevated())
            .child(cover_layer);
        if capsule_visible {
            // 一圈极细的混音光环，与 MIX 胶囊同步出现与退场。
            art = art.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(theme::radius_sm()))
                    .border_1()
                    .border_color(theme::cyan().opacity(0.7)),
            );
        }
        let mut art = art.child(crate::common::ornament::cut_br(
            theme::CUT_SM,
            theme::chrome(),
        ));
        if capsule_visible {
            let info = crate::common::anim::MixInfo {
                prev: prev_track
                    .as_ref()
                    .map_or("上一首", |track| track.title.as_str()),
                next: current
                    .as_ref()
                    .map_or("未在播放", |track| track.title.as_str()),
                prev_bpm,
                next_bpm: cur_bpm,
            };
            let capsule = crate::common::anim::mix_capsule("mini-mix", info, true, reduce, mixing)
                .absolute()
                .left(px(3.))
                .bottom(px(3.));
            art = art.child(crate::common::anim::mix_capsule_fade(
                "mini-mix", mixing, reduce, capsule,
            ));
        }

        let like_id = shown_id;
        let track_analysis = shown_id.and_then(|id| self.analysis.read(cx).get(id));

        let mut title_row = div()
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM))
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::FONT_TRACK))
                    .font_weight(theme::WEIGHT_BUTTON)
                    .text_color(if has_track {
                        theme::text()
                    } else {
                        theme::text_faint()
                    })
                    .child(title),
            );
        if !self.compact && has_track && quality != Quality::Lossy {
            title_row = title_row.child(quality_badge(
                quality,
                audio,
                format.clone(),
                track_analysis.as_deref(),
            ));
        }

        let MiniMeta { artists, album } = mini_meta(display.as_ref());
        let album_scope = album.as_deref().map(|title| {
            capstan_core::album_scope_key(
                title,
                display
                    .as_ref()
                    .and_then(|track| track.album_artist.as_deref()),
            )
        });
        let mini_view = cx.weak_entity();
        let mut subtitle_line = div()
            .flex()
            .items_center()
            .min_w_0()
            .overflow_hidden()
            .text_size(px(theme::FONT_CAPTION))
            .text_color(theme::text_muted());
        if artists.is_empty() {
            subtitle_line = match album {
                Some(album) => {
                    let album_view = mini_view.clone();
                    let album_target = album_scope.clone().unwrap_or_else(|| album.clone());
                    subtitle_line.child(
                        div()
                            .id("mini-album")
                            .min_w_0()
                            .truncate()
                            .cursor_pointer()
                            .hover(|style| style.text_color(theme::text()).underline())
                            .tooltip(crate::common::tooltip::builder(format!(
                                "打开专辑《{album}》"
                            )))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                album_view
                                    .update(cx, |_, cx| {
                                        cx.emit(MiniPlayerEvent::OpenAlbum(album_target.clone()));
                                    })
                                    .ok();
                            })
                            .child(album),
                    )
                }
                None => subtitle_line.child(subtitle),
            };
        } else {
            let artist = artists.join("/");
            let artist_view = mini_view.clone();
            subtitle_line = subtitle_line.child(crate::components::artist_links::artist_links(
                "mini-artist",
                Some(&artist),
                " / ",
                move |name, _, _, cx| {
                    artist_view
                        .update(cx, |_, cx| cx.emit(MiniPlayerEvent::OpenArtist(name)))
                        .ok();
                },
            ));
            if let Some(album) = album {
                let album_view = mini_view.clone();
                let album_target = album_scope.unwrap_or_else(|| album.clone());
                subtitle_line = subtitle_line.child(" · ").child(
                    div()
                        .id("mini-album")
                        .min_w_0()
                        .truncate()
                        .cursor_pointer()
                        .hover(|style| style.text_color(theme::text()).underline())
                        .tooltip(crate::common::tooltip::builder(format!(
                            "打开专辑《{album}》"
                        )))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            album_view
                                .update(cx, |_, cx| {
                                    cx.emit(MiniPlayerEvent::OpenAlbum(album_target.clone()));
                                })
                                .ok();
                        })
                        .child(album),
                );
            }
        }

        // 左侧可点区域。点它展开「正在播放」。爱心在这个区域之外，以免点击冒泡到这里。
        let info = div()
            .id("mini-info")
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(theme::GAP_MD))
            .when(has_track, |row| {
                row.cursor_pointer()
                    .hover(|style| style.opacity(0.85))
                    .on_click(cx.listener(|_, _: &ClickEvent, _window, cx| {
                        cx.emit(MiniPlayerEvent::OpenNowPlaying);
                    }))
                    .tooltip(crate::common::tooltip::builder("展开歌词页"))
            })
            .child(art)
            .child(crate::common::anim::track_swap(
                "mini-info",
                meta_seq,
                self.swap.dir(),
                crate::common::anim::SwapMotion {
                    duration_ms: 180,
                    delay_ms: 0,
                    offset: 6.0,
                },
                reduce,
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap(px(1.))
                    .child(title_row)
                    .child(subtitle_line),
            ));

        div()
            .id("mini-now-playing")
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM))
            .min_w_0()
            .child(info)
            .when(has_track && self.show_like, |row| {
                row.child(heart_button(like_id, self.liked, &self.library))
            })
    }
}

fn heart_button(
    id: Option<capstan_core::TrackId>,
    liked: bool,
    library: &Entity<LibraryEntity>,
) -> AnyElement {
    let library = library.clone();
    div()
        .id("mini-like")
        .flex_none()
        .size(px(28.))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(if liked {
            theme::like_accent()
        } else {
            theme::text_muted()
        })
        .hover(move |style| {
            style.bg(theme::hover()).text_color(if liked {
                theme::like_accent()
            } else {
                theme::text()
            })
        })
        .tooltip(crate::common::tooltip::builder(if liked {
            "取消收藏"
        } else {
            "收藏"
        }))
        .on_click(move |_, _, cx| {
            if let Some(id) = id {
                library.update(cx, |library, cx| {
                    library.toggle_like(id, cx);
                });
            }
        })
        .child(icon_inherit(
            if liked {
                Glyph::HeartFilled
            } else {
                Glyph::Heart
            },
            20.,
        ))
        .into_any_element()
}

/// 徽章上的字。有损格式由调用方过滤，这里只剩两档。
fn badge_label(quality: Quality) -> &'static str {
    if quality == Quality::HiRes {
        "HI-RES"
    } else {
        "LOSSLESS"
    }
}

/// 悬停提示。有规格时只说「点这里看」，数字留给浮层，以免两处重复。
fn badge_tip(audio: AudioInfo, format: Option<&str>) -> String {
    if !audio.is_empty() {
        return "点击查看音质详情".to_owned();
    }
    let codec = format.unwrap_or_default().to_uppercase();
    if codec.is_empty() {
        "无损音频".to_owned()
    } else {
        format!("无损音频（{codec}）")
    }
}

/// 什么规格都没读到时仍亮徽章。「无损」是编码事实，不依赖规格，但不挂浮层。
fn quality_badge(
    quality: Quality,
    audio: AudioInfo,
    format: Option<String>,
    analysis: Option<&TrackAnalysis>,
) -> AnyElement {
    let codec = format.unwrap_or_default().to_uppercase();
    let tip = badge_tip(audio, Some(codec.as_str()));

    let badge = div()
        .id("mini-quality")
        .flex_none()
        .px(px(theme::GAP_XS + 2.0))
        .py(px(1.))
        .rounded(px((theme::radius_sm() * 0.67).round()))
        // 音质是标签，不是「当前位置、可点、需要查看」，不占强调色。
        // 与列表里的 wav、mp3 格式标签同一种底，黄色留给需要强调的元素。
        .bg(theme::tag_bg())
        .text_size(px(theme::FONT_TAG))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(theme::tag_fg())
        .cursor_pointer()
        // 徽章落在「点开正在播放」的可点区域里，不拦截会连同面板一起打开。
        .on_click(|_, _, cx| cx.stop_propagation())
        .tooltip(crate::common::tooltip::builder(tip))
        .child(badge_label(quality));

    if audio.is_empty() && analysis.is_none() {
        return badge.into_any_element();
    }

    let mut rows = audio.details();
    if !codec.is_empty() {
        rows.push(("编码", codec));
    }
    if let Some(a) = analysis {
        rows.push(("BPM", format!("{:.1}", a.bpm)));
        if let Some(key) = a.key {
            rows.push(("调性", key.label()));
        }
        rows.push(("响度", format!("{:.1} LUFS", a.loudness_lufs)));
    }

    Popover::new("mini-quality-detail")
        // 底栏贴在窗口最下沿，浮层只能朝上开。
        .anchor(Anchor::BottomLeft)
        .arrow(true)
        .trigger(MenuTrigger::new(badge))
        .content(move |_, _, _| quality_detail(rows.clone()))
        .into_any_element()
}

fn quality_detail(rows: Vec<(&'static str, String)>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_XS))
        .min_w(px(168.))
        .children(rows.into_iter().map(|(label, value)| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_LG))
                .child(
                    div()
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(theme::FONT_CAPTION))
                        .font_weight(theme::WEIGHT_BUTTON)
                        .text_color(theme::text())
                        .child(value),
                )
        }))
}

#[cfg(test)]
mod tests {
    // 显式导入成员，避免 `crate::platform::*` 中的 gpui `test` 宏遮蔽内置 `#[test]`。
    use super::{badge_label, badge_tip, mini_meta};
    use capstan_core::{AudioInfo, Quality, Track};

    #[test]
    fn mini_meta_separates_each_artist_from_the_album() {
        let mut track = Track::fallback(std::path::Path::new("music/song.flac"));
        track.artist = Some("picco/どーばみん,KMNZ".into());
        track.album = Some("BE a mASTTR".into());

        assert_eq!(
            mini_meta(Some(&track)),
            super::MiniMeta {
                artists: vec!["picco".into(), "どーばみん".into(), "KMNZ".into()],
                album: Some("BE a mASTTR".into()),
            }
        );
    }

    #[test]
    fn mini_meta_keeps_album_without_inventing_an_artist_link() {
        let mut track = Track::fallback(std::path::Path::new("music/song.flac"));
        track.artist = Some("   ".into());
        track.album = Some("Album".into());

        assert_eq!(
            mini_meta(Some(&track)),
            super::MiniMeta {
                artists: Vec::new(),
                album: Some("Album".into()),
            }
        );
    }

    #[test]
    fn 徽章字样只有两档() {
        assert_eq!(badge_label(Quality::HiRes), "HI-RES");
        assert_eq!(badge_label(Quality::Lossless), "LOSSLESS");
    }

    #[test]
    fn 提示只在没有详情可弹时才报规格() {
        let audio = AudioInfo {
            sample_rate: Some(96000),
            bit_depth: Some(24),
            bitrate: Some(2834),
        };
        // 这些数字浮层里会出现一遍，tooltip 再写一遍就成了重复（浮层展开时两者同屏）
        assert_eq!(badge_tip(audio, Some("flac")), "点击查看音质详情");
        // 读不到规格时没有浮层可点，tooltip 就是唯一的说明。
        assert_eq!(
            badge_tip(AudioInfo::default(), Some("wav")),
            "无损音频（WAV）"
        );
        assert_eq!(badge_tip(AudioInfo::default(), None), "无损音频");
    }
}
