//! 矢量图标。描边类用 Lucide 路径（SVG 数据在 `icon_data.rs`，由脚本批量生成），
//! 填充类（运输控件、窗口控件）手写，因为 Lucide 的 2px 描边缩到 10–16px 几乎看不见。

use crate::icon_data::stroke_svg;
use crate::platform::*;

/// 填充类图标的 SVG 外壳。字符串里不能出现 `#`。`r#"..."#` 遇到 `"#` 会提前结束。
macro_rules! filled {
    ($($inner:literal),+ $(,)?) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor">"#,
            $($inner),+,
            "</svg>"
        )
    };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Glyph {
    // 填充类图标，用于运输控件。
    Play,
    Pause,
    SkipBack,
    SkipForward,
    HeartFilled,

    // 描边类图标，见 icon_data.rs。
    Search,
    Shuffle,
    /// 智能混排，按 BPM、调性与能量主动编排队列。
    SmartMix,
    RepeatAll,
    RepeatOne,
    List,
    Queue,
    Folder,
    Album,
    Artist,
    More,
    Heart,
    ChevronDown,
    ChevronRight,
    /// 上下双箭头，用于底部来源切换器等向上展开的选择控件。
    ChevronsUpDown,
    ArrowLeft,
    ArrowRight,
    Home,
    VolumeHigh,
    VolumeLow,
    VolumeMuted,
    Check,
    Clock,
    Trash,
    Import,
    Settings,
    Cross,
    Plus,
    Sort,
    Music,
    /// 拖拽手柄（两列圆点）。写成实心点。Lucide 的 `grip-vertical` 是描边圆，缩到 14px 会混成一片。
    Grip,

    Lyrics,
    Devices,
    PanelLeft,
    PanelRight,
    /// 明暗主题，半实心圆。
    Appearance,
    /// 插件管理入口，三方格加号。
    Plugins,
    /// 刷新。
    Refresh,

    // 窗口控件。手写的填充类，不在生成的那批里。
    WindowMinimize,
    WindowMaximize,
    WindowRestore,
    WindowClose,
}

impl Glyph {
    /// 无障碍名称。用于 tooltip 与 `aria` 语义。
    pub fn label(self) -> &'static str {
        match self {
            Glyph::Play => "播放",
            Glyph::Pause => "暂停",
            Glyph::SkipBack => "上一曲",
            Glyph::SkipForward => "下一曲",
            Glyph::HeartFilled => "取消收藏",
            Glyph::Search => "搜索",
            Glyph::Shuffle => "随机播放",
            Glyph::SmartMix => "智能混排",
            Glyph::RepeatAll => "列表循环",
            Glyph::RepeatOne => "单曲循环",
            Glyph::List => "列表视图",
            Glyph::Queue => "播放队列",
            Glyph::Folder => "文件夹",
            Glyph::Album => "专辑",
            Glyph::Artist => "艺术家",
            Glyph::More => "更多操作",
            Glyph::Heart => "收藏",
            Glyph::ChevronDown => "展开",
            Glyph::ChevronRight => "折叠",
            Glyph::ChevronsUpDown => "切换",
            Glyph::ArrowLeft => "返回",
            Glyph::ArrowRight => "前进",
            Glyph::Home => "首页",
            Glyph::VolumeHigh => "音量",
            Glyph::VolumeLow => "音量较低",
            Glyph::VolumeMuted => "静音",
            Glyph::Check => "已选中",
            Glyph::Clock => "最近",
            Glyph::Trash => "移除",
            Glyph::Import => "导入",
            Glyph::Settings => "设置",
            Glyph::Cross => "关闭",
            Glyph::Plus => "添加",
            Glyph::Sort => "排序",
            Glyph::Music => "音乐",
            Glyph::Grip => "拖动排序",
            Glyph::Lyrics => "歌词",
            Glyph::Devices => "播放设备",
            Glyph::PanelLeft => "切换侧边栏",
            Glyph::PanelRight => "正在播放视图",
            Glyph::Appearance => "外观",
            Glyph::Plugins => "插件",
            Glyph::Refresh => "刷新",
            Glyph::WindowMinimize => "最小化",
            Glyph::WindowMaximize => "最大化",
            Glyph::WindowRestore => "向下还原",
            Glyph::WindowClose => "关闭窗口",
        }
    }
}

/// gpui 把 SVG 渲染成纯 alpha 蒙版（只取 `p.alpha()`）再用 `text_color` 填色，
/// 所以 SVG 里写的 `fill` / `stroke` 一律无效，`currentColor` 也不会被解析。
pub fn icon(glyph: Glyph, size: f32, color: Rgba) -> impl IntoElement {
    let el = Icon::default()
        .data(svg_source(glyph).as_bytes())
        .with_size(px(size))
        .text_color(color)
        .into_any_element();
    optically_centered(glyph, size, el)
}

/// 静态波形标出当前曲目，暂停时仍保留。悬停可查看原序号。
pub(crate) fn current_track_marker(number: usize) -> AnyElement {
    let label = format!("当前曲目 · 第 {number} 首");
    div()
        .id(("current-track-marker", number))
        .flex_none()
        .aria_label(label.clone())
        .tooltip(crate::common::tooltip::builder(label))
        .child(icon(Glyph::SmartMix, 18., crate::theme::trace()))
        .into_any_element()
}

/// 颜色继承父级的图标。不设色时 `Icon` 回退到 `window.text_style().color`，
/// 因此能跟随 `.hover(|s| s.text_color(..))`；[`icon`] 设了色就烘死在子元素上。
pub fn icon_inherit(glyph: Glyph, size: f32) -> impl IntoElement {
    let el = Icon::default()
        .data(svg_source(glyph).as_bytes())
        .with_size(px(size))
        .into_any_element();
    optically_centered(glyph, size, el)
}

/// 播放三角的路径在 24 视框里本身偏右（底 8→尖 20），flex 居中仍会被读成偏右；
/// 按字号向左回补一点，按视觉重心居中。其余字形本身居中，不动。
const PLAY_OPTICAL_RATIO: f32 = 0.06;

fn optically_centered(glyph: Glyph, size: f32, el: AnyElement) -> AnyElement {
    if glyph == Glyph::Play {
        div()
            .relative()
            .left(px(-(size * PLAY_OPTICAL_RATIO)))
            .child(el)
            .into_any_element()
    } else {
        el
    }
}

fn svg_source(glyph: Glyph) -> &'static str {
    match glyph {
        Glyph::Play => filled!(
            r#"<path d="M8 6.2v11.6c0 1.1 1.2 1.78 2.14 1.22l9.9-5.8a1.42 1.42 0 0 0 0-2.44l-9.9-5.8A1.42 1.42 0 0 0 8 6.2Z"/>"#
        ),
        Glyph::Pause => filled!(
            r#"<rect x="6.5" y="4" width="4" height="16" rx="1.4"/>"#,
            r#"<rect x="13.5" y="4" width="4" height="16" rx="1.4"/>"#
        ),
        Glyph::SkipBack => filled!(
            r#"<rect x="4.5" y="4.5" width="2.8" height="15" rx="1.2"/>"#,
            r#"<path d="M19.5 6.2v11.6c0 1.1-1.2 1.78-2.14 1.22l-9.9-5.8a1.42 1.42 0 0 1 0-2.44l9.9-5.8A1.42 1.42 0 0 1 19.5 6.2Z"/>"#
        ),
        Glyph::SkipForward => filled!(
            r#"<rect x="16.7" y="4.5" width="2.8" height="15" rx="1.2"/>"#,
            r#"<path d="M4.5 6.2v11.6c0 1.1 1.2 1.78 2.14 1.22l9.9-5.8a1.42 1.42 0 0 0 0-2.44l-9.9-5.8A1.42 1.42 0 0 0 4.5 6.2Z"/>"#
        ),
        Glyph::Grip => filled!(
            r#"<circle cx="9" cy="6" r="1.6"/>"#,
            r#"<circle cx="9" cy="12" r="1.6"/>"#,
            r#"<circle cx="9" cy="18" r="1.6"/>"#,
            r#"<circle cx="15" cy="6" r="1.6"/>"#,
            r#"<circle cx="15" cy="12" r="1.6"/>"#,
            r#"<circle cx="15" cy="18" r="1.6"/>"#
        ),
        Glyph::HeartFilled => filled!(
            r#"<path d="M12 21.1l-1.38-1.26C5.5 15.24 2.2 12.24 2.2 8.55 2.2 5.55 4.55 3.2 7.55 3.2c1.7 0 3.33.79 4.45 2.04 1.12-1.25 2.75-2.04 4.45-2.04 3 0 5.35 2.35 5.35 5.35 0 3.69-3.3 6.69-8.42 11.29L12 21.1z"/>"#
        ),
        // 智能混排图标，五条节拍柱形传达按节奏与能量流动主动编排队列的语义。
        Glyph::SmartMix => filled!(
            r#"<rect x="2.5" y="10" width="2.2" height="4" rx="1.1"/>"#,
            r#"<rect x="6.7" y="6.5" width="2.2" height="11" rx="1.1"/>"#,
            r#"<rect x="10.9" y="3.5" width="2.2" height="17" rx="1.1"/>"#,
            r#"<rect x="15.1" y="7.5" width="2.2" height="9" rx="1.1"/>"#,
            r#"<rect x="19.3" y="10" width="2.2" height="4" rx="1.1"/>"#
        ),
        // 半实心圆。外圈描边 + 右半实心，缩到 14px 仍可辨认明暗两半。
        Glyph::Appearance => filled!(
            r#"<circle cx="12" cy="12" r="9" fill="none" stroke="currentColor" stroke-width="2"/>"#,
            r#"<path d="M12 3a9 9 0 0 1 0 18Z"/>"#
        ),
        // 插件管理入口，三格圆角方框配右上角加号。
        Glyph::Plugins => filled!(
            r#"<rect x="3" y="3" width="7" height="7" rx="1.8" fill="none" stroke="currentColor" stroke-width="2"/>"#,
            r#"<rect x="3" y="14" width="7" height="7" rx="1.8" fill="none" stroke="currentColor" stroke-width="2"/>"#,
            r#"<rect x="14" y="14" width="7" height="7" rx="1.8" fill="none" stroke="currentColor" stroke-width="2"/>"#,
            r#"<path d="M17.5 3.5v6M14.5 6.5h6" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>"#
        ),
        // 左侧边栏折叠与展开图标，与 PanelRight 保持对称描边几何。
        Glyph::PanelLeft => filled!(
            r#"<rect width="18" height="18" x="3" y="3" rx="2" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
            r#"<path d="M9 3v18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        // 环形刷新箭头。
        Glyph::Refresh => filled!(
            r#"<path d="M21 12a9 9 0 1 1-2.64-6.36" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>"#,
            r#"<path d="M21 3v6h-6" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        // 上下双尖括号，用于来源或账号切换器。
        Glyph::ChevronsUpDown => filled!(
            r#"<path d="m7 15 5 5 5-5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
            r#"<path d="m7 9 5-5 5 5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        // 窗口控件手写。几何按 24 视框的标准边界画，16px 下描边约 1.3px，接近设置齿轮。
        Glyph::WindowMinimize => filled!(r#"<rect x="3.5" y="11" width="17" height="2"/>"#),
        Glyph::WindowMaximize => filled!(
            r#"<rect x="3.5" y="3.5" width="17" height="17" fill="none" stroke="currentColor" stroke-width="2"/>"#
        ),
        Glyph::WindowRestore => filled!(
            r#"<rect x="7.5" y="3.5" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" opacity="0.55"/>"#,
            r#"<rect x="3.5" y="7.5" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2"/>"#
        ),
        Glyph::WindowClose => filled!(
            r#"<path d="M3.5 3.5 20.5 20.5M20.5 3.5 3.5 20.5" fill="none" stroke="currentColor" stroke-width="2"/>"#
        ),
        other => stroke_svg(other),
    }
}
