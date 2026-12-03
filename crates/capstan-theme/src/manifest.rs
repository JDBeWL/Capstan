//! `theme.toml` 的强类型模型与解析。
//!
//! 主题包只描述视觉能力：色板、几何、动效、字体回退与表面槽位。
//! 解析阶段就拒绝路径穿越、未知几何值与非法的缓动曲线，
//! 保证坏包在进入 UI 之前就被挡下，且错误信息能直接展示给主题作者。

use std::collections::{BTreeMap, BTreeSet};

use semver::Version;
use serde::{Deserialize, Deserializer, Serialize};

use crate::color::Rgba8;
use crate::error::ThemeError;
use crate::id::ThemeId;
use crate::tokens::{Appearance, ThemeTokens, TokenOverrides};

/// 当前主题包清单格式版本。
pub const THEME_SCHEMA_VERSION: u32 = 1;

/// 变体名称，例如「夏莱」。允许只写中文。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct VariantLabel {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zh: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub en: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ja: Option<String>,
}

impl VariantLabel {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.zh.is_none() && self.en.is_none() && self.ja.is_none()
    }

    #[must_use]
    pub fn pick(&self, locale: &str) -> &str {
        let lower = locale.to_ascii_lowercase();
        let preferred = if lower.starts_with("ja") {
            self.ja.as_deref()
        } else if lower.starts_with("zh") {
            self.zh.as_deref()
        } else {
            self.en.as_deref()
        };
        preferred
            .or(self.zh.as_deref())
            .or(self.en.as_deref())
            .or(self.ja.as_deref())
            .unwrap_or_default()
    }
}

impl<'de> Deserialize<'de> for VariantLabel {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Plain(String),
            Table {
                #[serde(default)]
                zh: Option<String>,
                #[serde(default)]
                en: Option<String>,
                #[serde(default)]
                ja: Option<String>,
            },
        }
        match Repr::deserialize(deserializer)? {
            Repr::Plain(text) => Ok(Self {
                zh: Some(text),
                en: None,
                ja: None,
            }),
            Repr::Table { zh, en, ja } => Ok(Self { zh, en, ja }),
        }
    }
}

/// 明暗档在设置页显示的名字，例如「阿罗娜 · 浅」。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppearanceLabels {
    pub light: Option<String>,
    pub dark: Option<String>,
}

impl AppearanceLabels {
    #[must_use]
    pub fn for_mode(&self, appearance: Appearance) -> Option<&str> {
        match appearance {
            Appearance::Light => self.light.as_deref(),
            Appearance::Dark => self.dark.as_deref(),
        }
    }
}

/// 圆角档位。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Radius {
    pub sm: f32,
    pub controls: f32,
    pub md: f32,
    pub lg: f32,
    pub pill: f32,
}

impl Default for Radius {
    fn default() -> Self {
        Self {
            sm: 8.0,
            controls: 8.0,
            md: 12.0,
            lg: 16.0,
            pill: 999.0,
        }
    }
}

/// 切角配置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CornerCut {
    pub enabled: bool,
    pub size: f32,
    pub corners: Vec<Corner>,
}

impl Default for CornerCut {
    fn default() -> Self {
        Self {
            enabled: false,
            size: 8.0,
            corners: vec![Corner::Tl, Corner::Br],
        }
    }
}

/// 卡片投影。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CardShadow {
    pub enabled: bool,
    pub blur: f32,
    pub offset_y: f32,
    pub spread: f32,
}

impl Default for CardShadow {
    fn default() -> Self {
        Self {
            enabled: true,
            blur: 20.0,
            offset_y: 8.0,
            spread: 0.0,
        }
    }
}

/// 头像形状。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AvatarShape {
    Circle,
    Square,
    #[default]
    Rounded,
}

/// 几何。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Geometry {
    pub radius: Radius,
    pub corner_cut: CornerCut,
    pub artist_avatar_shape: AvatarShape,
    pub card_shadow: CardShadow,
}

/// 四个角。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Corner {
    Tl,
    Tr,
    Bl,
    Br,
}

/// 悬停动效。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoverEffect {
    #[default]
    Fade,
    Instant,
    WipeHorizontal,
}

/// 加载指示器。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpinnerStyle {
    #[default]
    Standard,
    ConcentricHalo,
}

/// 各交互的时长，毫秒。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Durations {
    pub hover: u64,
    pub hover_row: u64,
    pub panel_in: u64,
    pub panel_out: u64,
    pub page: u64,
    pub seg: u64,
    pub nav: u64,
    pub toast_in: u64,
    pub toast_out: u64,
}

impl Default for Durations {
    fn default() -> Self {
        Self {
            hover: 150,
            hover_row: 140,
            panel_in: 180,
            panel_out: 150,
            page: 180,
            seg: 160,
            nav: 180,
            toast_in: 180,
            toast_out: 140,
        }
    }
}

impl Durations {
    fn all(&self) -> [(&'static str, u64); 9] {
        [
            ("hover", self.hover),
            ("hover_row", self.hover_row),
            ("panel_in", self.panel_in),
            ("panel_out", self.panel_out),
            ("page", self.page),
            ("seg", self.seg),
            ("nav", self.nav),
            ("toast_in", self.toast_in),
            ("toast_out", self.toast_out),
        ]
    }
}

/// 命名缓动曲线，均为 `cubic-bezier(x1, y1, x2, y2)`。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Easing {
    pub standard: [f32; 4],
    pub mechanical: [f32; 4],
    pub snap: [f32; 4],
}

impl Default for Easing {
    fn default() -> Self {
        Self {
            standard: [0.2, 0.8, 0.2, 1.0],
            mechanical: [0.7, 0.0, 0.2, 1.0],
            snap: [0.16, 1.0, 0.3, 1.0],
        }
    }
}

impl Easing {
    fn curves(&self) -> [(&'static str, [f32; 4]); 3] {
        [
            ("standard", self.standard),
            ("mechanical", self.mechanical),
            ("snap", self.snap),
        ]
    }
}

/// 动效。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Motion {
    pub hover_effect: HoverEffect,
    pub spinner_style: SpinnerStyle,
    pub durations_ms: Durations,
    pub easing: Easing,
}

/// 平台字体回退。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FontFallbacks {
    pub windows: Vec<String>,
    pub macos: Vec<String>,
    pub linux: Vec<String>,
}

impl FontFallbacks {
    #[must_use]
    pub fn for_current_platform(&self) -> &[String] {
        if cfg!(target_os = "windows") {
            &self.windows
        } else if cfg!(target_os = "macos") {
            &self.macos
        } else {
            &self.linux
        }
    }
}

/// 字体。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Typography {
    pub ui_font: Option<String>,
    pub field_font: Option<String>,
    pub label_font: Option<String>,
    /// 随包字体文件，相对主题包根目录。
    pub fonts: Vec<String>,
    pub fallbacks: FontFallbacks,
}

/// 贴图烘焙模式。宿主只认识这些内置模式，主题不能注入 shader。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BakeMode {
    #[default]
    None,
    Tint,
    TintAccent,
    CrystalTint,
    CrystalTintAccent,
    SurfaceAdaptive,
    MosaicAdaptive,
}

/// 图片适配。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFit {
    #[default]
    Cover,
    Contain,
    Tile,
}

/// 引用一个令牌名或字面颜色。`"accent"` 与 `"#335eea"` 都合法。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ColorRef(String);

impl ColorRef {
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 先按字面颜色解析，再按语义令牌名查找。
    #[must_use]
    pub fn resolve(&self, tokens: &ThemeTokens) -> Option<Rgba8> {
        if self.0.starts_with('#') {
            return Rgba8::parse(&self.0).ok();
        }
        let alias = match self.0.as_str() {
            "accent" => "signal",
            "text" => "ink",
            "text_muted" => "ink2",
            "text_faint" => "faint",
            "border" => "border_strong",
            "on_accent" | "text_on_accent" => "on_signal",
            other => other,
        };
        tokens.get(alias)
    }
}

/// 3-slice 前导指示条。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LeadingIndicator {
    pub width: f32,
    pub inset_y: f32,
    pub color: ColorRef,
}

impl Default for LeadingIndicator {
    fn default() -> Self {
        Self {
            width: 3.0,
            inset_y: 9.0,
            color: ColorRef::new("text_on_accent"),
        }
    }
}

/// `Stack` 槽位的一层。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SlotLayer {
    TiledImage {
        asset: String,
        #[serde(default)]
        bake: BakeMode,
        tile_w: f32,
        tile_h: f32,
        #[serde(default)]
        opacity: Option<f32>,
    },
    TopGradient {
        color: ColorRef,
        #[serde(default = "default_gradient_light")]
        alpha_light: f32,
        #[serde(default = "default_gradient_dark")]
        alpha_dark: f32,
        height: f32,
    },
    CornerWatermark {
        asset: String,
        #[serde(default)]
        bake: BakeMode,
        size: f32,
        #[serde(default)]
        top: f32,
        #[serde(default)]
        right: f32,
        #[serde(default = "default_watermark_light")]
        alpha_light: f32,
        #[serde(default = "default_watermark_dark")]
        alpha_dark: f32,
    },
    Solid {
        color: ColorRef,
    },
    StripePattern {
        color: ColorRef,
        angle: f32,
        width: f32,
        gap: f32,
    },
}

const fn default_gradient_light() -> f32 {
    0.045
}

const fn default_gradient_dark() -> f32 {
    0.06
}

const fn default_watermark_light() -> f32 {
    22.0 / 255.0
}

const fn default_watermark_dark() -> f32 {
    24.0 / 255.0
}

impl SlotLayer {
    fn collect_assets<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::TiledImage { asset, .. } | Self::CornerWatermark { asset, .. } => {
                out.push(asset);
            }
            Self::TopGradient { .. } | Self::Solid { .. } | Self::StripePattern { .. } => {}
        }
    }
}

/// 具名 UI 槽位。主题包把原语与自带贴图绑定到这些名字上。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Slot {
    None,
    Solid {
        color: ColorRef,
    },
    Image {
        asset: String,
        #[serde(default)]
        fit: ImageFit,
        #[serde(default)]
        opacity: Option<f32>,
    },
    Slice3 {
        asset: String,
        borders: [u32; 4],
        #[serde(default)]
        bake: BakeMode,
        #[serde(default)]
        leading_indicator: Option<LeadingIndicator>,
        #[serde(default)]
        tint: Option<ColorRef>,
    },
    Slice9 {
        asset: String,
        borders: [u32; 4],
        #[serde(default)]
        bake: BakeMode,
    },
    Stack {
        layers: Vec<SlotLayer>,
    },
    TriColorStrip {
        colors: Vec<Rgba8>,
        #[serde(default = "default_strip_height")]
        height: f32,
        #[serde(default)]
        sweep_on_start: bool,
    },
    ContourTerrain {
        #[serde(default)]
        color: Option<ColorRef>,
        #[serde(default = "default_contour_density")]
        density: f32,
        #[serde(default)]
        inset: f32,
    },
    StripePattern {
        color: ColorRef,
        angle: f32,
        width: f32,
        gap: f32,
    },
    CutPlate {
        color: ColorRef,
        #[serde(default)]
        cuts: Vec<Corner>,
        #[serde(default = "default_cut")]
        cut: f32,
        #[serde(default)]
        inset: f32,
    },
}

const fn default_strip_height() -> f32 {
    3.0
}

const fn default_contour_density() -> f32 {
    1.0
}

const fn default_cut() -> f32 {
    8.0
}

impl Slot {
    fn collect_assets<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::None
            | Self::Solid { .. }
            | Self::TriColorStrip { .. }
            | Self::ContourTerrain { .. }
            | Self::StripePattern { .. }
            | Self::CutPlate { .. } => {}
            Self::Image { asset, .. } | Self::Slice3 { asset, .. } | Self::Slice9 { asset, .. } => {
                out.push(asset);
            }
            Self::Stack { layers } => {
                for layer in layers {
                    layer.collect_assets(out);
                }
            }
        }
    }
}

/// 主题包的可选子配色（学院的泛化）。`tokens` 直接写在变体表里，
/// 也可以用 `[variants.light]` / `[variants.dark]` 做明暗分档覆盖。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThemeVariant {
    pub id: String,
    #[serde(default)]
    pub label: VariantLabel,
    #[serde(default)]
    pub swatch_light: Option<Rgba8>,
    #[serde(default)]
    pub swatch_dark: Option<Rgba8>,
    #[serde(flatten)]
    pub tokens: TokenOverrides,
    #[serde(default)]
    pub light: TokenOverrides,
    #[serde(default)]
    pub dark: TokenOverrides,
}

impl ThemeVariant {
    fn overrides_for(&self, appearance: Appearance) -> TokenOverrides {
        let mode = match appearance {
            Appearance::Light => &self.light,
            Appearance::Dark => &self.dark,
        };
        self.tokens.merged(mode)
    }

    #[must_use]
    pub fn swatch(&self, appearance: Appearance) -> Option<Rgba8> {
        match appearance {
            Appearance::Light => self.swatch_light,
            Appearance::Dark => self.swatch_dark,
        }
    }
}

/// 明暗两套基础色板。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Palettes {
    pub light: TokenOverrides,
    pub dark: TokenOverrides,
}

impl Palettes {
    fn for_mode(&self, appearance: Appearance) -> &TokenOverrides {
        match appearance {
            Appearance::Light => &self.light,
            Appearance::Dark => &self.dark,
        }
    }
}

/// `theme.toml` 根结构。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeManifest {
    pub schema_version: u32,
    pub id: ThemeId,
    pub name: String,
    pub version: Version,
    #[serde(default)]
    pub min_capstan_version: Option<Version>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub appearance_labels: AppearanceLabels,
    #[serde(default)]
    pub geometry: Geometry,
    #[serde(default)]
    pub motion: Motion,
    #[serde(default)]
    pub typography: Typography,
    #[serde(default)]
    pub palettes: Palettes,
    #[serde(default)]
    pub variants: Vec<ThemeVariant>,
    #[serde(default)]
    pub slots: BTreeMap<String, Slot>,
    #[serde(default)]
    pub preview: Option<String>,
}

impl ThemeManifest {
    /// 解析 `theme.toml`。语法错误带 TOML 行号。
    pub fn parse(source: &str) -> Result<Self, ThemeError> {
        toml::from_str(source).map_err(|error| ThemeError::Manifest(error.to_string()))
    }

    /// 结构、路径与几何校验。所有资产路径在这里就检查一次，
    /// 加载器再检查文件是否真的存在。
    pub fn validate(&self) -> Result<(), ThemeError> {
        if self.schema_version != THEME_SCHEMA_VERSION {
            return Err(ThemeError::UnsupportedSchema(self.schema_version));
        }
        if self.name.trim().is_empty() {
            return Err(ThemeError::Manifest("主题名称为空".to_owned()));
        }
        self.validate_geometry()?;
        self.validate_motion()?;
        self.validate_variants()?;

        for (slot, spec) in &self.slots {
            if slot.trim().is_empty() {
                return Err(ThemeError::Manifest("槽位名为空".to_owned()));
            }
            validate_slot_geometry(slot, spec)?;
        }
        for asset in self.asset_paths() {
            check_relative(&asset)?;
        }
        if let Some(preview) = &self.preview {
            check_relative(preview)?;
        }
        Ok(())
    }

    fn validate_geometry(&self) -> Result<(), ThemeError> {
        let radius = &self.geometry.radius;
        for (name, value) in [
            ("radius.sm", radius.sm),
            ("radius.controls", radius.controls),
            ("radius.md", radius.md),
            ("radius.lg", radius.lg),
            ("radius.pill", radius.pill),
            ("corner_cut.size", self.geometry.corner_cut.size),
            ("card_shadow.blur", self.geometry.card_shadow.blur),
            ("card_shadow.offset_y", self.geometry.card_shadow.offset_y),
            ("card_shadow.spread", self.geometry.card_shadow.spread),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(ThemeError::Manifest(format!(
                    "{name} 必须是有限的非负数，当前为 {value}"
                )));
            }
        }
        Ok(())
    }

    fn validate_motion(&self) -> Result<(), ThemeError> {
        for (name, value) in self.motion.durations_ms.all() {
            if !(1..=5000).contains(&value) {
                return Err(ThemeError::Manifest(format!(
                    "durations_ms.{name} 必须在 1..=5000，当前为 {value}"
                )));
            }
        }
        for (name, curve) in self.motion.easing.curves() {
            if !curve.iter().all(|value| value.is_finite()) {
                return Err(ThemeError::Manifest(format!("缓动曲线 {name} 含非有限值")));
            }
            if !(0.0..=1.0).contains(&curve[0]) || !(0.0..=1.0).contains(&curve[2]) {
                return Err(ThemeError::Manifest(format!(
                    "缓动曲线 {name} 的 x1/x2 必须在 0..=1，否则时间轴会倒流"
                )));
            }
        }
        Ok(())
    }

    fn validate_variants(&self) -> Result<(), ThemeError> {
        let mut seen = BTreeSet::new();
        for variant in &self.variants {
            if !is_variant_id(&variant.id) {
                return Err(ThemeError::Manifest(format!(
                    "变体 ID {:?} 不合法：只允许小写字母、数字、连字符与下划线",
                    variant.id
                )));
            }
            if !seen.insert(variant.id.as_str()) {
                return Err(ThemeError::Manifest(format!(
                    "变体 ID {:?} 重复",
                    variant.id
                )));
            }
            if variant.label.is_empty() {
                return Err(ThemeError::Manifest(format!(
                    "变体 {} 缺少名称",
                    variant.id
                )));
            }
        }
        Ok(())
    }

    /// 所有被槽位、字体与预览图引用的包内路径。
    #[must_use]
    pub fn asset_paths(&self) -> Vec<String> {
        let mut paths: Vec<&str> = Vec::new();
        for slot in self.slots.values() {
            slot.collect_assets(&mut paths);
        }
        for font in &self.typography.fonts {
            paths.push(font);
        }
        if let Some(preview) = &self.preview {
            paths.push(preview);
        }
        let unique: BTreeSet<String> = paths.into_iter().map(ToOwned::to_owned).collect();
        unique.into_iter().collect()
    }

    /// 解析成 UI 可读的完整主题。
    pub fn resolve(
        &self,
        appearance: Appearance,
        variant_id: Option<&str>,
    ) -> Result<Theme, ThemeError> {
        let variant = match variant_id {
            Some(id) => Some(
                self.variants
                    .iter()
                    .find(|variant| variant.id == id)
                    .ok_or_else(|| ThemeError::UnknownVariant(id.to_owned()))?,
            ),
            None => None,
        };
        let mut overrides = self.palettes.for_mode(appearance).clone();
        if let Some(variant) = variant {
            overrides = overrides.merged(&variant.overrides_for(appearance));
        }
        let tokens = overrides.resolve(&ThemeTokens::builtin(appearance));
        Ok(Theme {
            id: self.id.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            appearance,
            variant_id: variant.map(|variant| variant.id.clone()),
            tokens,
            geometry: self.geometry.clone(),
            motion: self.motion.clone(),
            typography: self.typography.clone(),
            slots: self.slots.clone(),
            variants: self.variants.clone(),
        })
    }
}

/// 解析完成、可直接喂给 UI 的主题。
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub id: ThemeId,
    pub name: String,
    pub version: Version,
    pub appearance: Appearance,
    pub variant_id: Option<String>,
    pub tokens: ThemeTokens,
    pub geometry: Geometry,
    pub motion: Motion,
    pub typography: Typography,
    pub slots: BTreeMap<String, Slot>,
    pub variants: Vec<ThemeVariant>,
}

impl Theme {
    /// 设置页展示名：`阿罗娜 · 浅` 优先用主题包给的标签。
    #[must_use]
    pub fn display_name(&self, labels: &AppearanceLabels) -> String {
        match labels.for_mode(self.appearance) {
            Some(label) if !label.trim().is_empty() => {
                format!("{label} · {}", self.name)
            }
            _ => self.name.clone(),
        }
    }
}

fn is_variant_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn check_relative(raw: &str) -> Result<(), ThemeError> {
    if is_safe_relative_path(raw) {
        Ok(())
    } else {
        Err(ThemeError::InvalidPath(raw.to_owned()))
    }
}

/// 包内相对路径判定。与 `capstan-plugin-api` 的同名规则保持一致：
/// 非空、正斜杠分隔、无 `..`、无盘符、无前导斜杠、无控制字符。
#[must_use]
pub fn is_safe_relative_path(raw: &str) -> bool {
    if raw.is_empty() || raw.starts_with('/') || raw.starts_with('\\') || raw.contains(':') {
        return false;
    }
    if raw.chars().any(char::is_control) || raw.contains('\\') {
        return false;
    }
    raw.split('/').all(|segment| {
        !segment.is_empty() && segment != "." && segment != ".." && !segment.ends_with('.')
    })
}

fn validate_slot_geometry(slot: &str, spec: &Slot) -> Result<(), ThemeError> {
    match spec {
        Slot::Slice3 { borders, .. } | Slot::Slice9 { borders, .. } => {
            if borders.iter().any(|value| *value > 4096) {
                return Err(ThemeError::Manifest(format!(
                    "槽位 {slot} 的贴图边界必须 ≤ 4096 像素"
                )));
            }
        }
        Slot::TriColorStrip { colors, height, .. } => {
            if colors.len() < 2 {
                return Err(ThemeError::Manifest(format!(
                    "槽位 {slot} 的三色条至少需要两种颜色"
                )));
            }
            if !height.is_finite() || *height <= 0.0 {
                return Err(ThemeError::Manifest(format!(
                    "槽位 {slot} 的三色条高度必须为正"
                )));
            }
        }
        Slot::StripePattern {
            angle, width, gap, ..
        } => {
            if !angle.is_finite() || !width.is_finite() || !gap.is_finite() || *width <= 0.0 {
                return Err(ThemeError::Manifest(format!(
                    "槽位 {slot} 的斜纹参数不合法"
                )));
            }
        }
        Slot::CutPlate { cut, .. } => {
            if !cut.is_finite() || *cut < 0.0 {
                return Err(ThemeError::Manifest(format!(
                    "槽位 {slot} 的切角尺寸不合法"
                )));
            }
        }
        Slot::Stack { layers } => {
            for layer in layers {
                match layer {
                    SlotLayer::TiledImage { tile_w, tile_h, .. } => {
                        if !tile_w.is_finite()
                            || !tile_h.is_finite()
                            || *tile_w <= 0.0
                            || *tile_h <= 0.0
                        {
                            return Err(ThemeError::Manifest(format!(
                                "槽位 {slot} 的平铺尺寸必须为正"
                            )));
                        }
                    }
                    SlotLayer::TopGradient { height, .. } => {
                        if !height.is_finite() || *height < 0.0 {
                            return Err(ThemeError::Manifest(format!(
                                "槽位 {slot} 的渐变高度不合法"
                            )));
                        }
                    }
                    SlotLayer::CornerWatermark {
                        size,
                        alpha_light,
                        alpha_dark,
                        ..
                    } => {
                        if !size.is_finite() || *size <= 0.0 {
                            return Err(ThemeError::Manifest(format!(
                                "槽位 {slot} 的水印尺寸必须为正"
                            )));
                        }
                        if !alpha_light.is_finite()
                            || !alpha_dark.is_finite()
                            || !(0.0..=1.0).contains(alpha_light)
                            || !(0.0..=1.0).contains(alpha_dark)
                        {
                            return Err(ThemeError::Manifest(format!(
                                "槽位 {slot} 的水印不透明度必须在 0..=1 之间"
                            )));
                        }
                    }
                    SlotLayer::Solid { .. } | SlotLayer::StripePattern { .. } => {}
                }
            }
        }
        Slot::None | Slot::Solid { .. } | Slot::Image { .. } | Slot::ContourTerrain { .. } => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ThemeManifest, VariantLabel};

    const SAMPLE: &str = r##"
schema_version = 1
id = "official.shittim"
name = "蔚蓝档案 · Shittim Chest"
version = "1.0.0"
min_capstan_version = "0.9.0"
preview = "preview.png"

[appearance_labels]
light = "阿罗娜 · 浅"
dark = "普拉娜 · 深"

[geometry]
radius = { sm = 6, controls = 8, md = 10, lg = 14, pill = 999 }
artist_avatar_shape = "circle"

[geometry.corner_cut]
enabled = false

[motion]
hover_effect = "instant"
spinner_style = "concentric_halo"
durations_ms = { hover = 120, hover_row = 120, panel_in = 180 }

[palettes.light]
signal = "#0076DC"
panel = "#FFFFFF"

[palettes.dark]
signal = "#5AA9E6"
panel = "#1B1F2A"

[typography]
ui_font = "Saira"

[typography.fallbacks]
windows = ["Resource Han Rounded CN", "Microsoft YaHei UI"]

[slots."page.backdrop"]
kind = "stack"
layers = [
  { kind = "tiled_image", asset = "assets/bg_mosaic.png", bake = "mosaic_adaptive", tile_w = 242.0, tile_h = 138.67 },
  { kind = "top_gradient", color = "accent", alpha_light = 0.045, alpha_dark = 0.06, height = 220.0 },
  { kind = "corner_watermark", asset = "assets/schale_crest.png", bake = "tint_accent", size = 176.0 },
]

[slots."nav.active_plate"]
kind = "slice3"
asset = "assets/navigator_bg.png"
borders = [28, 0, 230, 0]
bake = "crystal_tint_accent"
leading_indicator = { width = 3.0, inset_y = 9.0, color = "on_accent" }

[slots."window.top_strip"]
kind = "tri_color_strip"
colors = ["#F28BB2", "#FFD54A", "#7EE0C0"]
sweep_on_start = true

[[variants]]
id = "schale"
label = { zh = "夏莱", en = "SCHALE", ja = "シャーレ" }
swatch_light = "#0076DC"
swatch_dark = "#F28BB2"
signal = "#0076DC"

[[variants]]
id = "millennium"
label = "千年"
swatch_light = "#4B7BEC"
"##;

    #[test]
    fn parses_a_full_theme_and_resolves_tokens() {
        let manifest = ThemeManifest::parse(SAMPLE).expect("应能解析");
        manifest.validate().expect("应通过校验");
        assert_eq!(
            manifest.appearance_labels.light.as_deref(),
            Some("阿罗娜 · 浅")
        );
        assert_eq!(manifest.slots.len(), 3);
        assert_eq!(manifest.asset_paths().len(), 4);

        let theme = manifest
            .resolve(super::Appearance::Light, Some("schale"))
            .expect("应能解析变体");
        assert_eq!(
            theme.tokens.signal,
            super::Rgba8::parse("#0076DC").expect("颜色")
        );
        assert_eq!(theme.variant_id.as_deref(), Some("schale"));
    }

    #[test]
    fn missing_variant_is_an_error() {
        let manifest = ThemeManifest::parse(SAMPLE).expect("解析");
        let error = manifest
            .resolve(super::Appearance::Dark, Some("gehenna"))
            .expect_err("未知变体必须报错");
        assert!(error.to_string().contains("gehenna"));
    }

    #[test]
    fn rejects_path_traversal_and_bad_geometry() {
        let escaping = SAMPLE.replace("assets/bg_mosaic.png", "../bg_mosaic.png");
        let manifest = ThemeManifest::parse(&escaping).expect("语法合法");
        assert!(manifest.validate().is_err(), "路径穿越必须被拒绝");

        let bad_radius = SAMPLE.replace("sm = 6", "sm = -1");
        let manifest = ThemeManifest::parse(&bad_radius).expect("语法合法");
        assert!(manifest.validate().is_err(), "负圆角必须被拒绝");

        let bad_easing = SAMPLE.replace(
            "hover_effect = \"instant\"",
            "hover_effect = \"instant\"\neasing = { standard = [1.4, 0.0, 0.2, 1.0] }",
        );
        let manifest = ThemeManifest::parse(&bad_easing).expect("语法合法");
        assert!(manifest.validate().is_err(), "非法缓动必须被拒绝");
    }

    #[test]
    fn rejects_duplicate_variants_and_missing_labels() {
        let duplicate = SAMPLE.replace("id = \"millennium\"", "id = \"schale\"");
        let manifest = ThemeManifest::parse(&duplicate).expect("语法合法");
        assert!(manifest.validate().is_err(), "重复变体必须被拒绝");

        let unlabeled = SAMPLE.replace("label = \"千年\"\n", "");
        let manifest = ThemeManifest::parse(&unlabeled).expect("语法合法");
        assert!(manifest.validate().is_err(), "变体缺少名称必须被拒绝");
    }

    #[test]
    fn variant_label_accepts_plain_text() {
        #[derive(serde::Deserialize)]
        struct Wrapper {
            label: super::VariantLabel,
        }
        let wrapper = toml::from_str::<Wrapper>("label = \"夏莱\"").expect("解析");
        assert_eq!(wrapper.label.pick("zh-CN"), "夏莱");
        assert!(VariantLabel::default().is_empty());
    }

    #[test]
    fn corner_watermark_defaults_to_subtle_opacity_and_validates_range() {
        let manifest = ThemeManifest::parse(SAMPLE).expect("应能解析");
        let Some(super::Slot::Stack { layers }) = manifest.slots.get("page.backdrop") else {
            panic!("SAMPLE 应包含 page.backdrop 堆叠槽位");
        };
        let watermark = layers
            .iter()
            .find_map(|layer| match layer {
                super::SlotLayer::CornerWatermark {
                    alpha_light,
                    alpha_dark,
                    ..
                } => Some((*alpha_light, *alpha_dark)),
                _ => None,
            })
            .expect("应包含 CornerWatermark");
        assert!((watermark.0 - 22.0 / 255.0).abs() < 1e-5);
        assert!((watermark.1 - 24.0 / 255.0).abs() < 1e-5);

        let bad_alpha = SAMPLE.replace("size = 176.0", "size = 176.0, alpha_light = 1.5");
        let invalid = ThemeManifest::parse(&bad_alpha).expect("语法合法");
        assert!(invalid.validate().is_err(), "超范围不透明度必须被拒绝");
    }
}
