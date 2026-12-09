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
/// 得到一致结论。取值由 `build.rs` 在构建时从 workspace 的
/// `[workspace.metadata.product] version` 烘焙而来，不随 crate 自身版本变化，
/// 也不需要在发版时手工同步，否则主题会以为自己跑在更高的宿主上，
/// `min_capstan_version` 形同虚设。
pub const THEME_HOST_COMPAT: &str = env!("CAPSTAN_PRODUCT_VERSION");

/// 内置主题的显示名。
pub const BUILTIN_THEME_NAME: &str = "Default";

#[cfg(test)]
mod tests {
    use super::THEME_HOST_COMPAT;
    use std::path::Path;

    /// 基线由 `build.rs` 烘焙，理论上不可能漂；这条测试盯的是有人把常量改回字面量、
    /// 或 `build.rs` 读错键之后，值又与产品版本不符的情况。
    #[test]
    fn theme_host_compat_tracks_product_version() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
        let text = std::fs::read_to_string(&manifest).expect("读取 workspace Cargo.toml");
        let doc: toml::Value = toml::from_str(&text).expect("解析 workspace Cargo.toml");
        let product = doc["workspace"]["metadata"]["product"]["version"]
            .as_str()
            .expect("缺少 [workspace.metadata.product] version");
        assert_eq!(THEME_HOST_COMPAT, product);
    }
}
