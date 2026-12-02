use super::*;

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
pub(super) static THEME_STATE: AtomicU32 = AtomicU32::new(0);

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

pub(super) fn veil(color: u32, alpha: f32) -> Rgba {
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
