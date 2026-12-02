//! Capstan 主题引擎的纯数据层：`theme.toml` 解析、语义令牌合并与派生、WCAG 体检、目录包加载。
//!
//! 不依赖 GPUI。UI 只把 [`ThemeTokens`] 映射成 `Rgba`、把 [`Slot`] 交给表面渲染器；
//! 这样主题包可以在无窗口测试与 CI 里完整验收。

pub mod color;
pub mod error;
pub mod id;
pub mod manifest;
pub mod package;
pub mod tokens;
pub mod wcag;

pub use color::{ColorError, Rgba8};
pub use error::ThemeError;
pub use id::{ThemeId, ThemeIdError};
pub use manifest::{
    AppearanceLabels, AvatarShape, BakeMode, CardShadow, ColorRef, Corner, CornerCut, Easing,
    FontFallbacks, Geometry, HoverEffect, ImageFit, Motion, Palettes, Radius, Slot, SlotLayer,
    SpinnerStyle, THEME_SCHEMA_VERSION, Theme, ThemeManifest, ThemeVariant, Typography,
    VariantLabel, is_safe_relative_path,
};
pub use package::{MAX_MANIFEST_BYTES, MAX_THEME_PACKAGE_BYTES, ThemeAsset, ThemePackage};
pub use tokens::{
    Appearance, BUILTIN_DARK, BUILTIN_LIGHT, ThemeTokens, TokenOverrides, token_names,
};
pub use wcag::{AA_TEXT, AAA_SMALL, AuditIssue, ContrastCheck, NON_TEXT, Severity, ThemeAudit};

/// 唯一内置主题。主程序不捆绑终末地与蔚蓝档案。
pub const BUILTIN_THEME_ID: &str = "builtin.default";

/// 内置主题的显示名。
pub const BUILTIN_THEME_NAME: &str = "Default";
