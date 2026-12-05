//! 设置面板。每项平铺成「标题 + 一组互斥选项」，最多三个选项；另有只读的快捷键一览与数据统计。

use std::path::PathBuf;
use std::rc::Rc;

use crate::common::anim;
use crate::common::button::{ButtonKind, TAB_STOP, button_shell, text_button_animated};
use crate::common::thousands;
use crate::components::sidebar::Listing;
use crate::entities::RepeatState;
use crate::icon::{Glyph, icon};
use crate::persist::data_dir;
use crate::platform::*;
use crate::settings::{CacheBudget, LyricSize, Settings, TrackColumns, WindowRect};
use crate::shell::{Density, NavSection, PanelTab, SidebarState};
use crate::theme;
use capstan_analysis::{AutoMixPrefs, StylePreference, TransitionLength, TrimLevel};
use capstan_audio::CurvePreset;
use capstan_core::SortKey;
use capstan_lyrics::LyricProvider;

mod appearance;
mod audio;
mod automix;
mod data;
mod plugins;
mod state;

pub(crate) use appearance::WIDE_MIN;
pub use audio::SettingsEntity;
pub use data::{LibrarySnapshot, RootSnapshot, SettingsSnapshot};

/// 设置面板向外发出的命令。面板只负责收集意图，曲库与导航由根视图执行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsPanelEvent {
    Close,
    ForgetRoot(PathBuf),
    ImportFolder,
    Rescan,
    RefreshTags,
    /// 打开独立插件中心页。
    OpenPluginCenter,
    /// 缓存根目录已切换并迁移完成，封面缓存要改指新位置。
    CacheDirChanged,
}

pub use state::*;

/// 字节数转成给人看的单位。迁移结果只报个大概，不追求精确到字节。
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
