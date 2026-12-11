//! 返回与前进的落点管理与主区左上角的浮动返回按钮。
//! [`header_back_inset`] 由 [`back_btn`] 算出，各页头都靠它让位。

use crate::entities::{LibraryEntity, Scope};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity, drops_query_on};
use crate::theme;

use super::RootView;

impl RootView {
    /// 进入详情的入口有多个，落点由列表统一 emit；各入口各记一遍会漏。
    pub(super) fn record_return_point(&mut self, cx: &mut Context<Self>) {
        let from = self.shell.read(cx).nav_section();
        self.shell
            .update(cx, |shell, cx| shell.push_history(from, Scope::All, cx));
    }

    /// 切到搜索页，并把来源记进历史，顶栏 ← 才能退回来处。已经在搜索页时不处理。
    /// 作用域保持不变。搜索在当前这一屏内筛选，回车只是把结果画出来。
    pub(super) fn enter_search_page(&mut self, cx: &mut Context<Self>) {
        if self.shell.read(cx).nav_section() == NavSection::Search {
            return;
        }
        // 记录离开前的区段与作用域。先记再切，切换后 `scope()` 可能已被清空。
        let here = (
            self.shell.read(cx).nav_section(),
            self.library.read(cx).scope().clone(),
        );
        self.shell.update(cx, |shell, cx| {
            shell.push_history(here.0, here.1, cx);
            shell.set_nav(NavSection::Search, cx);
        });
    }

    /// 返回 `false` 表示历史栈为空、什么都没做，调用方据此试下一优先级。
    fn go_back(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.shell.read(cx).can_go_back() {
            return false;
        }
        navigate(&self.shell, &self.library, NavDirection::Back, cx);
        true
    }

    // 前进没有对称的方法。鼠标回调只拿得到 &mut App，只能走自由函数 `nav_click`。

    /// Esc 一次只退一步，优先级依次为音源浮层、歌词选择器、过渡编辑器、歌词遮罩、返回、收起右面板、清空搜索词。
    pub(super) fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell.read(cx).source_switcher_open() {
            self.shell.update(cx, ShellEntity::close_source_switcher);
            return;
        }
        if self.lyric_picker.read(cx).is_open() {
            if !self.lyrics_entity.read(cx).is_applying() {
                self.lyric_picker
                    .update(cx, crate::components::LyricPicker::close);
            }
            return;
        }
        if self.mix_editor.read(cx).is_open() {
            self.mix_editor
                .update(cx, crate::components::MixEditor::close);
            return;
        }
        // 遮罩在最上层，必须先关，否则这次 Esc 会去退导航。
        if self.shell.read(cx).shows_lyrics() {
            self.close_lyrics(cx);
            return;
        }

        // 判据是历史栈而不是 `is_scoped()`。栈空且收窄只可能是点侧栏「曲目」进来的，确实没有上一步。
        if self.go_back(cx) {
            return;
        }

        let panel_open = self.shell.read(cx).right_panel().is_some();
        if panel_open {
            if let Some(tab) = self.shell.read(cx).right_panel() {
                self.shell
                    .update(cx, |shell, cx| shell.toggle_panel(tab, cx));
            }
            return;
        }

        // 走搜索框而不是直接清曲库，否则框里留着旧文字。
        // 判据用 `has_query()`；`is_filtering()` 在「只进了专辑没搜索」时也是 true，那一步会静默无效。
        if self.library.read(cx).has_query() {
            self.search
                .update(cx, |search, cx| search.clear(window, cx));
            return;
        }

        // 查询词清空后再按一次才离开搜索页。落点固定为曲目列表，返回上一页会触及被搜索改动过的网格状态。
        if self.shell.read(cx).nav_section() == NavSection::Search {
            self.shell.update(cx, |shell, cx| {
                shell.clear_history();
                shell.set_nav(NavSection::Tracks, cx);
            });
        }
    }
}

/// 悬停提示说退到哪去。取历史栈顶，不是当前位置。
pub(super) fn back_tooltip(spot: Option<(NavSection, Option<String>)>) -> String {
    match spot {
        Some((NavSection::Settings, Some(_))) => "返回插件设置".to_owned(),
        Some((_, Some(label))) => format!("返回「{label}」"),
        Some((NavSection::Albums, None)) => "返回专辑".to_owned(),
        Some((NavSection::Artists, None)) => "返回艺术家".to_owned(),
        Some((NavSection::Library, None)) => "返回音乐库".to_owned(),
        Some((NavSection::Home, None)) => "返回首页".to_owned(),
        Some((NavSection::Search, None)) => "返回搜索".to_owned(),
        Some((NavSection::Settings, None)) => "返回设置".to_owned(),
        Some((NavSection::PluginPage, None)) => "返回来源页面".to_owned(),
        Some((NavSection::PluginDetail, None)) => "返回合集详情".to_owned(),
        // 曲目列表，或栈空（此时按钮不画，走不到这一支）
        _ => "返回曲目列表".to_owned(),
    }
}

/// 根据导航历史栈顶计算返回按钮的悬停提示文案。
pub fn back_hint_for(shell: &ShellEntity, library: &LibraryEntity) -> SharedString {
    SharedString::from(back_tooltip(shell.peek_history().map(|spot| {
        let label = match spot.section {
            NavSection::PluginDetail => spot.plugin_detail.as_ref().map(|d| d.title.clone()),
            NavSection::PluginPage => spot.plugin_page.as_ref().map(|p| p.title.clone()),
            NavSection::Settings => spot.settings_plugin_target.clone(),
            _ => library.label_for(&spot.scope),
        };
        (spot.section, label)
    })))
}

/// 详情页头左上角内联返回按钮，与封面左缘、分类眉标对齐在同一行内。
/// `hint` 只进悬停提示与无障碍名称，不画在按钮上。
pub fn inline_back_button(
    hint: SharedString,
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let on_click = nav_click(shell, library, NavDirection::Back);
    let id = ElementId::from(FLOATING_BACK_ID);

    // 终末地保留工业风切角方块与黄块擦入。
    if theme::is_industrial() {
        let hover = crate::common::hover::progress(id.clone(), window, cx);
        // 黄底擦入到一半时图标跨在黑与黄之间，颜色必须跟随进度，避免短暂失去可读性。
        let glyph_color = theme::text_on_control().blend(theme::text_on_accent().opacity(hover));
        return div()
            .id(id.clone())
            .relative()
            .flex_none()
            .size(px(back_btn()))
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::control())
            .cursor_pointer()
            .on_hover(crate::common::hover::bind(id, window.current_view()))
            .on_click(on_click)
            .child(crate::common::hover::fill(hover, theme::accent(), 0.0))
            .child(crate::common::ornament::cut_br(theme::CUT_SM, theme::bg()))
            .child(
                div()
                    .relative()
                    .text_color(glyph_color)
                    .child(icon_inherit(Glyph::ArrowLeft, 20.)),
            )
            .tooltip(crate::common::tooltip::builder(hint))
            .into_any_element();
    }

    // 默认与蔚蓝档案风格下为轻量圆角返回钮，悬停柔和提亮，不做擦入。
    div()
        .id(id)
        .relative()
        .flex_none()
        .size(px(back_btn()))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(theme::radius_controls()))
        .bg(theme::raised())
        .border_1()
        .border_color(theme::border())
        .text_color(theme::text_muted())
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(theme::hover())
                .text_color(theme::text())
                .border_color(theme::border_strong())
        })
        .active(|style| style.top(px(1.0)).opacity(0.92))
        .on_click(on_click)
        .child(icon_inherit(Glyph::ArrowLeft, 16.))
        .tooltip(crate::common::tooltip::builder(hint))
        .into_any_element()
}

/// 后退与前进只差「从哪条栈取落点」。
#[derive(Clone, Copy)]
pub enum NavDirection {
    Back,
    Forward,
}

/// 后退与前进的实际执行。弹出落点后先 `restore_scope` 再 `restore_spot`，反过来会渲染一帧错配的组合。
pub fn navigate(
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
    direction: NavDirection,
    cx: &mut App,
) {
    let here = {
        let scope = library.read(cx).scope().clone();
        shell.read(cx).capture_spot(scope)
    };

    let popped = shell.update(cx, |shell, _| match direction {
        NavDirection::Back => shell.pop_history(here),
        NavDirection::Forward => shell.pop_forward(here),
    });

    let Some(spot) = popped else {
        return;
    };
    let section = spot.section;
    let scope = spot.scope.clone();
    library.update(cx, |library, cx| {
        // 与 `go_to` 同一条规则，搜索词只属于搜索页，退到别处不得再用它过滤落点。
        // 少了这一步，从搜索页按下 ← 会回到一个仍被上次搜索过滤的列表，像没退出去。
        if drops_query_on(section) && library.has_query() {
            library.clear_query(cx);
        }
        library.restore_scope(scope, cx);
    });
    shell.update(cx, |shell, cx| {
        shell.restore_spot(spot);
        cx.notify();
    });
}

/// 从设置内的单插件详情页返回设置总览。上一落点本身就是设置总览时直接出栈，
/// 保证前进栈可回到该插件且关闭设置时不会再拐回详情页。
pub fn leave_plugin_settings(
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
    cx: &mut App,
) {
    let prev_is_overview = shell.read(cx).peek_history().is_some_and(|spot| {
        spot.section == NavSection::Settings && spot.settings_plugin_target.is_none()
    });
    if prev_is_overview {
        navigate(shell, library, NavDirection::Back, cx);
    } else {
        shell.update(cx, |shell, cx| {
            shell.set_settings_plugin_target(None, cx);
        });
    }
}

/// 关闭设置总览并回到最近的非设置落点；历史里没有非设置落点时退回曲目列表。
pub fn close_settings(shell: &Entity<ShellEntity>, library: &Entity<LibraryEntity>, cx: &mut App) {
    let here = {
        let scope = library.read(cx).scope().clone();
        shell.read(cx).capture_spot(scope)
    };
    let popped = shell.update(cx, |shell, _| shell.pop_history_outside_settings(here));
    let Some(spot) = popped else {
        shell.update(cx, |shell, cx| shell.set_nav(NavSection::Tracks, cx));
        return;
    };
    let section = spot.section;
    let scope = spot.scope.clone();
    library.update(cx, |library, cx| {
        if drops_query_on(section) && library.has_query() {
            library.clear_query(cx);
        }
        library.restore_scope(scope, cx);
    });
    shell.update(cx, |shell, cx| {
        shell.restore_spot(spot);
        cx.notify();
    });
}

/// 设置页开关。停留在插件设置子页时先回到设置总览，停留在总览时退出设置；
/// 从其他页面进入前压入当前作用域落点。
pub fn toggle_settings(shell: &Entity<ShellEntity>, library: &Entity<LibraryEntity>, cx: &mut App) {
    if shell.read(cx).nav_section() == NavSection::Settings {
        if shell.read(cx).settings_plugin_target().is_some() {
            leave_plugin_settings(shell, library, cx);
        } else {
            close_settings(shell, library, cx);
        }
        return;
    }
    let spot = (
        shell.read(cx).nav_section(),
        library.read(cx).scope().clone(),
    );
    shell.update(cx, |shell, cx| {
        shell.push_history(spot.0, spot.1, cx);
        shell.open_settings_overview(cx);
    });
}

/// 「点击即导航」的回调，浮动返回按钮与顶栏的前进、后退按钮共用。
pub fn nav_click(
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    direction: NavDirection,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
        navigate(&shell, &library, direction, cx);
    }
}

/// 浮动返回按钮的直径。默认与蔚蓝档案是 32px 轻量圆钮，终末地保留 40px 工业方块。
pub fn back_btn() -> f32 {
    if theme::is_industrial() { 40.0 } else { 32.0 }
}

/// 按钮离主区卡片顶端的距离，与页头标题行同高。
pub const BACK_INSET_TOP: f32 = theme::GAP_MD;
/// 页头为了让开返回按钮额外增加的左内边距。
pub fn header_back_inset() -> f32 {
    back_btn() + theme::GAP_LG
}

const FLOATING_BACK_ID: &str = "floating-back";

#[cfg(test)]
mod tests {
    // 不写 `use super::*`。glob 会带进 platform 里的 gpui `test` 过程宏，遮蔽内置 `#[test]`。
    use super::back_tooltip;
    use crate::shell::NavSection;

    #[test]
    fn back_tooltip_names_the_destination_not_the_current_place() {
        assert_eq!(back_tooltip(Some((NavSection::Albums, None))), "返回专辑");

        assert_eq!(
            back_tooltip(Some((NavSection::Tracks, Some("城市漫游".to_owned())))),
            "返回「城市漫游」"
        );

        assert_eq!(
            back_tooltip(Some((
                NavSection::Settings,
                Some("community.netease".to_owned())
            ))),
            "返回插件设置"
        );
        for spot in [
            None,
            Some((NavSection::Home, None)),
            Some((NavSection::Tracks, None)),
            Some((NavSection::Albums, None)),
            Some((NavSection::Artists, None)),
            Some((NavSection::Library, None)),
            Some((NavSection::Search, None)),
            Some((NavSection::Settings, None)),
        ] {
            assert!(
                !back_tooltip(spot.clone()).trim().is_empty(),
                "落点 {spot:?} 的返回提示是空的"
            );
        }
    }
}
