//! `resume.json` 与 `plugin-queue.json` 的读写策略，管什么时候写、什么时候装回来。
//! 存盘形状分别在 [`crate::resume`] 与 [`crate::queue_store`]。

use std::time::Duration;

use capstan_plugin_host::PluginHostManager;

use crate::components::SettingsEntity;
use crate::entities::{LibraryEntity, PlaybackEntity};
use crate::platform::*;

/// 播放中兜底写一次 `resume.json` 的间隔。强杀和崩溃拿不到退出回调，损失得限制在一格以内。
pub(super) const RESUME_INTERVAL: Duration = Duration::from_secs(15);

/// 把「正在播哪首、播到哪」写进 `resume.json`。设置项关着就一个字都不写。
/// 本地曲目按文件路径保存，插件曲目按去除了短链的 `(plugin_id, item_id)` 快照保存。
pub(super) fn save_resume(
    playback: &Entity<PlaybackEntity>,
    settings: &Entity<SettingsEntity>,
    cx: &mut App,
) {
    if !settings.read(cx).settings().resume_position {
        return;
    }
    let playback = playback.read(cx);
    let Some(track) = playback.current() else {
        return;
    };
    let position_ms = if track.is_live() {
        0
    } else {
        u64::try_from(playback.position().as_millis()).unwrap_or(u64::MAX)
    };
    if track.plugin_origin().is_some() {
        if let Some(resume) = crate::resume::Resume::for_plugin(track.clone(), position_ms) {
            resume.save();
        }
        return;
    }
    if track.is_remote() || track.path.as_os_str().is_empty() {
        return;
    }
    crate::resume::Resume::for_track(track, position_ms).save();
}

/// 启动时把上次退出前的插件播放队列装回内存（不混入本地曲库、不覆盖本地 `queue.json`）。
/// 安全模式或插件被临时停用时保留磁盘快照不清理，仅在所有条目对应插件均已卸载时清掉失效快照。
pub(super) fn restore_plugin_queue(
    library: &Entity<LibraryEntity>,
    plugin_host: Option<&PluginHostManager>,
    cx: &mut App,
) {
    let Some(stored) = crate::queue_store::load_plugin_queue() else {
        return;
    };
    let Some(host) = plugin_host else {
        return;
    };
    if host.safe_mode().enabled {
        return;
    }
    let mut kept = Vec::with_capacity(stored.tracks.len());
    let mut any_installed = false;
    for track in stored.tracks {
        let Some((plugin_id, _)) = track.plugin_origin() else {
            continue;
        };
        if host.has_plugin(plugin_id) {
            any_installed = true;
        }
        if host.is_plugin_enabled(plugin_id) {
            kept.push(track);
        }
    }
    if kept.is_empty() {
        if !any_installed {
            crate::queue_store::save_plugin_queue(None);
        }
        return;
    }
    library.update(cx, |library, cx| {
        library.restore_plugin_queue(kept, stored.order, stored.current_id, cx);
    });
}

/// 启动时把上次那首装回来、停在上次那一秒，不自动开播。
/// 插件曲目走延迟恢复（先静默恢复展示元信息与进度，等首次播放再解析最新流地址）。
pub(super) fn restore_resume(
    playback: &Entity<PlaybackEntity>,
    library: &Entity<LibraryEntity>,
    plugin_host: Option<&PluginHostManager>,
    cx: &mut App,
) {
    let Some(resume) = crate::resume::Resume::load() else {
        return;
    };
    if let Some(raw_track) = resume.plugin_track {
        let Some(track) = crate::resume::sanitize_plugin_track(raw_track) else {
            crate::resume::Resume::clear();
            return;
        };
        let Some((plugin_id, _)) = track.plugin_origin() else {
            crate::resume::Resume::clear();
            return;
        };
        let Some(host) = plugin_host else {
            return;
        };
        if host.safe_mode().enabled {
            return;
        }
        if !host.is_plugin_enabled(plugin_id) {
            if !host.has_plugin(plugin_id) {
                crate::resume::Resume::clear();
            }
            return;
        }
        let id = track.id;
        let resolved = library.read(cx).playlist().by_id(id).cloned();
        let track = if let Some(existing) = resolved {
            existing
        } else {
            // 没有对应队列快照时补建单曲插件队列，确保队列面板与底栏高亮一致。
            library.update(cx, |library, cx| {
                library.restore_plugin_queue(vec![track.clone()], Vec::new(), Some(id), cx);
            });
            track
        };
        let position = Duration::from_millis(resume.position_ms);
        library.update(cx, |library, cx| {
            library.set_now_playing(Some(id), cx);
            library.sync_playlist_cursor(id, cx);
        });
        playback.update(cx, |playback, cx| {
            playback.restore_deferred_plugin(track, position, cx);
        });
        return;
    }

    // 优先按 `storage_key` 定位。同一镜像的十几条 CUE 子轨共用一个路径，只比路径会永远
    // 恢复到第一轨。旧存档没有该字段时才退回按路径匹配。
    let track = {
        let library = library.read(cx);
        let tracks = library.tracks();
        resume
            .storage_key
            .as_deref()
            .and_then(|key| tracks.iter().find(|track| track.storage_key() == key))
            .or_else(|| tracks.iter().find(|track| track.path == resume.path))
            .cloned()
    };
    let Some(track) = track else {
        // 文件被移走或改名，这条记录留着也没用了。
        crate::resume::Resume::clear();
        return;
    };
    let id = track.id;
    let position = Duration::from_millis(resume.position_ms);
    // 先把曲库高亮与队列光标对准续播曲目，随后 `restore` 发出的 `Restored` 才能查到正确的下一首。
    library.update(cx, |library, cx| {
        library.set_now_playing(Some(id), cx);
        library.sync_playlist_cursor(id, cx);
    });
    // 静默恢复。订阅此时已经建立，普通 `load` 会在播放实体被可变借用时触发根视图回调。
    playback.update(cx, |playback, cx| playback.restore(track, position, cx));
}
