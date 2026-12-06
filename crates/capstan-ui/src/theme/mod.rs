//! 设计令牌。纸、板、墨三色，单一强调色、细线与切角，以及字体与动效。
//! 颜色、几何、动效与字体回退由当前主题包提供，内置 `Default` 兜底。

pub mod catalog;
mod palette;
pub mod runtime;
mod spec;
mod surface;
mod tokens;

use std::cell::RefCell;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::platform::*;

pub use palette::*;

/// 输入框、搜索框的底色。`theme` 模块同时 glob 引入平台与调色板，
/// 这里显式定义同名入口，避免 macOS 上解析到 GPUI 的 `surface`。
pub fn surface() -> Rgba {
    palette::surface()
}

pub use surface::SurfaceRenderer;
pub use tokens::*;
