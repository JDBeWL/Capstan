//! 宿主向插件广播的生命周期事件。发布与订阅必须是非阻塞的：
//! 宿主把事件投进有界队列，插件在自己的 epoch 预算内消费，拖慢或崩溃都只影响插件自身。

use serde::{Deserialize, Serialize};

use crate::id::PluginId;
use crate::media::{MediaItemId, TrackRef};

/// 播放状态。`Buffering` 是流媒体新增态，本地文件不会进入。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackState {
    Stopped,
    Buffering,
    Playing,
    Paused,
}

impl PlaybackState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Buffering => "buffering",
            Self::Playing => "playing",
            Self::Paused => "paused",
        }
    }
}

/// 事件负载。`kind` 与插件清单里的订阅项同名。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostEvent {
    TrackChanged {
        track: TrackRef,
        title: String,
        #[serde(default)]
        artist: Option<String>,
        #[serde(default)]
        album: Option<String>,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    PlaybackStateChanged {
        state: PlaybackState,
        position_ms: u64,
    },
    /// 低频节流后的进度推送（默认 1 Hz），给 Scrobbler 与歌词导出用。
    PositionTick {
        position_ms: u64,
    },
    TrackFinished {
        track: TrackRef,
        played_ms: u64,
    },
    LikeToggled {
        track: TrackRef,
        liked: bool,
    },
    QueueChanged {
        length: usize,
    },
    LibraryUpdated {
        added: usize,
        removed: usize,
    },
    ThemeChanged {
        theme_id: String,
        appearance: String,
    },
    /// 流媒体地址即将过期，插件可提前预热下一次 `resolve-stream`。
    StreamExpiringSoon {
        plugin_id: PluginId,
        item_id: MediaItemId,
        expires_at_unix: u64,
    },
}

impl HostEvent {
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::TrackChanged { .. } => "track_changed",
            Self::PlaybackStateChanged { .. } => "playback_state_changed",
            Self::PositionTick { .. } => "position_tick",
            Self::TrackFinished { .. } => "track_finished",
            Self::LikeToggled { .. } => "like_toggled",
            Self::QueueChanged { .. } => "queue_changed",
            Self::LibraryUpdated { .. } => "library_updated",
            Self::ThemeChanged { .. } => "theme_changed",
            Self::StreamExpiringSoon { .. } => "stream_expiring_soon",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HostEvent, PlaybackState};

    #[test]
    fn event_kinds_are_stable_snake_case() {
        let event = HostEvent::PlaybackStateChanged {
            state: PlaybackState::Buffering,
            position_ms: 0,
        };
        assert_eq!(event.kind(), "playback_state_changed");

        let json = serde_json::to_value(&event).expect("序列化");
        assert_eq!(json["kind"], "playback_state_changed");
        assert_eq!(json["state"], "buffering");
    }
}
