//! 设置面板。每项平铺成「标题 + 一组互斥选项」，最多三个选项；另有只读的快捷键一览与数据统计。

use std::path::PathBuf;
use std::rc::Rc;

use crate::common::anim;
use crate::common::button::{ButtonKind, TAB_STOP, button_shell, text_button_animated};
use crate::common::thousands;
use crate::icon::{Glyph, icon};
use crate::persist::{CacheScope, CacheUsage, ClearReport, data_dir};
use crate::platform::*;
use crate::settings::{CacheBudget, LyricSize, Settings};
use crate::shell::{Density, NavSection, PanelTab};
use crate::theme;
use capstan_analysis::{StylePreference, TransitionLength, TrimLevel};
use capstan_audio::CurvePreset;
use capstan_lyrics::LyricProvider;

mod appearance;
mod audio;
mod automix;
mod data;
mod plugins;
mod state;

pub use crate::entities::SettingsEntity;
pub(crate) use appearance::WIDE_MIN;
pub use data::{LibrarySnapshot, RootSnapshot, SettingsSnapshot};

/// 设置面板向外发出的命令。面板只负责收集意图，曲库与导航由根视图执行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsPanelEvent {
    Close,
    ForgetRoot(PathBuf),
    ImportFolder,
    Rescan,
    RefreshTags,
    /// 在设置页内进入单插件详情子页，或传入 `None` 返回设置总览。
    SelectPlugin(Option<String>),
    /// 某个插件已卸载，由根视图同步清理导航历史与当前子页引用。
    PluginUninstalled(String),
    /// 插件安装、启停、登录或配置变更，由根视图统一刷新来源、页面与歌词提供方。
    PluginsChanged,
    /// 请求根视图展示轻量提示文案。
    ShowToast(String),
    /// 缓存根目录已切换并迁移完成，封面缓存要改指新位置。
    CacheDirChanged,
    /// 用户主动请求清理指定范围的缓存。
    ClearCache(CacheScope),
}

pub use state::*;

/// 字节数转成给人看的单位。迁移与清理结果只报大概，不追求精确到字节。
pub(crate) fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub(crate) fn cache_scope_label(scope: CacheScope) -> &'static str {
    match scope {
        CacheScope::All => "全部缓存",
        CacheScope::Covers => "封面缓存",
        CacheScope::Streams => "流媒体缓存",
    }
}

pub(crate) fn format_cache_usage(usage: Option<CacheUsage>) -> String {
    let Some(usage) = usage else {
        return "正在计算…".to_owned();
    };
    if usage.total_bytes() == 0 && usage.total_files() == 0 {
        return "0 B".to_owned();
    }
    format!(
        "{}（封面 {} · 流媒体 {}）",
        human_bytes(usage.total_bytes()),
        human_bytes(usage.cover_bytes),
        human_bytes(usage.stream_bytes),
    )
}

pub(crate) fn format_clear_summary(scope: CacheScope, report: ClearReport) -> String {
    let label = cache_scope_label(scope);
    match (report.removed_files, report.skipped_files) {
        (0, 0) if scope.includes_covers() => format!("已清空{label}（磁盘无缓存文件）"),
        (0, 0) => format!("{label}已为空"),
        (0, skipped) => format!("{label}中有 {skipped} 个文件正在播放使用，暂无法清理"),
        (removed, 0) => format!(
            "已清理{label} {removed} 个文件（释放 {}）",
            human_bytes(report.freed_bytes)
        ),
        (removed, skipped) => format!(
            "已清理{label} {removed} 个文件（释放 {}），{skipped} 个使用中的文件已保留",
            human_bytes(report.freed_bytes)
        ),
    }
}
