//! 无视图协调层，承担混音预载规划与分析需求调度，不参与布局或绘制。`RootView` 只
//! 保留动作路由与浮层状态；预载键、当前曲与下一曲判断、混音计划下发都在这里，
//! 便于脱离窗口测试。

use std::time::Duration;

use capstan_analysis::{ArrangeItem, PlanContext, arrange_queue};
use capstan_audio::{MIN_LEAD_EXCLUSIVE, MIN_LEAD_SHARED, NextTrack, OutputMode};
use capstan_core::{CollectionId, SortKey, Track, TrackId, same_album_consecutive};

use crate::common::toast::ToastEntity;
use crate::components::SettingsEntity;
use crate::entities::{
    AnalysisEntity, AnalysisPriority, LibraryEntity, PlaybackEntity, PlaybackState, Step,
};
use crate::mix_overrides::MixOverridesEntity;
use crate::platform::*;
use crate::shell::ShellEntity;

type PreloadKey = (TrackId, Option<TrackId>, Option<u64>);

/// 预载去重状态。单独成结构，便于不依赖窗口验证“同键不重发、换曲或失效重发”。
#[derive(Default)]
struct PreloadState {
    key: Option<PreloadKey>,
}

impl PreloadState {
    fn invalidate(&mut self) {
        self.key = None;
    }

    /// 新键与上次不同才返回真，并记住新键。
    fn should_dispatch(&mut self, key: PreloadKey) -> bool {
        if self.key == Some(key) {
            return false;
        }
        self.key = Some(key);
        true
    }
}

/// 智能混排的重排窗口：`upcoming_only` 时锁住已播段与当前曲，只排后续。
fn smart_mix_prefix(
    order: &[TrackId],
    cursor: usize,
    playing: Option<TrackId>,
    upcoming_only: bool,
) -> (usize, Option<TrackId>) {
    if upcoming_only && playing.is_some() && cursor < order.len() {
        (cursor, Some(order[cursor]))
    } else {
        (0, playing.filter(|id| order.contains(id)))
    }
}

fn min_lead(mode: OutputMode) -> Duration {
    match mode {
        OutputMode::Shared => MIN_LEAD_SHARED,
        OutputMode::Exclusive => MIN_LEAD_EXCLUSIVE,
    }
}

/// 单曲循环或涉及远程流时不触发离线混音；其余情况由预载键去重。
fn should_plan_mix(enabled: bool, after: &Track, next: &Track) -> bool {
    enabled && next.id != after.id && !after.is_remote() && !next.is_remote()
}

fn preload_key(current: &Track, next: Option<&Track>, payload: Option<&NextTrack>) -> PreloadKey {
    let fingerprint = payload
        .and_then(|payload| payload.mix.as_ref())
        .map(capstan_audio::MixPlan::fingerprint);
    (current.id, next.map(|track| track.id), fingerprint)
}

pub(super) struct AppController {
    playback: Entity<PlaybackEntity>,
    library: Entity<LibraryEntity>,
    settings: Entity<SettingsEntity>,
    shell: Entity<ShellEntity>,
    analysis: Entity<AnalysisEntity>,
    overrides: Entity<MixOverridesEntity>,
    toast: Entity<ToastEntity>,
    /// 已下发的 `(当前曲, 下一曲, 混音计划指纹)`。相同就不重复打扰音频线程。
    preload: PreloadState,
}

impl AppController {
    pub(super) fn new(
        playback: Entity<PlaybackEntity>,
        library: Entity<LibraryEntity>,
        settings: Entity<SettingsEntity>,
        shell: Entity<ShellEntity>,
        analysis: Entity<AnalysisEntity>,
        overrides: Entity<MixOverridesEntity>,
        toast: Entity<ToastEntity>,
    ) -> Self {
        Self {
            playback,
            library,
            settings,
            shell,
            analysis,
            overrides,
            toast,
            preload: PreloadState::default(),
        }
    }

    /// 队列自然播完后的自动步进。
    #[allow(dead_code)]
    pub(super) fn handle_finished(&mut self, cx: &mut App) {
        let step = self.library.update(cx, |library, _| library.step_on_end());
        self.apply_step(step, cx);
    }

    /// 队列推进时同步 `now_playing`，否则高亮停在上一首。
    pub(super) fn apply_step(&mut self, step: Step, cx: &mut App) {
        match step {
            Step::Play(track) => {
                let id = track.id;
                self.library
                    .update(cx, |library, cx| library.set_now_playing(Some(id), cx));
                self.playback
                    .update(cx, |playback, cx| playback.load(track, true, cx));
            }
            Step::Restart => {
                self.playback.update(cx, |playback, _| playback.restart());
            }
            Step::Stop => {
                self.library
                    .update(cx, |library, cx| library.set_now_playing(None, cx));
                self.playback.update(cx, PlaybackEntity::stop);
            }
        }
    }

    /// 续播位置落盘：设置关着时由 `resume` 模块直接跳过。
    pub(super) fn save_resume(&self, cx: &mut App) {
        super::resume::save_resume(&self.playback, &self.settings, cx);
    }

    /// 启动时恢复上次曲目与位置（本地文件直载，插件曲目延迟恢复）。
    pub(super) fn restore_resume(
        &self,
        plugin_host: Option<&capstan_plugin_host::PluginHostManager>,
        cx: &mut App,
    ) {
        super::resume::restore_resume(&self.playback, &self.library, plugin_host, cx);
    }

    /// 设置变更统一广播到外壳、曲库、播放与分析。
    pub(super) fn broadcast_settings(&mut self, cx: &mut App) {
        let stored = self.settings.read(cx).settings().clone();
        self.shell
            .update(cx, |shell, cx| shell.set_density(stored.density, cx));
        self.library.update(cx, |library, cx| {
            library.set_recursive(stored.recursive_import, cx);
        });
        self.playback.update(cx, |playback, _cx| {
            playback.set_smooth_switch(stored.smooth_device_switch);
            playback.set_exclusive_output(stored.exclusive_output);
            playback.set_auto_mix(stored.auto_mix.enabled);
        });
        self.sync_analysis_demand(cx);
        self.refresh_preload(cx);
    }

    pub(super) fn sync_preload(&mut self, cx: &mut App) {
        self.sync_preload_inner(false, cx);
    }

    /// 链路重建后重新下发预载，即使下一首的 id 未变。
    pub(super) fn refresh_preload(&mut self, cx: &mut App) {
        self.sync_preload_inner(true, cx);
    }

    fn sync_preload_inner(&mut self, force: bool, cx: &mut App) {
        if force {
            self.preload.invalidate();
        }

        let (state, current, position, output_mode) = {
            let playback = self.playback.read(cx);
            (
                playback.state(),
                playback.current().cloned(),
                playback.position(),
                playback.output_mode(),
            )
        };

        let next = if current.is_some()
            && matches!(state, PlaybackState::Playing | PlaybackState::Paused)
        {
            self.library.read(cx).peek_on_end()
        } else {
            None
        };

        let prefs = self.settings.read(cx).settings().auto_mix;

        // 仅在启用自动混音时按需投递本地曲目的分析任务；远程流无法离线扫描，优雅跳过。
        if prefs.enabled
            && let Some(after) = current.as_ref()
        {
            let upcoming = self.library.read(cx).upcoming(3);
            let analysis = self.analysis.read(cx);
            if !after.is_remote() {
                analysis.request(after, AnalysisPriority::High);
            }
            for track in upcoming.iter().skip(1) {
                if !track.is_remote() {
                    analysis.request(track, AnalysisPriority::Medium);
                }
            }
            if let Some(next_track) = next.as_ref()
                && !next_track.is_remote()
            {
                analysis.request(next_track, AnalysisPriority::Medium);
            }
        }

        let next_payload = match (current.as_ref(), next.as_ref()) {
            (Some(after), Some(next_track)) if !after.is_remote() && !next_track.is_remote() => {
                // 单曲循环（下一首仍是同一曲目）不触发混音，保持无缝直连。
                let plan = if should_plan_mix(prefs.enabled, after, next_track) {
                    let (an_a, an_b) = {
                        let analysis = self.analysis.read(cx);
                        (analysis.get(after.id), analysis.get(next_track.id))
                    };
                    if let (Some(an_a), Some(an_b)) = (an_a, an_b) {
                        let override_plan = self
                            .overrides
                            .read(cx)
                            .get(after.id, next_track.id)
                            .cloned();
                        let min_lead = min_lead(output_mode);
                        let ctx = PlanContext {
                            current_position: position,
                            same_album_consecutive: same_album_consecutive(after, next_track),
                            min_lead,
                        };
                        Some(capstan_analysis::plan(
                            &an_a,
                            &an_b,
                            &prefs,
                            override_plan.as_ref(),
                            ctx,
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };
                // 一并保存完整媒体入口，远程换段时鉴权、续签与权限控制才不会丢。
                let input = self.playback.read(cx).media_input_for(next_track);
                Some(NextTrack {
                    path: next_track.path.clone(),
                    mix: plan,
                    input: Some(input),
                })
            }
            _ => None,
        };

        let Some(after) = current.as_ref() else {
            return;
        };
        let key = preload_key(after, next.as_ref(), next_payload.as_ref());
        if !self.preload.should_dispatch(key) {
            return;
        }

        self.playback.update(cx, |playback, _| {
            playback.preload_next(&after.path, next_payload);
        });
    }

    /// 根据设置、BPM 排序与智能混排状态，动态开启后台分析并按需投递未分析曲目。
    pub(super) fn sync_analysis_demand(&self, cx: &App) {
        let prefs = self.settings.read(cx).settings().auto_mix;
        let (sort_bpm, smart_mix) = {
            let library = self.library.read(cx);
            (library.sort_key() == SortKey::Bpm, library.is_smart_mix())
        };
        let want_background = (prefs.enabled && prefs.background_analyze) || sort_bpm || smart_mix;
        let analysis = self.analysis.read(cx);
        analysis.set_background_enabled(want_background);

        if smart_mix {
            // 智能混排优先分析当前播放队列中的未分析曲目。
            let queue_tracks: Vec<_> = {
                let library = self.library.read(cx);
                let playlist = library.playlist();
                playlist
                    .order()
                    .iter()
                    .filter_map(|id| playlist.by_id(*id).cloned())
                    .collect()
            };
            let fast_cap = queue_tracks.len().min(120);
            analysis.request_batch(&queue_tracks[..fast_cap], AnalysisPriority::Medium);
            if queue_tracks.len() > fast_cap {
                analysis.request_batch(&queue_tracks[fast_cap..], AnalysisPriority::Low);
            }
        }

        if (prefs.enabled && prefs.background_analyze) || sort_bpm {
            self.enqueue_background_analysis(cx);
        }
    }

    /// 将整库可播本地曲目按低优先级投递给分析线程（远程流不参与离线分析）。
    pub(super) fn enqueue_background_analysis(&self, cx: &App) {
        let tracks: Vec<_> = self
            .library
            .read(cx)
            .playlist()
            .tracks()
            .iter()
            .filter(|track| !track.is_remote())
            .cloned()
            .collect();
        self.analysis
            .read(cx)
            .request_batch(&tracks, AnalysisPriority::Low);
    }

    /// 结合分析结果与标签元数据主动编排队列。`upcoming_only` 为真时锁住已播与当前曲，只重排后续待播段。
    pub(super) fn arrange_smart_mix(&mut self, upcoming_only: bool, cx: &mut App) {
        let (order, cursor, playing, seed) = {
            let library = self.library.read(cx);
            if !library.is_smart_mix() {
                return;
            }
            let playlist = library.playlist();
            (
                playlist.order().to_vec(),
                playlist.cursor(),
                library.now_playing(),
                library.seed(),
            )
        };
        if order.len() <= 1 {
            return;
        }
        let has_remote = {
            let library = self.library.read(cx);
            let playlist = library.playlist();
            order.iter().any(|id| {
                playlist
                    .by_id(*id)
                    .is_some_and(capstan_core::Track::is_remote)
            })
        };
        if has_remote {
            return;
        }

        let (prefix_len, anchor) = smart_mix_prefix(&order, cursor, playing, upcoming_only);
        let prefix = &order[..prefix_len];
        let target_ids = &order[prefix_len..];

        let items: Vec<ArrangeItem> = {
            let library = self.library.read(cx);
            let playlist = library.playlist();
            let analysis = self.analysis.read(cx);
            target_ids
                .iter()
                .filter_map(|&id| {
                    let track = playlist.by_id(id)?;
                    Some(match analysis.get(id) {
                        Some(info) => ArrangeItem::from_analysis(
                            id,
                            &info,
                            track.artist.as_deref(),
                            track.album.as_deref(),
                        ),
                        None => ArrangeItem::from_metadata(
                            id,
                            track.bpm_tag,
                            track.artist.as_deref(),
                            track.album.as_deref(),
                        ),
                    })
                })
                .collect()
        };

        let mut next_order = Vec::with_capacity(order.len());
        next_order.extend_from_slice(prefix);
        next_order.extend(arrange_queue(&items, anchor, seed));

        if next_order != order {
            self.library.update(cx, |library, cx| {
                library.apply_smart_mix_order(next_order, cx);
            });
        }
    }

    /// 一次性按 BPM、调性与能量重排指定自建歌单的持久化成员顺序，并为尚未分析的曲目排入中优先级分析。
    pub(super) fn smart_reorder_collection(&mut self, id: CollectionId, cx: &mut App) {
        let Some((name, members, seed)) = ({
            let library = self.library.read(cx);
            library
                .collection_members(id)
                .map(|(name, members)| (name, members, library.seed()))
        }) else {
            return;
        };

        let (items, missing): (Vec<ArrangeItem>, Vec<capstan_core::Track>) = {
            let library = self.library.read(cx);
            let playlist = library.playlist();
            let analysis = self.analysis.read(cx);
            let mut items = Vec::with_capacity(members.len());
            let mut missing = Vec::new();
            for member_id in members {
                let Some(track) = playlist.by_id(member_id) else {
                    continue;
                };
                if let Some(info) = analysis.get(member_id) {
                    items.push(ArrangeItem::from_analysis(
                        member_id,
                        &info,
                        track.artist.as_deref(),
                        track.album.as_deref(),
                    ));
                } else {
                    missing.push(track.clone());
                    items.push(ArrangeItem::from_metadata(
                        member_id,
                        track.bpm_tag,
                        track.artist.as_deref(),
                        track.album.as_deref(),
                    ));
                }
            }
            (items, missing)
        };

        if items.len() <= 1 {
            self.toast.update(cx, |toast, cx| {
                toast.show_plain("歌单曲目不足，无需重排".to_owned(), cx);
            });
            return;
        }

        let ordered = arrange_queue(&items, None, seed);
        self.library.update(cx, |library, cx| {
            library.apply_collection_order(id, &ordered, cx);
        });

        let missing_count = missing.len();
        if missing_count > 0 {
            self.analysis
                .read(cx)
                .request_batch(&missing, AnalysisPriority::Medium);
        }

        let message = if missing_count == 0 {
            format!("已智能重排歌单「{name}」")
        } else {
            format!("已重排歌单「{name}」（{missing_count} 首分析中，稍后可再排）")
        };
        self.toast
            .update(cx, |toast, cx| toast.show_plain(message, cx));
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use capstan_analysis::{ArrangeItem, arrange_queue};
    use capstan_audio::OutputMode;
    use capstan_core::{Advance, Playlist, Track, TrackId};

    use super::{
        MIN_LEAD_EXCLUSIVE, MIN_LEAD_SHARED, PreloadState, min_lead, preload_key, should_plan_mix,
        smart_mix_prefix,
    };

    fn track(name: &str) -> Track {
        Track::fallback(Path::new(name))
    }

    #[test]
    fn 预载键在下一首变化时失效() {
        let a = track("/m/a.flac");
        let b = track("/m/b.flac");
        let key = preload_key(&a, Some(&b), None);
        assert_eq!(key, preload_key(&a, Some(&b), None), "同一对曲目应去重");
        assert_ne!(key, preload_key(&a, None, None), "清空预载必须重下");
    }

    #[test]
    fn 单曲循环不触发混音规划() {
        let a = track("/m/a.flac");
        assert!(!should_plan_mix(true, &a, &a));
        assert!(should_plan_mix(true, &a, &track("/m/b.flac")));
        assert!(!should_plan_mix(false, &a, &track("/m/b.flac")));
    }

    #[test]
    fn 输出模式决定混音最小提前量() {
        assert_eq!(min_lead(OutputMode::Shared), MIN_LEAD_SHARED);
        assert_eq!(min_lead(OutputMode::Exclusive), MIN_LEAD_EXCLUSIVE);
        assert!(MIN_LEAD_EXCLUSIVE >= Duration::from_secs(1));
    }

    #[test]
    fn 预载状态只在键变化或失效时重发() {
        let a = track("/m/a.flac");
        let b = track("/m/b.flac");
        let mut state = PreloadState::default();
        let key = preload_key(&a, Some(&b), None);
        assert!(state.should_dispatch(key), "首次必须下发");
        assert!(!state.should_dispatch(key), "同一对曲目不得重复下发");
        let changed = preload_key(&a, None, None);
        assert!(state.should_dispatch(changed), "下一首变化必须重下");
        state.invalidate();
        assert!(state.should_dispatch(changed), "链路重建后必须强制重下");
    }

    #[test]
    fn 切歌序列按当前与下一首推进预载() {
        let a = track("/m/a.flac");
        let b = track("/m/b.flac");
        let c = track("/m/c.flac");
        let mut state = PreloadState::default();
        assert!(state.should_dispatch(preload_key(&a, Some(&b), None)));
        assert!(
            state.should_dispatch(preload_key(&b, Some(&c), None)),
            "切到下一首后必须重下"
        );
        assert!(
            state.should_dispatch(preload_key(&c, None, None)),
            "队尾必须清空预载"
        );
        assert!(
            !state.should_dispatch(preload_key(&c, None, None)),
            "重复事件不得重发"
        );
    }

    #[test]
    fn 自动切歌推进队列并同步预载键() {
        let a = track("/m/a.flac");
        let b = track("/m/b.flac");
        let c = track("/m/c.flac");
        let mut playlist = Playlist::new();
        playlist.push([a.clone(), b.clone(), c.clone()]);
        playlist.play_order_index(0);

        let mut state = PreloadState::default();
        let current = playlist.current().cloned().expect("当前曲");
        let next = match playlist.peek_on_end() {
            Advance::To(index) => playlist
                .order()
                .get(index)
                .and_then(|id| playlist.by_id(*id))
                .cloned(),
            Advance::Restart | Advance::Stop => None,
        };
        assert_eq!(current.id, a.id);
        assert_eq!(next.as_ref().map(|track| track.id), Some(b.id));
        assert!(state.should_dispatch(preload_key(&current, next.as_ref(), None)));

        assert_eq!(playlist.on_track_ended(), Advance::To(1));
        let current = playlist.current().cloned().expect("切歌后的当前曲");
        let next = match playlist.peek_on_end() {
            Advance::To(index) => playlist
                .order()
                .get(index)
                .and_then(|id| playlist.by_id(*id))
                .cloned(),
            Advance::Restart | Advance::Stop => None,
        };
        assert_eq!(current.id, b.id);
        assert_eq!(next.as_ref().map(|track| track.id), Some(c.id));
        assert!(
            state.should_dispatch(preload_key(&current, next.as_ref(), None)),
            "切歌后必须按新的当前/下一首重下预载"
        );
    }

    #[test]
    fn 智能混排保留已播前缀并重排待播段() {
        let ids: Vec<_> = [
            "/m/a.flac",
            "/m/b.flac",
            "/m/c.flac",
            "/m/d.flac",
            "/m/e.flac",
        ]
        .into_iter()
        .map(|path| TrackId::from_path(Path::new(path)))
        .collect();
        let items: Vec<_> = ids
            .iter()
            .enumerate()
            .map(|(index, id)| {
                ArrangeItem::from_metadata(
                    *id,
                    Some(120.0 + index as f32 * 4.0),
                    Some("artist"),
                    Some("album"),
                )
            })
            .collect();

        let (prefix, anchor) = smart_mix_prefix(&ids, 2, Some(ids[2]), true);
        let planned = arrange_queue(&items[prefix..], anchor, 7);
        assert_eq!(prefix, 2, "已播段必须保持不动");
        assert_eq!(planned.len(), ids.len() - prefix);
        assert_eq!(planned.first().copied(), Some(ids[2]), "当前曲是编排锚点");
        assert!(planned.iter().all(|id| ids[prefix..].contains(id)));

        let mut full = ids[..prefix].to_vec();
        full.extend(planned);
        assert_eq!(&full[..prefix], &ids[..prefix], "前缀不得被重排");
        assert_eq!(full.len(), ids.len(), "重排不得丢曲目");
    }

    #[test]
    fn 智能混排重排只锁住已播段与当前曲() {
        let ids: Vec<_> = ["/m/a.flac", "/m/b.flac", "/m/c.flac", "/m/d.flac"]
            .into_iter()
            .map(|path| TrackId::from_path(Path::new(path)))
            .collect();

        let (prefix, anchor) = smart_mix_prefix(&ids, 2, Some(ids[2]), true);
        assert_eq!(prefix, 2, "待播重排必须保留前两首");
        assert_eq!(anchor, Some(ids[2]), "当前曲作为编排锚点");

        let (prefix, anchor) = smart_mix_prefix(&ids, 2, Some(ids[2]), false);
        assert_eq!(prefix, 0, "整队重排不保留前缀");
        assert_eq!(anchor, Some(ids[2]), "整队重排仍以当前曲为锚点");
    }

    #[test]
    fn 没有当前曲时智能混排不锁前缀() {
        let ids: Vec<_> = ["/m/a.flac", "/m/b.flac"]
            .into_iter()
            .map(|path| TrackId::from_path(Path::new(path)))
            .collect();
        let (prefix, anchor) = smart_mix_prefix(&ids, 1, None, true);
        assert_eq!(prefix, 0);
        assert_eq!(anchor, None);
    }
}
