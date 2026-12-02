use super::*;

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
pub(super) fn focus_ring_color() -> Hsla {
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
