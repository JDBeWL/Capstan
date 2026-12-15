//! 工业质感的自绘件，含切角、三色条、斜线纹与等高线。
//! 切角 = 可点击。在块的右下角盖一块底色三角，画在背景之后、内容之下。
//! 调用方必须给右侧留出 `cut + 一段固定值` 的内边距，文字才不会压进切角。

use std::cell::RefCell;
use std::time::Duration;

use crate::platform::*;
use crate::theme;

/// 3px 顶部三色强调条。槽位由主题包声明。
pub fn tri_strip() -> AnyElement {
    crate::theme::SurfaceRenderer::top_strip()
}

/// 启动首帧的顶部强调条，从左往右扫满，只播一次。
pub fn tri_strip_sweep() -> AnyElement {
    let sweep = match crate::theme::SurfaceRenderer::slot("window.top_strip") {
        Some(capstan_theme::Slot::TriColorStrip { sweep_on_start, .. }) => sweep_on_start,
        Some(_) => false,
        // 兼容没有声明顶部槽位的旧工业主题。
        None => theme::is_industrial(),
    };
    if !sweep {
        return div().into_any_element();
    }
    let duration_ms = crate::common::anim::MOTION_SWEEP_MS;
    div()
        .flex_none()
        .h(px(theme::TRI_H))
        .w_full()
        .overflow_hidden()
        .with_animation(
            "startup-tri-sweep",
            Animation::new(Duration::from_millis(duration_ms)).with_easing(theme::ease_ui_std()),
            move |el, t| {
                el.child(
                    div()
                        .h_full()
                        .w(relative(t))
                        .overflow_hidden()
                        .child(tri_strip()),
                )
            },
        )
        .into_any_element()
}

/// 右下角切角。`backdrop` 是块所在容器的底色，用来盖掉三角区域；仅 `Endfield` 绘制。
pub fn cut_br(size: f32, backdrop: Rgba) -> AnyElement {
    cut_corner(capstan_theme::Corner::Br, size, backdrop)
}

/// 左上角切角，仅 `Endfield` 风格绘制。
pub fn cut_tl(size: f32, backdrop: Rgba) -> AnyElement {
    cut_corner(capstan_theme::Corner::Tl, size, backdrop)
}

/// 按主题声明的角与基准尺寸绘制切角。未启用或该角不在清单里时返回空元素。
pub fn cut_corner(corner: capstan_theme::Corner, size: f32, backdrop: Rgba) -> AnyElement {
    if !theme::corner_cut_enabled() || !theme::cuts_corner(corner) {
        // 不画的时候也必须离流，这个空 div 会作为 flex 子项参与排布，父级设了 `gap` 的话
        // 就会在末尾多出一格，把前面的内容整体推偏（按钮里正好是 4px）。
        return div().absolute().into_any_element();
    }
    cut_corner_raw(corner, size * theme::corner_cut_scale(), backdrop)
}

/// 不受主题几何约束的原始切角，供 `cut_plate` 槽位自行声明角与尺寸。
pub fn cut_corner_raw(corner: capstan_theme::Corner, size: f32, backdrop: Rgba) -> AnyElement {
    if !size.is_finite() || size <= 0.0 {
        return div().absolute().into_any_element();
    }
    let cut = canvas(
        |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let mut path = PathBuilder::fill();
            path.move_to(match corner {
                capstan_theme::Corner::Tl => point(px(x), px(y)),
                capstan_theme::Corner::Tr => point(px(x + w), px(y)),
                capstan_theme::Corner::Bl => point(px(x), px(y + h)),
                capstan_theme::Corner::Br => point(px(x + w), px(y + h)),
            });
            match corner {
                capstan_theme::Corner::Tl => {
                    path.line_to(point(px(x + w), px(y)));
                    path.line_to(point(px(x), px(y + h)));
                }
                capstan_theme::Corner::Tr => {
                    path.line_to(point(px(x), px(y)));
                    path.line_to(point(px(x + w), px(y + h)));
                }
                capstan_theme::Corner::Bl => {
                    path.line_to(point(px(x + w), px(y + h)));
                    path.line_to(point(px(x), px(y)));
                }
                capstan_theme::Corner::Br => {
                    path.line_to(point(px(x), px(y + h)));
                    path.line_to(point(px(x + w), px(y)));
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, backdrop);
            }
        },
    )
    .absolute();
    let cut = match corner {
        capstan_theme::Corner::Tl => cut.top_0().left_0(),
        capstan_theme::Corner::Tr => cut.top_0().right_0(),
        capstan_theme::Corner::Bl => cut.bottom_0().left_0(),
        capstan_theme::Corner::Br => cut.bottom_0().right_0(),
    };
    cut.w(px(size)).h(px(size)).into_any_element()
}

/// 圆角卡片的四角外廓遮罩，用于在 `overflow_hidden` 仅按矩形裁切时
/// 以父容器底色覆盖弧外溢出的子元素像素，再由容器边框叠画其上。
pub fn rounded_corners_mask(radius: f32, border: f32, backdrop: Rgba) -> AnyElement {
    if !radius.is_finite() || radius <= 0.0 {
        return div().absolute().into_any_element();
    }
    let border = if border.is_finite() {
        border.max(0.0)
    } else {
        0.0
    };
    canvas(
        |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            if let Some(path) = build_rounded_corners_mask(x, y, w, h, radius, border) {
                window.paint_path(path, backdrop);
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

fn build_rounded_corners_mask(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    border: f32,
) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    // `bounds` 是扣除边框后的内容矩形，外圆角半径 `radius` 对应的内圆角半径为 `radius - border`。
    let inner_r = (radius - border).max(0.0).min(w * 0.5).min(h * 0.5);
    if inner_r <= 0.0 {
        return None;
    }
    // 遮罩弧落在边框中线，避免压暗内半侧边框同时完全覆盖弧外溢出的子元素。
    let mask_r = inner_r + border * 0.5;
    let dx = (mask_r * mask_r - inner_r * inner_r).max(0.0).sqrt();
    let offset = (inner_r - dx).max(0.0);
    let radii = point(px(mask_r), px(mask_r));

    let mut path = PathBuilder::fill();

    // 左上角。
    path.move_to(point(px(x), px(y)));
    path.line_to(point(px(x + offset), px(y)));
    path.arc_to(radii, px(0.0), false, false, point(px(x), px(y + offset)));
    path.line_to(point(px(x), px(y)));

    // 右上角。
    path.move_to(point(px(x + w), px(y)));
    path.line_to(point(px(x + w), px(y + offset)));
    path.arc_to(
        radii,
        px(0.0),
        false,
        false,
        point(px(x + w - offset), px(y)),
    );
    path.line_to(point(px(x + w), px(y)));

    // 右下角。
    path.move_to(point(px(x + w), px(y + h)));
    path.line_to(point(px(x + w - offset), px(y + h)));
    path.arc_to(
        radii,
        px(0.0),
        false,
        false,
        point(px(x + w), px(y + h - offset)),
    );
    path.line_to(point(px(x + w), px(y + h)));

    // 左下角。
    path.move_to(point(px(x), px(y + h)));
    path.line_to(point(px(x), px(y + h - offset)));
    path.arc_to(
        radii,
        px(0.0),
        false,
        false,
        point(px(x + offset), px(y + h)),
    );
    path.line_to(point(px(x), px(y + h)));

    path.build().ok()
}

/// 贴在容器底边的一条 1px 分隔线。绝对定位，不占布局。
/// 用 `border_b_1` 的话，定高容器会被吃掉 1px 内容区，只有部分风格画线时
/// 那一套风格的内容也会整体矮 1px。容器需要 `relative`。
pub fn rule_b(color: Rgba) -> AnyElement {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(theme::RULE_W))
        .bg(color)
        .into_any_element()
}

/// 斜线纹（`/` 方向），铺满所在容器。角度、线宽与间距来自 `section.eyebrow` 槽位。
/// 容器要 `relative`；作为背景层时放在第一个子元素。
pub fn hatch_fill(color: Rgba) -> AnyElement {
    crate::theme::SurfaceRenderer::hatch(color)
}

/// 通用斜纹填充。角度取 0..90 度，超出范围时退回 45 度。
pub fn stripe_fill(angle: f32, width: f32, gap: f32, color: Rgba) -> AnyElement {
    let angle = if angle.is_finite() && angle > 0.0 && angle < 90.0 {
        angle
    } else {
        45.0
    };
    let step = (width + gap).max(1.0);
    canvas(
        |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let slope = angle.to_radians().tan().max(0.05);
            let shift = h / slope;
            let mut start = -shift;
            let mut path = PathBuilder::fill();
            while start < w + shift {
                path.move_to(point(px(x + start), px(y + h)));
                path.line_to(point(px(x + start + width), px(y + h)));
                path.line_to(point(px(x + start + shift + width), px(y)));
                path.line_to(point(px(x + start + shift), px(y)));
                start += step;
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .absolute()
    .size_full()
    .into_any_element()
}

/// 两角各一片极淡的等高线，不闭合。几何由 [`crate::common::contour`] 生成，坡度叠加
/// 涟漪，只留横穿整片的开放线。纹理主题已有贴图背景，不再叠加；切换主题时旧背景
/// 若被 GPUI 复用，短路也能避免旧主题的细线残留。`ink` 是主题槽位给出的颜色引用，
/// 缺省沿用正文墨色；`inset` 收紧绘制区域，`density` 控制等值线密度（1.0 为基准）。
pub fn contour_fill(ink: Option<Rgba>, inset: f32, density: f32) -> AnyElement {
    if theme::is_textured() {
        return div().absolute().into_any_element();
    }
    let surface = canvas(
        |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let scale = window.scale_factor();
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            if w < 200.0 || h < 150.0 {
                return;
            }
            let ink = ink.unwrap_or_else(theme::text);
            // 右上。页头右侧那条空带，线从上边垂下来。
            let band_w = (w * 0.46).clamp(240.0, 460.0);
            let band_h = (h * 0.20).clamp(96.0, 148.0);
            paint_patch(
                window,
                ink.opacity(CONTOUR_INK),
                (x + w - band_w, y),
                (band_w, band_h),
                CONTOUR_SEED_TOP,
                scale,
                density,
            );
            // 左下。贴着左边与下边的一小片。它压在曲目上，比页头那条带淡一档。
            let corner_w = (w * 0.32).clamp(200.0, 340.0);
            let corner_h = (h * 0.26).clamp(120.0, 200.0);
            paint_patch(
                window,
                ink.opacity(CONTOUR_INK * 0.7),
                (x, y + h - corner_h),
                (corner_w, corner_h),
                CONTOUR_SEED_BOTTOM,
                scale,
                density,
            );
        },
    )
    .absolute()
    .size_full();
    let inset = if inset.is_finite() {
        inset.max(0.0)
    } else {
        0.0
    };
    let surface = if inset > 0.0 {
        surface
            .top(px(inset))
            .left(px(inset))
            .right(px(inset))
            .bottom(px(inset))
    } else {
        surface.inset_0()
    };
    surface.into_any_element()
}

/// 一整片等高线的墨色。只做底色质感，深色主题里同样是一层薄墨。
const CONTOUR_INK: f32 = 0.085;
/// 线宽。比 1px 细线略粗一点，缩放到高分屏才不会掉成虚线。
const CONTOUR_W: f32 = 1.2;
/// 淡出用的指数。压过线性，片缘那几档掉得更快，线不会被片的矩形边掐断。
const CONTOUR_FALLOFF: f32 = 1.5;
/// 两片各用一个种子，更换种子即换一片地形。
const CONTOUR_SEED_TOP: u32 = 20_261_013;
const CONTOUR_SEED_BOTTOM: u32 = 7_741;

/// 画一片等高线。第一次遇到这组尺寸、缩放与墨色时烘成位图，之后每帧只贴一次图。
/// 逐帧重跑路径光栅化约需 1.7ms，是这一屏最贵的绘制项。
fn paint_patch(
    window: &mut Window,
    ink: Rgba,
    origin: (f32, f32),
    extent: (f32, f32),
    seed: u32,
    scale: f32,
    density: f32,
) {
    let Some(image) = patch_image(window, extent, seed, scale, ink, density) else {
        return;
    };
    let bounds = Bounds {
        origin: point(px(origin.0), px(origin.1)),
        size: size(px(extent.0), px(extent.1)),
    };
    window
        .paint_image(bounds, bounds, Corners::default(), image, 0, false)
        .ok();
}

/// 贴图缓存的键，由主题代次、量化尺寸、种子、墨色与缩放组成；任一项变了才重烘。
#[derive(Clone, Copy, PartialEq, Eq)]
struct PatchKey {
    generation: u64,
    width_steps: i32,
    height_steps: i32,
    seed: u32,
    ink: u32,
    scale_pct: u16,
    density_pct: u16,
}

impl PatchKey {
    fn new(
        generation: u64,
        extent: (f32, f32),
        seed: u32,
        scale: f32,
        ink: Rgba,
        density: f32,
    ) -> Self {
        Self {
            generation,
            width_steps: (extent.0 / PATCH_STEP).ceil().max(1.0) as i32,
            height_steps: (extent.1 / PATCH_STEP).ceil().max(1.0) as i32,
            seed,
            ink: u32::from(ink),
            scale_pct: (scale * 100.0).round() as u16,
            density_pct: (density * 100.0).round() as u16,
        }
    }

    fn bake_extent(self) -> (f32, f32) {
        (
            self.width_steps as f32 * PATCH_STEP,
            self.height_steps as f32 * PATCH_STEP,
        )
    }
}

thread_local! {
    static PATCH_IMAGES: RefCell<Vec<(PatchKey, std::sync::Arc<RenderImage>)>> =
        const { RefCell::new(Vec::new()) };
}

/// 保留最近几份。拖窗口时会连续跨过几个量化档，留一份会一直重烘。
const PATCH_CACHE_LEN: usize = 8;

/// 尺寸量化步长。拖动窗口边框时每一帧的尺寸都不同，按真实尺寸做键即每帧重烘一次，
/// 单片 7 ms，两片占去一帧绘制时间的三分之二。量化到 16px 后一段拖动只烘几次，
/// 贴图最多被拉伸 16px，淡墨等高线在这个尺度上无法察觉。
const PATCH_STEP: f32 = 16.0;

fn patch_image(
    window: &mut Window,
    extent: (f32, f32),
    seed: u32,
    scale: f32,
    ink: Rgba,
    density: f32,
) -> Option<std::sync::Arc<RenderImage>> {
    // 向上取整，烘出的图不小于要贴的矩形，缩放只发生在档内，不会发糊。
    let key = PatchKey::new(
        crate::theme::runtime::generation(),
        extent,
        seed,
        scale,
        ink,
        density,
    );
    let hit = PATCH_IMAGES.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(cached, _)| *cached == key)
            .map(|(_, image)| std::sync::Arc::clone(image))
    });
    if hit.is_some() {
        return hit;
    }

    let bake_extent = key.bake_extent();
    let patched = crate::common::contour::patch(bake_extent.0, bake_extent.1, seed, density);
    let image = std::sync::Arc::new(RenderImage::new([bake(&patched, bake_extent, scale, ink)?]));
    let evicted = PATCH_IMAGES.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.push((key, std::sync::Arc::clone(&image)));
        if cache.len() > PATCH_CACHE_LEN {
            Some(cache.remove(0).1)
        } else {
            None
        }
    });
    // 淘汰的贴图必须从图集释放，否则连续拖窗口会累积无人使用的贴图。
    if let Some(old) = evicted {
        window.drop_image(old).ok();
    }
    Some(image)
}

/// 把一片等高线烘成 BGRA 位图，线宽、淡出档位、墨色都提前算进像素里。
/// 同一档内取最大覆盖，相邻线段在接头处才不会叠深；档与档之间是同一墨色的叠加，
/// 因此只需累一条 alpha 通道。
fn bake(
    patch: &crate::common::contour::Patch,
    extent: (f32, f32),
    scale: f32,
    ink: Rgba,
) -> Option<image::Frame> {
    let width = ((extent.0 * scale).ceil() as u32).max(1);
    let height = ((extent.1 * scale).ceil() as u32).max(1);
    if width > 4096 || height > 4096 {
        return None;
    }
    let len = (width * height) as usize;
    let mut cover = vec![0u8; len];
    let mut alpha = vec![0u8; len];
    let steps = usize::from(crate::common::contour::FADE_STEPS);

    for bucket in 1..=steps {
        for heavy in [false, true] {
            cover.fill(0);
            let half = if heavy { CONTOUR_W * 1.5 } else { CONTOUR_W } * scale * 0.5;
            let mut painted = false;
            for run in &patch.runs {
                if usize::from(run.weight) != bucket || run.heavy != heavy {
                    continue;
                }
                painted = true;
                for pair in run.points.windows(2) {
                    stamp(&mut cover, width, height, pair[0], pair[1], half, scale);
                }
            }
            if !painted {
                continue;
            }
            // 片心那一档用满墨色，往片缘一档比一档淡，最后一档几乎看不见。
            let strength = bucket as f32 / steps as f32;
            composite(&mut alpha, &cover, ink.a * strength.powf(CONTOUR_FALLOFF));
        }
    }

    let (r, g, b) = (
        (ink.r * 255.0).round() as u8,
        (ink.g * 255.0).round() as u8,
        (ink.b * 255.0).round() as u8,
    );
    let mut pixels = vec![0u8; len * 4];
    for (index, slot) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        // RenderImage 要 BGRA，通道顺序在这里就换好。
        slot[0] = b;
        slot[1] = g;
        slot[2] = r;
        slot[3] = alpha[index];
    }
    image::RgbaImage::from_raw(width, height, pixels).map(image::Frame::new)
}

/// 把一层的覆盖度并进 alpha 通道。同色叠加只需累 alpha，不必逐像素合成颜色。
fn composite(alpha: &mut [u8], cover: &[u8], level: f32) {
    for (dst, &cov) in alpha.iter_mut().zip(cover.iter()) {
        if cov == 0 {
            continue;
        }
        // level 已经把「档位强度 × 墨色 alpha」算进来，cover 是这一层的覆盖度。
        let src = (level * f32::from(cov) / 255.0 * 255.0)
            .round()
            .clamp(0.0, 255.0) as u32;
        let below = u32::from(*dst);
        // src over dst，a = a1 + a2(1 - a1)
        *dst = (src + below * (255 - src) / 255).min(255) as u8;
    }
}

/// 4×4 次采样铺一条线段。用线段自身的局部坐标判定内外，等价于一个方头矩形，
/// 比逐点做多边形内外测试便宜。
const SUBSAMPLES: u32 = 4;

fn stamp(
    cover: &mut [u8],
    width: u32,
    height: u32,
    a: (f32, f32),
    b: (f32, f32),
    half: f32,
    scale: f32,
) {
    let (x1, y1) = (a.0 * scale, a.1 * scale);
    let (x2, y2) = (b.0 * scale, b.1 * scale);
    let (dx, dy) = (x2 - x1, y2 - y1);
    let len_sq = dx * dx + dy * dy;
    if len_sq <= f32::EPSILON {
        return;
    }
    let len = len_sq.sqrt();
    let reach = (len + half).ceil();
    let min_x = (x1.min(x2) - reach).max(0.0) as u32;
    let min_y = (y1.min(y2) - reach).max(0.0) as u32;
    let max_x = (x1.max(x2) + reach).min((width - 1) as f32) as u32;
    let max_y = (y1.max(y2) + reach).min((height - 1) as f32) as u32;

    let inv = 1.0 / (SUBSAMPLES * SUBSAMPLES) as f32;
    for py in min_y..=max_y {
        for px in min_x..=max_x {
            let mut inside = 0u32;
            for sy in 0..SUBSAMPLES {
                for sx in 0..SUBSAMPLES {
                    let fx = px as f32 + (sx as f32 + 0.5) / SUBSAMPLES as f32;
                    let fy = py as f32 + (sy as f32 + 0.5) / SUBSAMPLES as f32;
                    let (rx, ry) = (fx - x1, fy - y1);
                    let along = (rx * dx + ry * dy) / len_sq;
                    let across = (rx * -dy + ry * dx) / len;
                    if (0.0..=1.0).contains(&along) && across.abs() <= half {
                        inside += 1;
                    }
                }
            }
            if inside > 0 {
                let cov = (inside as f32 * inv * 255.0).round() as u8;
                let slot = &mut cover[(py * width + px) as usize];
                *slot = (*slot).max(cov);
            }
        }
    }
}

/// 页面背景，槽位决定等高线、堆叠贴图或纯色。以主题代次作为元素 ID，切主题时
/// 强制重建背景子树，避免旧主题的 `canvas` 图层（尤其是等高线或水印）在新主题
/// 下残留成细线。
pub fn page_backdrop() -> AnyElement {
    div()
        .id(SharedString::from(format!(
            "page-backdrop-{}",
            crate::theme::runtime::generation()
        )))
        .absolute()
        .inset_0()
        .child(crate::theme::SurfaceRenderer::backdrop())
        .into_any_element()
}

/// 三色条必须是一条窄带，不能变成色块。
const _: () = assert!(crate::theme::TRI_H <= 4.0);

#[cfg(test)]
mod tests {
    // 不写 `use super::*`，`crate::platform::*` 带进来的 gpui `test` 宏会遮蔽内置 `#[test]`。
    use super::{PatchKey, build_rounded_corners_mask};
    use crate::platform::Rgba;

    #[test]
    fn patch_key_bake_extent_uses_quantized_dimensions_not_theme_generation() {
        let key = PatchKey::new(3, (460.0, 148.0), 42, 1.5, Rgba::default(), 1.0);
        let (w, h) = key.bake_extent();
        assert_eq!(w, 464.0, "宽度应按 16px 向上取整，不能受主题代次影响");
        assert_eq!(h, 160.0, "高度应按 16px 向上取整，不能拿宽度当高度");
    }

    #[test]
    fn rounded_corners_mask_builds_for_positive_radius_and_skips_degenerate_bounds() {
        assert!(build_rounded_corners_mask(0.0, 0.0, 358.0, 640.0, 12.0, 1.0).is_some());
        assert!(build_rounded_corners_mask(0.0, 0.0, 10.0, 10.0, 12.0, 1.0).is_some());
        assert!(build_rounded_corners_mask(0.0, 0.0, 358.0, 640.0, 0.0, 1.0).is_none());
        assert!(build_rounded_corners_mask(0.0, 0.0, 358.0, 640.0, 1.0, 1.0).is_none());
        assert!(build_rounded_corners_mask(0.0, 0.0, 0.0, 640.0, 12.0, 1.0).is_none());
    }
}
