//! 蔚蓝档案（Shittim Chest）风格自绘基元，含 -10° 斜切立体底板、
//! 精确 37° 天蓝斜纹、同心断环光环加载器与页面轻量光环底纹。

use std::time::Duration;

use crate::platform::*;
use crate::theme;

/// `-10deg` 斜切的水平切变正切值（`tan(10°)`）。
pub const SKEW_TAN: f32 = 0.176_326_98;

/// 37° 斜纹几何常量（`cot(37°)` 与 `1 / sin(37°)`）。
const COT_37_DEG: f32 = 1.327_044_8;
const INV_SIN_37_DEG: f32 = 1.661_64;

/// 斜切底板的配色与倒角参数。
#[derive(Clone, Copy)]
pub struct SkewPlateSpec {
    pub top: Rgba,
    pub bottom: Rgba,
    pub bevel: Rgba,
    pub outline: Option<Rgba>,
    pub bevel_px: f32,
    pub specular: bool,
}

/// 根据高度计算平行四边形的水平倾斜位移，窄按钮上夹在宽度的四分之一以内。
pub fn skew_dx(height: f32, width: f32) -> f32 {
    if height <= 0.0 || width <= 0.0 {
        return 0.0;
    }
    (height * SKEW_TAN).min(width * 0.25)
}

/// 返回 `-10deg` 平行四边形顺时针四个顶点（左上、右上、右下、左下）。
pub fn parallelogram_points(ox: f32, oy: f32, w: f32, h: f32) -> [Point<Pixels>; 4] {
    let dx = skew_dx(h, w);
    [
        point(px(ox + dx), px(oy)),
        point(px(ox + w), px(oy)),
        point(px(ox + w - dx), px(oy + h)),
        point(px(ox), px(oy + h)),
    ]
}

fn fill_polygon(pts: [Point<Pixels>; 4]) -> Option<Path<Pixels>> {
    let mut builder = PathBuilder::fill();
    builder.add_polygon(&pts, true);
    builder.build().ok()
}

/// 绘制 `-10deg` 斜切平行四边形立体底板，外层叠加正立文字子元素。
pub fn skewed_plate(spec: SkewPlateSpec) -> AnyElement {
    let dark = theme::mode().is_dark();
    canvas(
        |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let bevel = spec.bevel_px.max(0.0);
            let h = (f32::from(bounds.size.height) - bevel).max(8.0);
            if w <= 2.0 {
                return;
            }

            if bevel > 0.0 {
                let bevel_pts = parallelogram_points(ox, oy + bevel, w, h);
                if let Some(path) = fill_polygon(bevel_pts) {
                    window.paint_path(path, spec.bevel);
                }
            }

            let main_pts = parallelogram_points(ox, oy, w, h);
            if let Some(path) = fill_polygon(main_pts) {
                window.paint_path(
                    path,
                    linear_gradient(
                        180.0,
                        linear_color_stop(spec.top, 0.0),
                        linear_color_stop(spec.bottom, 1.0),
                    ),
                );
            }

            if spec.specular {
                let strip_h = 2.5_f32.min(h * 0.25);
                let dx = skew_dx(h, w);
                let strip_dx = skew_dx(strip_h, w);
                let strip_pts = [
                    point(px(ox + dx), px(oy)),
                    point(px(ox + w), px(oy)),
                    point(px(ox + w - strip_dx), px(oy + strip_h)),
                    point(px(ox + dx - strip_dx), px(oy + strip_h)),
                ];
                if let Some(path) = fill_polygon(strip_pts) {
                    let sheen = if dark {
                        rgba(0xFF_FF_FF_24)
                    } else {
                        rgba(0xFF_FF_FF_40)
                    };
                    window.paint_path(path, sheen);
                }
            }

            if let Some(stroke_color) = spec.outline {
                let mut outline = PathBuilder::stroke(px(1.5));
                outline.add_polygon(&main_pts, true);
                if let Ok(path) = outline.build() {
                    window.paint_path(path, stroke_color);
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}

/// 精确 37° 斜线纹（`/` 方向），水平步长按垂线间距与 `1 / sin(37°)` 换算。
/// 外层强制裁剪，避免调用方未设置 `overflow_hidden` 时斜纹溢出容器边界。
pub fn stripe_37_fill(color: Rgba, stroke_px: f32, pitch_px: f32) -> impl IntoElement {
    div().absolute().inset_0().overflow_hidden().child(
        canvas(
            |_bounds, _window, _cx| (),
            move |bounds, (), window, _cx| {
                let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                if w <= 0.0 || h <= 0.0 || stroke_px <= 0.0 || pitch_px <= 0.5 {
                    return;
                }
                let band = stroke_px * INV_SIN_37_DEG;
                let step = pitch_px * INV_SIN_37_DEG;
                let run = h * COT_37_DEG;

                let mut path: Option<Path<Pixels>> = None;
                let mut start = -(run + band);
                while start < w {
                    let p0 = point(px(x + start), px(y + h));
                    let p1 = point(px(x + start + band), px(y + h));
                    let p2 = point(px(x + start + run + band), px(y));
                    let p3 = point(px(x + start + run), px(y));
                    if let Some(existing) = path.as_mut() {
                        existing.move_to(p0);
                        existing.line_to(p1);
                        existing.line_to(p2);
                        existing.line_to(p3);
                    } else {
                        let mut created = Path::new(p0);
                        created.line_to(p1);
                        created.line_to(p2);
                        created.line_to(p3);
                        path = Some(created);
                    }
                    start += step;
                }
                if let Some(path) = path {
                    window.paint_path(path, color);
                }
            },
        )
        .size_full(),
    )
}

fn arc_endpoints(
    cx: f32,
    cy: f32,
    r: f32,
    start_deg: f32,
    sweep_deg: f32,
) -> (Point<Pixels>, Point<Pixels>) {
    let start_rad = start_deg.to_radians();
    let end_rad = (start_deg + sweep_deg).to_radians();
    (
        point(px(cx + r * start_rad.cos()), px(cy + r * start_rad.sin())),
        point(px(cx + r * end_rad.cos()), px(cy + r * end_rad.sin())),
    )
}

fn build_arc_stroke(
    cx: f32,
    cy: f32,
    radius: f32,
    start_deg: f32,
    sweep_deg: f32,
    stroke_width: f32,
) -> Option<Path<Pixels>> {
    if radius <= 1.0 || sweep_deg.abs() < 1.0 {
        return None;
    }
    let (start, end) = arc_endpoints(cx, cy, radius, start_deg, sweep_deg);
    let large_arc = sweep_deg.abs() > 180.0;
    let sweep_flag = sweep_deg >= 0.0;
    let mut builder = PathBuilder::stroke(px(stroke_width));
    builder.move_to(start);
    builder.arc_to(
        point(px(radius), px(radius)),
        px(0.0),
        large_arc,
        sweep_flag,
        end,
    );
    builder.build().ok()
}

fn build_four_point_sparkle(cx: f32, cy: f32, outer_r: f32, inner_r: f32) -> Option<Path<Pixels>> {
    let pts = [
        point(px(cx), px(cy - outer_r)),
        point(px(cx + inner_r), px(cy - inner_r)),
        point(px(cx + outer_r), px(cy)),
        point(px(cx + inner_r), px(cy + inner_r)),
        point(px(cx), px(cy + outer_r)),
        point(px(cx - inner_r), px(cy + inner_r)),
        point(px(cx - outer_r), px(cy)),
        point(px(cx - inner_r), px(cy - inner_r)),
    ];
    let mut builder = PathBuilder::fill();
    builder.add_polygon(&pts, true);
    builder.build().ok()
}

fn paint_halo_frame(
    size_px: f32,
    primary: Rgba,
    cyan: Rgba,
    sparkle_color: Rgba,
    phase: f32,
) -> impl IntoElement {
    let outer_angle = phase * 360.0;
    let inner_angle = -phase * 360.0 * 1.5;
    let pulse = 0.85 + 0.25 * (phase * std::f32::consts::TAU).sin().abs();

    canvas(
        move |_, _, _| {},
        move |bounds, (), window, _| {
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            let cx = f32::from(bounds.origin.x) + bw * 0.5;
            let cy = f32::from(bounds.origin.y) + bh * 0.5;
            let half = bw.min(bh) * 0.5;
            let stroke_w = (half / 12.0).clamp(1.5, 3.5);

            let outer_r = half * 0.84;
            for offset in [0.0_f32, 180.0_f32] {
                if let Some(path) =
                    build_arc_stroke(cx, cy, outer_r, outer_angle + offset, 128.0, stroke_w)
                {
                    window.paint_path(path, primary);
                }
            }

            let mid_r = half * 0.58;
            for offset in [0.0_f32, 120.0_f32, 240.0_f32] {
                if let Some(path) =
                    build_arc_stroke(cx, cy, mid_r, inner_angle + offset, 72.0, stroke_w * 0.8)
                {
                    window.paint_path(path, cyan);
                }
            }

            let sparkle_outer = half * 0.30 * pulse;
            let sparkle_inner = sparkle_outer * 0.28;
            if let Some(sparkle) = build_four_point_sparkle(cx, cy, sparkle_outer, sparkle_inner) {
                window.paint_path(sparkle, sparkle_color);
            }
        },
    )
    .size(px(size_px))
}

/// 同心断环光环加载器。严格仅使用学院主色与冰青，不出现黄色。
pub fn halo_spinner(id: impl Into<ElementId>, size_px: f32, animated: bool) -> AnyElement {
    let primary = theme::accent();
    let cyan = theme::cyan();
    let sparkle = theme::cyan_bright();

    if animated {
        div()
            .flex_none()
            .size(px(size_px))
            .flex()
            .items_center()
            .justify_center()
            .with_animation(
                id.into(),
                Animation::new(Duration::from_millis(4200)).repeat(),
                move |container, phase| {
                    container.child(paint_halo_frame(size_px, primary, cyan, sparkle, phase))
                },
            )
            .into_any_element()
    } else {
        div()
            .flex_none()
            .size(px(size_px))
            .flex()
            .items_center()
            .justify_center()
            .child(paint_halo_frame(size_px, primary, cyan, sparkle, 0.125))
            .into_any_element()
    }
}

/// 主区页面背景由柔和三角晶格底纹、顶部渐变与右上角夏莱徽章水印组成。
pub fn backdrop() -> AnyElement {
    let dark = theme::mode().is_dark();
    let top_alpha = if dark { 0.06 } else { 0.045 };
    let crest_alpha = if dark { 24 } else { 22 };

    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .child(crate::common::shittim_assets::tiled_mosaic(dark))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(220.))
                .bg(linear_gradient(
                    180.0,
                    linear_color_stop(theme::accent().opacity(top_alpha), 0.0),
                    linear_color_stop(theme::transparent(), 1.0),
                )),
        )
        .child(div().absolute().top(px(24.)).right(px(32.)).child(
            crate::common::shittim_assets::icon_asset(
                crate::common::shittim_assets::AssetId::SchaleCrest,
                crate::common::shittim_assets::BakeMode::Tint {
                    color: theme::accent_rgb(),
                    alpha: crest_alpha,
                },
                176.0,
            ),
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{COT_37_DEG, INV_SIN_37_DEG, parallelogram_points, skew_dx};

    #[test]
    fn skew_dx_respects_bounds_and_ten_degree_tan() {
        assert_eq!(skew_dx(0.0, 100.0), 0.0);
        assert_eq!(skew_dx(40.0, 0.0), 0.0);
        let dx = skew_dx(40.0, 120.0);
        assert!((dx - 40.0 * super::SKEW_TAN).abs() < 1e-4);
        // 极窄宽度的按钮不得过度倾斜，夹在宽度的四分之一以内。
        assert_eq!(skew_dx(100.0, 20.0), 5.0);
    }

    #[test]
    fn parallelogram_vertices_match_clockwise_skewed_order() {
        let pts = parallelogram_points(10.0, 20.0, 100.0, 40.0);
        let dx = skew_dx(40.0, 100.0);
        assert!((f32::from(pts[0].x) - (10.0 + dx)).abs() < 1e-4);
        assert!((f32::from(pts[0].y) - 20.0).abs() < 1e-4);
        assert!((f32::from(pts[1].x) - 110.0).abs() < 1e-4);
        assert!((f32::from(pts[2].x) - (110.0 - dx)).abs() < 1e-4);
        assert!((f32::from(pts[2].y) - 60.0).abs() < 1e-4);
        assert!((f32::from(pts[3].x) - 10.0).abs() < 1e-4);
    }

    #[test]
    fn stripe_37_constants_satisfy_right_triangle_identity() {
        let tan_37 = 37.0_f32.to_radians().tan();
        let sin_37 = 37.0_f32.to_radians().sin();
        assert!((COT_37_DEG - 1.0 / tan_37).abs() < 1e-4);
        assert!((INV_SIN_37_DEG - 1.0 / sin_37).abs() < 1e-4);
    }
}
