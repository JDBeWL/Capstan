//! 上次播放的位置落盘到独立的 `resume.json`，只在 `Settings::resume_position` 打开时读写。

use std::path::PathBuf;

use capstan_core::{Track, TrackId, TrackSource};
use serde::{Deserialize, Serialize};

use crate::persist;

const FILE: &str = "resume.json";

/// 清洗用于落盘的插件曲目快照，剥离有时效性的音频直链，只保留稳定的插件来源标识与展示元数据。
#[must_use]
pub fn sanitize_plugin_track(mut track: Track) -> Option<Track> {
    let (plugin_id, item_id) = track.plugin_origin()?;
    let plugin_id = plugin_id.trim().to_owned();
    let item_id = item_id.trim().to_owned();
    if plugin_id.is_empty() || item_id.is_empty() {
        return None;
    }
    let stable_key = format!("plugin://{plugin_id}/{item_id}");
    track.id = TrackId::from_remote(&stable_key);
    track.path = PathBuf::new();
    track.temporary = true;
    if let TrackSource::Remote {
        url,
        plugin_id: slot_plugin,
        item_id: slot_item,
        ..
    } = &mut track.source
    {
        url.clear();
        *slot_plugin = Some(plugin_id);
        *slot_item = Some(item_id);
    } else {
        return None;
    }
    Some(track)
}

/// 存路径而不是 `TrackId`。`TrackId` 由路径算出，重新导入会变，路径才是跨启动稳定的键。
/// CUE 子轨共用一个音频路径，额外存 `storage_key`（`cue:<歌本>#<轨号>`）才能真正定位到第 k 首。
/// 插件曲目没有本地路径，改存去除了短链 URL 的展示快照，靠 `(plugin_id, item_id)` 稳定恢复。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resume {
    #[serde(default)]
    pub path: PathBuf,
    pub position_ms: u64,
    /// 曲目在库里的唯一键。旧存档没有该字段，恢复时退回按 `path` 匹配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_track: Option<Track>,
}

impl Resume {
    pub fn new(path: impl Into<PathBuf>, position_ms: u64) -> Self {
        Self {
            path: path.into(),
            position_ms,
            storage_key: None,
            plugin_track: None,
        }
    }

    /// 为本地曲目构造续播记录。CUE 子轨写入 `storage_key`，重启后才能恢复到同一轨。
    #[must_use]
    pub fn for_track(track: &Track, position_ms: u64) -> Self {
        let key = track.storage_key().into_owned();
        Self {
            path: track.path.clone(),
            position_ms,
            storage_key: Some(key),
            plugin_track: None,
        }
    }

    /// 为插件曲目构造续播记录（不写入有时效性的音频直链）。
    #[must_use]
    pub fn for_plugin(track: Track, position_ms: u64) -> Option<Self> {
        let track = sanitize_plugin_track(track)?;
        let position_ms = if track.is_live() { 0 } else { position_ms };
        Some(Self {
            path: PathBuf::new(),
            position_ms,
            storage_key: None,
            plugin_track: Some(track),
        })
    }

    /// 读不到（首次启动、文件损坏）就当没有。
    pub fn load() -> Option<Self> {
        persist::load_or_none(FILE)
    }

    /// 写回磁盘。失败只记日志，不影响调用方。
    pub fn save(&self) {
        persist::save_lossy(FILE, self.clone());
    }

    /// 关掉设置项时清掉，否则下次再开会复活一个几个月前的位置。
    pub fn clear() {
        persist::remove_lossy(FILE);
    }
}

#[cfg(test)]
mod tests {
    use super::Resume;
    use std::path::Path;

    #[test]
    fn round_trips_through_json() {
        let resume = Resume::new(Path::new("D:/音乐/a.flac"), 83_000);
        let text = serde_json::to_string(&resume).expect("序列化不该失败");
        let back: Resume = serde_json::from_str(&text).expect("反序列化不该失败");
        assert_eq!(back, resume);
    }

    #[test]
    fn a_corrupt_file_reads_as_nothing() {
        let back: Result<Resume, _> = serde_json::from_str("这不是 JSON");
        assert!(back.is_err(), "坏文件应当解析失败，`load` 据此退回 None");
    }

    #[test]
    fn plugin_track_resume_strips_ephemeral_url_and_round_trips() {
        use capstan_core::Track;
        use std::time::Duration;

        let mut track = Track::remote_plugin(
            "community.netease",
            "song:12345",
            "https://m8.music.126.net/expired-token/song.flac?authSecret=abc",
            "夜航星",
            false,
        )
        .with_cover_url("https://p1.music.126.net/cover.jpg")
        .with_plugin_nav(
            Some("alb:99".to_owned()),
            vec![("不才".to_owned(), "art:7".to_owned())],
        );
        track.artist = Some("不才".to_owned());
        track.album = Some("三体".to_owned());
        track.duration = Some(Duration::from_secs(245));

        let resume = Resume::for_plugin(track.clone(), 92_500).expect("插件曲目应可构造续播记录");
        let saved_track = resume.plugin_track.as_ref().expect("应包含插件曲目快照");
        assert_eq!(
            saved_track.stream_url(),
            Some(""),
            "有时效性的音频直链不得落盘"
        );
        assert_eq!(
            saved_track.plugin_origin(),
            Some(("community.netease", "song:12345"))
        );
        assert_eq!(saved_track.id, track.id);

        let text = serde_json::to_string(&resume).expect("序列化不该失败");
        assert!(!text.contains("authSecret"), "JSON 中不应泄露短链签名");
        let back: Resume = serde_json::from_str(&text).expect("反序列化不该失败");
        assert_eq!(back, resume);

        // 直播流不保留非零续播秒数。
        let live = Track::remote_plugin(
            "community.netease",
            "live:1",
            "https://example.test/live.m3u8",
            "电台",
            true,
        );
        let live_resume = Resume::for_plugin(live, 45_000).expect("直播插件曲目");
        assert_eq!(live_resume.position_ms, 0);

        // 旧版仅有 path 与 position_ms 的本地续播 JSON 仍可无损读回。
        let legacy: Resume =
            serde_json::from_str(r#"{"path":"D:/音乐/a.flac","position_ms":12000}"#)
                .expect("旧版本地续播格式应兼容");
        assert_eq!(legacy.path, Path::new("D:/音乐/a.flac"));
        assert_eq!(legacy.position_ms, 12_000);
        assert!(legacy.plugin_track.is_none());
    }
}
