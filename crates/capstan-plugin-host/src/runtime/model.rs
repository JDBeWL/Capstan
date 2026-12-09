//! 插件运行时的数据模型，包含歌词、状态快照、页面条目、来源条目与回调类型别名。

use std::path::PathBuf;
use std::sync::Arc;

use capstan_plugin_api::{MediaItem, NavPage, PermissionSet, PluginKind, SourceStatus};

/// 插件返回的逐字歌词词元。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginLyricWord {
    pub start_ms: u32,
    pub end_ms: u32,
    pub text: String,
}

/// 插件返回的歌词行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginLyricLine {
    pub start_ms: u32,
    pub end_ms: u32,
    pub words: Vec<PluginLyricWord>,
    pub translation: Option<String>,
    pub romaji: Option<String>,
}

/// 插件返回的歌词文档。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginLyricDocument {
    pub lines: Vec<PluginLyricLine>,
    pub offset_ms: i32,
    pub synced: bool,
}

/// 顶栏与底栏状态徽章用的轻量插件运行总览。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PluginStatusOverview {
    pub enabled: usize,
    pub tripped: usize,
    pub load_errors: usize,
    pub safe_mode: bool,
}

/// 自定义字节流在解码阶段失败时的回调。
pub type StreamFailureHook = Arc<dyn Fn(&str) + Send + Sync>;

/// 插件通过宿主凭据接口写入或删除凭据后的回调，参数为插件 ID。
/// 用于推进流缓存代次，避免扫码登录或换账号后仍命中旧缓存。
pub type SecretChangeHook = Arc<dyn Fn(&str) + Send + Sync>;

/// 侧栏或顶栏插件页快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginPageEntry {
    pub plugin_id: String,
    pub plugin_name: String,
    pub page: NavPage,
}

/// 顶栏「音乐来源」切换器消费的已启用音源插件快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginSourceEntry {
    pub plugin_id: String,
    pub name: String,
    pub description: Option<String>,
    pub icon_path: Option<PathBuf>,
    pub accent_color: Option<String>,
    pub status: SourceStatus,
    pub pages: Vec<NavPage>,
}

/// 一次多源搜索中某个插件返回的命中。
#[derive(Clone, Debug, PartialEq)]
pub struct PluginSearchGroup {
    pub plugin_id: String,
    pub plugin_name: String,
    pub items: Vec<MediaItem>,
}

/// 面向 UI 的单插件运行状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginRuntimeState {
    Disabled,
    Ready,
    SafeModeDisabled,
    Tripped { reason: String, failures: u32 },
    LoadError(String),
}

/// 设置插件列表项快照。
#[derive(Clone, Debug)]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: PluginKind,
    pub is_music_source: bool,
    pub description: Option<String>,
    pub author: Option<String>,
    pub icon_path: Option<PathBuf>,
    pub accent_color: Option<String>,
    pub status: Option<SourceStatus>,
    pub enabled: bool,
    pub permissions: String,
    pub permission_set: Option<PermissionSet>,
    pub settings_count: usize,
    pub source_repo: Option<String>,
    pub can_check_update: bool,
    pub runtime_state: PluginRuntimeState,
}
