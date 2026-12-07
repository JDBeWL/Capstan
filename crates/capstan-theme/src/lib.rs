//! Capstan 主题引擎的纯数据层，负责 `theme.toml` 解析、语义令牌合并与派生、目录包
//! 加载。不依赖 GPUI，UI 只把 [`ThemeTokens`] 映射成 `Rgba`、把 [`Slot`] 交给表面
//! 渲染器，因此主题包可以在无窗口测试与 CI 里完整验收。

pub mod color;
pub mod error;
pub mod id;
pub mod manifest;
pub mod package;
pub mod tokens;

pub use color::{ColorError, Rgba8};
pub use error::ThemeError;
pub use id::{ThemeId, ThemeIdError};
pub use manifest::{
    AppearanceLabels, AvatarShape, BakeMode, CardShadow, ColorRef, Corner, CornerCut, Durations,
    Easing, FontFallbacks, Geometry, HoverEffect, ImageFit, LeadingIndicator, Motion, Palettes,
    Radius, Slot, SlotLayer, SpinnerStyle, THEME_SCHEMA_VERSION, Theme, ThemeManifest,
    ThemeVariant, Typography, VariantLabel, is_safe_relative_path, known_slot_names,
};
pub use package::{MAX_MANIFEST_BYTES, MAX_THEME_PACKAGE_BYTES, ThemeAsset, ThemePackage};
pub use tokens::{
    Appearance, BUILTIN_DARK, BUILTIN_LIGHT, ThemeTokens, TokenOverrides, default_tokens,
    token_names,
};

/// 唯一内置主题。主程序不捆绑终末地与蔚蓝档案。
pub const BUILTIN_THEME_ID: &str = "builtin.default";

/// 主题包宿主兼容基线。安装器与运行时共用同一条基线，保证同一份包在两处
/// 得到一致结论。它必须等于 workspace 的 `[workspace.metadata.product] version`
/// （CI 会比对），否则主题会以为自己跑在更高的宿主上，`min_capstan_version` 形同虚设。
pub const THEME_HOST_COMPAT: &str = "0.8.15";

/// 内置主题的显示名。
pub const BUILTIN_THEME_NAME: &str = "Default";
