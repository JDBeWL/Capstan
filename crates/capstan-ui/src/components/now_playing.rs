//! 右侧「正在播放」面板，封面 + 标题 + 关于艺术家 + 制作人员 + 下一首。
//! 封面按需加载。曲目变化时才读标签、解码，结果落到 `CoverCache`。

use std::sync::Arc;
use std::time::Duration;

use capstan_analysis::TrackAnalysis;
use capstan_core::{Track, TrackId, UNKNOWN_ARTIST, artist_keys_str, format_duration};
use capstan_plugin_host::PluginHostManager;

use crate::common::anim::{CoverSwap, MixPresence};
use crate::common::thousands;
use crate::common::toast::ToastEntity;
use crate::cover::CoverCache;
use crate::entities::{
    AnalysisEntity, AnalysisEvent, LibraryEntity, PlaybackEntity, PlaybackEvent,
};
use crate::icon::Glyph;
use crate::platform::*;
use crate::shell::ShellEntity;
use crate::theme;

use super::panel_close_button;

mod render;
use render::shown_artists;

const COVER_SIZE: f32 = 200.0;
/// 「下一首」卡片里的小封面边长。
const UP_NEXT_COVER: f32 = 44.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NowPlayingEvent {
    EditTransition(TrackId, TrackId),
}

pub struct NowPlaying {
    playback: Entity<PlaybackEntity>,
    covers: Entity<CoverCache>,
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    analysis: Entity<AnalysisEntity>,
    toast: Entity<ToastEntity>,
    plugin_host: Option<Arc<PluginHostManager>>,
    /// 这一栏正在画的两张封面（当前曲 + 下一首），用来判断缓存的 notify 到底有没有改变画面。
    shown: [Option<Arc<RenderImage>>; 2],
    /// 切歌过渡的序号、方向与旧封面。
    swap: CoverSwap,
    /// 混音胶囊的显隐窗口。
    mix_capsule: MixPresence,
    /// 混音结束后等淡出播完再通知一帧，把胶囊从树里摘掉。
    #[allow(dead_code)]
    mix_hide: Option<Task<()>>,
    _track_sub: Subscription,
    _cover_sub: Subscription,
    _library_sub: Subscription,
    _user_sub: Option<Subscription>,
    _queue_sub: Option<Subscription>,
    _change_subs: Vec<Subscription>,
    _shell_sub: Subscription,
    _analysis_sub: Subscription,
}

impl EventEmitter<NowPlayingEvent> for NowPlaying {}

impl NowPlaying {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        playback: Entity<PlaybackEntity>,
        covers: Entity<CoverCache>,
        library: Entity<LibraryEntity>,
        shell: Entity<ShellEntity>,
        analysis: Entity<AnalysisEntity>,
        toast: Entity<ToastEntity>,
        plugin_host: Option<Arc<PluginHostManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        // 播放实体每 100ms 因进度通知一次，而 GPUI 通知会使整树失效。
        // 此处仅订阅语义事件；逐帧进度由 `SeekBar` 与 `VolumeControl` 处理。
        let track_sub = cx.subscribe(&playback, |this, _, event: &PlaybackEvent, cx| {
            match event {
                PlaybackEvent::TrackChanged => {
                    let dir = this.library.read(cx).switch_dir();
                    this.swap.on_track(dir, this.shown[0].clone());
                    this.refresh_covers(cx);
                    cx.notify();
                }
                // 续播不是切歌，直接落到目标画面。
                PlaybackEvent::Restored => {
                    this.swap.clear();
                    this.refresh_covers(cx);
                    cx.notify();
                }
                // 状态变化与混音进度都要跟；混音态切换还要作废交叉淡化的旧图。
                PlaybackEvent::StateChanged | PlaybackEvent::MixProgress => cx.notify(),
                PlaybackEvent::MixingChanged => {
                    this.swap.clear();
                    if this.playback.read(cx).is_mixing() {
                        this.mix_hide = None;
                    } else {
                        // 淡出后补一帧，把胶囊和它的音柱动画一起摘掉。
                        let executor = cx.background_executor().clone();
                        this.mix_hide = Some(cx.spawn(async move |this, cx| {
                            executor.timer(Duration::from_millis(220)).await;
                            this.update(cx, |_, cx| cx.notify()).ok();
                        }));
                    }
                    cx.notify();
                }
                // 设备列表只有底栏的设备菜单关心。失败提示由 `RootView` 统一弹 toast，
                // 这一栏的错误卡片跟着 `StateChanged` 重绘就够了。
                PlaybackEvent::Finished
                | PlaybackEvent::TrackStarted { .. }
                | PlaybackEvent::Sought
                | PlaybackEvent::BufferingChanged
                | PlaybackEvent::VolumeChanged
                | PlaybackEvent::DevicesChanged
                | PlaybackEvent::OutputModeChanged
                | PlaybackEvent::Failed(_)
                | PlaybackEvent::Notice(_) => {}
            }
        });

        // 封面解码完成时缓存会 notify。只在这一栏要画的那两张真的换了才重绘：
        // 否则滚动曲库时每张完成解码的封面都会导致整栏重排一次。
        let cover_sub = cx.observe(&covers, |this, _, cx| {
            this.refresh_covers(cx);
        });

        // 关注状态、艺术家统计、下一首都来自曲库；曲库变了要重画。
        let library_sub = cx.observe(&library, |_, _, cx| cx.notify());
        let user_sub = library
            .read(cx)
            .user_data()
            .map(|signal| cx.subscribe(&signal, |_, _, _, cx| cx.notify()));
        let queue_sub = library
            .read(cx)
            .queue_entity()
            .map(|signal| cx.subscribe(&signal, |_, _, _, cx| cx.notify()));
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        // 浮层模式下右上角新增关闭键；面板实体不一定随根视图重绘，需自行订阅外壳。
        let shell_sub = cx.observe(&shell, |_, _, cx| cx.notify());
        let analysis_sub = cx.subscribe(&analysis, |this, _, event: &AnalysisEvent, cx| {
            if let AnalysisEvent::Ready(id) = event {
                let current = this.playback.read(cx).current().map(|t| t.id);
                let prev = this.playback.read(cx).previous_track().map(|t| t.id);
                let next = App::update_entity(cx, &this.library, |library, _| {
                    library.upcoming_ids(2).into_iter().nth(1)
                });
                if current == Some(*id) || prev == Some(*id) || next == Some(*id) {
                    cx.notify();
                }
            }
        });

        let mut this = Self {
            playback,
            covers,
            library,
            shell,
            analysis,
            toast,
            plugin_host,
            shown: [None, None],
            swap: CoverSwap::new(),
            mix_capsule: MixPresence::new(),
            mix_hide: None,
            _track_sub: track_sub,
            _cover_sub: cover_sub,
            _library_sub: library_sub,
            _user_sub: user_sub,
            _queue_sub: queue_sub,
            _change_subs: change_subs,
            _shell_sub: shell_sub,
            _analysis_sub: analysis_sub,
        };
        this.refresh_covers(cx);
        this
    }

    /// 缓存里任何一张图解码完都会 notify，这里只回答「这一栏要画的两张封面换了没有」。
    /// 发请求交给渲染路径的 [`crate::common::cover::cover_state`]，它本来就管三态。
    fn refresh_covers(&mut self, cx: &mut Context<Self>) {
        let current = self.playback.read(cx).current().map(|track| track.id);
        let next = App::update_entity(cx, &self.library, |library, _| {
            library.upcoming_ids(2).into_iter().nth(1)
        });
        let fresh = [
            current.and_then(|id| self.covers.read(cx).ready(id, COVER_SIZE)),
            next.and_then(|id| self.covers.read(cx).ready(id, UP_NEXT_COVER)),
        ];

        let changed = fresh
            .iter()
            .zip(&self.shown)
            .any(|(new, old)| match (new, old) {
                (Some(new), Some(old)) => !Arc::ptr_eq(new, old),
                (new, old) => new.is_some() != old.is_some(),
            });
        if changed {
            self.shown = fresh;
            cx.notify();
        }
    }

    /// 从曲库派生的三样东西，即当前曲的艺术家、每位艺术家的分组统计与队列里的下一首。
    /// 全部读缓存与只取两首，适合每帧调用。
    fn derived(&self, track: Option<&Track>, cx: &mut App) -> Derived {
        App::update_entity(cx, &self.library, |library, app| {
            // 标签里的「甲/乙」是两个人，不是一个人名，艺术家分组里也没有这一整串。
            // 按拆开的单人查统计与关注，一栏里就该列几行；查整串会让统计和关注一起消失。
            let groups = library.artists();
            let artists = shown_artists(track.and_then(|t| t.artist.as_deref()))
                .into_iter()
                .map(|name| ArtistLine {
                    stats: groups
                        .iter()
                        .find(|group| group.name == name)
                        .map(|group| (group.track_count(), group.album_count())),
                    following: library.is_following(app, name),
                    name: name.to_owned(),
                })
                .collect();

            // `upcoming(2)` 的第一首是当前曲（光标位），第二首才是真正的「下一首」。
            let next = library.upcoming(2).into_iter().nth(1);

            Derived { artists, next }
        })
    }
}

/// 「关于艺术家」卡里的一行。一首曲目有几位艺术家就有几行，每行各自关注、各自计数。
struct ArtistLine {
    /// 拆分后的单个名字，见 `capstan_core::artist_keys`。
    name: String,
    /// 这位艺术家名下的曲目数与专辑数；曲库里查不到（刚移出）时为 `None`。
    stats: Option<(usize, usize)>,
    following: bool,
}

struct Derived {
    /// 空表表示这一首没有可显示的艺术家，整张卡不画。
    artists: Vec<ArtistLine>,
    next: Option<Track>,
}

#[cfg(test)]
mod tests;
