//! 歌词全屏视图。盖在主区卡片上，当前句居中、逐字点亮、点击跳转。
//! 重绘只有两个来源，即换行与换字各一次，以及正在填的那一格每 `SWEEP_STEP` 一次。
//! 后者只在确有一格字正在被填时推帧，其余时间这一屏静止。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use capstan_core::{LyricLine, Lyrics, Quality, Track, format_duration};
use capstan_plugin_host::PluginHostManager;

use crate::common::anim::{CoverSwap, MetaHandoff, MixPresence, smoothstep};
use crate::common::toast::ToastEntity;
use crate::components::{LyricPicker, SettingsEntity};
use crate::cover::CoverCache;
use crate::entities::{
    AnalysisEntity, LibraryEntity, LyricOrigin, LyricsEntity, LyricsState, MIX_TITLE_HANDOFF,
    PlaybackEntity, PlaybackEvent, UserDataEvent, error_message,
};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::ShellEntity;
use crate::theme;

pub(crate) const SPLIT_MIN_W: f32 = 820.0;

/// 文字盒高与字号的比例。gpui 默认行高为字号的 1.618 倍，会使原文盒明显高于译文盒。
const LINE_BOX_RATIO: f32 = 1.3;
/// 药丸的上下内边距，左右内边距使用 `GAP_LG`。
const PILL_PAD_Y: f32 = theme::GAP_XS;
/// 相邻两行的净间距。字号档位与当前行状态不影响该间距。
const ROW_GAP: f32 = 22.0;
/// 邻行相对当前行的字号比例，避免固定像素差在小字号档下压缩过多。
const IDLE_RATIO: f32 = 0.7;
/// 邻行字号的可读下限，用于防止设置异常导致字号过小。
const IDLE_FLOOR: f32 = 16.0;
/// 译文相对原文的字号差，单位为像素。
const TRANSLATION_STEP: f32 = 4.0;
/// 近邻行的不透明度，替代 gpui 元素样式不支持的 `blur` 雾化效果。
const OPACITY_NEAR: f32 = 0.5;
/// 远邻行的不透明度。
const OPACITY_FAR: f32 = 0.22;
/// 未唱字符的不透明度，必须高于邻行以保持可读性。
const OPACITY_UNSUNG: f32 = 0.6;
const _: () = assert!(OPACITY_UNSUNG > OPACITY_NEAR);
/// 已唱段末尾的柔化带宽度，单位为字符格宽度；约三分之一字身可形成连续渐变。
const WIPE_FEATHER: f32 = 0.35;
/// 逐字填充的刷新间隔。单字时长 150–400 ms，60 Hz 下每格更新 9 至 24 次，
/// 更高频率难以分辨且只增加开销。
const SWEEP_STEP: Duration = Duration::from_millis(16);
/// 两次音频快照之间最多补多少时间。超过就等新快照，避免卡顿后外推过冲再回跳。
const MAX_SMOOTH: Duration = Duration::from_millis(150);

/// 换行滚动的刷新间隔。后端采用 `Present(0)`，呈现不等垂直同步，需提高绘制频率，
/// 避免 60 Hz 合成时重复使用同一帧。
const SCROLL_STEP: Duration = Duration::from_millis(12);

/// 换行滚动时长，采用起步快、接近目标时减速且不回弹的缓动。
const SCROLL_SECONDS: f32 = 0.26;
/// 缓动结束后的补帧额度。渲染前已检查 `is_animating`，需包含到达终点的那一帧。
const SCROLL_SETTLE: Duration = Duration::from_millis(24);

/// 滚轮一格折算的像素。平台给的是「行数」，按三行左右的高度换算，
/// 与常见列表的手感一致。
const WHEEL_LINE_HEIGHT: f32 = 56.0;

/// 手动浏览的保留时长。滚过之后先按用户的意思停住，但只停这么久：
/// 再往后播放翻到下一句，视线就该交还给当前句，否则歌词会一直停在半空，
/// 仍须用户自行点击「回到当前」。
const MANUAL_HOLD: Duration = Duration::from_secs(3);

/// 空状态眉标字号，比正文的 `// ...` 大一档以保持视觉层级。
const NOTICE_EYEBROW: f32 = 15.0;
/// 入场位移时长，晚于遮罩淡入开始。
const MOTION_IN_MS: u64 = 320;

mod active_row;
mod cover_motion;
mod layout_head;
mod layout_tail;
mod mix_stage;
mod ramp;
mod state;
mod text_layout;

use cover_motion::*;
use layout_head::*;
pub(crate) use layout_tail::close_lyrics_or_picker;
use mix_stage::*;
use ramp::*;
pub use state::*;
use text_layout::*;
