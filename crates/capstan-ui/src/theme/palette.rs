use super::runtime;
use std::cell::RefCell;

use super::*;
use crate::platform::Rgba;
use capstan_theme::{Rgba8, ThemeTokens};

/// 主题能力族。由主题包的几何与槽位推导，不再是主题名。
/// 旧存档里的 `Default` / `Endfield` / `Shittim` 仍能反序列化。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Flavor {
    #[default]
    #[serde(alias = "Default")]
    Plain,
    #[serde(alias = "Endfield")]
    Industrial,
    #[serde(alias = "Shittim")]
    Textured,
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

/// 完整主题调色板，字段保存原始 sRGB，函数仅按明暗取色。两套主题层级一致，
/// 板色亮于纸色，切角处始终露出较暗的纸色。带透明度的颜色也在此定值，不在调用处
/// 叠加 `text().opacity(..)`；深色墨色转为浅色，派生遮罩与荧光笔独立取值，避免成为白雾。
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
    pub(crate) hover: u32,
    pub(crate) cursor: u32,
    pub(crate) tag_bg: u32,
    pub(crate) tag_fg: u32,
    pub(crate) danger: u32,
    pub(crate) on_danger: u32,
    pub(crate) control: u32,
    pub(crate) on_control: u32,
    pub(crate) control_hover: u32,
    pub(crate) on_control_hover: u32,
    pub(crate) trace: u32,
    playing_fg: Rgba8,
    progress_tip: Rgba8,
}

/// 打包存储当前主题态，避免切换风格、明暗与学院时读到半更新组合。
pub fn mode() -> Appearance {
    runtime::active().appearance
}

pub fn flavor() -> Flavor {
    runtime::active().flavor
}

pub fn variant_label() -> Option<String> {
    runtime::active().variant_label.clone()
}

pub fn is_plain() -> bool {
    matches!(flavor(), Flavor::Plain)
}

/// Plain 也包括无贴图、无切角的外部主题。仅内置 Default 采用这套控件层级。
pub(crate) fn is_builtin_default() -> bool {
    runtime::active().root.is_none()
}

pub fn is_industrial() -> bool {
    matches!(flavor(), Flavor::Industrial)
}

pub fn is_textured() -> bool {
    matches!(flavor(), Flavor::Textured)
}

pub(crate) fn tokens() -> ThemeTokens {
    runtime::active().tokens
}

thread_local! {
    static PALETTE_CACHE: RefCell<Option<(u64, Palette)>> = const { RefCell::new(None) };
}

fn palette() -> Palette {
    let generation = runtime::generation();
    PALETTE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((cached, palette)) = cache.as_ref()
            && *cached == generation
        {
            return *palette;
        }
        let theme = runtime::active();
        let palette = palette_from_tokens(&theme.tokens, theme.flavor);
        *cache = Some((generation, palette));
        palette
    })
}

pub(crate) fn rgb24(color: Rgba8) -> u32 {
    (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)
}

fn palette_from_tokens(tokens: &ThemeTokens, flavor: Flavor) -> Palette {
    // 仅在切换学院或明暗后计算，避免在进度条的每一帧重复算亮度。
    let mut playing_fg = if flavor == Flavor::Industrial {
        tokens.ink
    } else {
        tokens.active_row_fg
    };
    let mut progress_tip = tokens.cyan;
    if flavor == Flavor::Textured {
        let row = tokens.active_row_bg.composite_over(tokens.panel);
        if playing_fg.contrast_on(row) < 4.5 {
            playing_fg = if tokens.accent_hover.contrast_on(row) >= 4.5 {
                tokens.accent_hover
            } else {
                tokens.ink
            };
        }
        // 进度与音量共用渐变末端和滑柄。亮色辅色在浅底上过淡时向学院主色收拢。
        let visible = |color: Rgba8| {
            color.contrast_on(tokens.rule_soft) >= 3.0 && color.contrast_on(tokens.chip) >= 3.0
        };
        if !visible(progress_tip) {
            let tint = tokens.signal.mix(tokens.cyan, 0.25);
            progress_tip = if visible(tint) { tint } else { tokens.signal };
        }
    }
    Palette {
        playing_fg,
        progress_tip,
        paper: rgb24(tokens.paper),
        panel: rgb24(tokens.panel),
        ink: rgb24(tokens.ink),
        ink2: rgb24(tokens.ink2),
        faint: rgb24(tokens.faint),
        rule: rgb24(tokens.rule),
        rule_soft: rgb24(tokens.rule_soft),
        chip: rgb24(tokens.chip),
        signal: rgb24(tokens.signal),
        on_signal: rgb24(tokens.on_signal),
        accent_hover: rgb24(tokens.accent_hover),
        hover: rgb24(tokens.hover),
        cursor: rgb24(tokens.cursor),
        tag_bg: rgb24(tokens.tag_bg),
        tag_fg: rgb24(tokens.tag_fg),
        danger: rgb24(tokens.danger),
        on_danger: rgb24(tokens.on_danger),
        control: rgb24(tokens.control),
        on_control: rgb24(tokens.on_control),
        control_hover: rgb24(tokens.control_hover),
        on_control_hover: rgb24(tokens.on_control_hover),
        trace: rgb24(tokens.trace),
    }
}

/// 每个 Rgba8 转成 gpui 的 `Rgba`，alpha 一并保留。
pub(crate) fn rgba8(color: Rgba8) -> Rgba {
    rgba(
        (u32::from(color.r) << 24)
            | (u32::from(color.g) << 16)
            | (u32::from(color.b) << 8)
            | u32::from(color.a),
    )
}

/// 内置 Default 的静态色板已移除，内置令牌与主题包统一走 `capstan_theme::default_tokens()`。
pub(super) fn c(value: u32) -> Rgba {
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

/// 外壳表面色（顶栏、侧栏、底栏与画布外槽）。默认主题中 `paper == panel` 时向深或浅偏移一档，
/// 让内嵌圆角主画布自然浮出；自定义主题若已自行区分 `paper` 与 `panel` 则直接尊重主题色板。
pub fn sidebar_bg() -> Rgba {
    if is_plain() && tokens().paper == tokens().panel {
        if mode().is_dark() {
            c(0x18_18_1A)
        } else {
            c(0xF3_F4_F6)
        }
    } else {
        window_base()
    }
}

/// 侧栏与外壳交互项（导航行、工具项、账号切换、顶栏按钮）的悬停柔底。
/// 默认主题使用透明中性叠色，在深浅色阶外壳上都能保持清晰对比。
pub fn sidebar_hover() -> Rgba {
    if is_plain() {
        text().opacity(if mode().is_dark() { 0.08 } else { 0.06 })
    } else {
        elevated()
    }
}

/// 内嵌圆角画布与停靠面板的边界线。默认主题弱化为极淡的发丝描边，仅辅助色阶分层；
/// 工业与贴图主题仍保留常规分隔线。
pub fn sidebar_edge() -> Rgba {
    if is_plain() {
        text().opacity(if mode().is_dark() { 0.07 } else { 0.08 })
    } else {
        border()
    }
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

/// 强调色按钮底部 2px 压边的深调色。
pub fn accent_press() -> Rgba {
    rgba8(tokens().accent_press)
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
    trace_for(&palette())
}

pub(crate) fn trace_for(palette: &Palette) -> Rgba {
    c(palette.trace)
}

pub fn text() -> Rgba {
    c(palette().ink)
}
/// 艺术家、专辑、时长这类次要信息。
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
    rgba8(tokens().mark)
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

/// 盖在内容上的遮罩。
pub fn scrim() -> Rgba {
    rgba8(tokens().scrim)
}
/// 拖放提示这类全窗遮罩，比 [`scrim`] 更重。颜色仍跟着 `scrim` 走。
pub fn scrim_heavy() -> Rgba {
    veil(rgb24(tokens().scrim), 0.85)
}

pub(super) fn veil(color: u32, alpha: f32) -> Rgba {
    c(color).opacity(alpha)
}

/// 完全透明的背景，用于「未选中行」占位。
pub fn transparent() -> Rgba {
    rgba(0x00000000)
}

/// 当前主题的柔色底，供系统标签与胶囊使用。
pub fn soft_tint() -> Rgba {
    rgba8(tokens().soft_tint)
}

/// 战术高亮黄。Shittim 下严格限用于 ≤ 2% 的主起播按钮与实时混音徽章，Endfield 退回 `accent`。
pub fn tactical() -> Rgba {
    rgba8(tokens().tactical)
}

pub fn tactical_bright() -> Rgba {
    rgba8(tokens().tactical_bright)
}

pub fn tactical_deep() -> Rgba {
    rgba8(tokens().tactical_deep)
}

pub fn text_on_tactical() -> Rgba {
    rgba8(tokens().on_tactical)
}

/// 冰青辅助高亮，用于 Shittim 光环、进度高光与聚焦指示。
pub fn cyan() -> Rgba {
    rgba8(tokens().cyan)
}

pub(crate) fn progress_tip() -> Rgba {
    rgba8(palette().progress_tip)
}

pub(crate) fn playing_row_fg() -> Rgba {
    rgba8(palette().playing_fg)
}

pub fn cyan_bright() -> Rgba {
    rgba8(tokens().cyan_bright)
}

pub fn border_strong() -> Rgba {
    rgba8(tokens().border_strong)
}

pub fn topbar_bg() -> Rgba {
    rgba8(tokens().topbar_bg)
}

pub fn stripe_color() -> Rgba {
    rgba8(tokens().stripe)
}

pub fn shadow_color() -> Rgba {
    rgba8(tokens().shadow)
}

pub fn dialogue_bg() -> Rgba {
    rgba8(tokens().dialogue_bg)
}

#[cfg(test)]
mod tests {
    use super::{Flavor, palette_from_tokens};
    use capstan_theme::{Appearance, ThemePackage};

    #[test]
    fn shittim_playback_contrast_across_installed_variants() {
        let Some(root) = std::env::var_os("CAPSTAN_THEME_TEST_ROOT") else {
            return;
        };
        let path = std::path::PathBuf::from(root).join("shittim");
        if !path.join("theme.toml").is_file() {
            return;
        }
        let pack = ThemePackage::load_dir(&path).expect("加载 Shittim");
        for variant in &pack.manifest.variants {
            for mode in [Appearance::Light, Appearance::Dark] {
                let t = pack
                    .theme(mode, Some(&variant.id))
                    .expect("解析学院配色")
                    .tokens;
                let p = palette_from_tokens(&t, Flavor::Textured);
                let row = t.active_row_bg.composite_over(t.panel);
                let label = format!("{} {mode:?}", variant.id);
                assert!(t.on_signal.contrast_on(t.signal) >= 4.5, "{label} 播放键");
                assert!(p.playing_fg.contrast_on(row) >= 4.5, "{label} 正在播放");
                for track in [t.rule_soft, t.chip] {
                    assert!(t.signal.contrast_on(track) >= 3.0, "{label} 轨道起点");
                    assert!(p.progress_tip.contrast_on(track) >= 3.0, "{label} 滑柄");
                }
            }
        }
    }
}
