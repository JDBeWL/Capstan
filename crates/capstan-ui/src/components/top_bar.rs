//! 顶部栏，兼任自绘的窗口标题栏，含前进后退、居中主导航、搜索、设置与窗口控件。
//! 拖拽热区一律作为可点击元素的兄弟节点。命中测试取首个命中条目，包裹按钮会让点击变成拖动窗口；
//! 确需包裹时，被包裹者必须自行调用 `.occlude()` 拦截命中测试。

use crate::components::search_box::SearchBox;
use crate::components::window_controls;
use crate::entities::{LibraryEntity, Scope};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::root::{NavDirection, nav_click, toggle_settings};
use crate::shell::{NavSection, ShellEntity};
use crate::theme;

pub struct TopBar {
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    search: Entity<SearchBox>,
}

impl TopBar {
    pub fn new(
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        search: Entity<SearchBox>,
        cx: &mut Context<Self>,
    ) -> Self {
        let _ = cx;
        Self {
            shell,
            library,
            search,
        }
    }
}

impl Render for TopBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_back, can_forward, nav, width) = {
            let shell = self.shell.read(cx);
            (
                shell.can_go_back(),
                shell.can_go_forward(),
                shell.nav_section(),
                shell.width(),
            )
        };
        let in_collection_scope = matches!(
            self.library.read(cx).scope(),
            Scope::Favorites | Scope::Collection(_)
        );
        let settings_active = nav == NavSection::Settings;
        let search_active = nav == NavSection::Search;
        let show_search_box = width >= SEARCH_BOX_MIN_W;
        let side = if width >= SYMMETRIC_CENTER_MIN_W {
            side_min()
        } else {
            LEFT_MIN
        };

        let shittim = theme::is_textured();
        // 窄窗口下页签须避让左右固定控件，右侧搜索与窗口控件会压缩居中空间。
        // 几乎没有余量。左对齐后，中间整段都能用来拖窗口。
        let compact_nav = width < COMPACT_NAV_MIN_W;

        let home_active = nav == NavSection::Home;
        let catalog_active = nav.in_library() && !in_collection_scope;
        let library_active = nav == NavSection::Library || in_collection_scope;

        div()
            .flex_none()
            .relative()
            .h(px(theme::TOP_BAR_H))
            .flex()
            .items_center()
            .bg(theme::topbar_bg())
            // 分界线用绝对定位的细线，不用 `border_b_1`：边框占掉的是 64px 高度里的
            // 1px，栏内所有元素（导航圆钮、页签、搜索框、窗口控件）会整体上移 0.5px，
            // 三套风格就对不齐了。底栏的 1px 抖动也是同一个原因。
            .when(theme::is_industrial(), |bar| {
                bar.child(crate::common::ornament::rule_b(theme::border()))
            })
            .when(shittim, |bar| {
                bar.child(crate::common::ornament::rule_b(theme::border_soft()))
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(side))
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .pl(px(theme::GAP_XL))
                    .child(nav_button(
                        "top-back",
                        Glyph::ArrowLeft,
                        "后退",
                        can_back.then(|| {
                            Box::new(nav_click(
                                self.shell.clone(),
                                self.library.clone(),
                                NavDirection::Back,
                            )) as NavClick
                        }),
                    ))
                    .child(nav_button(
                        "top-forward",
                        Glyph::ArrowRight,
                        "前进",
                        can_forward.then(|| {
                            Box::new(nav_click(
                                self.shell.clone(),
                                self.library.clone(),
                                NavDirection::Forward,
                            )) as NavClick
                        }),
                    ))
                    .when(compact_nav, |row| {
                        row.child(nav_tabs(
                            width,
                            home_active,
                            catalog_active,
                            library_active,
                            &self.shell,
                            &self.library,
                        ))
                    })
                    .child(drag_area()),
            )
            .child(if compact_nav {
                // 页签已经并入左组，这一格只留零宽占位，保持左右两栏的分配不变。
                div().flex_none().into_any_element()
            } else {
                nav_tabs(
                    width,
                    home_active,
                    catalog_active,
                    library_active,
                    &self.shell,
                    &self.library,
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(side))
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .pr(px(theme::GAP_LG))
                    .child(drag_area())
                    .child(if show_search_box {
                        let box_w = if width >= SYMMETRIC_CENTER_MIN_W {
                            theme::SEARCH_W
                        } else {
                            164.0
                        };
                        self.search
                            .clone()
                            .cached(
                                StyleRefinement::default()
                                    .w(px(box_w))
                                    .h(px(theme::SEARCH_H)),
                            )
                            .into_any_element()
                    } else {
                        search_icon_button(
                            self.shell.clone(),
                            self.library.clone(),
                            self.search.clone(),
                            search_active,
                        )
                    })
                    .child(settings_button(
                        self.shell.clone(),
                        self.library.clone(),
                        settings_active,
                    ))
                    .child(window_controls::window_controls(window)),
            )
    }
}

/// 三个主导航页签。宽窗口居中、窄窗口并入左组，两处共用同一份定义。
fn nav_tabs(
    width: f32,
    home_active: bool,
    catalog_active: bool,
    library_active: bool,
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
) -> AnyElement {
    let compact = width < COMPACT_NAV_MIN_W;
    div()
        .flex_none()
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        // 收起成左组之后左右都有余量，页签之间可以松一点。
        .gap(px(if compact { 8.0 } else { 12.0 }))
        .child(top_tab(
            "top-tab-home",
            "首页",
            home_active,
            compact,
            NavSection::Home,
            shell,
            library,
        ))
        .child(top_tab(
            "top-tab-catalog",
            "曲库",
            catalog_active,
            compact,
            NavSection::Tracks,
            shell,
            library,
        ))
        .child(top_tab(
            "top-tab-library",
            "音乐库",
            library_active,
            compact,
            NavSection::Library,
            shell,
            library,
        ))
        .into_any_element()
}

fn top_tab(
    id: &'static str,
    label: &'static str,
    active: bool,
    compact: bool,
    target: NavSection,
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
) -> AnyElement {
    let shell = shell.clone();
    let library = library.clone();
    let fg = if active {
        theme::active_row_fg()
    } else {
        theme::text()
    };
    let mut tab = div()
        .id(id)
        .relative()
        .flex_none()
        .px(px(if compact { 10.0 } else { 14.0 }))
        .py(px(6.0))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .font(theme::ui_font())
        .text_size(px(if compact { 15.0 } else { 18.0 }))
        .font_weight(FontWeight::BOLD)
        .text_color(fg)
        .cursor_pointer()
        .role(Role::Tab)
        .aria_selected(active)
        .hover(|style| style.bg(theme::hover()))
        .on_click(move |_, _, cx| {
            let current = shell.read(cx).nav_section();
            let scoped = library.read(cx).scope().is_scoped();
            if current == target && !scoped {
                shell.update(cx, ShellEntity::close_lyrics);
                return;
            }
            crate::shell::go_to(target, &shell, &library, cx);
        })
        .child(label);

    if active && theme::is_industrial() {
        // 下划线也用绝对定位。`border_b_2` 会让页签盒子高 2px，在 `items_center` 里
        // 文字随之上移 1px——切换页签时标题会轻微跳一下。两端内缩避开圆角。
        tab = tab.child(
            div()
                .absolute()
                .left(px(4.))
                .right(px(4.))
                .bottom_0()
                .h(px(2.))
                .bg(theme::accent()),
        );
    }
    tab.into_any_element()
}

fn search_icon_button(
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    search: Entity<SearchBox>,
    active: bool,
) -> AnyElement {
    div()
        .id("top-search-btn")
        .flex_none()
        .size(px(TRIGGER_PX))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .role(Role::Button)
        .aria_label("搜索")
        .text_color(if active {
            theme::active_row_fg()
        } else {
            theme::text_muted()
        })
        .when(active, |button| button.bg(theme::active_row_bg()))
        .when(!active, |button| {
            button.hover(|style| style.bg(theme::elevated()).text_color(theme::text()))
        })
        .on_click(move |_, window, cx| {
            crate::shell::go_to(NavSection::Search, &shell, &library, cx);
            // 窄窗口的输入框在搜索页里，顺手聚焦，点一下图标就能直接打字。
            search.update(cx, |search, cx| search.focus(window, cx));
        })
        .child(icon_inherit(Glyph::Search, 17.))
        .tooltip(crate::common::tooltip::builder("搜索"))
        .into_any_element()
}

/// 拖拽区只登记命中盒，不绑监听器。
/// 双击交由 `DefWindowProc` 执行最大化与还原切换；若自行接管 `zoom_window`，则只最大化而不切换，与系统行为冲突。
fn drag_area() -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .window_control_area(WindowControlArea::Drag)
}

/// 顶栏的导航圆按钮。
/// `on_click` 用 `Option` 而不是 `enabled` 标志。禁用态要真的解绑点击，只改颜色会留下按不动的按钮。
fn nav_button(
    id: &'static str,
    glyph: Glyph,
    label: &'static str,
    on_click: Option<NavClick>,
) -> AnyElement {
    let enabled = on_click.is_some();

    let mut button = div()
        .id(id)
        .relative()
        .flex_none()
        .size(px(TOP_NAV_BTN))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::transparent())
        .text_color(if enabled {
            theme::text()
        } else {
            theme::text_faint()
        })
        .child(crate::common::ornament::cut_br(
            theme::CUT_SM,
            theme::chrome(),
        ))
        .child(icon_inherit(glyph, 18.));

    if let Some(on_click) = on_click {
        button = button
            .cursor_pointer()
            .hover(|style| style.bg(theme::elevated()))
            .on_click(on_click);
    }

    button
        .tooltip(crate::common::tooltip::builder(label))
        .into_any_element()
}

type NavClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

fn settings_button(
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    active: bool,
) -> AnyElement {
    let active_bg = if theme::is_plain() {
        theme::active_row_bg()
    } else {
        theme::accent()
    };
    let active_text = if theme::is_plain() {
        theme::active_row_fg()
    } else {
        theme::text_on_accent()
    };
    div()
        .id("top-settings")
        .relative()
        .flex_none()
        .size(px(TRIGGER_PX))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .role(Role::Button)
        .aria_label("设置")
        .text_color(if active {
            active_text
        } else {
            theme::text_muted()
        })
        .when(active, |button| button.bg(active_bg))
        .child(if active {
            crate::common::ornament::cut_br(theme::CUT_SM, theme::chrome()).into_any_element()
        } else {
            div().into_any_element()
        })
        .when(!active, |button| {
            button.hover(|style| style.bg(theme::elevated()).text_color(theme::text()))
        })
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            toggle_settings(&shell, &library, cx);
        })
        .child(icon_inherit(Glyph::Settings, 18.))
        .tooltip(crate::common::tooltip::builder("设置"))
        .into_any_element()
}

const TOP_NAV_BTN: f32 = 32.0;
/// 设置入口与窗口控件的按钮尺寸。
const TRIGGER_PX: f32 = 32.0;
/// 窗口宽度达到此值才在顶栏直接展示完整搜索框。
/// 顶栏放得下完整搜索框的最小宽度。窄于它时顶栏只留图标，输入框改由搜索页自己画。
pub(crate) const SEARCH_BOX_MIN_W: f32 = 760.0;
/// 窄于它就把导航页签并进左侧、不再居中。再窄下去居中的页签会被两侧控件挤住。
const COMPACT_NAV_MIN_W: f32 = 680.0;
/// 窗口宽度达到此值时左右两侧按等宽对称留白，居中导航落在窗口正中。
const SYMMETRIC_CENTER_MIN_W: f32 = 960.0;
/// 左组的内容宽，两颗导航按钮 + 间距 + 左内边距。
const LEFT_MIN: f32 = 2.0 * TOP_NAV_BTN + theme::GAP_SM + theme::GAP_XL;
/// 窗口控件的内容宽，最小化、最大化、关闭三颗加两道间距。
const WINDOW_CTRLS_W: f32 = 3.0 * TRIGGER_PX + 2.0 * theme::GAP_XS;
/// 右组完整宽度（含搜索框 + 设置 + 窗口控件 + 间距 + 右内边距）。
fn right_min() -> f32 {
    theme::SEARCH_W + TRIGGER_PX + WINDOW_CTRLS_W + 2.0 * theme::GAP_SM + theme::GAP_LG
}

pub(crate) fn side_min() -> f32 {
    right_min().max(LEFT_MIN)
}

#[cfg(test)]
mod tests {
    use super::{
        LEFT_MIN, SYMMETRIC_CENTER_MIN_W, TRIGGER_PX, WINDOW_CTRLS_W, right_min, side_min,
    };
    use crate::theme;

    const CLIENT_MIN: f32 = 560.0;
    const CENTER_TABS_EST_W: f32 = 220.0;

    #[test]
    fn 顶栏在最小窗口也放得下() {
        let compact_right = TRIGGER_PX * 2.0 + WINDOW_CTRLS_W + 2.0 * theme::GAP_SM + theme::GAP_LG;
        assert!(
            LEFT_MIN + CENTER_TABS_EST_W + compact_right <= CLIENT_MIN,
            "最小窗口 {CLIENT_MIN}px 下顶栏三组宽度超出上限"
        );
        assert!(
            2.0 * side_min() + CENTER_TABS_EST_W <= SYMMETRIC_CENTER_MIN_W,
            "对称居中档 {SYMMETRIC_CENTER_MIN_W}px 下留位超出上限"
        );
    }

    #[test]
    fn 留位按的是右组() {
        assert!(
            LEFT_MIN <= right_min(),
            "左组 {LEFT_MIN} 比右组 {} 还宽，等宽就要改按左组留位",
            right_min()
        );
    }
}
