//! 源自 `Shittim Canvas NEXT` 的界面贴图解码、配色烘焙与 3-slice、9-slice 绘制基元。
//! 贴图按需解码并烘焙为 `BGRA` 放入每线程 LRU，淘汰时及时从窗口图集释放。

use std::cell::RefCell;
use std::sync::Arc;

use image::ImageFormat;

use capstan_theme::ImageFit;

use crate::platform::*;
use crate::theme;

/// 收录自 `Shittim Canvas NEXT` 的内置贴图标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AssetId {
    BgMosaic,
    BgWave,
    NavigatorBg,
    TabBg,
    TabSelectedBg,
    DialogBg,
    DialogPlainBg,
    OkBtn,
    BtnPrimaryYellow,
    ToastBg,
    SearchField,
    TitleDivider,
    SchaleCrest,
}

/// 贴图颜色烘焙模式。缓存键直接包含此枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BakeMode {
    /// 保持原色（只做 `RGBA` 到 `BGRA` 通道重排）。
    AsIs,
    /// 将原始灰度与亮度乘以目标 `0xRRGGBB`，透明度乘以 `alpha / 255`。
    Tint { color: u32, alpha: u8 },
    /// 保留晶格明暗层次并将其重映射到学院主色的深调版，确保纯白前景字清晰可读。
    CrystalTint { color: u32 },
    /// 面板、按钮与选项卡的明暗自适应；深色自动重映射到 `Plana` 深靛蓝晶格。
    SurfaceAdaptive { dark: bool },
    /// 浅粉晶格底纹平铺，在阿罗娜浅色与普拉娜深色下自动控制对比度与不透明度。
    MosaicAdaptive { dark: bool },
}

#[derive(Clone)]
struct AssetMeta {
    bytes: Arc<[u8]>,
    w: u32,
    h: u32,
    /// 9-slice 与 3-slice 边框像素，顺序为 `[left, top, right, bottom]`。
    borders: [u32; 4],
}

macro_rules! asset_meta {
    ($file:literal, $w:expr, $h:expr, [$l:expr, $t:expr, $r:expr, $b:expr]) => {
        AssetMeta {
            bytes: crate::theme::runtime::asset_bytes(concat!("assets/", $file))
                .unwrap_or_default(),
            w: $w,
            h: $h,
            borders: [$l, $t, $r, $b],
        }
    };
}

impl AssetId {
    /// 包内文件名。绘制原语与测试都按它以 `assets/<file>` 取字节。
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::BgMosaic => "bg_mosaic.png",
            Self::BgWave => "bg_wave.png",
            Self::NavigatorBg => "navigator_bg.png",
            Self::TabBg => "tab_bg.png",
            Self::TabSelectedBg => "tab_selected_bg.png",
            Self::DialogBg => "dialog_bg.png",
            Self::DialogPlainBg => "dialog_plain_bg.png",
            Self::OkBtn => "ok_btn.png",
            Self::BtnPrimaryYellow => "btn_primary_yellow.png",
            Self::ToastBg => "toast_bg.png",
            Self::SearchField => "search_field.png",
            Self::TitleDivider => "title_divider.png",
            Self::SchaleCrest => "schale_crest.png",
        }
    }

    /// 该内嵌图对应的主题槽位名。槽位存在时优先走通用渲染器。
    #[must_use]
    pub const fn slot_name(self) -> Option<&'static str> {
        match self {
            Self::BgMosaic | Self::BgWave | Self::SchaleCrest => None,
            Self::NavigatorBg => Some("nav.active_plate"),
            Self::TabBg => Some("nav.tab"),
            Self::TabSelectedBg => Some("nav.tab_selected"),
            Self::DialogBg => Some("dialog"),
            Self::DialogPlainBg => Some("dialog.plain"),
            Self::OkBtn => Some("dialog.ok_button"),
            Self::BtnPrimaryYellow => Some("button.primary"),
            Self::ToastBg => Some("toast"),
            Self::SearchField => Some("search.field"),
            Self::TitleDivider => Some("section.divider"),
        }
    }

    fn meta(self) -> AssetMeta {
        match self {
            Self::BgMosaic => asset_meta!("bg_mosaic.png", 375, 316, [0, 0, 0, 0]),
            Self::BgWave => asset_meta!("bg_wave.png", 750, 442, [0, 0, 0, 0]),
            Self::NavigatorBg => asset_meta!("navigator_bg.png", 288, 120, [28, 0, 230, 0]),
            Self::TabBg => asset_meta!("tab_bg.png", 240, 100, [50, 0, 170, 0]),
            Self::TabSelectedBg => asset_meta!("tab_selected_bg.png", 240, 100, [50, 0, 170, 0]),
            Self::DialogBg => asset_meta!("dialog_bg.png", 250, 250, [81, 47, 118, 83]),
            Self::DialogPlainBg => asset_meta!("dialog_plain_bg.png", 250, 250, [74, 88, 128, 112]),
            Self::OkBtn => asset_meta!("ok_btn.png", 280, 90, [122, 0, 122, 0]),
            Self::BtnPrimaryYellow => {
                asset_meta!("btn_primary_yellow.png", 256, 128, [117, 0, 132, 0])
            }
            Self::ToastBg => asset_meta!("toast_bg.png", 320, 80, [147, 0, 145, 0]),
            Self::SearchField => asset_meta!("search_field.png", 120, 120, [13, 13, 13, 13]),
            Self::TitleDivider => asset_meta!("title_divider.png", 394, 20, [24, 0, 24, 0]),
            Self::SchaleCrest => asset_meta!("schale_crest.png", 128, 128, [0, 0, 0, 0]),
        }
    }
}

type CacheKey = (u64, AssetId, BakeMode);

thread_local! {
    static ASSET_CACHE: RefCell<Vec<(CacheKey, Arc<RenderImage>)>> =
        const { RefCell::new(Vec::new()) };
}

const ASSET_CACHE_CAP: usize = 64;

/// 归一化矩形 `[x, y, w, h]`，供像素校验与绘制复用。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SubRect {
    pub dest_x: f32,
    pub dest_y: f32,
    pub dest_w: f32,
    pub dest_h: f32,
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

fn clamp_edge(val: f32) -> f32 {
    val.max(0.0)
}

/// 计算水平 3-slice 切片的目标矩形与源图归一化 UV。端帽保持纵横比，窄宽下按比例收窄防重叠。
pub(crate) fn compute_3slice_rects(
    ox: f32,
    oy: f32,
    w: f32,
    h: f32,
    tex_w: u32,
    tex_h: u32,
    border_l: u32,
    border_r: u32,
) -> Vec<SubRect> {
    let mut out = Vec::with_capacity(3);
    if w <= 0.5 || h <= 0.5 || tex_w == 0 || tex_h == 0 {
        return out;
    }
    let tw = tex_w as f32;
    let bl = (border_l as f32).min(tw * 0.9);
    let br = (border_r as f32).min(tw - bl);
    let scale = h / (tex_h as f32);
    let raw_l = bl * scale;
    let raw_r = br * scale;
    let cap_sum = raw_l + raw_r;
    let cap_scale = if cap_sum > w && cap_sum > 0.0 {
        w / cap_sum
    } else {
        1.0
    };
    let dl = raw_l * cap_scale;
    let dr = raw_r * cap_scale;
    let dm = clamp_edge(w - dl - dr);

    let ul = bl / tw;
    let ur = (tw - br) / tw;
    if dl > 0.25 && ul > 0.0 {
        out.push(SubRect {
            dest_x: ox,
            dest_y: oy,
            dest_w: dl,
            dest_h: h,
            u0: 0.0,
            v0: 0.0,
            u1: ul,
            v1: 1.0,
        });
    }
    if dm > 0.25 && ur > ul {
        out.push(SubRect {
            dest_x: ox + dl,
            dest_y: oy,
            dest_w: dm,
            dest_h: h,
            u0: ul,
            v0: 0.0,
            u1: ur,
            v1: 1.0,
        });
    }
    if dr > 0.25 && ur < 1.0 {
        out.push(SubRect {
            dest_x: ox + dl + dm,
            dest_y: oy,
            dest_w: dr,
            dest_h: h,
            u0: ur,
            v0: 0.0,
            u1: 1.0,
            v1: 1.0,
        });
    }
    out
}

/// 计算 9-slice 的最多九块矩形与源图 UV。宽高不足时对边角按比例压缩。
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_9slice_rects(
    ox: f32,
    oy: f32,
    w: f32,
    h: f32,
    tex_w: u32,
    tex_h: u32,
    borders: [u32; 4],
    corner_scale: f32,
) -> Vec<SubRect> {
    let mut out = Vec::with_capacity(9);
    if w <= 0.5 || h <= 0.5 || tex_w == 0 || tex_h == 0 {
        return out;
    }
    let [bl, bt, br, bb] = borders;
    let tw = tex_w as f32;
    let th = tex_h as f32;

    let raw_l = bl as f32 * corner_scale;
    let raw_r = br as f32 * corner_scale;
    let sx = if raw_l + raw_r > w && (raw_l + raw_r) > 0.0 {
        w / (raw_l + raw_r)
    } else {
        1.0
    };
    let dl = raw_l * sx;
    let dr = raw_r * sx;
    let dm = clamp_edge(w - dl - dr);

    let raw_t = bt as f32 * corner_scale;
    let raw_b = bb as f32 * corner_scale;
    let sy = if raw_t + raw_b > h && (raw_t + raw_b) > 0.0 {
        h / (raw_t + raw_b)
    } else {
        1.0
    };
    let dt = raw_t * sy;
    let db = raw_b * sy;
    let dmy = clamp_edge(h - dt - db);

    let u1 = (bl as f32 / tw).clamp(0.0, 1.0);
    let u2 = (1.0 - br as f32 / tw).clamp(u1, 1.0);
    let v1 = (bt as f32 / th).clamp(0.0, 1.0);
    let v2 = (1.0 - bb as f32 / th).clamp(v1, 1.0);

    let xs = [
        (ox, dl, 0.0, u1),
        (ox + dl, dm, u1, u2),
        (ox + dl + dm, dr, u2, 1.0),
    ];
    let ys = [
        (oy, dt, 0.0, v1),
        (oy + dt, dmy, v1, v2),
        (oy + dt + dmy, db, v2, 1.0),
    ];

    for &(dy, dh, tv0, tv1) in &ys {
        if dh <= 0.25 || tv1 <= tv0 {
            continue;
        }
        for &(dx, dw, tu0, tu1) in &xs {
            if dw <= 0.25 || tu1 <= tu0 {
                continue;
            }
            out.push(SubRect {
                dest_x: dx,
                dest_y: dy,
                dest_w: dw,
                dest_h: dh,
                u0: tu0,
                v0: tv0,
                u1: tu1,
                v1: tv1,
            });
        }
    }
    out
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    let v = f32::from(a) + (f32::from(b) - f32::from(a)) * t.clamp(0.0, 1.0);
    v.round().clamp(0.0, 255.0) as u8
}

/// 将解码后的 `RGBA` 像素原地烘焙成 GPUI 所需的 `BGRA`。
pub(crate) fn bake_pixels(rgba: &mut [u8], mode: BakeMode) {
    let mean_luma = if matches!(mode, BakeMode::CrystalTint { .. }) {
        let (chunks, _) = rgba.as_chunks::<4>();
        let mut sum = 0.0_f32;
        let mut count = 0_u32;
        for px in chunks {
            if px[3] > 128 {
                sum += (0.2126 * f32::from(px[0])
                    + 0.7152 * f32::from(px[1])
                    + 0.0722 * f32::from(px[2]))
                    / 255.0;
                count += 1;
            }
        }
        if count > 0 { sum / count as f32 } else { 0.5 }
    } else {
        0.5
    };

    let (chunks, _) = rgba.as_chunks_mut::<4>();
    for px in chunks {
        let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
            px[3] = 0;
            continue;
        }
        let (nr, ng, nb, na) = match mode {
            BakeMode::AsIs => (r, g, b, a),
            BakeMode::Tint { color, alpha } => {
                let tr = ((color >> 16) & 0xFF) as u16;
                let tg = ((color >> 8) & 0xFF) as u16;
                let tb = (color & 0xFF) as u16;
                let lum =
                    ((u16::from(r) * 77 + u16::from(g) * 150 + u16::from(b) * 29) >> 8).max(16);
                let mix_r = (u16::midpoint(u16::from(r), lum) * tr / 255).min(255) as u8;
                let mix_g = (u16::midpoint(u16::from(g), lum) * tg / 255).min(255) as u8;
                let mix_b = (u16::midpoint(u16::from(b), lum) * tb / 255).min(255) as u8;
                let na = ((u16::from(a) * u16::from(alpha)) / 255) as u8;
                (mix_r, mix_g, mix_b, na)
            }
            BakeMode::CrystalTint { color } => {
                let luma =
                    (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)) / 255.0;
                // 围绕贴图自身均值微调明暗，保留晶格折面质感并让所有按钮与选项卡处于同一亮度档。
                let delta = ((luma - mean_luma) * 1.4).clamp(-0.06, 0.06);
                let shade_channel = |ch: u32| -> u8 {
                    let base = ch as f32;
                    let scaled = if delta >= 0.0 {
                        base + (255.0 - base) * delta
                    } else {
                        base * (1.0 + delta)
                    };
                    scaled.round().clamp(0.0, 255.0) as u8
                };
                (
                    shade_channel((color >> 16) & 0xFF),
                    shade_channel((color >> 8) & 0xFF),
                    shade_channel(color & 0xFF),
                    a,
                )
            }
            BakeMode::SurfaceAdaptive { dark } => {
                if dark {
                    // 将浅灰与纯白面板晶格映射至 Plana 深炭灰区间，去除蓝偏并避免纯黑。
                    let luma =
                        (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b))
                            / 255.0;
                    let warm_bias =
                        ((f32::from(b) + f32::from(g) * 0.5) - f32::from(r) * 1.3).max(0.0) / 255.0;
                    let base_r = lerp_u8(0x23, 0x2F, luma);
                    let base_g = lerp_u8(0x23, 0x2F, luma);
                    let base_b = lerp_u8(0x2C, 0x3B, luma);
                    let boost = warm_bias.clamp(0.0, 1.0);
                    let fr = lerp_u8(base_r, 0x3C, boost);
                    let fg = lerp_u8(base_g, 0x33, boost);
                    let fb = lerp_u8(base_b, 0x45, boost);
                    (fr, fg, fb, a)
                } else {
                    (r, g, b, a)
                }
            }
            BakeMode::MosaicAdaptive { dark } => {
                let luma =
                    (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)) / 255.0;
                let facet = ((luma - 0.945) / 0.030).clamp(0.0, 1.0);
                if dark {
                    // 深色下将晶格底纹映射至柔和 Plana 深炭灰三角切面。
                    let fr = lerp_u8(0x1C, 0x28, facet);
                    let fg = lerp_u8(0x1C, 0x28, facet);
                    let fb = lerp_u8(0x23, 0x32, facet);
                    let na = ((u16::from(a) * 120) / 255) as u8;
                    (fr, fg, fb, na)
                } else {
                    // 浅色下映射至柔和雪晴蓝白晶格，保持通透但不抢正文对比。
                    let fr = lerp_u8(0xE8, 0xF8, facet);
                    let fg = lerp_u8(0xF0, 0xFB, facet);
                    let fb = lerp_u8(0xF8, 0xFF, facet);
                    let na = ((u16::from(a) * 115) / 255) as u8;
                    (fr, fg, fb, na)
                }
            }
        };
        // GPUI 的 `RenderImage` 使用 `BGRA` 像素顺序。
        px[0] = nb;
        px[1] = ng;
        px[2] = nr;
        px[3] = na;
    }
}

fn decode_and_bake(asset: AssetId, bake: BakeMode) -> Option<Arc<RenderImage>> {
    let meta = asset.meta();
    let img = image::load_from_memory_with_format(&meta.bytes, ImageFormat::Png).ok()?;
    let mut rgba = img.into_rgba8();
    let w = rgba.width();
    let h = rgba.height();
    if asset == AssetId::BgMosaic && h > 4 {
        let row_bytes = w as usize * 4;
        let pixels: &mut [u8] = rgba.as_mut();
        let src_start = 4 * row_bytes;
        let src_end = 5 * row_bytes;
        for row in 0..4 {
            let dst_start = row * row_bytes;
            pixels.copy_within(src_start..src_end, dst_start);
        }
    }
    bake_pixels(rgba.as_mut(), bake);
    let frame = image::Frame::new(rgba);
    let _ = (w, h);
    Some(Arc::new(RenderImage::new([frame])))
}

fn get_image(window: &mut Window, asset: AssetId, bake: BakeMode) -> Option<Arc<RenderImage>> {
    let generation = crate::theme::runtime::generation();
    // 主题换代会换掉整套贴图；旧代次的图集条目如果不主动释放，会一直留在显存里。
    let stale = ASSET_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let mut stale = Vec::new();
        cache.retain(|(k, image)| {
            if k.0 == generation {
                true
            } else {
                stale.push(Arc::clone(image));
                false
            }
        });
        stale
    });
    for old in stale {
        window.drop_image(old).ok();
    }
    let key = (generation, asset, bake);
    let hit = ASSET_CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, img)| Arc::clone(img))
    });
    if hit.is_some() {
        return hit;
    }

    let created = decode_and_bake(asset, bake)?;
    let evicted = ASSET_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.push((key, Arc::clone(&created)));
        if cache.len() > ASSET_CACHE_CAP {
            Some(cache.remove(0).1)
        } else {
            None
        }
    });
    if let Some(old) = evicted {
        window.drop_image(old).ok();
    }
    Some(created)
}

type ThemeCacheKey = (u64, String, BakeMode, [u32; 4], Option<(u32, u32)>);
type ThemeImage = (Arc<RenderImage>, u32, u32);
type ThemeCache = Vec<(ThemeCacheKey, ThemeImage)>;

thread_local! {
    static THEME_ASSET_CACHE: RefCell<ThemeCache> = const { RefCell::new(Vec::new()) };
}

/// 高倍放大上限（物理像素），避免小图标按极端窗口尺寸无限扩张。
const MAX_UPSCALE_PX: u32 = 1024;
/// 拖窗口时目标尺寸每帧都在变；量化后同一档内复用同一张烘好的贴图。
const TARGET_STEP_PX: u32 = 32;

/// 在预乘 alpha 空间使用 `Lanczos3` 放大位图，避免直通 alpha 插值产生暗边，
/// 同时显著缓解低分辨率贴图直接交由 GPU 双线性拉伸造成的发糊。
fn upscale_premultiplied(
    rgba: &image::RgbaImage,
    target_w: u32,
    target_h: u32,
) -> image::RgbaImage {
    let mut premul = rgba.clone();
    let premul_bytes: &mut [u8] = premul.as_mut();
    let (chunks, _) = premul_bytes.as_chunks_mut::<4>();
    for px in chunks {
        let a = u16::from(px[3]);
        px[0] = ((u16::from(px[0]) * a + 127) / 255) as u8;
        px[1] = ((u16::from(px[1]) * a + 127) / 255) as u8;
        px[2] = ((u16::from(px[2]) * a + 127) / 255) as u8;
    }
    let mut resized = image::imageops::resize(
        &premul,
        target_w,
        target_h,
        image::imageops::FilterType::Lanczos3,
    );
    let resized_bytes: &mut [u8] = resized.as_mut();
    let (chunks, _) = resized_bytes.as_chunks_mut::<4>();
    for px in chunks {
        let a = u16::from(px[3]);
        for ch in &mut px[..3] {
            *ch = (u16::from(*ch) * 255 + a / 2)
                .checked_div(a)
                .map_or(0, |v| v.min(255) as u8);
        }
    }
    resized
}

fn decode_theme_asset(
    asset: &str,
    bake: BakeMode,
    target_size: Option<(u32, u32)>,
) -> Option<(Arc<RenderImage>, u32, u32)> {
    let bytes = crate::theme::runtime::asset_bytes(asset)?;
    let img = image::load_from_memory(bytes.as_ref()).ok()?;
    let mut rgba = img.into_rgba8();
    if let Some((tw, th)) = target_size {
        let tw = tw.clamp(1, MAX_UPSCALE_PX);
        let th = th.clamp(1, MAX_UPSCALE_PX);
        if tw > rgba.width() || th > rgba.height() {
            rgba = upscale_premultiplied(&rgba, tw.max(rgba.width()), th.max(rgba.height()));
        }
    }
    let (w, h) = (rgba.width(), rgba.height());
    bake_pixels(rgba.as_mut(), bake);
    let frame = image::Frame::new(rgba);
    Some((Arc::new(RenderImage::new([frame])), w, h))
}

fn get_theme_image(
    window: &mut Window,
    asset: &str,
    bake: BakeMode,
    borders: [u32; 4],
) -> Option<(Arc<RenderImage>, u32, u32)> {
    get_theme_image_scaled(window, asset, bake, borders, None)
}

fn get_theme_image_scaled(
    window: &mut Window,
    asset: &str,
    bake: BakeMode,
    borders: [u32; 4],
    target_size: Option<(u32, u32)>,
) -> Option<(Arc<RenderImage>, u32, u32)> {
    let target_size = target_size.map(|(width, height)| {
        let snap = |value: u32| {
            value
                .max(1)
                .div_ceil(TARGET_STEP_PX)
                .saturating_mul(TARGET_STEP_PX)
                .min(MAX_UPSCALE_PX)
        };
        (snap(width), snap(height))
    });
    let generation = crate::theme::runtime::generation();
    // 与 `ASSET_CACHE` 同理，旧代次的缩放、切片结果在换主题后不会再被命中。
    let stale = THEME_ASSET_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let mut stale = Vec::new();
        cache.retain(|(k, image)| {
            if k.0 == generation {
                true
            } else {
                stale.push(Arc::clone(&image.0));
                false
            }
        });
        stale
    });
    for old in stale {
        window.drop_image(old).ok();
    }
    let key = (generation, asset.to_owned(), bake, borders, target_size);
    let hit = THEME_ASSET_CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, image)| image.clone())
    });
    if hit.is_some() {
        return hit;
    }
    let created = decode_theme_asset(asset, bake, target_size)?;
    let evicted = THEME_ASSET_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.push((key, created.clone()));
        if cache.len() > ASSET_CACHE_CAP {
            Some(cache.remove(0).1.0)
        } else {
            None
        }
    });
    if let Some(old) = evicted {
        window.drop_image(old).ok();
    }
    Some(created)
}

/// 按主题槽位声明的资产路径与边框绘制 3-slice。
pub fn slice3_asset(asset: &str, borders: [u32; 4], bake: BakeMode) -> AnyElement {
    let asset = asset.to_owned();
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let Some((img, w, h)) = get_theme_image(window, &asset, bake, borders) else {
                return;
            };
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            for rect in compute_3slice_rects(ox, oy, width, height, w, h, borders[0], borders[2]) {
                paint_subrect(window, &img, rect);
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}

/// 按主题槽位声明的资产路径与边框绘制 9-slice。
pub fn slice9_asset(
    asset: &str,
    borders: [u32; 4],
    bake: BakeMode,
    corner_scale: f32,
) -> AnyElement {
    let asset = asset.to_owned();
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let Some((img, w, h)) = get_theme_image(window, &asset, bake, borders) else {
                return;
            };
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            for rect in compute_9slice_rects(ox, oy, width, height, w, h, borders, corner_scale) {
                paint_subrect(window, &img, rect);
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}

/// 普通图片槽位。按 `ImageFit` 处理 cover、contain 与 tile；容器负责裁剪溢出部分。
pub fn image_asset(asset: &str, fit: ImageFit, opacity: f32) -> AnyElement {
    let asset = asset.to_owned();
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .opacity(opacity)
        .child(
            canvas(
                move |_bounds, _window, _cx| (),
                move |bounds, (), window, _cx| {
                    let Some((img, src_w, src_h)) =
                        get_theme_image(window, &asset, BakeMode::AsIs, [0, 0, 0, 0])
                    else {
                        return;
                    };
                    let ox = f32::from(bounds.origin.x);
                    let oy = f32::from(bounds.origin.y);
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    let sw = src_w.max(1) as f32;
                    let sh = src_h.max(1) as f32;
                    match fit {
                        ImageFit::Tile => {
                            let (tile_w, tile_h) = clamp_tile_size(sw, sh, w, h);
                            let mut y = oy;
                            while y < oy + h {
                                let mut x = ox;
                                while x < ox + w {
                                    let draw_w = tile_w.min(ox + w - x);
                                    let draw_h = tile_h.min(oy + h - y);
                                    paint_subrect(
                                        window,
                                        &img,
                                        SubRect {
                                            dest_x: x,
                                            dest_y: y,
                                            dest_w: draw_w,
                                            dest_h: draw_h,
                                            u0: 0.0,
                                            v0: 0.0,
                                            u1: draw_w / tile_w,
                                            v1: draw_h / tile_h,
                                        },
                                    );
                                    x += tile_w;
                                }
                                y += tile_h;
                            }
                        }
                        ImageFit::Cover | ImageFit::Contain => {
                            let scale = if fit == ImageFit::Cover {
                                (w / sw).max(h / sh)
                            } else {
                                (w / sw).min(h / sh)
                            };
                            let dw = sw * scale;
                            let dh = sh * scale;
                            paint_subrect(
                                window,
                                &img,
                                SubRect {
                                    dest_x: ox + (w - dw) / 2.0,
                                    dest_y: oy + (h - dh) / 2.0,
                                    dest_w: dw,
                                    dest_h: dh,
                                    u0: 0.0,
                                    v0: 0.0,
                                    u1: 1.0,
                                    v1: 1.0,
                                },
                            );
                        }
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

/// 指定尺寸的图片槽位；尺寸为 `None` 时铺满父容器。
/// 按物理像素做 `Lanczos3` 预放大以缓解低分辨率贴图发糊，同时内缩 1.5 个源纹素，
/// 避免 GPUI 图集边缘双线性采样渗出 1px 竖线或边框。
pub fn image_asset_sized(
    asset: &str,
    bake: BakeMode,
    width: Option<f32>,
    height: Option<f32>,
) -> AnyElement {
    let asset = asset.to_owned();
    let mut canvas = canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if w <= 0.5 || h <= 0.5 {
                return;
            }
            let scale = window.scale_factor().max(1.0);
            let target_w = (w * scale).round().max(1.0) as u32;
            let target_h = (h * scale).round().max(1.0) as u32;
            let Some((img, tex_w, tex_h)) = get_theme_image_scaled(
                window,
                &asset,
                bake,
                [0, 0, 0, 0],
                Some((target_w, target_h)),
            ) else {
                return;
            };
            let inset_u = 1.5 / (tex_w as f32).max(4.0);
            let inset_v = 1.5 / (tex_h as f32).max(4.0);
            paint_subrect(
                window,
                &img,
                SubRect {
                    dest_x: ox,
                    dest_y: oy,
                    dest_w: w,
                    dest_h: h,
                    u0: inset_u,
                    v0: inset_v,
                    u1: 1.0 - inset_u,
                    v1: 1.0 - inset_v,
                },
            );
        },
    )
    .size_full();
    if let Some(width) = width {
        canvas = canvas.w(px(width));
    }
    if let Some(height) = height {
        canvas = canvas.h(px(height));
    }
    canvas.into_any_element()
}

/// 按逻辑瓦片尺寸平铺主题包内的图片。
/// 单帧最多绘制的平铺瓦片数。极小瓦片在 4K 面积上会放大成百万次绘制，
/// 超过上限时按比例放大瓦片，宁可纹理变粗也不让界面卡死。
const MAX_TILES_PER_FRAME: f32 = 4096.0;

fn clamp_tile_size(tile_w: f32, tile_h: f32, w: f32, h: f32) -> (f32, f32) {
    let tile_w = tile_w.max(1.0);
    let tile_h = tile_h.max(1.0);
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return (tile_w, tile_h);
    }
    let cols = (w / tile_w).ceil().max(1.0);
    let rows = (h / tile_h).ceil().max(1.0);
    if cols * rows <= MAX_TILES_PER_FRAME {
        return (tile_w, tile_h);
    }
    let scale = (cols * rows / MAX_TILES_PER_FRAME).sqrt();
    (tile_w * scale, tile_h * scale)
}

pub fn tiled_asset(
    asset: &str,
    bake: BakeMode,
    tile_w: f32,
    tile_h: f32,
    opacity: f32,
) -> AnyElement {
    let asset = asset.to_owned();
    div()
        .absolute()
        .inset_0()
        .opacity(opacity)
        .child(
            canvas(
                move |_bounds, _window, _cx| (),
                move |bounds, (), window, _cx| {
                    let Some((img, _, _)) = get_theme_image(window, &asset, bake, [0, 0, 0, 0])
                    else {
                        return;
                    };
                    let ox = f32::from(bounds.origin.x);
                    let oy = f32::from(bounds.origin.y);
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    let (tile_w, tile_h) = clamp_tile_size(tile_w, tile_h, w, h);
                    let mut y = 0.0;
                    while y < h {
                        let draw_h = tile_h.min(h - y);
                        let mut x = 0.0;
                        while x < w {
                            let draw_w = tile_w.min(w - x);
                            paint_subrect(
                                window,
                                &img,
                                SubRect {
                                    dest_x: ox + x,
                                    dest_y: oy + y,
                                    dest_w: draw_w,
                                    dest_h: draw_h,
                                    u0: 0.0,
                                    v0: 0.0,
                                    u1: draw_w / tile_w,
                                    v1: draw_h / tile_h,
                                },
                            );
                            x += tile_w;
                        }
                        y += tile_h;
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

fn paint_subrect(window: &mut Window, img: &Arc<RenderImage>, rect: SubRect) {
    let du = rect.u1 - rect.u0;
    let dv = rect.v1 - rect.v0;
    if du <= 1e-4 || dv <= 1e-4 || rect.dest_w <= 0.25 || rect.dest_h <= 0.25 {
        return;
    }
    let iw = rect.dest_w / du;
    let ih = rect.dest_h / dv;
    let ix = rect.dest_x - rect.u0 * iw;
    let iy = rect.dest_y - rect.v0 * ih;

    let clip = Bounds {
        origin: point(px(rect.dest_x), px(rect.dest_y)),
        size: size(px(rect.dest_w), px(rect.dest_h)),
    };
    let image_bounds = Bounds {
        origin: point(px(ix), px(iy)),
        size: size(px(iw), px(ih)),
    };
    window
        .paint_image(
            clip,
            image_bounds,
            Corners::all(px(0.0)),
            Arc::clone(img),
            0,
            false,
        )
        .ok();
}

/// 按当前学院返回导航选中板与活动标签页的晶格烘焙模式，统一重映射到当前强调色亮度。
pub fn plate_bake() -> BakeMode {
    BakeMode::CrystalTint {
        color: theme::accent_rgb(),
    }
}

/// 当前主题是否能为该内置贴图提供可绘制来源，优先同名槽位，其次包内同名资产。
/// 第三方贴图主题不一定携带 Shittim 的整套贴图，调用方据此退回纯色或描边样式。
#[must_use]
pub fn available(asset: AssetId) -> bool {
    asset
        .slot_name()
        .is_some_and(crate::theme::SurfaceRenderer::has)
        || crate::theme::runtime::asset_bytes(&format!("assets/{}", asset.file_name())).is_some()
}

/// 播放键的图标与实际绘制的底板配对。旧版未染色的黄底仍用深蓝前景。
pub(crate) fn primary_button() -> Option<(AnyElement, Rgba)> {
    let asset = AssetId::BtnPrimaryYellow;
    if let Some((plate, bake)) = theme::SurfaceRenderer::slice3_with_bake(asset.slot_name()?) {
        let ink = match bake {
            BakeMode::CrystalTint { color } | BakeMode::Tint { color, .. } => {
                if color == theme::accent_rgb() {
                    theme::text_on_accent()
                } else {
                    let bg = capstan_theme::Rgba8::from_rgb24(color);
                    if bg.contrast_ratio(capstan_theme::Rgba8::WHITE) >= 4.5 {
                        rgb(0xffffff)
                    } else {
                        rgb(0x000000)
                    }
                }
            }
            BakeMode::SurfaceAdaptive { .. } | BakeMode::MosaicAdaptive { .. } => theme::text(),
            BakeMode::AsIs => theme::on_cyan_btn(),
        };
        return Some((plate, ink));
    }
    theme::runtime::asset_bytes(&format!("assets/{}", asset.file_name()))?;
    Some((slice3(asset, BakeMode::AsIs), theme::on_cyan_btn()))
}

/// 铺满父容器的水平 3-slice 贴图绘制，保留斜边端帽不拉伸。
pub fn slice3(asset: AssetId, bake: BakeMode) -> AnyElement {
    if let Some(slot) = asset.slot_name()
        && let Some(rendered) = crate::theme::SurfaceRenderer::slice3(slot)
    {
        return rendered;
    }
    let meta = asset.meta();
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let Some(img) = get_image(window, asset, bake) else {
                return;
            };
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            for rect in compute_3slice_rects(
                ox,
                oy,
                w,
                h,
                meta.w,
                meta.h,
                meta.borders[0],
                meta.borders[2],
            ) {
                paint_subrect(window, &img, rect);
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}

/// 铺满父容器的 9-slice 贴图绘制，适用于弹窗、说明卡与搜索框。
pub fn slice9(asset: AssetId, bake: BakeMode, corner_scale: f32) -> AnyElement {
    if let Some(slot) = asset.slot_name()
        && let Some(rendered) = crate::theme::SurfaceRenderer::slice9(slot, corner_scale)
    {
        return rendered;
    }
    let meta = asset.meta();
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let Some(img) = get_image(window, asset, bake) else {
                return;
            };
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            for rect in
                compute_9slice_rects(ox, oy, w, h, meta.w, meta.h, meta.borders, corner_scale)
            {
                paint_subrect(window, &img, rect);
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}

/// 将 `bg_mosaic` 按固定逻辑步长无缝平铺满当前容器，不拉伸畸变。
pub fn tiled_mosaic(dark: bool) -> AnyElement {
    let bake = BakeMode::MosaicAdaptive { dark };
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let Some(img) = get_image(window, AssetId::BgMosaic, bake) else {
                return;
            };
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if w <= 1.0 || h <= 1.0 {
                return;
            }
            let tile_w = 242.0_f32;
            let tile_h = 138.67_f32;
            let u_start = 1.5_f32 / 375.0_f32;
            let u_span = 361.5_f32 / 375.0_f32;
            let v_start = 8.0_f32 / 316.0_f32;
            let v_span = 208.0_f32 / 316.0_f32;
            let mut y = 0.0_f32;
            while y < h {
                let draw_h = tile_h.min(h - y);
                let v1 = v_start + (draw_h / tile_h) * v_span;
                let mut x = 0.0_f32;
                while x < w {
                    let draw_w = tile_w.min(w - x);
                    let u1 = u_start + (draw_w / tile_w) * u_span;
                    paint_subrect(
                        window,
                        &img,
                        SubRect {
                            dest_x: ox + x,
                            dest_y: oy + y,
                            dest_w: draw_w,
                            dest_h: draw_h,
                            u0: u_start,
                            v0: v_start,
                            u1,
                            v1,
                        },
                    );
                    x += tile_w;
                }
                y += tile_h;
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}

/// 将等比例或图标类贴图按目标尺寸绘制在固定盒内。
/// 内缩 1.5 个源纹素，避免双线性采样在图集边缘渗出 1px 边框线。
pub fn icon_asset(asset: AssetId, bake: BakeMode, size_px: f32) -> AnyElement {
    let meta = asset.meta();
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let Some(img) = get_image(window, asset, bake) else {
                return;
            };
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let draw = size_px.min(w).min(h).max(1.0);
            let dx = ox + (w - draw) * 0.5;
            let dy = oy + (h - draw) * 0.5;
            let inset_u = 1.5 / (meta.w as f32).max(4.0);
            let inset_v = 1.5 / (meta.h as f32).max(4.0);
            paint_subrect(
                window,
                &img,
                SubRect {
                    dest_x: dx,
                    dest_y: dy,
                    dest_w: draw,
                    dest_h: draw,
                    u0: inset_u,
                    v0: inset_v,
                    u1: 1.0 - inset_u,
                    v1: 1.0 - inset_v,
                },
            );
        },
    )
    .size(px(size_px))
    .flex_none()
    .into_any_element()
}

/// 在绝对定位区域右侧靠底或靠边按纵横比铺入斜切晶格浪纹（`BG2`）。
pub fn wave_overlay(dark: bool, alpha: u8) -> AnyElement {
    let bake = if dark {
        BakeMode::Tint {
            color: 0x32_2A_36,
            alpha,
        }
    } else {
        BakeMode::Tint {
            color: 0xD4_EB_FF,
            alpha,
        }
    };
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let Some(img) = get_image(window, AssetId::BgWave, bake) else {
                return;
            };
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if w <= 10.0 || h <= 10.0 {
                return;
            }
            let aspect = 750.0 / 442.0;
            let draw_w = (w * 0.65).max(320.0).min(w);
            let draw_h = (draw_w / aspect).min(h * 0.72);
            let draw_x = ox + w - draw_w;
            let draw_y = oy + h - draw_h;
            let rect = Bounds {
                origin: point(px(draw_x), px(draw_y)),
                size: size(px(draw_w), px(draw_h)),
            };
            window
                .paint_image(rect, rect, Corners::all(px(0.0)), img, 0, false)
                .ok();
        },
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}

/// `+ ─────── +` 横向章节分隔条，使用 `title_divider.png` 按 3-slice 拉伸。
pub fn title_divider(_dark: bool) -> AnyElement {
    let tint = u32::from(theme::border_strong()) >> 8;
    div()
        .relative()
        .flex_none()
        .w_full()
        .h(px(14.))
        .child(slice3(
            AssetId::TitleDivider,
            BakeMode::Tint {
                color: tint,
                alpha: 210,
            },
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{BakeMode, bake_pixels, compute_3slice_rects, compute_9slice_rects};

    #[test]
    fn three_slice_covers_wide_normal_and_narrow_widths_without_gaps() {
        for width in [480.0_f32, 180.0, 72.0, 24.0] {
            let rects = compute_3slice_rects(10.0, 20.0, width, 32.0, 288, 120, 28, 230);
            assert!(!rects.is_empty());
            let total_w: f32 = rects.iter().map(|r| r.dest_w).sum();
            assert!(
                (total_w - width).abs() < 0.01,
                "3-slice width mismatch for w={width}: got {total_w}"
            );
            for window in rects.windows(2) {
                let gap = (window[1].dest_x - (window[0].dest_x + window[0].dest_w)).abs();
                assert!(gap < 0.01, "3-slice gap {gap}");
            }
        }
    }

    #[test]
    fn nine_slice_covers_target_box_without_negative_sizes() {
        for (w, h) in [(480.0_f32, 180.0), (160.0, 80.0), (28.0, 28.0)] {
            let rects = compute_9slice_rects(0.0, 0.0, w, h, 250, 250, [81, 47, 118, 83], 0.45);
            assert!(!rects.is_empty());
            let area: f32 = rects
                .iter()
                .map(|r| {
                    assert!(r.dest_w > 0.0 && r.dest_h > 0.0);
                    r.dest_w * r.dest_h
                })
                .sum();
            assert!(
                (area - w * h).abs() < 1.0,
                "9-slice area mismatch for {w}x{h}: got {area}"
            );
        }
    }

    #[test]
    fn dark_surface_adaptive_maps_white_to_plana_charcoal_without_pure_black() {
        let mut pixels = vec![255_u8, 255, 255, 255, 225, 240, 255, 200];
        bake_pixels(&mut pixels, BakeMode::SurfaceAdaptive { dark: true });
        let (chunks, _) = pixels.as_chunks::<4>();
        for chunk in chunks {
            let (b, g, r, a) = (chunk[0], chunk[1], chunk[2], chunk[3]);
            assert!(a > 0);
            assert!(r >= 0x20 && g >= 0x20 && b >= 0x28, "avoid pure black");
            assert!(
                r < 0x50 && g < 0x50 && b < 0x58,
                "should dim into Plana charcoal"
            );
            assert!(
                b.saturating_sub(r) <= 0x16,
                "should not carry a heavy navy cast"
            );
        }
    }

    #[test]
    fn crystal_tint_preserves_target_brightness_on_dark_plate() {
        let mut pixels = vec![90_u8, 129, 161, 255, 90, 129, 161, 255];
        bake_pixels(&mut pixels, BakeMode::CrystalTint { color: 0xF2_8B_B2 });
        let (b, g, r, a) = (pixels[0], pixels[1], pixels[2], pixels[3]);
        assert_eq!(a, 255);
        assert!((i16::from(b) - 0xB2).abs() <= 16, "b={b}");
        assert!((i16::from(g) - 0x8B).abs() <= 16, "g={g}");
        assert!((i16::from(r) - 0xF2).abs() <= 16, "r={r}");
    }

    #[test]
    fn premultiplied_upscale_preserves_white_silhouette_without_dark_fringe() {
        let mut src = image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 0]));
        for y in 2..6 {
            for x in 2..6 {
                src.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
            }
        }
        let dst = super::upscale_premultiplied(&src, 24, 24);
        assert_eq!((dst.width(), dst.height()), (24, 24));
        for px in dst.pixels() {
            if px[3] > 0 {
                assert!(
                    px[0] >= 250 && px[1] >= 250 && px[2] >= 250,
                    "semi-transparent edge should stay white without dark halo: {:?}",
                    px.0
                );
            }
        }
    }
}
