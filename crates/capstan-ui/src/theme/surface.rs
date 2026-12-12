//! 通用表面渲染器。组件只说「画哪个槽位」，不再认识主题名、内嵌贴图名或学院；
//! 槽位不存在时返回空元素，由调用方决定是否保留布局占位。

use capstan_theme::{BakeMode as ThemeBakeMode, ColorRef, Slot, SlotLayer};

use crate::common::{ornament, shittim_assets};
use crate::platform::*;
use crate::theme::{self, runtime};

pub struct SurfaceRenderer;

impl SurfaceRenderer {
    /// 当前主题声明的槽位。返回克隆，避免把运行时锁带进绘制闭包。
    #[must_use]
    pub fn slot(name: &str) -> Option<Slot> {
        runtime::active().slots.get(name).cloned()
    }

    #[must_use]
    pub fn has(name: &str) -> bool {
        Self::slot(name).is_some()
    }

    /// 顶部强调条。
    pub fn top_strip() -> AnyElement {
        let Some(Slot::TriColorStrip { colors, height, .. }) = Self::slot("window.top_strip")
        else {
            return div().into_any_element();
        };
        let mut strip = div().flex_none().h(px(height)).w_full().flex();
        for color in colors {
            strip = strip.child(div().flex_1().h_full().bg(super::palette::rgba8(color)));
        }
        strip.into_any_element()
    }

    /// 页面背景。
    pub fn backdrop() -> AnyElement {
        match Self::slot("page.backdrop") {
            Some(Slot::ContourTerrain {
                color,
                density,
                inset,
            }) => {
                let ink = color.as_ref().and_then(resolve);
                div()
                    .absolute()
                    .inset_0()
                    .child(ornament::contour_fill(ink, inset, density))
                    .into_any_element()
            }
            Some(Slot::Stack { layers }) => Self::stack(&layers),
            Some(Slot::Image {
                asset,
                fit,
                opacity,
            }) => shittim_assets::image_asset(&asset, fit, opacity.unwrap_or(1.0)),
            Some(Slot::Solid { color }) => {
                if let Some(color) = resolve(&color) {
                    div().absolute().inset_0().bg(color).into_any_element()
                } else {
                    div().into_any_element()
                }
            }
            Some(Slot::CutPlate {
                color,
                cuts,
                cut,
                inset,
            }) => {
                let fill = resolve(&color).unwrap_or_else(theme::panel);
                let inset = if inset.is_finite() {
                    inset.max(0.0)
                } else {
                    0.0
                };
                let mut plate = div()
                    .absolute()
                    .top(px(inset))
                    .left(px(inset))
                    .right(px(inset))
                    .bottom(px(inset))
                    .bg(fill);
                for corner in cuts {
                    plate = plate.child(ornament::cut_corner_raw(corner, cut, theme::bg()));
                }
                plate.into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    /// 通用堆叠层。所有层都只读槽位参数，不依赖主题名。
    fn stack(layers: &[SlotLayer]) -> AnyElement {
        let mut stack = div().absolute().inset_0().overflow_hidden();
        for layer in layers {
            let child = match layer {
                SlotLayer::TiledImage {
                    asset,
                    bake,
                    tile_w,
                    tile_h,
                    opacity,
                } => shittim_assets::tiled_asset(
                    asset,
                    ui_bake(*bake),
                    *tile_w,
                    *tile_h,
                    opacity.unwrap_or(1.0),
                ),
                SlotLayer::TopGradient {
                    color,
                    alpha_light,
                    alpha_dark,
                    height,
                } => {
                    let alpha = if theme::mode().is_dark() {
                        *alpha_dark
                    } else {
                        *alpha_light
                    };
                    let color = resolve(color).unwrap_or_else(theme::accent);
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(*height))
                        .bg(linear_gradient(
                            180.0,
                            linear_color_stop(color.opacity(alpha), 0.0),
                            linear_color_stop(theme::transparent(), 1.0),
                        ))
                        .into_any_element()
                }
                SlotLayer::CornerWatermark {
                    asset,
                    bake,
                    size,
                    top,
                    right,
                    alpha_light,
                    alpha_dark,
                } => {
                    let alpha = if theme::mode().is_dark() {
                        *alpha_dark
                    } else {
                        *alpha_light
                    };
                    let alpha_u8 = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
                    let baked = ui_bake_with_alpha(*bake, alpha_u8);
                    let container = div()
                        .absolute()
                        .top(px(*top))
                        .right(px(*right))
                        .w(px(*size))
                        .h(px(*size))
                        .overflow_hidden()
                        .child(shittim_assets::image_asset_sized(
                            asset,
                            baked,
                            Some(*size),
                            Some(*size),
                        ));
                    if matches!(baked, shittim_assets::BakeMode::Tint { .. }) {
                        container.into_any_element()
                    } else {
                        container.opacity(alpha).into_any_element()
                    }
                }
                SlotLayer::Solid { color } => {
                    let color = resolve(color).unwrap_or_else(theme::panel);
                    div().absolute().inset_0().bg(color).into_any_element()
                }
                SlotLayer::StripePattern {
                    color,
                    angle,
                    width,
                    gap,
                } => {
                    let color = resolve(color).unwrap_or_else(theme::accent);
                    ornament::stripe_fill(*angle, *width, *gap, color)
                }
            };
            stack = stack.child(child);
        }
        stack.into_any_element()
    }

    /// 分区标题斜纹。颜色由调用方给出，角度、线宽、间距来自槽位。
    pub fn hatch(color: Rgba) -> AnyElement {
        match Self::slot("section.eyebrow") {
            Some(Slot::StripePattern {
                angle, width, gap, ..
            }) => ornament::stripe_fill(angle, width, gap, color),
            _ => div().into_any_element(),
        }
    }

    /// 3-slice 槽位。
    pub fn slice3(name: &str) -> Option<AnyElement> {
        Self::slice3_with_bake(name).map(|(surface, _)| surface)
    }

    /// 附带最终生效的烘焙方式。显式 tint 的优先级高于槽位的 bake。
    pub(crate) fn slice3_with_bake(name: &str) -> Option<(AnyElement, shittim_assets::BakeMode)> {
        match Self::slot(name)? {
            Slot::Slice3 {
                asset,
                borders,
                bake,
                leading_indicator,
                tint,
            } => {
                let bake = tint
                    .as_ref()
                    .and_then(|tint| tint.resolve(&runtime::active().tokens))
                    .map_or_else(
                        || ui_bake(bake),
                        |color| shittim_assets::BakeMode::Tint {
                            color: super::palette::rgb24(color),
                            alpha: 255,
                        },
                    );
                let rendered = shittim_assets::slice3_asset(&asset, borders, bake);
                let surface = if let Some(indicator) = leading_indicator
                    && let Some(color) = resolve(&indicator.color)
                {
                    div()
                        .absolute()
                        .inset_0()
                        .child(rendered)
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(indicator.inset_y))
                                .bottom(px(indicator.inset_y))
                                .w(px(indicator.width))
                                .bg(color),
                        )
                        .into_any_element()
                } else {
                    rendered
                };
                Some((surface, bake))
            }
            _ => None,
        }
    }

    /// 3-slice 槽位，但强制以明暗自适应表面模式烘焙，保证其上的常规深色、浅色字色与强调徽章对比清晰。
    pub fn slice3_adaptive(name: &str, dark: bool) -> Option<AnyElement> {
        match Self::slot(name)? {
            Slot::Slice3 { asset, borders, .. } => Some(shittim_assets::slice3_asset(
                &asset,
                borders,
                shittim_assets::BakeMode::SurfaceAdaptive { dark },
            )),
            _ => None,
        }
    }

    /// 9-slice 槽位。
    pub fn slice9(name: &str, corner_scale: f32) -> Option<AnyElement> {
        match Self::slot(name)? {
            Slot::Slice9 {
                asset,
                borders,
                bake,
            } => Some(shittim_assets::slice9_asset(
                &asset,
                borders,
                ui_bake(bake),
                corner_scale,
            )),
            _ => None,
        }
    }

    /// 3-slice 槽位；缺槽位时执行调用方给的兜底。
    pub fn slice3_or(name: &str, fallback: impl FnOnce() -> AnyElement) -> AnyElement {
        Self::slice3(name).unwrap_or_else(fallback)
    }

    /// 9-slice 槽位；缺槽位时执行调用方给的兜底。
    pub fn slice9_or(
        name: &str,
        corner_scale: f32,
        fallback: impl FnOnce() -> AnyElement,
    ) -> AnyElement {
        Self::slice9(name, corner_scale).unwrap_or_else(fallback)
    }

    /// 普通图片槽位。
    pub fn image(name: &str) -> Option<AnyElement> {
        match Self::slot(name)? {
            Slot::Image {
                asset,
                fit,
                opacity,
            } => Some(shittim_assets::image_asset(
                &asset,
                fit,
                opacity.unwrap_or(1.0),
            )),
            _ => None,
        }
    }
}

fn resolve(color: &ColorRef) -> Option<Rgba> {
    color
        .resolve(&runtime::active().tokens)
        .map(super::palette::rgba8)
}

fn ui_bake(mode: ThemeBakeMode) -> shittim_assets::BakeMode {
    ui_bake_with_alpha(mode, 255)
}

fn ui_bake_with_alpha(mode: ThemeBakeMode, alpha: u8) -> shittim_assets::BakeMode {
    match mode {
        ThemeBakeMode::None => shittim_assets::BakeMode::AsIs,
        ThemeBakeMode::Tint | ThemeBakeMode::TintAccent => shittim_assets::BakeMode::Tint {
            color: theme::accent_rgb(),
            alpha,
        },
        ThemeBakeMode::CrystalTint | ThemeBakeMode::CrystalTintAccent => {
            shittim_assets::BakeMode::CrystalTint {
                color: theme::accent_rgb(),
            }
        }
        ThemeBakeMode::SurfaceAdaptive => shittim_assets::BakeMode::SurfaceAdaptive {
            dark: theme::mode().is_dark(),
        },
        ThemeBakeMode::MosaicAdaptive => shittim_assets::BakeMode::MosaicAdaptive {
            dark: theme::mode().is_dark(),
        },
    }
}
