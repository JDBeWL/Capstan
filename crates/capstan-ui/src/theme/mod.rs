//! 设计令牌。纸、板、墨三色，单一强调色、细线与切角，以及字体与动效。
//! 浅色是默认，深色是一整套平行取值。不是把浅色反相，而是各自的纸、板、墨、细线。
//! 所有文字色对背景的对比度必须 ≥ 4.5:1，即 WCAG AA 的要求；本文件末尾的测试对全部主题逐项强制。

mod palette;
mod shittim;
mod surfaces;
mod tokens;

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};

use crate::platform::*;

pub use palette::*;
pub use shittim::{ShittimExtras, ShittimSchool};
pub use tokens::*;
