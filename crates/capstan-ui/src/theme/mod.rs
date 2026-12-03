//! 设计令牌。纸、板、墨三色，单一强调色、细线与切角，以及字体与动效。
//! 颜色、几何、动效与字体回退由当前主题包提供，内置 `Default` 兜底。

pub mod catalog;
#[cfg(test)]
mod export;
mod palette;
pub mod runtime;
mod shittim;
mod spec;
mod surfaces;
mod tokens;

use std::cell::RefCell;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::platform::*;

pub use palette::*;
pub use shittim::{ShittimExtras, ShittimSchool};
pub use tokens::*;
