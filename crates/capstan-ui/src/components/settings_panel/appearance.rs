use super::*;

pub(super) const CONTENT_MAX_W: f32 = 860.0;
/// 版本号相对「关闭」按钮的基线下沉量。
/// 前者是 12px 的字段字，后者是 14px 的半粗正文，两者都按盒子中心对齐；但中文的字面
/// 压在基线之下（约 2px），数字正好坐在基线上，看上去就是「关闭」往下掉了半格。
/// 把版本号压下去 1px 之后，两处的字面视觉中心才对得上。
pub(super) const VERSION_DROP: f32 = 1.0;
/// 一栏宽过这个数才把快捷键表分成三栏并排。
pub(crate) const WIDE_MIN: f32 = 700.0;

/// 一节设置。小字眉标 + 中文标题，下面直接接行。不铺底色、不加边框、不画页签。
/// 分区只交给行间的 1px 细线，页面上没有第二层容器。
pub(super) fn section(english: &str, title: &str) -> Div {
    div().w_full().flex().flex_col().child(
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .pb(px(theme::GAP_MD))
            .child(crate::common::section::eyebrow(english))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::FONT_SUBTITLE))
                    .font_weight(theme::WEIGHT_SUBTITLE)
                    .text_color(theme::text())
                    .child(title.to_owned()),
            ),
    )
}

/// 细线列表的一行，上下留白 + 一条下细线。行是高是矮由内容决定。
pub(super) fn row() -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::GAP_LG))
        .py(px(theme::GAP_MD))
        .border_b_1()
        .border_color(theme::border())
}

/// 不是「标签 + 控件」而是一整块内容（音乐文件夹、统计、独占格式）的行。
pub(super) fn block_row(body: impl IntoElement) -> Div {
    row().child(div().w_full().min_w_0().flex().flex_col().child(body))
}

/// 页头。左上角不再有浮动返回钮，眉标直接从左边距起排；版本号旁挂一个轻量关闭入口。
pub(super) fn header(panel: &Entity<SettingsPanel>) -> impl IntoElement {
    let nav_panel = panel.clone();
    let close = button_shell("settings-close", ButtonKind::Ghost)
        // 按钮壳现在三套风格同一套几何，这里不再需要单独钉尺寸。
        .on_click(move |_, _, cx| {
            // 导航与回退由根视图统一处理；面板只发出关闭意图。
            nav_panel.update(cx, |_, cx| cx.emit(SettingsPanelEvent::Close));
        })
        .child("关闭");

    div()
        .flex_none()
        .w_full()
        .max_w(px(CONTENT_MAX_W))
        .mx_auto()
        .flex()
        .flex_col()
        .pt(px(theme::GAP_XL))
        .pb(px(theme::GAP_LG))
        .px(px(theme::PAGE_PAD))
        .child(div().h(px(theme::GAP_LG)).flex().items_center().child(
            crate::common::section::eyebrow(if theme::is_shittim() {
                "Schale / Config"
            } else {
                "Config / 设置"
            }),
        ))
        .child(
            div()
                .w_full()
                .flex()
                .items_end()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(crate::common::section::page_title("设置"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_MD))
                        .child(
                            crate::common::section::field(concat!("v", env!("CARGO_PKG_VERSION")))
                                // 只动位置，不跟着按钮一起改字号：版本号仍是页头里最轻的一档。
                                .relative()
                                .top(px(VERSION_DROP)),
                        )
                        .child(close),
                ),
        )
}

/// 快捷键表里每组的小标题。用 `text_muted` 而非 `text_faint`；它是一组行的抬头，
/// 比行文字更淡会失去层次。
pub(super) fn sub_title(text: &str) -> impl IntoElement {
    div()
        .font(theme::label_font())
        .text_size(px(theme::FONT_CAPTION))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(theme::text_muted())
        .child(text.to_owned())
}

/// 一行设置。左边名字，右边一组互斥选项。同一行里解决，不占两行高度。
/// `on_pick` 收到选项下标，由调用方映射成枚举。回调签名压成 `Picker`，
/// 到处写全 `Rc<dyn Fn…>` 已跨过 clippy 的类型复杂度上限。
pub(super) type Picker = Rc<dyn Fn(usize, &mut App)>;

pub(super) fn choice_row(
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
    glyph: Glyph,
    title: &str,
    options: &[(&str, bool)],
    on_pick: &Picker,
) -> impl IntoElement {
    row()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .child(icon(glyph, 15., theme::text_muted()))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text())
                        .child(title.to_owned()),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .child(segmented(window, cx, title, options, on_pick)),
        )
}

pub(super) fn provider_chip_colors(active: bool, shittim: bool) -> (Rgba, Rgba, Rgba) {
    if active {
        if shittim {
            (theme::raised(), theme::accent(), theme::border())
        } else {
            (theme::control(), theme::text_on_control(), theme::border())
        }
    } else {
        (theme::raised(), theme::text_muted(), theme::border())
    }
}

pub(super) fn provider_display_order(selected: &[LyricProvider]) -> Vec<LyricProvider> {
    selected
        .iter()
        .copied()
        .chain(
            LyricProvider::all()
                .into_iter()
                .filter(|provider| !selected.contains(provider)),
        )
        .collect()
}

/// 来源选择与优先级同处一行。勾选和上下移动都直接落盘，最后一项移除会自动关闭自动获取。
pub(super) fn lyrics_providers_row(
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
    settings: &Entity<SettingsEntity>,
    selected: &[LyricProvider],
) -> impl IntoElement {
    let mut controls = div()
        .flex_none()
        .flex()
        .flex_wrap()
        .justify_end()
        .gap(px(theme::GAP_SM));
    for provider in provider_display_order(selected) {
        let active = selected.contains(&provider);
        let (background, foreground, border) = provider_chip_colors(active, theme::is_shittim());
        let for_toggle = settings.clone();
        let chip = div()
            .id(SharedString::from(format!("lyrics-provider-{provider:?}")))
            .relative()
            .h(px(30.))
            .px(px(theme::GAP_MD))
            .flex()
            .items_center()
            .gap(px(4.))
            .rounded(px(theme::radius_controls()))
            .border_1()
            .border_color(border)
            .bg(background)
            .text_color(foreground)
            .text_size(px(theme::FONT_CAPTION))
            .cursor_pointer()
            .tab_index(TAB_STOP)
            .focus_visible(theme::focus_ring)
            .role(Role::Button)
            .aria_selected(active)
            .tooltip(crate::common::tooltip::builder(format!(
                "{}歌词来源",
                if active { "取消" } else { "选择" }
            )))
            .when(active, |el| el.child(crate::common::mark::edge(6., 7.)))
            .child(provider.label())
            .on_click(move |_, _, cx| {
                for_toggle.update(cx, |this, cx| this.toggle_lyric_provider(provider, cx));
            });
        let mut group = div().flex().items_center().gap(px(1.)).child(chip);
        if active {
            group = group
                .child(
                    crate::common::button::IconButton::new(
                        ("lyrics-provider-up", provider as usize),
                        Glyph::ChevronRight,
                    )
                    .box_size(20.)
                    .glyph_size(12.)
                    .label("提高来源优先级")
                    .enabled(selected.first() != Some(&provider))
                    .on_click({
                        let settings = settings.clone();
                        move |_, _, cx| {
                            cx.stop_propagation();
                            settings.update(cx, |this, cx| {
                                this.move_lyric_provider(provider, true, cx);
                            });
                        }
                    })
                    .hover_progress(window, cx)
                    .render(),
                )
                .child(
                    crate::common::button::IconButton::new(
                        ("lyrics-provider-down", provider as usize),
                        Glyph::ChevronDown,
                    )
                    .box_size(20.)
                    .glyph_size(12.)
                    .label("降低来源优先级")
                    .enabled(selected.last() != Some(&provider))
                    .on_click({
                        let settings = settings.clone();
                        move |_, _, cx| {
                            cx.stop_propagation();
                            settings.update(cx, |this, cx| {
                                this.move_lyric_provider(provider, false, cx);
                            });
                        }
                    })
                    .hover_progress(window, cx)
                    .render(),
                );
        }
        controls = controls.child(group);
    }
    row()
        .flex_wrap()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .child(icon(Glyph::Music, 15., theme::text_muted()))
                .child(
                    div()
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text())
                        .child("歌词来源"),
                ),
        )
        .child(controls)
        .children(selected.is_empty().then(|| {
            div()
                .w_full()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("请选择至少一个来源")
        }))
}

/// 无障碍状态由 `aria_selected` 与提示里的「（已选中）」表达。
/// 当前段用一块墨底在等宽分段之间滑动，文字层再盖在上面。
pub(super) fn segmented(
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
    title: &str,
    options: &[(&str, bool)],
    on_pick: &Picker,
) -> Div {
    let gap = 2.0;
    let pad = 3.0;
    let active = options.iter().position(|(_, on)| *on).unwrap_or(0);
    // 中文字宽约等于字号；按最长一项定等宽，选项少时也不会忽宽忽窄。
    let max_chars = options
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or(1);
    let seg_w = max_chars as f32 * theme::FONT_CAPTION + 2.0 * theme::GAP_MD;
    let slide = anim::segment_slide(
        SharedString::from(format!("settings-seg-{title}")),
        active,
        window,
        cx,
    );

    let shittim = theme::is_shittim();
    let radius = theme::radius_controls();
    let inner_radius = (radius - 2.0).max(0.0);

    let mut track = div()
        .relative()
        .flex()
        .gap(px(gap))
        .p(px(pad))
        .h(px(32.))
        .rounded(px(radius))
        .bg(theme::sunken())
        .border_1()
        .border_color(theme::border())
        .child(
            div()
                .absolute()
                .top(px(pad))
                .bottom(px(pad))
                .left(px(pad + slide * (seg_w + gap)))
                .w(px(seg_w))
                .rounded(px(inner_radius))
                .when(shittim, |el| {
                    el.bg(theme::raised()).shadow(vec![BoxShadow {
                        color: rgba(0x0000_0022).into(),
                        offset: point(px(0.0), px(1.0)),
                        blur_radius: px(3.0),
                        spread_radius: px(0.0),
                        inset: false,
                    }])
                })
                .when(!shittim, |el| el.bg(theme::control())),
        );

    let active_fg = if shittim {
        theme::accent()
    } else {
        theme::text_on_control()
    };

    for (index, (label, active)) in options.iter().enumerate() {
        let label = (*label).to_owned();
        let active = *active;
        // 字色跟着滑块走。滑到哪一段，哪一段反白；只按逻辑选中切换会有一半时间字压白底。
        let under = (slide - index as f32).abs() < 0.5;
        let on_pick = Rc::clone(on_pick);
        let a11y = format!("{title}：{label}{}", if active { "（已选中）" } else { "" });

        track = track.child(
            div()
                .id(SharedString::from(format!("choice-{title}-{index}")))
                .w(px(seg_w))
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .tab_index(TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Button)
                .aria_selected(active)
                .text_size(px(theme::FONT_CAPTION))
                .font_weight(if active && shittim {
                    theme::WEIGHT_TITLE
                } else {
                    theme::WEIGHT_BUTTON
                })
                .text_color(if under {
                    active_fg
                } else {
                    theme::text_muted()
                })
                .cursor_pointer()
                // 悬停只改字色，再铺一层底色会盖住滑过来的墨块。
                .when(!under, |seg| {
                    seg.hover(|style| style.text_color(theme::text()))
                })
                .on_click(cx.listener(move |_, _, _, cx| on_pick(index, cx)))
                .tooltip(crate::common::tooltip::builder(a11y))
                .child(label),
        );
    }

    track
}

/// 蔚蓝档案风格下的 11 所学院配色选择器。按窗口宽度在两行与三行间折行。
pub(super) fn school_picker(
    current: theme::ShittimSchool,
    appearance: theme::Appearance,
    wide: bool,
    settings: &Entity<SettingsEntity>,
    cx: &App,
) -> Div {
    let _ = cx;
    let cols = if wide { 6 } else { 4 };
    let mut grid = div().w_full().flex().flex_col().gap(px(theme::GAP_SM));

    for chunk in theme::ShittimSchool::ALL.chunks(cols) {
        let mut row = div().w_full().flex().gap(px(theme::GAP_SM));
        for &school in chunk {
            let active = school == current;
            let tokens = school.tokens();
            let raw_hex = if appearance.is_dark() {
                tokens.plana_primary
            } else {
                tokens.primary
            };
            let accent = rgb(raw_hex);
            let soft = accent.opacity(if appearance.is_dark() { 0.20 } else { 0.12 });
            let tip = format!(
                "{} · {} / {}",
                school.label_zh(),
                school.label_en(),
                school.label_ja()
            );
            let settings = settings.clone();
            row = row.child(
                div()
                    .id(("school-pick", usize::from(school.as_u8())))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h(px(34.))
                    .px(px(theme::GAP_MD))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(theme::radius_controls()))
                    .border_1()
                    .border_color(if active { accent } else { theme::border() })
                    .bg(if active { soft } else { theme::raised() })
                    .cursor_pointer()
                    .tab_index(TAB_STOP)
                    .focus_visible(theme::focus_ring)
                    .role(Role::Button)
                    .aria_selected(active)
                    // 悬停时把边框点亮成该学院自己的颜色，底色极轻地染一点。
                    .hover(move |style| {
                        style.border_1().border_color(accent).bg(if active {
                            soft
                        } else {
                            accent.opacity(0.06)
                        })
                    })
                    .tooltip(crate::common::tooltip::builder(tip))
                    .on_click(move |_, _, cx| {
                        settings.update(cx, |this, cx| this.set_shittim_school(school, cx));
                    })
                    // 左侧色点 + 极淡同色光晕。
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .size(px(14.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .absolute()
                                    .size(px(14.))
                                    .rounded_full()
                                    .bg(accent.opacity(0.18)),
                            )
                            .child(div().size(px(10.)).rounded_full().bg(accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::FONT_CAPTION))
                            .font_weight(if active {
                                theme::WEIGHT_TITLE
                            } else {
                                theme::WEIGHT_TRACK
                            })
                            .text_color(if active { accent } else { theme::text() })
                            .child(school.label_zh()),
                    )
                    .when(active, |el| el.child(crate::common::mark::edge(5., 9.))),
            );
        }
        // 末行不足一整行时补空白占位，保证所有学院胶囊等宽对齐。
        for _ in chunk.len()..cols {
            row = row.child(div().flex_1().min_w_0());
        }
        grid = grid.child(row);
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_MD))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(sub_title("学院配色"))
                .child(crate::common::section::field(format!(
                    "{} · {}",
                    current.label_en(),
                    current.label_ja()
                ))),
        )
        .child(grid)
}

/// 一行「名字 + 值」的只读信息（快捷键表、独占格式那类短值）。
/// 名字占剩余宽度，放不下就折行；值固定不收缩、靠右。反过来会让长名字把按键挤成省略号；
/// 字号用 `FONT_CAPTION` 而非 `FONT_MICRO`，10px 中文在浅色底上难以辨认。
pub(super) fn info_row(label: &str, value: impl Into<String>) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(theme::GAP_MD))
        .text_size(px(theme::FONT_CAPTION))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(theme::text_muted())
                .child(label.to_owned()),
        )
        .child(
            div()
                .flex_none()
                .text_color(theme::text())
                .text_right()
                .child(value.into()),
        )
}
