//! 设置面板的只读数据快照。面板不持有播放、外壳或曲库实体；根视图在相关实体变化
//! 时收集快照并推入，因此面板只依赖设置实体，渲染与命令都保持单向。

use std::path::PathBuf;

/// 音乐目录及其曲目数。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootSnapshot {
    pub path: PathBuf,
    pub count: usize,
}

/// 曲库统计与导入区所需的数据。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LibrarySnapshot {
    pub tracks: usize,
    pub albums: usize,
    pub artists: usize,
    pub liked: usize,
    pub followed: usize,
    pub recent: usize,
    pub collections: usize,
    pub roots: Vec<RootSnapshot>,
    pub scanning: bool,
}

impl LibrarySnapshot {
    pub fn has_tracks(&self) -> bool {
        self.tracks > 0
    }
}

/// 设置面板一帧所需的全部外部状态。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettingsSnapshot {
    pub exclusive_output: bool,
    pub output_detail: String,
    pub endpoint: Option<String>,
    pub wide: bool,
    pub nav_is_settings: bool,
    pub active_plugin_id: Option<String>,
    pub library: LibrarySnapshot,
}
