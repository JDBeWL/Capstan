//! 播放队列落盘到 `queue.json`。存 `Track::storage_key()`，整轨本地曲目就是路径本身
//! （与旧文件完全同形），CUE 子轨是 `cue:<歌本>#<轨号>`，远程曲目是 `remote:` / `plugin:`
//! 前缀。`None` 表示队列跟着曲库走（没有显式队列），文件里写 `null`。
//! `queue-order.json` 只存智能混排产出的顺序，`queue.json` 始终保留混排前的原队列。

use capstan_core::{Track, TrackId};
use serde::{Deserialize, Serialize};

use crate::persist;

const FILE: &str = "queue.json";

/// 智能混排后的播放顺序快照。
const ORDER_FILE: &str = "queue-order.json";

/// 插件临时播放队列快照。与本地 `queue.json` 隔离存储，切回本地队列时清除。
const PLUGIN_QUEUE_FILE: &str = "plugin-queue.json";

#[derive(Serialize, Deserialize)]
struct Stored {
    /// `None` = 队列跟着曲库走。字符串是 `storage_key`，旧文件里就是纯路径。
    paths: Option<Vec<String>>,
}

/// 持久化的插件播放队列，保存去除了时效短链的曲目展示快照、播放顺序与当前光标。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredPluginQueue {
    pub tracks: Vec<Track>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<TrackId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_id: Option<TrackId>,
}

/// 读上次的显式队列。文件不存在、损坏、或本来就跟着曲库走，都返回 `None`。
pub fn load() -> Option<Vec<String>> {
    persist::load_or_none::<Stored>(FILE).and_then(|stored| stored.paths)
}

/// 写回显式队列；`None` 写成 `null`，下次启动继续跟着曲库走。
pub fn save(keys: Option<Vec<String>>) {
    persist::save_lossy(FILE, Stored { paths: keys });
}

/// 读上次混排产出的顺序。未排过或已关闭混排时返回 `None`。
pub fn load_arranged() -> Option<Vec<String>> {
    persist::load_or_none::<Stored>(ORDER_FILE).and_then(|stored| stored.paths)
}

/// 写入混排后的顺序；`None` 写成 `null`。关掉混排时清除，否则下次打开混排会先被这一版覆盖。
pub fn save_arranged(keys: Option<Vec<String>>) {
    persist::save_lossy(ORDER_FILE, Stored { paths: keys });
}

/// 读取上次退出前的插件播放队列快照；无效条目会被过滤，全部无效或不存在时返回 `None`。
pub fn load_plugin_queue() -> Option<StoredPluginQueue> {
    let stored = persist::load_or_none::<StoredPluginQueue>(PLUGIN_QUEUE_FILE)?;
    sanitize_plugin_queue(stored)
}

/// 写回插件播放队列快照；传 `None` 或无有效条目时移除文件，表示当前队列回到本地。
pub fn save_plugin_queue(queue: Option<StoredPluginQueue>) {
    match queue.and_then(sanitize_plugin_queue) {
        Some(stored) => persist::save_lossy(PLUGIN_QUEUE_FILE, stored),
        None => persist::remove_lossy(PLUGIN_QUEUE_FILE),
    }
}

fn sanitize_plugin_queue(stored: StoredPluginQueue) -> Option<StoredPluginQueue> {
    let tracks: Vec<Track> = stored
        .tracks
        .into_iter()
        .filter_map(crate::resume::sanitize_plugin_track)
        .collect();
    if tracks.is_empty() {
        return None;
    }
    let valid_ids: std::collections::HashSet<TrackId> = tracks.iter().map(|t| t.id).collect();
    let order: Vec<TrackId> = stored
        .order
        .into_iter()
        .filter(|id| valid_ids.contains(id))
        .collect();
    let current_id = stored.current_id.filter(|id| valid_ids.contains(id));
    Some(StoredPluginQueue {
        tracks,
        order,
        current_id,
    })
}

#[cfg(test)]
mod tests {
    // 不写 `use super::*`，`crate::platform::*` 带进来的 gpui `test` 宏会遮蔽内置 `#[test]`。
    use super::Stored;

    /// 「跟着曲库走」与「显式队列」必须在落盘形状上分得开，否则重启时会多出一条空队列。
    #[test]
    fn 跟着曲库走和有显式队列在落盘形状上分得开() {
        let following: Stored = serde_json::from_str(r#"{"paths":null}"#).expect("null 要能读");
        assert!(following.paths.is_none());

        let explicit: Stored =
            serde_json::from_str(r#"{"paths":["D:/m/a.flac","D:/m/b.flac"]}"#).expect("数组要能读");
        assert_eq!(explicit.paths.map(|paths| paths.len()), Some(2));
    }

    #[test]
    fn plugin_queue_sanitizes_urls_and_drops_invalid_entries() {
        use super::{StoredPluginQueue, sanitize_plugin_queue};
        use capstan_core::{Track, TrackId};
        use std::path::Path;

        let song_a = Track::remote_plugin(
            "community.netease",
            "song:1",
            "https://cdn.example/secret-1.flac",
            "A",
            false,
        );
        let song_b = Track::remote_plugin(
            "community.netease",
            "song:2",
            "https://cdn.example/secret-2.flac",
            "B",
            false,
        );
        let local = Track::fallback(Path::new("D:/m/local.flac"));
        let orphan_id = TrackId::from_remote("plugin://community.netease/song:999");

        let cleaned = sanitize_plugin_queue(StoredPluginQueue {
            tracks: vec![song_a.clone(), local, song_b.clone()],
            order: vec![song_b.id, orphan_id, song_a.id],
            current_id: Some(song_b.id),
        })
        .expect("有效插件队列应保留");

        assert_eq!(cleaned.tracks.len(), 2);
        assert!(cleaned.tracks.iter().all(|t| t.stream_url() == Some("")));
        assert_eq!(cleaned.order, vec![song_b.id, song_a.id]);
        assert_eq!(cleaned.current_id, Some(song_b.id));

        let json = serde_json::to_string(&cleaned).expect("序列化");
        assert!(!json.contains("secret-1"));
        let back: StoredPluginQueue = serde_json::from_str(&json).expect("反序列化");
        assert_eq!(back, cleaned);
    }
}
