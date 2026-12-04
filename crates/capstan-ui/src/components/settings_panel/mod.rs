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
}

pub use state::*;
