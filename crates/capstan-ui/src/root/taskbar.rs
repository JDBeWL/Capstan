//! 任务栏联动，负责窗口标题、缩略图封面、缩略图按钮与点击分发。
//! 窗口过程把点击放进队列，这里在 UI 线程异步接收；Windows 之外整体是空实现。

use std::sync::{Arc, OnceLock};

use capstan_core::{Track, playlist::Advance};
use capstan_taskbar::{Art, Availability, Labels, Taskbar, TaskbarAction};

use crate::cover::{CoverKey, TASKBAR_BUCKET};
use crate::icon::Glyph;
use crate::platform::*;

use super::RootView;

const APP_TITLE: &str = "Capstan";
const FALLBACK_PNG: &[u8] = include_bytes!("../../assets/brand/capstan-mark-128.png");

impl RootView {
    /// 挂上任务栏集成。失败只影响缩略图，不影响窗口与播放。
    pub(super) fn attach_taskbar(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(hwnd) = window_hwnd(window) else {
            return;
        };
        let labels = Labels {
            prev: Glyph::SkipBack.label(),
            play: Glyph::Play.label(),
            pause: Glyph::Pause.label(),
            next: Glyph::SkipForward.label(),
            like: Glyph::Heart.label(),
            unlike: Glyph::HeartFilled.label(),
        };
        let Some(taskbar) = Taskbar::attach(hwnd, labels) else {
            log::warn!("任务栏集成不可用，使用默认缩略图");
            return;
        };

        let actions = taskbar.actions();
        self.taskbar = Some(taskbar);
        self.spawn_taskbar_pump(actions, cx);
        self.sync_taskbar_track(cx);
    }

    #[allow(clippy::used_underscore_binding)]
    fn spawn_taskbar_pump(
        &mut self,
        actions: async_channel::Receiver<TaskbarAction>,
        cx: &mut Context<Self>,
    ) {
        self._taskbar_pump = Some(cx.spawn(async move |this, cx| {
            // 点击由窗口过程直接写入通道，空闲时协程挂起，不再每 50ms 轮询队列。
            while let Ok(first) = actions.recv().await {
                let mut pending = vec![first];
                while let Ok(action) = actions.try_recv() {
                    pending.push(action);
                }
                if this
                    .update(cx, |view, cx| view.handle_taskbar_actions(pending, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn handle_taskbar_actions(&mut self, actions: Vec<TaskbarAction>, cx: &mut Context<Self>) {
        for action in actions {
            match action {
                TaskbarAction::Prev => {
                    let step = self.library.update(cx, |library, _| library.step_prev());
                    self.apply_step(step, cx);
                }
                TaskbarAction::Next => {
                    let step = self.library.update(cx, |library, _| library.step_next());
                    self.apply_step(step, cx);
                }
                TaskbarAction::TogglePlay => self.toggle_play(cx),
                TaskbarAction::ToggleLike => {
                    let Some(id) = self.playback.read(cx).current().map(|track| track.id) else {
                        continue;
                    };
                    self.library
                        .update(cx, |library, cx| library.toggle_like(id, cx));
                    self.sync_taskbar_state(cx);
                }
            }
        }
    }

    /// 换曲后同步工具栏状态与缩略图。
    pub(super) fn sync_taskbar_track(&mut self, cx: &mut Context<Self>) {
        let Some(taskbar) = &self.taskbar else {
            return;
        };
        let current = self.playback.read(cx).current().cloned();
        if let Some(track) = &current {
            self.sync_taskbar_cover(track, cx);
        } else {
            taskbar.set_shared_art(fallback_art());
        }
        self.sync_taskbar_state(cx);
    }

    pub(super) fn sync_taskbar_state(&mut self, cx: &App) {
        let Some(taskbar) = &self.taskbar else {
            return;
        };
        let playback = self.playback.read(cx);
        let library = self.library.read(cx);
        let current = playback.current();
        let availability = Availability {
            prev: match library.playlist().peek_prev() {
                Advance::To(_) => true,
                Advance::Restart => current.is_some(),
                Advance::Stop => false,
            },
            play: current.is_some() || library.first_playable_id().is_some(),
            next: matches!(library.playlist().peek_next(), Advance::To(_)),
            like: current.is_some(),
        };
        let liked = current.is_some_and(|track| library.is_liked(cx, track.id));
        taskbar.set_controls(availability, playback.is_playing(), liked);
    }

    /// 缓存里已有任务栏档位就直接用，没有就按曲目来源请求；请求期间先挂着品牌标。
    fn sync_taskbar_cover(&mut self, track: &Track, cx: &mut Context<Self>) {
        let key = CoverKey::Track(track.id, TASKBAR_BUCKET);
        let cached = self.covers.read(cx).ready_key(key);
        if let Some(taskbar) = &self.taskbar {
            taskbar.set_shared_art(
                cached
                    .as_deref()
                    .and_then(art_from_image)
                    .map(Arc::new)
                    .or_else(fallback_art),
            );
        }
        if cached.is_some() {
            return;
        }

        if self.covers.read(cx).is_missing_key(key) {
            return;
        }
        self.covers.update(cx, |covers, cx| {
            covers.request_track_bucket(track, TASKBAR_BUCKET, cx);
        });
    }

    /// 封面解码完成。只认任务栏档位与当前曲，迟到的旧曲目事件直接丢弃。
    pub(super) fn on_cover_ready(&mut self, key: CoverKey, cx: &App) {
        let current = self.playback.read(cx).current().map(|track| track.id);
        if current.map(|id| CoverKey::Track(id, TASKBAR_BUCKET)) != Some(key) {
            return;
        }
        let Some(image) = self.covers.read(cx).ready_key(key) else {
            return;
        };
        if let Some(taskbar) = &self.taskbar {
            taskbar.set_shared_art(art_from_image(&image).map(Arc::new).or_else(fallback_art));
        }
    }

    /// 窗口标题与缩略图头部共用的名字。
    pub(super) fn taskbar_title(&self, cx: &App) -> String {
        self.playback
            .read(cx)
            .current()
            .map_or_else(|| APP_TITLE.to_owned(), track_title)
    }
}

fn track_title(track: &Track) -> String {
    match track.artist.as_deref().filter(|artist| !artist.is_empty()) {
        Some(artist) => format!("{} - {artist}", track.title),
        None => track.title.clone(),
    }
}

fn art_from_image(image: &RenderImage) -> Option<Art> {
    let bytes = image.as_bytes(0)?;
    let size = image.size(0);
    Some(Art {
        width: u32::try_from(size.width.0).ok()?,
        height: u32::try_from(size.height.0).ok()?,
        bgra: bytes.to_vec(),
    })
}

/// 无曲目或没有封面时的缩略图。PNG 只解一次，后续共享像素。
fn fallback_art() -> Option<Arc<Art>> {
    static FALLBACK: OnceLock<Option<Arc<Art>>> = OnceLock::new();
    FALLBACK
        .get_or_init(|| {
            let image = image::load_from_memory(FALLBACK_PNG).ok()?.to_rgba8();
            let (width, height) = image.dimensions();
            let mut bgra = image.into_raw();
            for pixel in bgra.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            Some(Arc::new(Art {
                width,
                height,
                bgra,
            }))
        })
        .as_ref()
        .map(Arc::clone)
}
