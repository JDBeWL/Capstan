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
    hover: Option<f32>,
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

    /// 采样悬停进度，让悬停底色从左擦入。必须在渲染期调用。
    pub fn hover_progress(mut self, window: &mut Window, cx: &mut App) -> Self {
        self.hover = Some(crate::common::hover::progress(self.id.clone(), window, cx));
        self
    }

    /// 选中态。`默认` 用柔和主题蓝高亮，`Shittim` 与 `Endfield` 用强调色底板。
    pub fn active(mut self, active: bool) -> Self {
        if active {
            if theme::is_default() {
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
        let shittim = theme::is_shittim();
        let has_hover = hover.is_some();

        let mut element = div()
            .id(id)
            .relative()
            .flex_none()
            .size(px(box_size))
            .flex()
            .items_center()
            .justify_center()
            .text_color(effective_color);

        if let Some(progress) = hover {
            if theme::is_endfield() {
                element = element.child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(relative(progress))
                        .bg(hover_fill),
                );
            } else if !shittim {
                // 默认风格保留柔和淡入；蔚蓝档案改由悬停样式瞬时铺底，与按钮外壳一致。
                element = element.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(theme::radius_sm()))
                        .bg(hover_fill)
                        .opacity(progress),
                );
            }
        }

        if !theme::is_endfield() {
            element = element.rounded(px(if shittim {
                theme::radius_controls()
            } else {
                theme::radius_sm()
            }));
        }

        element = element.child(icon_inherit(glyph, glyph_size));

        if enabled {
            element = element.cursor_pointer();
            if has_hover && !shittim {
                element = element.on_hover(crate::common::hover::bind(hover_id));
            }
            element = element
                .hover(move |style| {
                    let style = style.text_color(hover_color);
                    if shittim { style.bg(hover_fill) } else { style }
                })
                // 按下就下沉一像素。100ms 级的回应，不做过渡。
                .active(|style| style.top(px(1.)).opacity(0.92))
                // 进入 Tab 序列。gpui 不提供默认的 Tab 绑定，需由 `capstan-app::keymap` 自行绑定；
                // 但聚焦后按 Enter / Space 触发 `on_click` 属内建行为，无需自行接管。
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
/// 横向内边距左右一致：右边多留 `CUT` 给切角是多余的，切角最宽 8px，这里已经留了 16。
pub const BTN_PX: f32 = theme::GAP_LG;
/// 外框高度。三种风格、四种规格共用这一个值——高度一旦由「行高 + 内边距」算出来，
/// 各风格的中文回退字体行高不同，同一排的两个按钮就会一高一矮。
pub const BTN_H: f32 = 32.0;
pub const BTN_FONT: f32 = theme::FONT_BODY;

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
    /// 上下边框占掉的厚度。gpui 的盒子高度 = 内容 + padding + border，
    /// 外框高度既然定死，这一截就要从内容高度里扣回来，否则描边规格会高出一截。
    /// 两套壳给规格配的边框不同，所以这里跟着风格走。
    pub fn border_v(self) -> f32 {
        if theme::is_shittim() {
            return match self {
                // 底部 2px 压边。
                Self::Primary => 2.0,
                // 1px 描边 + 2px 底边。
                Self::Secondary | Self::Outline => 3.0,
                Self::Ghost => 0.0,
            };
        }
        // 另外两套只有 Outline 带 1px 描边。
        if self == Self::Outline { 2.0 } else { 0.0 }
    }

    /// 常态底色、常态文字色、悬停底色与悬停文字色。
    fn colors(self) -> (Rgba, Rgba, Rgba, Rgba) {
        if theme::is_default() {
            return match self {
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
                theme::text_on_accent(),
            ),
            Self::Secondary => (
                theme::elevated(),
                theme::text(),
                theme::control_hover(),
                theme::text_on_accent(),
            ),
            // Ghost 与 Outline 仅在描边上有别，由 `border_v` 处理；颜色完全一致。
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
    button_shell_with_hover(id, kind, None)
}

/// 与 [`button_shell`] 相同，但悬停底色从左擦入。
pub fn button_shell_animated(
    id: impl Into<ElementId>,
    kind: ButtonKind,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id = id.into();
    let hover = crate::common::hover::progress(id.clone(), window, cx);
    button_shell_with_hover(id, kind, Some(hover))
}

fn button_shell_with_hover(
    id: impl Into<ElementId>,
    kind: ButtonKind,
    hover: Option<f32>,
) -> Stateful<Div> {
    if theme::is_shittim() {
        return shittim_button_shell(id, kind, hover);
    }

    let (base_bg, base_color, hover_fill, hover_color) = kind.colors();
    let id = id.into();
    let plain = theme::is_default();

    let mut shell = div()
        .id(id.clone())
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(theme::GAP_XS))
        .px(px(BTN_PX))
        .h(px(BTN_H - kind.border_v()))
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
        Some(progress) => {
            if plain {
                shell
                    .on_hover(crate::common::hover::bind(id))
                    .hover(move |style| style.text_color(hover_color))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(theme::radius_sm()))
                            .bg(hover_fill)
                            .opacity(progress),
                    )
            } else {
                shell
                    // 黄块从左擦入，盖在常态底色上、切角和文字之下。
                    .on_hover(crate::common::hover::bind(id))
                    .hover(move |style| style.text_color(hover_color))
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(relative(progress))
                            .bg(hover_fill),
                    )
            }
        }
        None => shell.hover(move |style| style.bg(hover_fill).text_color(hover_color)),
    };

    // 切角画在背景之后、内容之前；右侧留白保证内容不进入切角。
    shell = shell
        .active(|style| style.top(px(1.)).opacity(0.92))
        .child(crate::common::ornament::cut_br(theme::CUT, theme::bg()));

    if kind == ButtonKind::Outline {
        shell.border_1().border_color(theme::border())
    } else {
        shell
    }
}

fn shittim_button_shell(
    id: impl Into<ElementId>,
    kind: ButtonKind,
    hover: Option<f32>,
) -> Stateful<Div> {
    // Shittim 用瞬时悬停，不做擦入；进度参数仅为签名对齐保留。
    let _ = hover;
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
        .h(px(BTN_H - kind.border_v()))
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

    // 底部 2px 压边做微立体。用底边框而不是绝对定位的色条：边框随圆角收口，
    // 不会在圆角外露出细线。Primary 只留底边，Secondary/Outline 再套一圈 1px 描边。
    if kind == ButtonKind::Primary {
        shell = shell.border_b(px(2.0)).border_color(press_edge);
    } else if border != theme::transparent() {
        shell = shell.border_1().border_color(border).border_b(px(2.0));
    }

    shell.hover(move |style| style.bg(hover_fill).text_color(hover_text))
}

pub fn chip_colors(active: bool) -> (Rgba, Rgba) {
    if active {
        if theme::is_default() {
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
    if theme::is_shittim() {
        return shittim_chip_shell(id, glyph, label, active, theme::accent());
    }

    let label: SharedString = label.into();
    let plain = theme::is_default();
    let (base_bg, base_color) = chip_colors(active);
    let (hover_fill, hover_ink) = if plain {
        (theme::active_row_bg(), theme::active_row_fg())
    } else {
        (theme::accent(), theme::text_on_accent())
    };

    div()
        .id(id)
        .relative()
        // 可收缩而不是 `flex_none`。详情页头图那一排在 560px 窗口下放不下四件东西，
        // 不伸缩时最右的「更多」会被主区卡片裁掉。文字由下面的 `truncate` 兜住。
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .pl(px(theme::GAP_MD))
        .pr(px(theme::GAP_MD + if plain { 0.0 } else { theme::CUT }))
        .py(px(if plain { 8. } else { 6. }))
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
        .child(crate::common::ornament::cut_br(theme::CUT, theme::bg()))
        // 图标跟随父级 `text_color`，见 [`icon_inherit`]。
        .child(icon_inherit(glyph, 14.))
        .child(div().min_w_0().truncate().child(label))
}

/// 关注/羁绊开关小块。Shittim 下激活态呈现 `MomoTalk` 玫瑰粉羁绊胶囊，Endfield 与常规 chip 一致。
pub fn bond_chip(
    id: impl Into<ElementId>,
    glyph: Glyph,
    label: impl Into<SharedString>,
    active: bool,
) -> Stateful<Div> {
    if !theme::is_shittim() || !active {
        return toggle_chip(id, glyph, label, active);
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
        .px(px(theme::GAP_MD))
        .h(px(32.))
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
    fn button_kinds_are_distinct() {
        assert_ne!(ButtonKind::Primary, ButtonKind::Ghost);
        assert_ne!(ButtonKind::Primary, ButtonKind::Secondary);
        assert_ne!(ButtonKind::Secondary, ButtonKind::Ghost);
        assert_ne!(ButtonKind::Outline, ButtonKind::Ghost);
    }

    /// 外框高度现在由 `BTN_H` 一处定死，规格只负责把边框厚度还回去。
    /// 边框厚到吃掉整个外框就会把文字压没，这条把上界钉住。
    #[test]
    fn every_kind_leaves_room_for_the_label() {
        for kind in [
            ButtonKind::Primary,
            ButtonKind::Secondary,
            ButtonKind::Ghost,
            ButtonKind::Outline,
        ] {
            let border = kind.border_v();
            assert!(border >= 0.0, "{kind:?} 的边框厚度不能是负数");
            assert!(
                super::BTN_H - border >= super::BTN_FONT,
                "{kind:?} 的外框容不下一行字"
            );
        }
    }
}
