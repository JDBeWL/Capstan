//! 可视化过渡编辑器。展示上下双轨能量包络与节拍网格，支持拖拽出点与入点吸附网格、
//! 编辑音量与低频自动化曲线控制点、实时试听，以及按曲目对持久化覆盖。

pub mod paint;

use std::sync::Arc;
use std::time::{Duration, Instant};

use capstan_analysis::{
    PlanContext, StylePreference, TrackAnalysis, apply_style_recipe, plan as plan_mix,
};
use capstan_audio::{Automation, CurvePreset, MixKind, MixPlan, MixStyle, TempoMode};
use capstan_core::{Track, TrackId, format_duration, same_album_consecutive};

use crate::components::SettingsEntity;
use crate::entities::{AnalysisEntity, AnalysisEvent, AnalysisPriority, PlaybackEntity};
use crate::icon::{Glyph, icon};
use crate::mix_overrides::MixOverridesEntity;
use crate::platform::*;
use crate::theme;

pub use paint::curve_preview;

mod curve;
mod state;
mod state_actions;
mod timeline;
mod timeline_curve;

pub use state::*;
