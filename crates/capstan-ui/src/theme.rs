//! 设计令牌。纸、板、墨三色，单一强调色、细线与切角，以及字体与动效。
//! 浅色是默认，深色是一整套平行取值。不是把浅色反相，而是各自的纸、板、墨、细线。
//! 所有文字色对背景的对比度必须 ≥ 4.5:1，即 WCAG AA 的要求；本文件末尾的测试对全部主题逐项强制。

mod shittim;

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};

use crate::platform::*;

pub use shittim::{ShittimExtras, ShittimSchool};

/// 界面视觉风格。存档里写 `"Default"` / `"Endfield"` / `"Shittim"`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiStyle {
    #[default]
    Default,
    Endfield,
    Shittim,
}

/// 界面明暗。存档里写 `"Light"` / `"Dark"`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Appearance {
    #[default]
    Light,
    Dark,
}

impl Appearance {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

/// 完整主题调色板，字段保存原始 sRGB，函数仅按明暗取色。
/// 两套主题层级一致，板色亮于纸色，切角处始终露出较暗的纸色。
/// 带透明度的颜色也在此定值，不在调用处叠加 `text().opacity(..)`。
/// 深色墨色转为浅色，派生遮罩与荧光笔独立取值，避免变成白雾。
#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub(crate) paper: u32,
    pub(crate) panel: u32,
    pub(crate) ink: u32,
    pub(crate) ink2: u32,
    pub(crate) faint: u32,
    pub(crate) rule: u32,
    pub(crate) rule_soft: u32,
    pub(crate) chip: u32,
    pub(crate) signal: u32,
    pub(crate) on_signal: u32,
    pub(crate) accent_hover: u32,
    pub(crate) mark_color: u32,
    pub(crate) mark_alpha: f32,
    pub(crate) hover: u32,
    pub(crate) cursor: u32,
    pub(crate) tag_bg: u32,
    pub(crate) tag_fg: u32,
    pub(crate) scrim: u32,
    pub(crate) scrim_alpha: f32,
    pub(crate) danger: u32,
    pub(crate) on_danger: u32,
    pub(crate) control: u32,
    pub(crate) on_control: u32,
    pub(crate) control_hover: u32,
    pub(crate) on_control_hover: u32,
    pub(crate) trace: u32,
}

const LIGHT: Palette = Palette {
    paper: 0xf4f4f2,
    panel: 0xffffff,
    ink: 0x161616,
    ink2: 0x3f3f3f,
    faint: 0x5c5c5c,
    rule: 0xd9d9d6,
    rule_soft: 0xe4e4e0,
    chip: 0xe4e4e0,
    signal: 0xfffa00,
    on_signal: 0x161616,
    accent_hover: 0xe6e100,
    mark_color: 0xfffa00,
    mark_alpha: 0.55,
    hover: 0xf4f4f2,
    cursor: 0xe4e4e0,
    tag_bg: 0xe4e4e0,
    tag_fg: 0x3f3f3f,
    scrim: 0x161616,
    scrim_alpha: 0.50,
    danger: 0xb3_26_1e,
    on_danger: 0xffffff,
    control: 0x161616,
    on_control: 0xffffff,
    control_hover: 0xfffa00,
    on_control_hover: 0x161616,
    trace: 0x161616,
};

/// 深色主题为纸 #191919、板 #222222、墨 #EDEDED，黄不变。
/// 三级文字留出一档台阶，ink → ink2 → faint 依次为 #EDEDED → #C0C0C0 → #A3A3A3；
/// 遮罩 #000000 @ 0.63、荧光笔黄 @ 0.22 也在这里定值，不从墨色派生。
const DARK: Palette = Palette {
    paper: 0x191919,
    panel: 0x222222,
    ink: 0xededed,
    ink2: 0xc0c0c0,
    faint: 0xa3a3a3,
    rule: 0x353535,
    rule_soft: 0x2a2a2a,
    chip: 0x2e2e2e,
    signal: 0xfffa00,
    on_signal: 0x161616,
    accent_hover: 0xfff84d,
    mark_color: 0xfffa00,
    mark_alpha: 0.22,
    hover: 0x191919,
    cursor: 0x303030,
    tag_bg: 0x3a3a3a,
    tag_fg: 0xededed,
    scrim: 0x000000,
    scrim_alpha: 0.63,
    danger: 0xff8a7a,
    on_danger: 0x161616,
    control: 0xededed,
    on_control: 0x161616,
    control_hover: 0xfffa00,
    on_control_hover: 0x161616,
    trace: 0xfffa00,
};

const DEFAULT_LIGHT: Palette = Palette {
    paper: 0xffffff,
    panel: 0xffffff,
    ink: 0x161616,
    ink2: 0x59595c,
    faint: 0x5c5c62,
    rule: 0xe8e8ed,
    rule_soft: 0xf0f0f4,
    chip: 0xf5f5f7,
    signal: 0x335eea,
    on_signal: 0xffffff,
    accent_hover: 0x284fd4,
    mark_color: 0x335eea,
    mark_alpha: 0.18,
    hover: 0xf5f5f7,
    cursor: 0xd6ddf6,
    tag_bg: 0xeef0f4,
    tag_fg: 0x2b2d38,
    scrim: 0x000000,
    scrim_alpha: 0.45,
    danger: 0xd93025,
    on_danger: 0xffffff,
    control: 0x335eea,
    on_control: 0xffffff,
    control_hover: 0x284fd4,
    on_control_hover: 0xffffff,
    trace: 0x335eea,
};

const DEFAULT_DARK: Palette = Palette {
    paper: 0x222222,
    panel: 0x222222,
    ink: 0xffffff,
    ink2: 0xc8c8ce,
    faint: 0xb2b2ba,
    rule: 0x353538,
    rule_soft: 0x2c2c2f,
    chip: 0x323234,
    signal: 0x335eea,
    on_signal: 0xffffff,
    accent_hover: 0x284fd4,
    mark_color: 0x557aff,
    mark_alpha: 0.26,
    hover: 0x2a2a2d,
    cursor: 0x3b4257,
    tag_bg: 0x38383c,
    tag_fg: 0xf4f4f6,
    scrim: 0x000000,
    scrim_alpha: 0.62,
    danger: 0xff6b6b,
    on_danger: 0x161616,
    control: 0x335eea,
    on_control: 0xffffff,
    control_hover: 0x284fd4,
    on_control_hover: 0xffffff,
    trace: 0x82a8ff,
};

/// 打包存储当前主题态，避免切换风格、明暗与学院时读到半更新组合。
/// bit 0 = dark，bits 1..=2 = style（0=默认, 1=Endfield, 2=Shittim），bits 3..=6 = school。
static THEME_STATE: AtomicU32 = AtomicU32::new(0);

fn pack_state(style: UiStyle, mode: Appearance, school: ShittimSchool) -> u32 {
    let dark_bit = u32::from(mode.is_dark());
    let style_bits = match style {
        UiStyle::Default => 0u32,
        UiStyle::Endfield => 1u32,
        UiStyle::Shittim => 2u32,
    } << 1;
    let school_bits = u32::from(school.as_u8()) << 3;
    dark_bit | style_bits | school_bits
}

pub fn mode() -> Appearance {
    if THEME_STATE.load(Ordering::Relaxed) & 1 == 1 {
        Appearance::Dark
    } else {
        Appearance::Light
    }
}

pub fn style() -> UiStyle {
    match (THEME_STATE.load(Ordering::Relaxed) >> 1) & 0x03 {
        1 => UiStyle::Endfield,
        2 => UiStyle::Shittim,
        _ => UiStyle::Default,
    }
}

pub fn school() -> ShittimSchool {
    let raw = ((THEME_STATE.load(Ordering::Relaxed) >> 3) & 0x0f) as u8;
    ShittimSchool::from_u8(raw)
}

pub fn is_default() -> bool {
    matches!(style(), UiStyle::Default)
}

pub fn is_endfield() -> bool {
    matches!(style(), UiStyle::Endfield)
}

pub fn is_shittim() -> bool {
    matches!(style(), UiStyle::Shittim)
}

pub fn set_mode(mode: Appearance) {
    set_theme(style(), mode, school());
}

pub fn set_theme(style: UiStyle, mode: Appearance, school: ShittimSchool) {
    THEME_STATE.store(pack_state(style, mode, school), Ordering::Relaxed);
}

fn palette() -> &'static Palette {
    palette_for_style(style(), mode(), school())
}

pub(crate) fn palette_for_style(
    style: UiStyle,
    mode: Appearance,
    school: ShittimSchool,
) -> &'static Palette {
    match style {
        UiStyle::Default => match mode {
            Appearance::Light => &DEFAULT_LIGHT,
            Appearance::Dark => &DEFAULT_DARK,
        },
        UiStyle::Endfield => match mode {
            Appearance::Light => &LIGHT,
            Appearance::Dark => &DARK,
        },
        UiStyle::Shittim => shittim::palette(mode, school),
    }
}

#[cfg(test)]
pub(crate) fn palette_for(mode: Appearance) -> &'static Palette {
    palette_for_style(UiStyle::Endfield, mode, ShittimSchool::Schale)
}

fn c(value: u32) -> Rgba {
    rgb(value)
}

/// 纸色。窗口底、侧栏、顶栏和底栏。比板色更暗，让板浮出来。
pub fn window_base() -> Rgba {
    c(palette().paper)
}
/// 板色。主内容区与右面板的底，是给人读的那一张纸。
pub fn bg() -> Rgba {
    c(palette().panel)
}
/// 通栏外壳（顶栏与底栏）的底色，与纸同色，靠 1px 细线分区。
pub fn chrome() -> Rgba {
    window_base()
}

/// 面板底色，与 [`bg`] 同为板色。
pub fn panel() -> Rgba {
    bg()
}

/// 输入框、搜索框的底色。与板同色，靠 1px 细线分界。
pub fn surface() -> Rgba {
    bg()
}
/// 安静的填充，用于待机按钮、标签块与列头。
pub fn elevated() -> Rgba {
    c(palette().chip)
}

/// 陷入板面的凹槽底（分段轨道、搜索框这类区域）。浅色比板面更蓝，深色比板面更沉。
pub fn sunken() -> Rgba {
    if mode().is_dark() {
        panel()
    } else {
        elevated()
    }
}

/// 浮在板面上的抬升表面（滑块、色票、次级按钮）。浅色取纯白，深色取比板面亮一档的板岩。
pub fn raised() -> Rgba {
    if mode().is_dark() {
        elevated()
    } else {
        panel()
    }
}

/// 学院强调色的柔底，用于开启态与选中态。深色下提高一档透明度以保持可读。
pub fn accent_soft() -> Rgba {
    accent().opacity(if mode().is_dark() { 0.20 } else { 0.12 })
}

/// 强调色按钮底部 2px 压边的深调色。Shittim 取学院深调 / Plana 压边色，其余主题比强调色再深一档。
pub fn accent_press() -> Rgba {
    if is_shittim() {
        let t = school().tokens();
        if mode().is_dark() {
            c(t.plana_bevel)
        } else {
            c(t.deep)
        }
    } else {
        accent_hover()
    }
}
/// 列表行的悬停底色，退回纸色。像被按下去一层。
pub fn hover() -> Rgba {
    c(palette().hover)
}
/// 键盘光标所在行的底色，从板色往外再走一档。
/// 纸与板之间只有 1.10:1 的余量，容纳不下两级「压下去」。浅色的板是纯白，只能都往下走；
/// 深色的板上方还有空间，于是悬停退到纸色、光标抬到 chip 一侧，两个状态隔着板色各占一边。
pub fn cursor() -> Rgba {
    c(palette().cursor)
}

/// 分隔线。
pub fn border() -> Rgba {
    c(palette().rule)
}
/// 比 [`border`] 更弱的分隔线。
pub fn border_soft() -> Rgba {
    c(palette().rule_soft)
}

/// 标出「这里」的线。Endfield 下浅色用墨、深色用黄；Shittim 下用学院主色。
pub fn trace() -> Rgba {
    trace_for(palette())
}

pub(crate) fn trace_for(palette: &Palette) -> Rgba {
    c(palette.trace)
}

pub fn text() -> Rgba {
    c(palette().ink)
}
/// 歌手、专辑、时长这类次要信息。
pub fn text_muted() -> Rgba {
    c(palette().ink2)
}
/// 序号、占位符、次要图标。
pub fn text_faint() -> Rgba {
    c(palette().faint)
}

/// 强调色。Endfield 为信号黄，Shittim 为当前学院主色。
pub fn accent() -> Rgba {
    c(palette().signal)
}

/// 当前强调色的原始 `0xRRGGBB` 取值，供贴图着色烘焙复用。
pub fn accent_rgb() -> u32 {
    palette().signal
}

/// 青亮按钮与战术黄按钮上的深海蓝前景字色，保证高亮底下的 AAA 对比度。
pub fn on_cyan_btn() -> Rgba {
    c(0x1B_30_4E)
}

/// 深靛蓝导航选中底板与深蓝标签卡上的高对比纯白前景字色。
pub fn on_navy_plate() -> Rgba {
    c(0xFF_FF_FF)
}

/// 强调块悬停填充。
pub fn accent_hover() -> Rgba {
    c(palette().accent_hover)
}
/// 强调色上的字与图形。
pub fn text_on_accent() -> Rgba {
    c(palette().on_signal)
}
/// 荧光笔。输入框里选中的文字、搜索命中的片段。
pub fn mark() -> Rgba {
    let p = palette();
    c(p.mark_color).opacity(p.mark_alpha)
}

/// 主控件的填充色。播放键、进度条已播段、勾选框。
pub fn control() -> Rgba {
    c(palette().control)
}
/// 主控件悬停填充。
pub fn control_hover() -> Rgba {
    c(palette().control_hover)
}
/// 压在 [`control`] 上的图形，如播放三角与勾选框的对勾。
pub fn text_on_control() -> Rgba {
    c(palette().on_control)
}
/// 压在 [`control_hover`] 上的字与图形。
pub fn text_on_control_hover() -> Rgba {
    c(palette().on_control_hover)
}

/// 红色只给删除，其余告警用战术高亮与指示线。
pub fn danger() -> Rgba {
    c(palette().danger)
}
pub fn text_on_danger() -> Rgba {
    c(palette().on_danger)
}

/// 进度与音量轨道的底色。
pub fn track() -> Rgba {
    elevated()
}

/// 格式标签（wav / mp3）的底色。
pub fn tag_bg() -> Rgba {
    c(palette().tag_bg)
}
/// 格式标签上的字。
pub fn tag_fg() -> Rgba {
    c(palette().tag_fg)
}

/// 盖在内容上的遮罩。两套主题都是暗的，不从墨色派生。
pub fn scrim() -> Rgba {
    veil(palette().scrim, palette().scrim_alpha)
}
/// 拖放提示这类全窗遮罩，比 [`scrim`] 更重。颜色仍跟着 `scrim` 走。
pub fn scrim_heavy() -> Rgba {
    veil(palette().scrim, 0.85)
}

fn veil(color: u32, alpha: f32) -> Rgba {
    c(color).opacity(alpha)
}

/// 完全透明的背景，用于「未选中行」占位。
pub fn transparent() -> Rgba {
    rgba(0x00000000)
}

/// 当前 Shittim 风格附属色板。在非 Shittim 模式下也可安全读取用于配色预览或兜底。
pub fn shittim_extras() -> ShittimExtras {
    shittim::extras(mode(), school())
}

/// 战术高亮黄。Shittim 下严格限用于 ≤ 2% 的主起播按钮与实时混音徽章，Endfield 退回 `accent`。
pub fn tactical() -> Rgba {
    if is_shittim() {
        c(shittim_extras().tactical)
    } else {
        accent()
    }
}

pub fn tactical_bright() -> Rgba {
    if is_shittim() {
        c(shittim_extras().tactical_bright)
    } else {
        accent_hover()
    }
}

pub fn tactical_deep() -> Rgba {
    if is_shittim() {
        c(shittim_extras().tactical_deep)
    } else {
        accent_hover()
    }
}

pub fn text_on_tactical() -> Rgba {
    if is_shittim() {
        c(shittim_extras().on_tactical)
    } else {
        text_on_accent()
    }
}

/// 冰青辅助高亮，用于 Shittim 光环、进度高光与聚焦指示。
pub fn cyan() -> Rgba {
    if is_shittim() {
        c(shittim_extras().cyan)
    } else {
        accent()
    }
}

pub fn cyan_bright() -> Rgba {
    if is_shittim() {
        c(shittim_extras().cyan_bright)
    } else {
        accent_hover()
    }
}

pub fn border_strong() -> Rgba {
    if is_shittim() {
        c(shittim_extras().border_strong)
    } else {
        border()
    }
}

pub fn topbar_bg() -> Rgba {
    if is_shittim() {
        c(shittim_extras().topbar)
    } else {
        chrome()
    }
}

pub fn stripe_color() -> Rgba {
    if is_shittim() {
        rgba(shittim_extras().stripe_rgba)
    } else {
        text().opacity(0.05)
    }
}

pub fn shadow_color() -> Rgba {
    if is_shittim() {
        rgba(shittim_extras().shadow_rgba)
    } else {
        transparent()
    }
}

pub fn dialogue_bg() -> Rgba {
    if is_shittim() {
        rgba(shittim_extras().dialogue_bg_rgba)
    } else {
        control()
    }
}

pub fn dialogue_fg() -> Rgba {
    if is_shittim() {
        c(shittim_extras().dialogue_fg)
    } else {
        text_on_control()
    }
}

/// 收藏红心激活色。默认使用品牌强调色，Shittim 采用 `MomoTalk` 珊瑚粉，Endfield 沿用墨色。
pub fn like_accent() -> Rgba {
    if is_shittim() {
        c(shittim_extras().momo_like)
    } else if is_default() {
        trace()
    } else {
        text()
    }
}

/// 正在播放曲目行与胶囊选中态的柔和底色。
pub fn active_row_bg() -> Rgba {
    if is_default() {
        if mode().is_dark() {
            c(0x26_31_4c)
        } else {
            c(0xea_ef_fd)
        }
    } else if is_shittim() {
        accent().opacity(0.14)
    } else {
        transparent()
    }
}

/// 正在播放曲目行与胶囊选中态的高亮前景色。
pub fn active_row_fg() -> Rgba {
    if is_default() {
        if mode().is_dark() {
            c(0x82_a8_ff)
        } else {
            c(0x33_5e_ea)
        }
    } else if is_shittim() {
        accent()
    } else {
        text()
    }
}

/// 关注按钮的背景、边框与前景色。Shittim 激活态使用 `MomoTalk` 羁绊粉，
/// 默认使用柔和蓝底，Endfield 使用常规 chip。
pub fn bond_colors(active: bool) -> (Rgba, Rgba, Rgba) {
    if is_shittim() {
        if active {
            let ex = shittim_extras();
            (
                c(ex.momo_bond_bg),
                c(ex.momo_bond_border),
                c(ex.momo_bond_fg),
            )
        } else {
            (panel(), border_strong(), text_muted())
        }
    } else if is_default() {
        if active {
            (active_row_bg(), active_row_bg(), active_row_fg())
        } else {
            (elevated(), elevated(), text_muted())
        }
    } else if active {
        (accent(), accent(), text_on_accent())
    } else {
        (elevated(), elevated(), text_muted())
    }
}

/// 卡片柔和阴影。Endfield 不用阴影（返回空列表），默认与 Shittim 返回弥散柔和阴影。
pub fn card_shadow() -> Vec<BoxShadow> {
    if is_endfield() {
        return Vec::new();
    }
    if is_default() {
        let shadow = if mode().is_dark() {
            rgba(0x0000_0040)
        } else {
            rgba(0x0000_0016)
        };
        return vec![BoxShadow {
            color: shadow.into(),
            offset: point(px(0.0), px(8.0)),
            blur_radius: px(20.0),
            spread_radius: px(0.0),
            inset: false,
        }];
    }
    vec![BoxShadow {
        color: shadow_color().into(),
        offset: point(px(0.0), px(4.0)),
        blur_radius: px(12.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// 切角内边距让位量。非 Endfield 风格无切角，右侧不额外留白。
pub fn cut_inset(cut: f32) -> f32 {
    if is_endfield() { cut } else { 0.0 }
}

/// 界面宽体拉丁。Saira，静态切到 100% 宽度。
pub const FONT_UI: &str = "Saira";
/// 字段数字。Saira 112% 宽，等宽数字。
pub const FONT_FIELD: &str = "Saira Field";
/// 眉标与字标，Saira 125% 宽。
pub const FONT_LABEL: &str = "Saira Label";

pub fn ui_font_family() -> &'static str {
    FONT_UI
}

pub fn field_font_family() -> &'static str {
    FONT_FIELD
}

/// 一套主题下的三种字体。构造一次后按主题态缓存，渲染路径只做廉价 clone。
/// `Font` 内部是 `SharedString` / `Arc`，clone 不复制字体名与回退列表。
struct FontBundle {
    state: u32,
    ui: Font,
    field: Font,
    label: Font,
}

thread_local! {
    static FONT_BUNDLE: RefCell<Option<FontBundle>> = const { RefCell::new(None) };
}

fn build_fonts(state: u32) -> FontBundle {
    let fallbacks = || Some(FontFallbacks::from_fonts(ui_fallbacks()));
    FontBundle {
        state,
        ui: Font {
            family: ui_font_family().into(),
            features: FontFeatures::default(),
            fallbacks: fallbacks(),
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        },
        field: Font {
            family: field_font_family().into(),
            features: tabular_features(),
            fallbacks: fallbacks(),
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        },
        label: Font {
            family: FONT_LABEL.into(),
            features: FontFeatures::default(),
            fallbacks: fallbacks(),
            weight: FontWeight::SEMIBOLD,
            style: FontStyle::Normal,
        },
    }
}

fn with_fonts<R>(read: impl FnOnce(&FontBundle) -> R) -> R {
    FONT_BUNDLE.with(|slot| {
        let state = THEME_STATE.load(Ordering::Relaxed);
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_none_or(|bundle| bundle.state != state) {
            *slot = Some(build_fonts(state));
        }
        match slot.as_ref() {
            Some(bundle) => read(bundle),
            None => unreachable!("字体缓存刚被填充"),
        }
    })
}

/// 界面字体。两套风格共用内置 Saira 静态字重，Shittim 中文优先回退圆体/静宽黑体。
pub fn ui_font() -> Font {
    with_fonts(|fonts| fonts.ui.clone())
}

/// 字段字体，宽体 + 等宽数字。
pub fn field_font() -> Font {
    with_fonts(|fonts| fonts.field.clone())
}

/// 眉标与字标字体。
pub fn label_font() -> Font {
    with_fonts(|fonts| fonts.label.clone())
}

fn ui_fallbacks() -> Vec<String> {
    if is_shittim() {
        shittim_fallbacks()
    } else {
        cjk_fallbacks()
    }
}

fn shittim_fallbacks() -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec![
            "Resource Han Rounded CN".to_owned(),
            "Microsoft YaHei UI".to_owned(),
            "Microsoft YaHei".to_owned(),
            "Segoe UI".to_owned(),
            "Noto Sans SC".to_owned(),
        ]
    } else if cfg!(target_os = "macos") {
        vec![
            "Resource Han Rounded CN".to_owned(),
            "PingFang SC".to_owned(),
            "Hiragino Sans GB".to_owned(),
            "Noto Sans SC".to_owned(),
        ]
    } else {
        vec![
            "Resource Han Rounded CN".to_owned(),
            "Noto Sans CJK SC".to_owned(),
            "WenQuanYi Micro Hei".to_owned(),
            "Noto Sans SC".to_owned(),
        ]
    }
}

/// 系统里能接住中文的黑体。顺序即优先级，缺哪个就落下一个。
pub fn cjk_fallbacks() -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec![
            "Microsoft YaHei UI".to_owned(),
            "Microsoft YaHei".to_owned(),
        ]
    } else if cfg!(target_os = "macos") {
        vec!["PingFang SC".to_owned(), "Hiragino Sans GB".to_owned()]
    } else {
        vec![
            "Noto Sans CJK SC".to_owned(),
            "Noto Sans SC".to_owned(),
            "WenQuanYi Micro Hei".to_owned(),
        ]
    }
}

/// 等宽数字特性。Saira 自带 `tnum`，不依赖系统字体。
fn tabular_features() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".to_owned(), 1)]))
}

/// 徽标、快捷键提示、眉标。
pub const FONT_MICRO: f32 = 10.0;
/// 时长、时间戳、辅助信息、格式标签的基准。
pub const FONT_CAPTION: f32 = 12.0;
/// 列表副标题、按钮、导航项。
pub const FONT_BODY: f32 = 14.0;
/// 列表主标题，即歌名。
pub const FONT_TRACK: f32 = 15.0;
/// 面板标题、底栏当前曲名。
pub const FONT_SUBTITLE: f32 = 16.0;
/// 页面大标题、区块标题。
pub const FONT_TITLE: f32 = 22.0;
/// 页面头部标题，即压在标题区上的那一行。
pub const FONT_HERO: f32 = 34.0;
/// 字号之间的相对关系是布局前提，写成编译期断言。
const _: () = assert!(FONT_HERO > FONT_TITLE);
const _: () = assert!(FONT_HERO > FONT_SUBTITLE);
const _: () = assert!(FONT_HERO <= 40.0);
/// 空状态。
pub const FONT_DISPLAY: f32 = 30.0;
/// 格式标签（wav / mp3）的字号。
pub const FONT_TAG: f32 = 10.0;
/// 眉标与字段。
pub const FONT_EYEBROW: f32 = 10.0;
pub const FONT_FIELD_SIZE: f32 = 12.0;
/// 首页字标。
pub const FONT_WORDMARK: f32 = 64.0;
/// 展示页的空心大编号。
pub const FONT_HOLLOW_NO: f32 = 120.0;

/// 数字（时长、列表序号、区块编号）的宽体等宽字体。
pub const FONT_MONO: &str = FONT_FIELD;

pub const WEIGHT_TITLE: FontWeight = FontWeight::BOLD;
pub const WEIGHT_SUBTITLE: FontWeight = FontWeight::SEMIBOLD;
/// 按钮与导航项的字重，600。
pub const WEIGHT_BUTTON: FontWeight = FontWeight::SEMIBOLD;
/// 列表歌名。常态 regular，播放态额外加粗，见 `track_list`。
pub const WEIGHT_TRACK: FontWeight = FontWeight::NORMAL;

/// 形状圆角按风格分派。`默认` 依次为 8、12、16、999，
/// `Shittim` 依次为 6、10、14、999，`Endfield` 均为 0。
pub fn radius_sm() -> f32 {
    match style() {
        UiStyle::Default => 8.0,
        UiStyle::Shittim => 6.0,
        UiStyle::Endfield => 0.0,
    }
}

/// 高频工具栏、分段器与色票使用的正交圆角：常规主题 8px，Endfield 保持直角。
pub fn radius_controls() -> f32 {
    match style() {
        UiStyle::Endfield => 0.0,
        UiStyle::Default | UiStyle::Shittim => 8.0,
    }
}

pub fn radius_md() -> f32 {
    match style() {
        UiStyle::Default => 12.0,
        UiStyle::Shittim => 10.0,
        UiStyle::Endfield => 0.0,
    }
}

pub fn radius_lg() -> f32 {
    match style() {
        UiStyle::Default => 16.0,
        UiStyle::Shittim => 14.0,
        UiStyle::Endfield => 0.0,
    }
}

pub fn radius_card() -> f32 {
    radius_lg()
}

pub fn radius_pill() -> f32 {
    if is_endfield() { 0.0 } else { 999.0 }
}

/// 切角尺寸。可点的小块切右下角，抽屉切左上角。
pub const CUT_SM: f32 = 6.0;
pub const CUT: f32 = 8.0;
pub const CUT_LG: f32 = 24.0;
/// 细线宽度。
pub const RULE_W: f32 = 1.0;
/// 三色条的厚度。
pub const TRI_H: f32 = 3.0;

/// 卡片之间的缝宽，也是窗口四周的留白。
pub const GUTTER: f32 = 8.0;

pub const GAP_XS: f32 = 4.0;
pub const GAP_SM: f32 = 8.0;
pub const GAP_MD: f32 = 12.0;
pub const GAP_LG: f32 = 16.0;
pub const GAP_XL: f32 = 24.0;

/// 引擎播不了的曲目在列表里压暗到此值。
pub const UNPLAYABLE_OPACITY: f32 = 0.5;

/// 顶部栏高度。
pub const TOP_BAR_H: f32 = 64.0;
/// 底栏高度。窄窗口只换排布，不再加高。
pub const BOTTOM_BAR_H: f32 = 64.0;
/// 主内容区最大阅读宽度。
pub const CONTENT_MAX_W: f32 = 1240.0;

/// 页面内容的左右边距。页头、区块与卡片共用这一条竖线。
pub const PAGE_PAD: f32 = GAP_XL;

/// 侧边导航展开宽度。
pub const SIDEBAR_W: f32 = 232.0;
pub const SIDEBAR_ICON_W: f32 = 64.0;
/// 导航项高度，容得下英文眉标 + 中文两行。
pub const SIDEBAR_ITEM_H: f32 = 48.0;
pub const SIDEBAR_INDICATOR_W: f32 = 4.0;
pub const RIGHT_PANEL_W: f32 = 360.0;
/// 底栏左栏满宽，即曲目身份区。要放得下 52px 封面、一个不太早截断的歌名和音质徽章；
/// 240 只够四个汉字，长一点的日文曲名一律变成「ありが…」。
pub const BOTTOM_LEFT_W: f32 = 360.0;
/// 中档窗口（[`crate::shell::MEDIUM_MIN`]）下的左栏宽度。那一档主区只剩一条传输带，
/// 左栏必须在这里停一下，否则传输键组会被挤压。
pub const BOTTOM_LEFT_MEDIUM_W: f32 = 240.0;
/// 窗口宽到这个数，左栏才涨到 [`BOTTOM_LEFT_W`]。
pub const BOTTOM_LEFT_FULL_W: f32 = 1200.0;
/// 底栏右栏宽度，即功能入口与音量。
pub const BOTTOM_RIGHT_W: f32 = 320.0;
pub const BOTTOM_CENTER_MAX: f32 = 620.0;
pub const ROW_H_COMPACT: f32 = 40.0;
pub const ROW_H_COMFORTABLE: f32 = 52.0;
/// 行首「光标在这」竖条的宽度。
pub const ROW_CURSOR_BAR_W: f32 = 3.0;
/// 行首索引列宽。
pub const ROW_INDEX_W: f32 = 36.0;
/// 曲库列表专辑列与时长列的默认宽度。用户拖动表头后覆盖，落盘在 `settings.json`。
pub const COLUMN_ALBUM_W: f32 = 220.0;
pub const COLUMN_TIME_W: f32 = 60.0;
/// 列表行与列头的左内边距。
pub const ROW_PAD_LEFT: f32 = 12.0;
/// 行首编号、播放图标与右侧内容之间的间距。
pub const ROW_INDEX_GAP: f32 = 16.0;
pub const COLUMN_HEADER_H: f32 = 32.0;
pub const SEARCH_H: f32 = 34.0;
pub const SEARCH_W: f32 = 200.0;
pub const MINI_COVER: f32 = 46.0;

/// 键盘焦点环的宽度。画在元素外侧，不占布局。
pub const FOCUS_RING_W: f32 = 2.0;

/// 焦点环用 [`trace`]。浅色墨、深色黄，对纸、板与 chip 都有 3:1 以上。
fn focus_ring_color() -> Hsla {
    trace().into()
}

pub fn focus_ring(style: StyleRefinement) -> StyleRefinement {
    style.shadow(vec![
        BoxShadow::new(px(0.), px(0.), focus_ring_color()).spread_radius(px(FOCUS_RING_W)),
    ])
}

/// 机械动效。慢起硬停，像闸门。
pub fn ease_mech() -> impl Fn(f32) -> f32 {
    cubic_bezier(0.7, 0.0, 0.2, 1.0)
}

/// 出现与到位，迅速进入后稳住。
pub fn ease_snap() -> impl Fn(f32) -> f32 {
    cubic_bezier(0.16, 1.0, 0.3, 1.0)
}

/// 普通过渡，用于颜色与三色条扫过。
pub fn ease_std() -> impl Fn(f32) -> f32 {
    cubic_bezier(0.2, 0.7, 0.1, 1.0)
}

/// Shittim 轻快减速曲线。
pub fn ease_shittim() -> impl Fn(f32) -> f32 {
    cubic_bezier(0.2, 0.8, 0.2, 1.0)
}

/// 按当前风格分派主要交互曲线。终末地慢起硬停，蔚蓝档案轻快减速，默认保持柔和淡入。
pub fn ease_ui() -> impl Fn(f32) -> f32 {
    match style() {
        UiStyle::Endfield => cubic_bezier(0.7, 0.0, 0.2, 1.0),
        // 蔚蓝档案轻快减速，默认保持柔和淡入。
        UiStyle::Shittim | UiStyle::Default => cubic_bezier(0.2, 0.8, 0.2, 1.0),
    }
}

/// 按当前风格分派入场与行悬停曲线。
pub fn ease_ui_snap() -> impl Fn(f32) -> f32 {
    match style() {
        UiStyle::Endfield => cubic_bezier(0.16, 1.0, 0.3, 1.0),
        UiStyle::Shittim | UiStyle::Default => cubic_bezier(0.2, 0.8, 0.2, 1.0),
    }
}

/// 按当前风格分派常规渐变过渡曲线。
pub fn ease_ui_std() -> impl Fn(f32) -> f32 {
    match style() {
        UiStyle::Endfield => cubic_bezier(0.2, 0.7, 0.1, 1.0),
        UiStyle::Shittim | UiStyle::Default => cubic_bezier(0.2, 0.8, 0.2, 1.0),
    }
}

/// 一次操作的回应急在 100–400ms；单个入场 ≤ 650ms。
pub const MOTION_PRESS_MS: u64 = 100;
pub const MOTION_ROW_MS: u64 = 200;
/// 悬停回应。按钮 280ms mech，列表行 250ms snap。
pub const MOTION_HOVER_MS: u64 = 280;
pub const MOTION_HOVER_ROW_MS: u64 = 250;
pub const MOTION_PANEL_IN_MS: u64 = 280;
/// 抽屉退出 240ms；遮罩与歌词退出 160ms。
pub const MOTION_PANEL_OUT_MS: u64 = 240;
pub const MOTION_OVERLAY_OUT_MS: u64 = 160;
pub const MOTION_PAGE_MS: u64 = 360;
pub const MOTION_TOAST_IN_MS: u64 = 280;
pub const MOTION_TOAST_OUT_MS: u64 = 160;

pub fn motion_hover_ms() -> u64 {
    match style() {
        UiStyle::Endfield => MOTION_HOVER_MS,
        // 蔚蓝档案的悬停是瞬时亮起，比默认再快一档，避免拖影。
        UiStyle::Shittim => 120,
        UiStyle::Default => 150,
    }
}

pub fn motion_hover_row_ms() -> u64 {
    match style() {
        UiStyle::Endfield => MOTION_HOVER_ROW_MS,
        UiStyle::Shittim => 120,
        UiStyle::Default => 140,
    }
}

pub fn motion_panel_in_ms() -> u64 {
    if is_endfield() {
        MOTION_PANEL_IN_MS
    } else {
        180
    }
}

pub fn motion_panel_out_ms() -> u64 {
    if is_endfield() {
        MOTION_PANEL_OUT_MS
    } else {
        150
    }
}

pub fn motion_page_ms() -> u64 {
    if is_endfield() { MOTION_PAGE_MS } else { 180 }
}

pub fn motion_toast_in_ms() -> u64 {
    if is_endfield() {
        MOTION_TOAST_IN_MS
    } else {
        180
    }
}

pub fn motion_toast_out_ms() -> u64 {
    if is_endfield() {
        MOTION_TOAST_OUT_MS
    } else {
        140
    }
}

pub fn motion_seg_ms() -> u64 {
    match style() {
        UiStyle::Endfield => 280,
        // 分段滑块的位移：蔚蓝档案 160ms 利落到位，默认同档。
        UiStyle::Shittim | UiStyle::Default => 160,
    }
}

pub fn motion_nav_ms() -> u64 {
    if is_endfield() { 360 } else { 180 }
}

/// CSS `cubic-bezier(x1, y1, x2, y2)` 的求值。牛顿迭代解 x(u) = t，再取 y(u)。
/// gpui 的 `with_easing` 只接受 `Fn(f32) -> f32`，没有现成的贝塞尔构造器。
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32) -> impl Fn(f32) -> f32 {
    let sample = move |a: f32, b: f32, u: f32| {
        let v = 1.0 - u;
        3.0 * v * v * u * a + 3.0 * v * u * u * b + u * u * u
    };
    let slope = move |a: f32, b: f32, u: f32| {
        let v = 1.0 - u;
        3.0 * v * v * a + 6.0 * v * u * (b - a) + 3.0 * u * u * (1.0 - b)
    };

    move |t: f32| {
        let t = t.clamp(0.0, 1.0);
        let mut u = t;
        for _ in 0..6 {
            let x = sample(x1, x2, u) - t;
            if x.abs() < 1e-5 {
                break;
            }
            let d = slope(x1, x2, u);
            if d.abs() < 1e-5 {
                break;
            }
            u = (u - x / d).clamp(0.0, 1.0);
        }
        sample(y1, y2, u)
    }
}

/// WCAG 2.1 相对亮度。
#[cfg(test)]
fn relative_luminance(color: Rgba) -> f32 {
    fn channel(c: f32) -> f32 {
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

/// 把 `fg` 合成到 `bg` 上。`opacity()` 只改 alpha、不做预乘，故按 source-over 计算。
#[cfg(test)]
fn over(fg: Rgba, bg: Rgba) -> Rgba {
    Rgba {
        r: fg.r * fg.a + bg.r * (1.0 - fg.a),
        g: fg.g * fg.a + bg.g * (1.0 - fg.a),
        b: fg.b * fg.a + bg.b * (1.0 - fg.a),
        a: 1.0,
    }
}

/// WCAG 2.1 对比度，返回 1.0 ~ 21.0。两个参数都允许带透明度，先依次压到 `base` 上再算。
#[cfg(test)]
fn contrast_ratio(foreground: Rgba, background: Rgba, base: Rgba) -> f32 {
    let bg_opaque = over(background, base);
    let fg_opaque = over(foreground, bg_opaque);

    let (l1, l2) = (relative_luminance(fg_opaque), relative_luminance(bg_opaque));
    let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use crate::platform::{Rgba, rgb};

    use super::{Appearance, Palette, trace_for};

    /// WCAG AA 正文的门槛。
    const AA: f32 = 4.5;
    /// 非文字对比度的门槛，适用于焦点环与当前行底色。
    const NON_TEXT_AA: f32 = 3.0;

    fn color(value: u32) -> Rgba {
        rgb(value)
    }

    fn modes() -> [(Appearance, &'static Palette); 2] {
        [
            (Appearance::Light, super::palette_for(Appearance::Light)),
            (Appearance::Dark, super::palette_for(Appearance::Dark)),
        ]
    }

    fn assert_pass(fg: Rgba, surface: Rgba, base: Rgba, name: &str) {
        let ratio = super::contrast_ratio(fg, surface, base);
        assert!(
            ratio >= AA,
            "{name} 的对比度只有 {ratio:.2}:1，低于 AA 要求的 {AA}:1"
        );
    }

    fn assert_same_color(a: Rgba, b: Rgba, name: &str) {
        for (channel, a, b) in [("r", a.r, b.r), ("g", a.g, b.g), ("b", a.b, b.b)] {
            assert!(
                (a - b).abs() < 0.02,
                "{name} 的 {channel} 通道是 {a:.3}，期望 {b:.3}"
            );
        }
    }

    #[test]
    fn light_palette_keeps_the_established_values() {
        let p = super::palette_for(Appearance::Light);
        assert_eq!(p.paper, 0xf4f4f2);
        assert_eq!(p.panel, 0xffffff);
        assert_eq!(p.ink, 0x161616);
        assert_eq!(p.ink2, 0x3f3f3f);
        assert_eq!(p.faint, 0x5c5c5c);
        assert_eq!(p.rule, 0xd9d9d6);
        assert_eq!(p.chip, 0xe4e4e0);
        assert_eq!(p.signal, 0xfffa00);
        assert_eq!(p.on_control, 0xffffff);
    }

    #[test]
    fn dark_palette_matches_the_second_theme_spec() {
        let light = super::palette_for(Appearance::Light);
        let dark = super::palette_for(Appearance::Dark);

        assert_eq!(dark.paper, 0x191919);
        assert_eq!(dark.panel, 0x222222);
        assert_eq!(dark.ink, 0xededed);
        assert_eq!(dark.rule, 0x353535);
        assert_eq!(dark.chip, 0x2e2e2e);
        assert_eq!(dark.danger, 0xff8a7a);
        // 三级文字。第三级取 ink-2，第二级比它亮一档，否则两级只差 1.09:1。
        assert_eq!(dark.faint, 0xa3a3a3);
        assert_eq!(dark.ink2, 0xc0c0c0);
        // 封面占位是墨块 + 反白字。深色的墨是浅色，字必须跟着翻成深墨，
        // 否则浅墨底压白字，整张占位只剩一块空白色块。
        assert_eq!(
            dark.on_control, 0x161616,
            "深色的封面首字必须与墨底反相，白字压在浅墨上读不出来"
        );

        assert_eq!(light.signal, dark.signal, "强调色两套一致");
        assert_eq!(
            light.on_signal, dark.on_signal,
            "黄块上的字两套都必须是深墨"
        );
        // 黄块悬停档各走各的。浅色压暗，深色提亮。
        assert_eq!(light.accent_hover, 0xe6e100);
        assert_eq!(dark.accent_hover, 0xfff84d);
        // 遮罩两套都是暗的。浅色是墨 50%，深色是纯黑 63%。
        assert_eq!(light.scrim, 0x161616);
        assert_eq!(light.scrim_alpha, 0.50);
        assert_eq!(dark.scrim, 0x000000);
        assert_eq!(dark.scrim_alpha, 0.63);
        // 荧光笔浅色重、深色轻，免得吞掉浅色字。
        assert_eq!(light.mark_alpha, 0.55);
        assert_eq!(dark.mark_alpha, 0.22);

        assert_same_color(trace_for(light), color(light.ink), "浅色的 trace");
        assert_same_color(trace_for(dark), color(dark.signal), "深色的 trace");
        assert_same_color(
            color(light.on_control),
            rgb(0xffffff),
            "浅色封面占位上的字母",
        );
    }

    #[test]
    fn scrim_is_dark_in_both_themes() {
        for (mode, p) in modes() {
            let paper = super::relative_luminance(color(p.paper));
            for (name, veil) in [
                ("scrim", super::veil(p.scrim, p.scrim_alpha)),
                ("scrim_heavy", super::veil(p.scrim, 0.85)),
            ] {
                let under = super::relative_luminance(super::over(veil, color(p.panel)));
                assert!(
                    under < paper,
                    "{mode:?} 的 {name} 把主区留在 {under:.3}，比纸色 {paper:.3} 还亮：\
                     遮罩必须压暗内容，不能跟着墨色翻成浅色"
                );
            }
        }
    }

    #[test]
    fn text_colors_pass_aa_on_every_background_layer() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            let layers = [
                ("bg", color(p.panel)),
                ("panel", color(p.panel)),
                ("elevated", color(p.chip)),
                ("surface", color(p.panel)),
                ("chrome", color(p.paper)),
            ];
            let colors = [
                ("text", color(p.ink)),
                ("text_muted", color(p.ink2)),
                ("text_faint", color(p.faint)),
            ];

            for (layer_name, layer) in layers {
                for (color_name, fg) in colors {
                    assert_pass(
                        fg,
                        layer,
                        base,
                        &format!("{mode:?} {color_name} on {layer_name}"),
                    );
                }
            }
        }
    }

    #[test]
    fn accent_variants_pass_aa_in_their_intended_role() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.on_signal),
                color(p.signal),
                base,
                &format!("{mode:?} 黄块上的字"),
            );
            assert_pass(
                color(p.ink),
                color(p.panel),
                base,
                &format!("{mode:?} 正文 on 板"),
            );
            assert_pass(
                color(p.ink),
                color(p.paper),
                base,
                &format!("{mode:?} 正文 on 纸"),
            );
        }
    }

    #[test]
    fn control_fill_keeps_opposite_glyphs_legible() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.on_control),
                color(p.ink),
                base,
                &format!("{mode:?} glyph on control"),
            );
            assert_pass(
                color(p.on_signal),
                color(p.signal),
                base,
                &format!("{mode:?} glyph on control hover"),
            );
            assert_pass(
                color(p.on_signal),
                color(p.accent_hover),
                base,
                &format!("{mode:?} glyph on accent hover"),
            );
        }
    }

    #[test]
    fn window_close_button_uses_contrast_glyph_on_danger() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.on_danger),
                color(p.danger),
                base,
                &format!("{mode:?} text_on_danger on danger"),
            );
        }
    }

    #[test]
    fn mark_keeps_text_readable_and_stays_yellow() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            let mark = super::veil(p.signal, p.mark_alpha);
            assert_pass(color(p.ink), mark, base, &format!("{mode:?} ink on mark"));
            // 荧光笔是强调色，不是灰色。若哪次改成墨色叠层，红蓝两个通道就会相等。
            let composited = super::over(mark, color(p.panel));
            assert!(
                composited.r > composited.b + 0.15,
                "{mode:?} 的选中高亮退成了灰（r={:.2} b={:.2}）",
                composited.r,
                composited.b
            );
        }
    }

    #[test]
    fn cards_sit_brighter_than_the_gap_around_them() {
        for (mode, p) in modes() {
            let bg = super::relative_luminance(color(p.panel));
            let gap = super::relative_luminance(color(p.paper));
            let chrome = super::relative_luminance(color(p.paper));
            assert!(bg > gap + 1e-6, "{mode:?} 主内容的板必须比纸色外壳亮");
            assert!(bg > chrome + 1e-6, "{mode:?} 主内容的板必须比通栏外壳亮");
        }

        assert_eq!(
            super::panel(),
            super::bg(),
            "侧栏 / 右面板与主区同色：分区交给 1px 细线，不交给明暗差"
        );
        assert_eq!(super::chrome(), super::window_base());
    }

    #[test]
    fn status_colors_pass_aa() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.danger),
                color(p.panel),
                base,
                &format!("{mode:?} danger on panel"),
            );
        }
    }

    #[test]
    fn settings_selection_is_readable_without_color() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.ink2),
                color(p.panel),
                base,
                &format!("{mode:?} 未选中分段文字"),
            );
            assert_pass(
                color(p.on_control),
                color(p.ink),
                base,
                &format!("{mode:?} 选中分段文字"),
            );
        }
    }

    #[test]
    fn hover_row_stays_readable() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.ink),
                color(p.hover),
                base,
                &format!("{mode:?} text on hover"),
            );
            assert_pass(
                color(p.ink2),
                color(p.hover),
                base,
                &format!("{mode:?} text_muted on hover"),
            );
        }
    }

    #[test]
    fn disabled_transport_button_is_readable() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            for (name, fg) in [
                ("text", p.ink),
                ("text_muted", p.ink2),
                ("text_faint", p.faint),
            ] {
                assert_pass(
                    color(fg),
                    color(p.chip),
                    base,
                    &format!("{mode:?} {name} on track"),
                );
            }
        }
    }

    #[test]
    fn cursor_row_is_distinct_from_hover_and_the_page() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            let hover = color(p.hover);
            let cursor = color(p.cursor);
            let hover_l = super::relative_luminance(hover);
            let cursor_l = super::relative_luminance(cursor);

            assert!(
                (cursor_l - hover_l).abs() > 1e-3,
                "{mode:?} 的光标行和悬停行同色，鼠标停 A 行、光标在 B 行就分不出来"
            );

            let separation = super::contrast_ratio(cursor, hover, base);
            assert!(
                separation >= 1.15,
                "{mode:?} 光标行与悬停行只差 {separation:.2}:1"
            );

            let ratio = super::contrast_ratio(cursor, base, base);
            assert!(
                ratio >= 1.2,
                "{mode:?} 光标行底色对列表底只有 {ratio:.2}:1，长列表里找不出是哪一行"
            );

            for (name, fg) in [
                ("text", p.ink),
                ("text_muted", p.ink2),
                ("text_faint", p.faint),
            ] {
                assert_pass(
                    color(fg),
                    cursor,
                    base,
                    &format!("{mode:?} {name} on cursor"),
                );
            }
        }
    }

    #[test]
    fn focus_ring_is_trace_and_visible() {
        for (mode, p) in modes() {
            let ring = trace_for(p);
            let base = color(p.panel);
            for (name, surface) in [
                ("bg", color(p.panel)),
                ("elevated", color(p.chip)),
                ("chrome", color(p.paper)),
            ] {
                let ratio = super::contrast_ratio(ring, surface, base);
                assert!(
                    ratio >= NON_TEXT_AA,
                    "{mode:?} 焦点环压在 {name} 上只有 {ratio:.2}:1，\
                     低于非文字对比度的 {NON_TEXT_AA}:1"
                );
            }
        }

        let ring: Rgba = super::focus_ring_color().into();
        assert_same_color(
            ring,
            trace_for(super::palette_for_style(
                super::UiStyle::Default,
                Appearance::Light,
                super::ShittimSchool::Schale,
            )),
            "焦点环（默认风格浅色）",
        );
    }

    #[test]
    fn default_palettes_pass_aa_and_active_row_contrast() {
        for mode in [Appearance::Light, Appearance::Dark] {
            let p = super::palette_for_style(
                super::UiStyle::Default,
                mode,
                super::ShittimSchool::Schale,
            );
            let base = color(p.panel);

            for (layer_name, layer) in [
                ("panel", color(p.panel)),
                ("paper", color(p.paper)),
                ("chip", color(p.chip)),
                ("hover", color(p.hover)),
                ("cursor", color(p.cursor)),
            ] {
                for (fg_name, fg) in [("ink", p.ink), ("ink2", p.ink2), ("faint", p.faint)] {
                    assert_pass(
                        color(fg),
                        layer,
                        base,
                        &format!("默认风格 {mode:?} {fg_name} on {layer_name}"),
                    );
                }
            }

            let separation = super::contrast_ratio(color(p.cursor), color(p.hover), base);
            assert!(
                separation >= 1.15,
                "默认风格 {mode:?} 光标行与悬停行分离度只有 {separation:.2}:1"
            );
            let cursor_ratio = super::contrast_ratio(color(p.cursor), base, base);
            assert!(
                cursor_ratio >= 1.2,
                "默认风格 {mode:?} 光标行对底色只有 {cursor_ratio:.2}:1"
            );

            let (active_surface, active_label) = if mode.is_dark() {
                (rgb(0x26_31_4c), rgb(0x82_a8_ff))
            } else {
                (rgb(0xea_ef_fd), rgb(0x33_5e_ea))
            };
            assert_pass(
                active_label,
                active_surface,
                base,
                &format!("默认风格 {mode:?} active_row_fg on active_row_bg"),
            );
            assert_pass(
                color(p.ink),
                active_surface,
                base,
                &format!("默认风格 {mode:?} ink on active_row_bg"),
            );
            assert_pass(
                color(p.on_signal),
                color(p.signal),
                base,
                &format!("默认风格 {mode:?} on_signal on signal"),
            );
            assert_pass(
                color(p.on_signal),
                color(p.accent_hover),
                base,
                &format!("默认风格 {mode:?} on_signal on accent_hover"),
            );
            assert_pass(
                color(p.on_danger),
                color(p.danger),
                base,
                &format!("默认风格 {mode:?} on_danger on danger"),
            );

            let tag_ratio = super::contrast_ratio(color(p.tag_fg), color(p.tag_bg), base);
            assert!(
                tag_ratio >= 7.0,
                "默认风格 {mode:?} tag 文字只有 {tag_ratio:.2}:1"
            );

            let ring = trace_for(p);
            for (name, surface) in [
                ("bg", color(p.panel)),
                ("elevated", color(p.chip)),
                ("chrome", color(p.paper)),
            ] {
                let ratio = super::contrast_ratio(ring, surface, base);
                assert!(
                    ratio >= NON_TEXT_AA,
                    "默认风格 {mode:?} 焦点环压在 {name} 上只有 {ratio:.2}:1"
                );
            }
        }
    }

    #[test]
    fn tag_text_is_readable_on_its_pill() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            let ratio = super::contrast_ratio(color(p.tag_fg), color(p.tag_bg), base);
            // 标签是 10px 的小字，只满足 4.5 太紧。深色的标签底压到 #3A3A3A 时，
            // 次要墨色正好落在 4.51:1，肉眼已经发虚。小字按 AAA 要求。
            assert!(
                ratio >= 7.0,
                "{mode:?} 格式标签文字只有 {ratio:.2}:1，10px 的小字读不清"
            );
        }
    }

    #[test]
    fn luminance_endpoints_are_sane() {
        let white = rgb(0xffffff);
        let black = rgb(0x000000);
        assert!((super::relative_luminance(white) - 1.0).abs() < 1e-4);
        assert!(super::relative_luminance(black).abs() < 1e-6);
        assert!((super::contrast_ratio(white, black, black) - 21.0).abs() < 0.05);
    }

    #[test]
    fn motion_curves_start_and_end_where_they_should() {
        fn check(curve: impl Fn(f32) -> f32) {
            assert!(curve(0.0).abs() < 0.01, "缓动曲线的起点必须是 0");
            assert!((curve(1.0) - 1.0).abs() < 0.01, "缓动曲线的终点必须是 1");
        }
        check(super::ease_snap());
        check(super::ease_mech());
        check(super::ease_std());
        check(super::ease_shittim());
    }

    #[test]
    fn shittim_palettes_pass_aa_and_have_no_pure_black_across_all_22_variants() {
        for mode in [Appearance::Light, Appearance::Dark] {
            for &school in super::ShittimSchool::ALL {
                let p = super::palette_for_style(super::UiStyle::Shittim, mode, school);
                let ex = super::shittim::extras(mode, school);
                let base = color(p.panel);

                // 禁止纯黑。
                assert_ne!(p.paper, 0x00_00_00, "{mode:?} {school:?} paper 不得为纯黑");
                assert_ne!(p.panel, 0x00_00_00, "{mode:?} {school:?} panel 不得为纯黑");
                assert_ne!(p.scrim, 0x00_00_00, "{mode:?} {school:?} scrim 不得为纯黑");

                // 主内容板必须比纸色外壳亮。
                assert!(
                    super::relative_luminance(color(p.panel))
                        > super::relative_luminance(color(p.paper)) + 1e-6,
                    "{mode:?} {school:?} panel 必须比 paper 亮"
                );

                // 三级文字在所有表面、悬停行与光标行上必须满足 AA（≥ 4.5:1）。
                for (layer_name, layer) in [
                    ("panel", color(p.panel)),
                    ("paper", color(p.paper)),
                    ("chip", color(p.chip)),
                    ("hover", color(p.hover)),
                    ("cursor", color(p.cursor)),
                ] {
                    for (fg_name, fg) in [("ink", p.ink), ("ink2", p.ink2), ("faint", p.faint)] {
                        assert_pass(
                            color(fg),
                            layer,
                            base,
                            &format!("Shittim {mode:?} {school:?} {fg_name} on {layer_name}"),
                        );
                    }
                }

                // 光标行与悬停行分离度，以及与底色的对比度。
                let separation = super::contrast_ratio(color(p.cursor), color(p.hover), base);
                assert!(
                    separation >= 1.15,
                    "Shittim {mode:?} {school:?} 光标行与悬停行分离度只有 {separation:.2}:1"
                );
                let cursor_ratio = super::contrast_ratio(color(p.cursor), base, base);
                assert!(
                    cursor_ratio >= 1.2,
                    "Shittim {mode:?} {school:?} 光标行对底色只有 {cursor_ratio:.2}:1"
                );

                // 学院主色、控件色、战术黄与危险色按钮对比度。
                assert_pass(
                    color(p.on_signal),
                    color(p.signal),
                    base,
                    &format!("Shittim {mode:?} {school:?} on_signal on signal"),
                );
                assert_pass(
                    color(p.on_control),
                    color(p.control),
                    base,
                    &format!("Shittim {mode:?} {school:?} on_control on control"),
                );
                assert_pass(
                    color(p.on_control_hover),
                    color(p.control_hover),
                    base,
                    &format!("Shittim {mode:?} {school:?} on_control_hover on control_hover"),
                );
                assert_pass(
                    color(ex.on_tactical),
                    color(ex.tactical),
                    base,
                    &format!("Shittim {mode:?} {school:?} on_tactical on tactical"),
                );
                assert_pass(
                    color(p.on_danger),
                    color(p.danger),
                    base,
                    &format!("Shittim {mode:?} {school:?} on_danger on danger"),
                );
                assert_pass(
                    color(p.danger),
                    color(p.panel),
                    base,
                    &format!("Shittim {mode:?} {school:?} danger on panel"),
                );

                // 10px 标签文字按 AAA（≥ 7.0:1）检验。
                let tag_ratio = super::contrast_ratio(color(p.tag_fg), color(p.tag_bg), base);
                assert!(
                    tag_ratio >= 7.0,
                    "Shittim {mode:?} {school:?} tag 文字只有 {tag_ratio:.2}:1"
                );

                // 焦点环非文字对比度 ≥ 3.0:1。
                let ring = trace_for(p);
                for (name, surface) in [
                    ("bg", color(p.panel)),
                    ("elevated", color(p.chip)),
                    ("chrome", color(p.paper)),
                ] {
                    let ratio = super::contrast_ratio(ring, surface, base);
                    assert!(
                        ratio >= NON_TEXT_AA,
                        "Shittim {mode:?} {school:?} 焦点环压在 {name} 上只有 {ratio:.2}:1"
                    );
                }

                // 遮罩必须压暗内容。
                let paper_lum = super::relative_luminance(color(p.paper));
                for (name, veil) in [
                    ("scrim", super::veil(p.scrim, p.scrim_alpha)),
                    ("scrim_heavy", super::veil(p.scrim, 0.85)),
                ] {
                    let under = super::relative_luminance(super::over(veil, base));
                    assert!(
                        under < paper_lum,
                        "Shittim {mode:?} {school:?} {name} 未压暗内容"
                    );
                }

                // 荧光笔在浅色保持天蓝、深色保持樱粉且正文可读。
                let mark = super::veil(p.mark_color, p.mark_alpha);
                assert_pass(
                    color(p.ink),
                    mark,
                    base,
                    &format!("Shittim {mode:?} {school:?} ink on mark"),
                );
                let composited = super::over(mark, base);
                if mode.is_dark() {
                    assert!(
                        composited.r > composited.g + 0.04,
                        "Shittim {mode:?} {school:?} 荧光笔偏离樱粉色相（r={:.2} g={:.2}）",
                        composited.r,
                        composited.g
                    );
                } else {
                    assert!(
                        composited.b > composited.r + 0.04,
                        "Shittim {mode:?} {school:?} 荧光笔偏离蓝青色相（r={:.2} b={:.2}）",
                        composited.r,
                        composited.b
                    );
                }

                // MomoTalk 收藏色与羁绊胶囊对比度。
                assert_pass(
                    color(ex.momo_like),
                    base,
                    base,
                    &format!("Shittim {mode:?} {school:?} momo_like on panel"),
                );
                assert_pass(
                    color(ex.momo_bond_fg),
                    color(ex.momo_bond_bg),
                    base,
                    &format!("Shittim {mode:?} {school:?} momo_bond_fg on momo_bond_bg"),
                );
            }
        }
    }
}
