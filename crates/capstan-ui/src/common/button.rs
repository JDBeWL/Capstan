//! 按钮一族，含图标按钮 [`IconButton`]、文字按钮 [`text_button`]、胶囊 chip 与四种规格 [`ButtonKind`]。

use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::theme;

/// 图标按钮。链式配置，最后调 [`render`](IconButton::render)。
pub struct IconButton {
    id: ElementId,
    glyph: Glyph,
    box_size: f32,
    glyph_size: f32,
    color: Rgba,
    hover_color: Rgba,
    base_bg: Rgba,
    hover_fill: Rgba,
    enabled: bool,
    label: Option<&'static str>,
    /// 悬停擦入进度；`None` 表示该按钮不参与动效，即调用方未提供 window。
    hover: Option<(f32, EntityId)>,
    on_click: Option<ClickHandler>,
}

/// 图标按钮的点击回调形状。到处写全 `Box<dyn Fn…>` 已经跨过 clippy 的复杂度上限。
type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

impl IconButton {
    pub fn new(id: impl Into<ElementId>, glyph: Glyph) -> Self {
        Self {
            id: id.into(),
            glyph,
            box_size: 32.0,
            glyph_size: 16.0,
            color: theme::text_muted(),
            hover_color: theme::text(),
            base_bg: theme::transparent(),
            hover_fill: theme::elevated(),
            enabled: true,
            label: None,
            hover: None,
            on_click: None,
        }
    }

    pub fn box_size(mut self, size: f32) -> Self {
        self.box_size = size;
        self
    }

    pub fn glyph_size(mut self, size: f32) -> Self {
        self.glyph_size = size;
        self
    }

    /// 常态颜色。悬停色不在这里配，由 `new` 定成 `text`。
    pub fn color(mut self, color: Rgba) -> Self {
        self.color = color;
        self
    }

    /// 禁用态，降级颜色且不绑事件。
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// 悬停提示。同时写入无障碍名称 `aria_label`，图标按钮除图标外没有其它名字。
    pub fn label(mut self, label: &'static str) -> Self {
        self.label = Some(label);
        self
    }

    /// 采样悬停进度，按主题的 `hover_effect` 擦入或淡入。必须在渲染期调用。
    pub fn hover_progress(mut self, window: &mut Window, cx: &mut App) -> Self {
        self.hover = Some((
            crate::common::hover::progress(self.id.clone(), window, cx),
            window.current_view(),
        ));
        self
    }

    /// 选中态。`默认` 用柔和主题蓝高亮，`Shittim` 与 `Endfield` 用强调色底板。
    pub fn active(mut self, active: bool) -> Self {
        if active {
            if theme::is_plain() {
                self.base_bg = theme::active_row_bg();
                self.hover_fill = theme::active_row_bg();
                self.color = theme::active_row_fg();
                self.hover_color = theme::active_row_fg();
            } else {
                self.base_bg = theme::accent();
                self.hover_fill = theme::accent_hover();
                self.color = theme::text_on_accent();
                self.hover_color = theme::text_on_accent();
            }
        }
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// 返回带 id 的元素，可直接作为下拉菜单的触发器，见 [`crate::common::menu::dropdown`]。
    pub fn render(self) -> Stateful<Div> {
        let IconButton {
            id,
            glyph,
            box_size,
            glyph_size,
            color,
            hover_color,
            base_bg,
            hover_fill,
            enabled,
            label,
            hover,
            on_click,
        } = self;

        let effective_color = if enabled { color } else { theme::text_faint() };
        let hover_id = id.clone();
        let shittim = theme::is_textured();
        let instant = theme::hover_is_instant();

        let mut element = div()
            .id(id)
            .relative()
            .flex_none()
            .size(px(box_size))
            .flex()
            .items_center()
            .justify_center()
            .text_color(effective_color);

        if let Some((progress, _)) = hover
            && !instant
        {
            let radius = if theme::is_industrial() {
                0.0
            } else if shittim {
                theme::radius_controls()
            } else {
                theme::radius_sm()
            };
            element = element.child(crate::common::hover::fill(progress, hover_fill, radius));
        }

        if !theme::is_industrial() {
            element = element.rounded(px(if shittim {
                theme::radius_controls()
            } else {
                theme::radius_sm()
            }));
        }

        element = element.child(icon_inherit(glyph, glyph_size));

        if enabled {
            element = element.cursor_pointer();
            if let Some((_, owner)) = hover
                && !instant
            {
                element = element.on_hover(crate::common::hover::bind(hover_id, owner));
            }
            element = element
                .hover(move |style| {
                    let style = style.text_color(hover_color);
                    if instant { style.bg(hover_fill) } else { style }
                })
                // 按下就下沉一像素。100ms 级的回应，不做过渡。
                .active(|style| style.top(px(1.)).opacity(0.92))
                // 进入 Tab 序列。gpui 不提供默认的 Tab 绑定，需由 `capstan-app::keymap` 自行绑定；
                // 但聚焦后按 Enter 或 Space 触发 `on_click` 属内建行为，无需自行接管。
                .tab_index(TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Button);
            if let Some(handler) = on_click {
                element = element.on_click(handler);
            }
        } else {
            // 禁用态不进 Tab 序列。
            // 光标要显式设成默认箭头；否则沿用指针形状，看起来仍像可点击。
            element = element.cursor_default();
        }

        if base_bg != theme::transparent() {
            element = element.bg(base_bg);
        }

        if let Some(label) = label {
            element = element
                .aria_label(label)
                .tooltip(crate::common::tooltip::builder(label));
        }

        element
    }
}

/// Tab 序列里的位置。所有控件均用 0，即按文档顺序前进。
pub const TAB_STOP: isize = 0;

/// 按钮的几何规格，尺寸与字级只有这一个来源。
/// 横向内边距左右一致，右边多留 `CUT` 给切角是多余的，切角最宽 8px，这里已经留了 16。
pub const BTN_PX: f32 = theme::GAP_LG;
/// 外框高度。三种风格、四种规格共用这一个值。高度一旦由「行高 + 内边距」算出来，
/// 各风格的中文回退字体行高不同，同一排的两个按钮就会一高一矮。
pub const BTN_H: f32 = 36.0;
pub const BTN_FONT: f32 = theme::FONT_BODY;

// 边框算在 `BTN_H` 里面（gpui 的尺寸是 border-box），所以最厚的规格吃掉最多的文字空间。
// 最厚的是 Shittim 的 Secondary，上下 1 + 2 px。这条在编译期校验，防止日后把高度调小。
const _: () = assert!(BTN_H - 3.0 >= BTN_FONT);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ButtonKind {
    /// 实心强调色，一屏最多一个，用作主行动。
    Primary,
    /// 常驻灰底，次要但常驻的操作。
    Secondary,
    /// 透明底，悬停才出现底色。
    Ghost,
    /// 透明底 + 描边，下拉触发器用。
    Outline,
}

impl ButtonKind {
    /// 常态底色、常态文字色、悬停底色与悬停文字色。
    pub(crate) fn colors(self) -> (Rgba, Rgba, Rgba, Rgba) {
        if theme::is_plain() {
            return match self {
                Self::Primary if theme::is_builtin_default() => (
                    theme::control(),
                    theme::text_on_control(),
                    theme::control_hover(),
                    theme::text_on_control_hover(),
                ),
                Self::Primary => (
                    theme::active_row_bg(),
                    theme::active_row_fg(),
                    theme::accent(),
                    theme::text_on_accent(),
                ),
                Self::Secondary => (
                    theme::elevated(),
                    theme::text(),
                    theme::cursor(),
                    theme::text(),
                ),
                Self::Ghost | Self::Outline => (
                    theme::transparent(),
                    theme::text_muted(),
                    theme::hover(),
                    theme::text(),
                ),
            };
        }
        match self {
            Self::Primary => (
                theme::control(),
                theme::text_on_control(),
                theme::control_hover(),
                theme::text_on_control_hover(),
            ),
            Self::Secondary => (
                theme::elevated(),
                theme::text(),
                theme::control_hover(),
                theme::text_on_control_hover(),
            ),
            // Ghost 与 Outline 仅在描边上有别；颜色完全一致。
            Self::Ghost | Self::Outline => (
                theme::transparent(),
                theme::text_muted(),
                theme::elevated(),
                theme::text(),
            ),
        }
    }
}

/// 按钮外壳。直角、右下切角、内边距、字级、悬停反馈；内容用 `.child`、行为用 `.on_click` 补。
/// 切角里不压字，右侧内边距 = 常态内边距 + 切角宽度。
pub fn button_shell(id: impl Into<ElementId>, kind: ButtonKind) -> Stateful<Div> {
    button_shell_with_hover(id, kind, None, theme::bg())
}

/// 与 [`button_shell`] 相同，但切角按 `backdrop` 盖色。
pub fn button_shell_on(
    id: impl Into<ElementId>,
    kind: ButtonKind,
    backdrop: Rgba,
) -> Stateful<Div> {
    button_shell_with_hover(id, kind, None, backdrop)
}

/// 与 [`button_shell`] 相同，但悬停底色按主题的 `hover_effect` 擦入或淡入。
pub fn button_shell_animated(
    id: impl Into<ElementId>,
    kind: ButtonKind,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id = id.into();
    let hover = crate::common::hover::progress(id.clone(), window, cx);
    button_shell_with_hover(id, kind, Some((hover, window.current_view())), theme::bg())
}

fn button_shell_with_hover(
    id: impl Into<ElementId>,
    kind: ButtonKind,
    hover: Option<(f32, EntityId)>,
    backdrop: Rgba,
) -> Stateful<Div> {
    if theme::is_textured() {
        return shittim_button_shell(id, kind, hover);
    }

    let (base_bg, base_color, hover_fill, hover_color) = kind.colors();
    let id = id.into();
    let plain = theme::is_plain();

    let mut shell = div()
        .id(id.clone())
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(theme::GAP_XS))
        .px(px(BTN_PX))
        // 高度直接给 `BTN_H`，gpui 的尺寸是 border-box，描边已经算在里面。
        // 之前按 `BTN_H - 边框厚度` 写，带描边的规格反而比无描边的矮 1–3px。
        .h(px(BTN_H))
        .when(plain, |el| el.rounded(px(theme::radius_sm())))
        .text_size(px(BTN_FONT))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(base_color)
        .bg(base_bg)
        .cursor_pointer()
        .tab_index(TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button);

    shell = match hover {
        Some((progress, owner)) => {
            let radius = if plain { theme::radius_sm() } else { 0.0 };
            shell
                .on_hover(crate::common::hover::bind(id, owner))
                .hover(move |style| style.text_color(hover_color))
                .child(crate::common::hover::fill(progress, hover_fill, radius))
        }
        None => shell.hover(move |style| style.bg(hover_fill).text_color(hover_color)),
    };

    // 切角画在背景之后、内容之前；右侧留白保证内容不进入切角。
    shell = shell.active(|style| style.top(px(1.)).opacity(0.92));
    if base_bg.a > 0.0 {
        shell = shell.child(crate::common::ornament::cut_br(theme::CUT, backdrop));
    }

    if kind == ButtonKind::Outline {
        shell.border_1().border_color(theme::border())
    } else {
        shell
    }
}

fn shittim_button_shell(
    id: impl Into<ElementId>,
    kind: ButtonKind,
    hover: Option<(f32, EntityId)>,
) -> Stateful<Div> {
    let id = id.into();
    let (bg, fg, border, press_edge, hover_fill, hover_text) = match kind {
        ButtonKind::Primary => (
            theme::accent(),
            theme::text_on_accent(),
            theme::transparent(),
            theme::accent_press(),
            theme::accent_hover(),
            theme::text_on_accent(),
        ),
        ButtonKind::Secondary => (
            theme::raised(),
            theme::text(),
            theme::border_strong(),
            theme::border(),
            theme::sunken(),
            theme::text(),
        ),
        ButtonKind::Outline => (
            theme::raised(),
            theme::text(),
            theme::border(),
            theme::border(),
            theme::sunken(),
            theme::text(),
        ),
        ButtonKind::Ghost => (
            theme::transparent(),
            theme::text_muted(),
            theme::transparent(),
            theme::transparent(),
            theme::hover(),
            theme::text(),
        ),
    };

    let mut shell = div()
        .id(id.clone())
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(theme::GAP_XS))
        .px(px(BTN_PX))
        .h(px(BTN_H))
        .rounded(px(theme::radius_controls()))
        .text_size(px(BTN_FONT))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(fg)
        .bg(bg)
        .cursor_pointer()
        .tab_index(TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .active(|style| style.top(px(1.)).opacity(0.94));

    // 底部 2px 压边做微立体。用底边框而不是绝对定位的色条，边框随圆角收口，
    // 不会在圆角外露出细线。Primary 只留底边，Secondary/Outline 再套一圈 1px 描边。
    if kind == ButtonKind::Primary {
        shell = shell.border_b(px(2.0)).border_color(press_edge);
    } else if border != theme::transparent() {
        shell = shell.border_1().border_color(border).border_b(px(2.0));
    } else {
        // Ghost 也保留一圈透明描边。来源标签会在 Ghost 与 Secondary 之间切换，
        // 少了这 1px，选中的瞬间标签会变宽 2px，后面几个跟着整体重排。
        shell = shell.border_1().border_color(theme::transparent());
    }

    if let Some((progress, owner)) = hover
        && !theme::hover_is_instant()
    {
        shell
            .on_hover(crate::common::hover::bind(id, owner))
            .hover(move |style| style.text_color(hover_text))
            .child(crate::common::hover::fill(
                progress,
                hover_fill,
                theme::radius_controls(),
            ))
    } else {
        shell.hover(move |style| style.bg(hover_fill).text_color(hover_text))
    }
}

pub fn chip_colors(active: bool) -> (Rgba, Rgba) {
    if active {
        if theme::is_plain() {
            (theme::active_row_bg(), theme::active_row_fg())
        } else {
            (theme::accent(), theme::text_on_accent())
        }
    } else {
        (theme::elevated(), theme::text_muted())
    }
}

/// 「开关」小块。图标 + 文字，`默认` 为圆角柔和胶囊，`Endfield` 为切角块，`Shittim` 为渐变胶囊。
pub fn toggle_chip(
    id: impl Into<ElementId>,
    glyph: Glyph,
    label: impl Into<SharedString>,
    active: bool,
) -> Stateful<Div> {
    toggle_chip_on(id, glyph, label, active, theme::bg())
}

/// 与 [`toggle_chip`] 相同，但切角按 `backdrop` 盖色，供放在卡片等非页面底色上的 chip 使用。
pub fn toggle_chip_on(
    id: impl Into<ElementId>,
    glyph: Glyph,
    label: impl Into<SharedString>,
    active: bool,
    backdrop: Rgba,
) -> Stateful<Div> {
    if theme::is_textured() {
        return shittim_chip_shell(id, glyph, label, active, theme::accent());
    }

    let label: SharedString = label.into();
    let plain = theme::is_plain();
    let (base_bg, base_color) = chip_colors(active);
    let (hover_fill, hover_ink) = if plain {
        (theme::active_row_bg(), theme::active_row_fg())
    } else {
        (theme::accent(), theme::text_on_accent())
    };

    div()
        .id(id)
        .relative()
        // 可收缩而不是 `flex_none`。详情页头图那一排在 560px 窗口下放不下四个元素，
        // 不伸缩时最右的「更多」会被主区卡片裁掉。文字由下面的 `truncate` 兜住。
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .pl(px(BTN_PX))
        .pr(px(BTN_PX + if plain { 0.0 } else { theme::CUT }))
        // 定高而不是行高 + 纵向内边距，三套风格的中文回退字行高不同，
        // 同一颗胶囊会一高一矮，和旁边的「播放」按钮并排就对不齐。
        .h(px(BTN_H))
        .when(plain, |el| el.rounded(px(theme::radius_sm())))
        .tab_index(TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .aria_selected(active)
        .bg(base_bg)
        .text_color(base_color)
        .cursor_pointer()
        .when(!active, |chip| {
            chip.hover(move |style| style.bg(hover_fill).text_color(hover_ink))
        })
        .active(|style| style.top(px(1.)).opacity(0.92))
        .text_size(px(theme::FONT_CAPTION))
        .font_weight(theme::WEIGHT_BUTTON)
        .child(crate::common::ornament::cut_br(theme::CUT, backdrop))
        // 图标跟随父级 `text_color`，见 [`icon_inherit`]。
        .child(icon_inherit(glyph, 14.))
        .child(div().min_w_0().truncate().child(label))
}

/// 关注与羁绊开关小块。Shittim 下激活态呈现 `MomoTalk` 玫瑰粉羁绊胶囊，Endfield 与常规 chip 一致。
pub fn bond_chip(
    id: impl Into<ElementId>,
    glyph: Glyph,
    label: impl Into<SharedString>,
    active: bool,
) -> Stateful<Div> {
    bond_chip_on(id, glyph, label, active, theme::bg())
}

/// 与 [`bond_chip`] 相同，但切角按 `backdrop` 盖色。
pub fn bond_chip_on(
    id: impl Into<ElementId>,
    glyph: Glyph,
    label: impl Into<SharedString>,
    active: bool,
    backdrop: Rgba,
) -> Stateful<Div> {
    if !theme::is_textured() || !active {
        return toggle_chip_on(id, glyph, label, active, backdrop);
    }
    let rose = if theme::mode().is_dark() {
        0xF2_8B_B2
    } else {
        0xC83864
    };
    shittim_chip_shell(id, glyph, label, true, rgb(rose))
}

fn shittim_chip_shell(
    id: impl Into<ElementId>,
    glyph: Glyph,
    label: impl Into<SharedString>,
    active: bool,
    accent: Rgba,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let bg = if active {
        accent.opacity(if theme::mode().is_dark() { 0.20 } else { 0.12 })
    } else {
        theme::raised()
    };
    let border = if active {
        accent
    } else {
        theme::border_strong()
    };
    let fg = if active { accent } else { theme::text() };
    let hover_fill = if active {
        accent.opacity(0.16)
    } else {
        theme::sunken()
    };

    div()
        .id(id)
        .relative()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .px(px(BTN_PX))
        // 胶囊和文字按钮同高。详情页头图里「关注」与「随机播放」就挨着「播放」按钮，
        // 矮 4px 会在同一行里显出一高一矮。
        .h(px(BTN_H))
        .rounded(px(theme::radius_controls()))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(theme::FONT_CAPTION))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(fg)
        .cursor_pointer()
        .hover(move |style| {
            style
                .bg(hover_fill)
                .text_color(if active { accent } else { theme::text() })
        })
        .active(|style| style.top(px(1.)).opacity(0.94))
        .tab_index(TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .aria_selected(active)
        .child(icon_inherit(glyph, 14.))
        .child(div().min_w_0().truncate().child(label))
}

pub fn text_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    // `IntoElement` 只对具体类型实现，泛型 `impl Into<SharedString>` 要先落成 `SharedString`。
    let label: SharedString = label.into();
    button_shell(id, kind).on_click(on_click).child(label)
}

/// 与 [`text_button`] 相同，但悬停底色从左擦入。
pub fn text_button_animated(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    window: &mut Window,
    cx: &mut App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let label: SharedString = label.into();
    button_shell_animated(id, kind, window, cx)
        .on_click(on_click)
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::ButtonKind;

    #[test]
    fn default_distinguishes_primary_buttons_navigation_and_playback() {
        use crate::theme::{self, Appearance, runtime};
        let _guard = runtime::test_lock();
        let original = theme::mode();
        for mode in [Appearance::Light, Appearance::Dark] {
            runtime::set_builtin(mode);
            let (fill, ink, hover, hover_ink) = ButtonKind::Primary.colors();
            assert_eq!((fill, ink), (theme::control(), theme::text_on_control()));
            assert_eq!(
                (hover, hover_ink),
                (theme::control_hover(), theme::text_on_control_hover())
            );
            assert_ne!(fill, theme::active_row_bg());
            assert_ne!(theme::playing_row_bg(), theme::active_row_bg());
            assert_ne!(theme::playing_row_bg(), theme::panel());
            assert_ne!(theme::playing_row_bg(), theme::cursor());
            let tokens = runtime::active().tokens;
            assert_eq!(theme::progress_fill(), theme::trace());
            for track in [tokens.rule_soft, tokens.chip] {
                assert!(tokens.trace.contrast_on(track) >= 3.0);
            }
        }
        runtime::set_builtin(original);
    }

    #[test]
    fn button_kinds_are_distinct() {
        assert_ne!(ButtonKind::Primary, ButtonKind::Ghost);
        assert_ne!(ButtonKind::Primary, ButtonKind::Secondary);
        assert_ne!(ButtonKind::Secondary, ButtonKind::Ghost);
        assert_ne!(ButtonKind::Outline, ButtonKind::Ghost);
    }

    #[test]
    fn only_buttons_with_an_opaque_fill_get_a_cut_corner() {
        assert_eq!(
            ButtonKind::Ghost.colors().0.a,
            0.0,
            "Ghost 常态底色应当全透明"
        );
        assert_eq!(
            ButtonKind::Outline.colors().0.a,
            0.0,
            "Outline 常态底色应当全透明"
        );
        assert!(
            ButtonKind::Secondary.colors().0.a > 0.0,
            "Secondary 有底色，切角才有意义"
        );
    }
}
