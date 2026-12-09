//! 根视图上的动作。一次用户意图落到多个实体上，这里不持有状态。

use std::sync::Arc;
use std::time::Duration;

use capstan_core::{CollectionId, SortKey, Track, TrackId};

use crate::entities::{LibraryEntity, PlaybackEntity, PlaybackState, Step};
use crate::platform::*;
use crate::shell::ShellEntity;

use super::RootView;

/// 键盘焦点是否落在可 Tab 到的控件上。gpui 内建会将 Enter / Space 转为聚焦控件自身的 `on_click`，
/// 而这两个键已绑定播放动作；鼠标点击按钮同样留下焦点，故还需判定「上一次输入为键盘」。
pub(super) fn control_has_focus(window: &Window, cx: &App) -> bool {
    window.last_input_was_keyboard() && window.focused(cx).is_some_and(|handle| handle.tab_stop)
}

impl RootView {
    /// 什么都没装载时音频线程会忽略 `PlayerCommand::TogglePlay`，所以这里先送一首进播放器。
    /// 队列走到头后也要补回 `now_playing`，否则列表一行都不亮。
    /// 启动延迟恢复的插件曲目在首次点击播放时才按需解析最新流地址并跳转到保存的进度。
    pub(super) fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if let Some((track, seek_pos)) = self.playback.read(cx).deferred_plugin_resume() {
            let id = track.id;
            self.library
                .update(cx, |library, cx| library.set_now_playing(Some(id), cx));
            self.play_plugin_track_at(track, seek_pos, cx);
            return;
        }

        let (current, stopped) = {
            let playback = self.playback.read(cx);
            (
                playback.current().map(|track| track.id),
                playback.state() == PlaybackState::Stopped,
            )
        };

        if let Some(id) = current {
            if stopped {
                self.library
                    .update(cx, |library, cx| library.set_now_playing(Some(id), cx));
            }
            self.playback.update(cx, PlaybackEntity::toggle_play);
            return;
        }

        // 什么都没装载时不能走「光标那一首」，光标完全可能停在一首引擎播不了的曲目上
        // （列表里它们照常显示、置灰），那时按空格只该得到一条提示。
        self.library.update(cx, LibraryEntity::play_first_playable);
    }

    /// 队列推进时同步 `now_playing`，否则高亮停在上一首；插件队列曲目在此按需解析流地址。
    pub(super) fn apply_step(&mut self, step: Step, cx: &mut Context<Self>) {
        match step {
            Step::Play(track) => {
                let id = track.id;
                self.library
                    .update(cx, |library, cx| library.set_now_playing(Some(id), cx));
                self.play_track_or_plugin(track, cx);
            }
            Step::Restart => {
                if let Some((track, _)) = self.playback.read(cx).deferred_plugin_resume() {
                    self.play_plugin_track_at(track, Duration::ZERO, cx);
                } else {
                    self.controller.apply_step(step, cx);
                }
            }
            Step::Stop => {
                self.controller.apply_step(step, cx);
            }
        }
    }

    /// 统一播放入口，本地曲目直交播放实体，插件队列曲目在后台解析最新流地址后交由原生音频引擎。
    pub(super) fn play_track_or_plugin(&mut self, track: Track, cx: &mut Context<Self>) {
        if track.plugin_origin().is_some() {
            self.play_plugin_track_at(track, Duration::ZERO, cx);
            return;
        }
        self.playback
            .update(cx, |playback, cx| playback.load(track, true, cx));
    }

    /// 解析插件曲目的最新播放地址并从 `start_position` 起播。
    pub(super) fn play_plugin_track_at(
        &mut self,
        track: Track,
        start_position: Duration,
        cx: &mut Context<Self>,
    ) {
        if let Some((plugin_id, item_id)) = track.plugin_origin() {
            let plugin_id = plugin_id.to_owned();
            let item_id = item_id.to_owned();
            if let Some(host) = self.plugin_host.clone() {
                crate::components::plugin_page::resolve_and_play_plugin_track_at(
                    host,
                    plugin_id,
                    item_id,
                    &track,
                    start_position,
                    self.playback.clone(),
                    self.toast.clone(),
                    cx,
                );
                return;
            }
            self.toast.update(cx, |toast, cx| {
                toast.show_plain("插件运行时未启用，无法播放该来源曲目".to_owned(), cx);
            });
            return;
        }
        self.playback
            .update(cx, |playback, cx| playback.load(track, true, cx));
    }

    /// 让音频线程预载下一首。下一首的口径必须与自然播完一致，故取 `peek_on_end`。
    /// 仅在 `(当前曲, 下一曲)` 变化时下发；槽位替换不影响正在播放的段。
    pub(super) fn sync_preload(&mut self, cx: &mut Context<Self>) {
        self.controller.sync_preload(cx);
    }

    /// 链路重建后重新下发预载，即使下一首的 id 未变。seek、换设备与换输出模式
    /// 都会重建，新链路上没有预载。
    pub(super) fn refresh_preload(&mut self, cx: &mut Context<Self>) {
        self.controller.refresh_preload(cx);
    }

    /// 分析完成时同步 BPM 到曲库，按需刷新 BPM 排序、智能混排待播队列与混音预载。
    pub(super) fn on_analysis_ready(&mut self, id: TrackId, cx: &mut Context<Self>) {
        if let Some(bpm) = self.analysis.read(cx).get(id).map(|a| a.bpm) {
            // 整库分析时每 100ms 会落一批结果。逐首写曲库并 notify 会让所有观察者
            // 每首重绘一次；先攒起来，短防抖后一次 `set_analyzed_bpms`。
            self.queue_analysis_bpm(id, bpm, cx);
        }

        let in_upcoming_smart_mix = {
            let library = self.library.read(cx);
            if library.is_smart_mix() {
                let order = library.playlist().order();
                let cursor = library.playlist().cursor();
                order.get(cursor..).is_some_and(|tail| tail.contains(&id))
            } else {
                false
            }
        };
        if in_upcoming_smart_mix {
            self.schedule_smart_mix_refresh(cx);
        }

        let current_id = self.playback.read(cx).current().map(|t| t.id);
        let next_id = self.library.read(cx).peek_on_end().map(|t| t.id);
        if current_id == Some(id) || next_id == Some(id) {
            self.refresh_preload(cx);
        }
    }

    /// 把一首分析结果并入待提交队列，并重启 120ms 防抖窗口。
    pub(super) fn queue_analysis_bpm(&mut self, id: TrackId, bpm: f32, cx: &mut Context<Self>) {
        if let Some(entry) = self
            .pending_bpms
            .iter_mut()
            .find(|(pending, _)| *pending == id)
        {
            entry.1 = bpm;
        } else {
            self.pending_bpms.push((id, bpm));
        }

        // 已有定时器时不再重置。分析泵每 100ms 落一批，如果每批都取消上一个 120ms
        // 定时器，结果持续到达时可能永远等不到 flush。
        if self.bpm_flush.is_some() {
            return;
        }

        let executor = cx.background_executor().clone();
        self.bpm_flush = Some(cx.spawn(async move |this, cx| {
            executor.timer(Duration::from_millis(120)).await;
            this.update(cx, |this, cx| {
                this.bpm_flush = None;
                let pending = std::mem::take(&mut this.pending_bpms);
                if pending.is_empty() {
                    return;
                }
                let changed = this
                    .library
                    .update(cx, |library, cx| library.set_analyzed_bpms(pending, cx));
                if changed && this.library.read(cx).sort_key() == SortKey::Bpm {
                    this.schedule_bpm_resort(cx);
                }
            })
            .ok();
        }));
    }

    /// 磁盘分析缓存批量恢复完成，一次性写入 BPM、同步当前排序，并补派未分析曲目。
    pub(super) fn on_analysis_hydrated(&mut self, bpms: &[(TrackId, f32)], cx: &mut Context<Self>) {
        if !bpms.is_empty() {
            let changed = self.library.update(cx, |library, cx| {
                library.set_analyzed_bpms(bpms.iter().copied(), cx)
            });
            if changed && self.library.read(cx).sort_key() == SortKey::Bpm {
                self.library.update(cx, LibraryEntity::apply_current_sort);
            }
        }
        // 启动时不重排智能混排。队列按 `queue.json` 原样恢复，即用户退出前看到的顺序；
        // 此处若按刚恢复的分析结果再编排一遍，等于每次启动都改动一次队列。
        // 需要新顺序时可点队列面板的重排按钮（`reroll_smart_mix`），播放中也会自动刷新待播尾部。
        self.sync_analysis_demand(cx);
        self.refresh_preload(cx);
    }

    pub(super) fn sync_analysis_demand(&self, cx: &App) {
        self.controller.sync_analysis_demand(cx);
    }

    pub(super) fn arrange_smart_mix(&mut self, upcoming_only: bool, cx: &mut Context<Self>) {
        self.controller.arrange_smart_mix(upcoming_only, cx);
    }

    pub(super) fn smart_reorder_collection(&mut self, id: CollectionId, cx: &mut Context<Self>) {
        self.controller.smart_reorder_collection(id, cx);
    }

    #[allow(clippy::used_underscore_binding)]
    fn schedule_bpm_resort(&mut self, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        self._bpm_sort_task = Some(cx.spawn(async move |this, cx| {
            executor.timer(Duration::from_millis(800)).await;
            let _ = this.update(cx, |this, cx| {
                this._bpm_sort_task = None;
                if this.library.read(cx).sort_key() == SortKey::Bpm {
                    this.library.update(cx, LibraryEntity::apply_current_sort);
                }
            });
        }));
    }

    #[allow(clippy::used_underscore_binding)]
    fn schedule_smart_mix_refresh(&mut self, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        self._smart_mix_task = Some(cx.spawn(async move |this, cx| {
            executor.timer(Duration::from_millis(1200)).await;
            let _ = this.update(cx, |this, cx| {
                this._smart_mix_task = None;
                if this.library.read(cx).is_smart_mix() {
                    this.arrange_smart_mix(true, cx);
                }
            });
        }));
    }

    /// 打开指定两首曲目的过渡编辑器弹窗。
    pub(super) fn open_mix_editor(&mut self, a_id: TrackId, b_id: TrackId, cx: &mut Context<Self>) {
        let pair = {
            let library = self.library.read(cx);
            let playlist = library.playlist();
            playlist
                .by_id(a_id)
                .cloned()
                .zip(playlist.by_id(b_id).cloned())
        };
        let Some((track_a, track_b)) = pair else {
            return;
        };
        if track_a.is_remote() || track_b.is_remote() {
            return;
        }
        self.mix_editor
            .update(cx, |editor, cx| editor.open(track_a, track_b, cx));
        cx.notify();
    }

    pub(super) fn nudge_seek(&mut self, delta: i64, cx: &mut Context<Self>) {
        self.playback.update(cx, |playback, cx| {
            let current = playback.position().as_millis() as i64;
            let total = playback.duration().as_millis() as i64;
            let target = (current + delta).clamp(0, total.max(0)) as u64;
            playback.seek(Duration::from_millis(target), cx);
        });
    }

    pub(super) fn remove_focused(&mut self, cx: &mut Context<Self>) {
        let removed = self.library.update(cx, LibraryEntity::remove_focused);
        if let Some((track, index)) = removed {
            self.offer_remove_undo(track, index, cx);
        }
    }

    /// 弹「已移除 + 撤销」，撤销时把曲目插回原处。
    /// 闭包要 `'static`，所以把 `Entity` 句柄克隆进去。
    pub(super) fn offer_remove_undo(
        &mut self,
        track: capstan_core::Track,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let title = track.title.clone();
        let library = self.library.clone();

        self.toast.update(cx, |toast, cx| {
            toast.show_undo(
                format!("已移除《{title}》"),
                move |_window, cx| {
                    // 撤销只动曲库，正在播的音频不受影响。
                    library.update(cx, |library, cx| library.restore(&track, index, cx));
                },
                cx,
            );
        });
    }

    pub(super) fn offer_clear_undo(
        &mut self,
        tracks: Vec<capstan_core::Track>,
        cx: &mut Context<Self>,
    ) {
        let count = tracks.len();
        let library = self.library.clone();

        self.toast.update(cx, |toast, cx| {
            toast.show_undo(
                format!("已清空曲库（{count} 首）"),
                move |_window, cx| {
                    library.update(cx, |library, cx| library.restore_all(tracks, cx));
                },
                cx,
            );
        });
    }

    /// 按曲目串行同步插件红心。等待期间用户再次点击只更新任务里的最新意图，
    /// 本次请求完成后再补发一次，保证远端最终状态与界面一致。
    pub(super) fn spawn_plugin_like_sync(&mut self, id: TrackId, cx: &mut Context<Self>) {
        let Some(job) = self.plugin_like_jobs.get(&id) else {
            return;
        };
        let plugin_id = job.plugin_id.clone();
        let item_id = job.item_id.clone();
        let initial = job.desired;
        let Some(host) = self.plugin_host.clone() else {
            self.plugin_like_jobs.remove(&id);
            return;
        };
        let source_name = crate::components::plugin_page::plugin_display_name(&host, &plugin_id);
        let library = self.library.clone();
        let shell = self.shell.clone();
        let toast = self.toast.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let mut desired = initial;
            loop {
                let sent = desired;
                let sync_host = Arc::clone(&host);
                let sync_plugin = plugin_id.clone();
                let sync_item = item_id.clone();
                let result = executor
                    .spawn(async move { sync_host.sync_like(&sync_plugin, &sync_item, sent) })
                    .await;
                let next = this.update(cx, |this, cx| match result {
                    Ok(()) => {
                        let _ = shell.update(cx, ShellEntity::bump_plugin_catalog);
                        let msg = if sent {
                            format!("已同步到{source_name}「我喜欢的音乐」")
                        } else {
                            format!("已从{source_name}「我喜欢的音乐」移除")
                        };
                        toast.update(cx, |toast, cx| toast.show_plain(msg, cx));
                        // 请求期间用户又改了回去，保留任务并补发最新意图。
                        if let Some(job) = this.plugin_like_jobs.get(&id)
                            && job.desired != sent
                        {
                            desired = job.desired;
                            return Some(());
                        }
                        this.plugin_like_jobs.remove(&id);
                        None
                    }
                    Err(error) => {
                        // 失败时远端仍是本轮请求前的状态，界面回滚到 `!sent` 即与之一致；
                        // 期间积攒的新意图不再补发，避免基于错误前提继续翻转。
                        library.update(cx, |lib, cx| {
                            lib.set_remote_like(id, !sent, cx);
                        });
                        let reason =
                            crate::components::plugin_page::format_plugin_host_error(&error);
                        toast.update(cx, |toast, cx| {
                            toast.show_plain(format!("同步到{source_name}喜欢失败：{reason}"), cx);
                        });
                        this.plugin_like_jobs.remove(&id);
                        None
                    }
                });
                match next {
                    Ok(Some(())) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }
}
