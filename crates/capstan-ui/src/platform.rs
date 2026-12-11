//! GPUI 依赖的唯一入口。crates.io 上 `gpui` 存在多个互不兼容的分叉，
//! 切换分叉只需修改此文件；其余文件统一使用 `crate::platform::*`。
//! `pub use gpui::*` 会导入同名 `test` 宏，测试模块不得使用 glob 导入。

use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

pub use gpui::*;

pub use gpui::prelude::*;

pub(crate) const HOT_RELOAD_LOG_TARGET: &str = "gpui::hot_reload";

/// 组件库的窗口根。每个窗口的根视图都必须包一层，否则主题、浮层、焦点陷阱拿不到宿主上下文。
pub use gpui_component::Root;

/// 图标元素。gpui 把 SVG 渲染成纯 alpha 蒙版、只用 `text_color` 填色，SVG 里的 fill 无效。
pub use gpui_component::Icon;

pub use gpui_component::Sizable;

/// 文本输入。自带 `key_context("Input")`，根视图上的裸字母快捷键要靠 `&& !Input` 谓词避让，
/// 否则在搜索框里输入「s」会切换播放模式。
pub use gpui_component::input::{Input, InputEvent, InputState};

pub use gpui_component::ThemeMode;

/// 纯时序过渡。状态键、缓动和逐帧采样，不绑任何视觉属性。
pub use gpui_base::motion;

/// 组件库的主题全局态，只管组件库控件内部的颜色；本项目的配色在 `crate::theme`。
pub use gpui_component::Theme;
/// 右键菜单。`context_menu` 只在右键打开；左键点击展开用 [`crate::common::menu::dropdown`]。
pub use gpui_component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};

/// 点击展开的浮层。触发器要 `Selectable`，本项目用 [`crate::common::menu::MenuTrigger`] 适配。
pub use gpui_component::popover::Popover;

/// 模态对话框。`window.open_dialog(cx, |dialog, ..| ..)` 由组件库的 `Root` 托管层与焦点，
/// 因此必须经由 `WindowExt`，而非自行绘制一层遮罩。
pub use gpui_component::WindowExt;

pub use gpui_component::Selectable;

/// 滚动条。gpui 本身不绘制滚动条，虚拟列表仅维护偏移量，屏幕上空无一物。
/// 组件库这个独立元素要的是 [`ScrollbarHandle`]，两个句柄都实现了它。
pub use gpui_component::scroll::{Scrollbar, ScrollbarHandle, ScrollbarMode};

pub fn application() -> Application {
    gpui_platform::application()
}

#[cfg(all(test, target_os = "windows"))]
pub(crate) fn native_test_text_system() -> WindowTextSystem {
    let platform = gpui_platform::current_platform(false);
    WindowTextSystem::new(std::sync::Arc::new(TextSystem::new(platform.text_system())))
}

/// 内嵌的 Saira 静态切字。100%、112% 与 125% 三种宽度，各带常用字重。
/// gpui 没有 `font-stretch`，宽度只能在字体文件里切好，再用不同族名选用。
const UI_FONTS: [&[u8]; 8] = [
    include_bytes!("../assets/fonts/Saira-Regular.ttf"),
    include_bytes!("../assets/fonts/Saira-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Saira-Bold.ttf"),
    include_bytes!("../assets/fonts/Saira-ExtraBold.ttf"),
    include_bytes!("../assets/fonts/SairaField-Regular.ttf"),
    include_bytes!("../assets/fonts/SairaField-SemiBold.ttf"),
    include_bytes!("../assets/fonts/SairaLabel-SemiBold.ttf"),
    include_bytes!("../assets/fonts/SairaLabel-ExtraBold.ttf"),
];

/// 初始化组件库。必须在开窗前调用，否则开窗时 panic：
/// `no state of type gpui_component::theme::Theme exists`。
pub fn init(cx: &mut App) {
    // 灰度渲染避免 ClearType 彩边在非 RGB 子像素面板上模糊。
    cx.set_text_rendering_mode(TextRenderingMode::Grayscale);
    if let Err(err) = cx.text_system().add_fonts(
        UI_FONTS
            .iter()
            .map(|data| Cow::Borrowed(*data))
            .collect::<Vec<_>>(),
    ) {
        log::error!("加载界面字体失败：{err}");
    }

    gpui_component::init(cx);
    // 组件库只管输入框与菜单等浮层内部的颜色，本项目的配色在 `crate::theme`。
    set_appearance(crate::theme::Appearance::Light, cx);
}

/// 激活指定主题包，并同步组件库的 `ThemeMode` 与配色。
/// 窗口已经开着时，调用方还要 `cx.refresh_windows()`，否则缓存过的元素不会重画。
pub fn apply_theme(
    theme_id: &str,
    variant: Option<&str>,
    appearance: crate::theme::Appearance,
    cx: &mut App,
) {
    if let Err(error) = crate::theme::runtime::activate(theme_id, variant, appearance) {
        log::warn!("激活主题 {theme_id} 失败，已回退 Default：{error}");
    }
    register_theme_fonts(cx);
    // 主题可能不支持请求的明暗模式，激活层会就地回退；组件库必须跟随实际模式。
    let applied = crate::theme::runtime::active().appearance;
    sync_component_theme(applied, cx);
}

/// 已注册过的主题字体，按路径、文件大小与修改时间记录。
/// 主题更新后同名文件内容会变，只按路径去重会把旧字体一直留在字体库里。
type FontFingerprint = (PathBuf, u64, u128);
static REGISTERED_THEME_FONTS: OnceLock<Mutex<HashSet<FontFingerprint>>> = OnceLock::new();
static THEME_FONTS_GENERATION: AtomicU64 = AtomicU64::new(0);

/// 异步注册主题字体后，缓存的文本布局需要重新测量。
pub(crate) fn theme_fonts_generation() -> u64 {
    THEME_FONTS_GENERATION.load(Ordering::Relaxed)
}

fn font_fingerprint(path: &PathBuf) -> Option<FontFingerprint> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    Some((path.clone(), metadata.len(), modified))
}

fn register_theme_fonts(cx: &mut App) {
    let active = crate::theme::runtime::active();
    let Some(root) = active.root.as_deref() else {
        return;
    };
    let paths: Vec<PathBuf> = active
        .typography
        .fonts
        .iter()
        .map(|relative| root.join(relative))
        .collect();
    if paths.is_empty() {
        return;
    }

    // 主题字体按需读取，不能占着切主题的这一帧。指纹校验与读盘都放后台，
    // 主线程只负责把已经读好的字节交给字体系统，再触发一次重绘。
    let executor = cx.background_executor().clone();
    cx.spawn(async move |async_cx| {
        let loaded = executor
            .spawn(async move {
                let registered = REGISTERED_THEME_FONTS.get_or_init(|| Mutex::new(HashSet::new()));
                let mut pending = Vec::new();
                for path in paths {
                    let Some(fingerprint) = font_fingerprint(&path) else {
                        log::warn!("主题字体读取失败：{}", path.display());
                        continue;
                    };
                    if registered
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .contains(&fingerprint)
                    {
                        continue;
                    }
                    match fs::read(&path) {
                        Ok(bytes) => pending.push((fingerprint, bytes)),
                        Err(_) => log::warn!("主题字体读取失败：{}", path.display()),
                    }
                }
                pending
            })
            .await;
        if loaded.is_empty() {
            return;
        }
        async_cx.update(|app| {
            let registered = REGISTERED_THEME_FONTS.get_or_init(|| Mutex::new(HashSet::new()));
            for (fingerprint, bytes) in loaded {
                let label = fingerprint.0.display().to_string();
                if let Err(error) = app.text_system().add_fonts(vec![Cow::Owned(bytes)]) {
                    log::error!("加载主题字体 {label} 失败：{error}");
                } else {
                    registered
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(fingerprint);
                    THEME_FONTS_GENERATION.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
        async_cx.refresh();
    })
    .detach();
}

fn sync_component_theme(appearance: crate::theme::Appearance, cx: &mut App) {
    let mode = if appearance.is_dark() {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);

    Theme::update(cx, |theme| {
        theme.radius = px(crate::theme::radius_sm());
        theme.radius_lg = px(crate::theme::radius_lg());
        theme.shadow = crate::theme::runtime::active().geometry.card_shadow.enabled;
        theme.font_family = crate::theme::ui_font_family().into();
        theme.mono_font_family = crate::theme::field_font_family().into();
        theme.font_size = px(crate::theme::FONT_BODY);

        theme.colors.background = crate::theme::bg().into();
        theme.colors.foreground = crate::theme::text().into();
        theme.colors.border = crate::theme::border().into();
        theme.colors.input = crate::theme::border().into();
        theme.colors.popover = crate::theme::panel().into();
        theme.colors.popover_foreground = crate::theme::text().into();
        theme.colors.muted = crate::theme::elevated().into();
        theme.colors.muted_foreground = crate::theme::text_faint().into();
        theme.colors.accent = crate::theme::accent().into();
        theme.colors.accent_foreground = crate::theme::text_on_accent().into();
        theme.colors.primary = crate::theme::control().into();
        theme.colors.primary_foreground = crate::theme::text_on_control().into();
        theme.colors.primary_hover = crate::theme::control_hover().into();
        theme.colors.primary_active = crate::theme::control_hover().into();
        theme.colors.ring = crate::theme::trace().into();
        theme.colors.caret = crate::theme::text().into();
        theme.colors.selection = crate::theme::mark().into();
        theme.colors.scrollbar_thumb = crate::theme::border().into();
        theme.colors.scrollbar_thumb_hover = crate::theme::text_faint().into();
    });
}

/// 兼容既有的仅明暗切换入口，保留当前视觉风格与学院选择。
pub fn set_appearance(appearance: crate::theme::Appearance, cx: &mut App) {
    let theme = crate::theme::runtime::active();
    apply_theme(&theme.id, theme.variant.as_deref(), appearance, cx);
}

/// 读取窗口当前对应的系统明暗档。
#[must_use]
pub fn window_appearance(window: &Window) -> crate::theme::Appearance {
    match window.appearance() {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => crate::theme::Appearance::Dark,
        WindowAppearance::Light | WindowAppearance::VibrantLight => crate::theme::Appearance::Light,
    }
}

pub fn rooted<T: Render + 'static>(
    view: Entity<T>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Root> {
    cx.new(|cx| Root::new(view, window, cx))
}

/// 主窗口的 Win32 句柄。任务栏集成只接受这一种；其余平台与测试窗口返回 `None`。
pub fn window_hwnd(window: &Window) -> Option<isize> {
    #[cfg(windows)]
    {
        use raw_window_handle::RawWindowHandle;
        // 固有方法 `Window::window_handle` 返回的是实体句柄，这里要的是 trait 的原始句柄。
        let handle = raw_window_handle::HasWindowHandle::window_handle(window)
            .ok()?
            .as_raw();
        match handle {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
            _ => None,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

#[cfg(test)]
mod tests {
    #[gpui::test]
    fn initialization_uses_grayscale_text_rendering(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            super::init(cx);
            assert_eq!(cx.text_rendering_mode(), gpui::TextRenderingMode::Grayscale);
        });
    }
}
