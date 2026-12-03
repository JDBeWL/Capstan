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
            crate::common::section::eyebrow(if theme::is_textured() {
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
        let (background, foreground, border) = provider_chip_colors(active, theme::is_textured());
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

    let shittim = theme::is_textured();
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

fn rgba8_to_gpui(c: capstan_theme::Rgba8) -> Rgba {
    rgba(
        (u32::from(c.r) << 24)
            | (u32::from(c.g) << 16)
            | (u32::from(c.b) << 8)
            | u32::from(c.a),
    )
}

fn to_pkg_appearance(appearance: theme::Appearance) -> capstan_theme::Appearance {
    if appearance.is_dark() {
        capstan_theme::Appearance::Dark
    } else {
        capstan_theme::Appearance::Light
    }
}

/// 打开主题包所在目录。
pub(super) fn open_theme_dir(path: &std::path::Path) {
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

/// 外观页的主题选择网格：内置 Default + 已安装主题包。
/// 标题右侧提供 `[ + 安装主题 ]` 入口；卡片上半区用主题 Token 画微型骨架预览。
pub(super) fn installed_theme_grid(
    catalog: &theme::catalog::ThemeCatalog,
    active_id: &str,
    active_variant: Option<&str>,
    effective_appearance: theme::Appearance,
    wide: bool,
    status: Option<&str>,
    settings: &Entity<SettingsEntity>,
    panel: &Entity<SettingsPanel>,
) -> Div {
    struct CardSpec {
        id: String,
        name: String,
        meta: String,
        builtin: bool,
        active: bool,
        removable: bool,
        root: Option<PathBuf>,
        tokens: capstan_theme::ThemeTokens,
        geometry: capstan_theme::Geometry,
    }

    let header_panel = panel.clone();
    let add_btn = button_shell("theme-open-install", ButtonKind::Ghost)
        .on_click(move |_, window, cx| {
            open_install_theme_dialog(&header_panel, window, cx);
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(icon(Glyph::Plus, 13., theme::text_muted()))
                .child("安装主题"),
        );

    let header = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::GAP_MD))
        .child(sub_title("界面风格"))
        .child(add_btn);

    let pkg_mode = to_pkg_appearance(effective_appearance);
    let mut cards = Vec::with_capacity(1 + catalog.themes().len());
    cards.push(CardSpec {
        id: theme::runtime::BUILTIN_ID.to_owned(),
        name: "默认".to_owned(),
        meta: "内置".to_owned(),
        builtin: true,
        active: active_id == theme::runtime::BUILTIN_ID,
        removable: false,
        root: None,
        tokens: capstan_theme::ThemeTokens::builtin(pkg_mode),
        geometry: capstan_theme::Geometry::default(),
    });

    for installed in catalog.themes() {
        let active = installed.id().as_str() == active_id;
        let removable = theme::runtime::is_managed(installed.package.root());
        let meta = if installed.variant_count() > 0 {
            format!("v{} · {} 变体", installed.version(), installed.variant_count())
        } else {
            format!("v{}", installed.version())
        };
        let variant_for_preview = if active {
            active_variant
        } else {
            installed
                .package
                .manifest
                .variants
                .first()
                .map(|v| v.id.as_str())
        };
        let preview_mode = if theme::catalog::theme_supports_mode(&installed.package.manifest, pkg_mode) {
            pkg_mode
        } else if pkg_mode == capstan_theme::Appearance::Dark {
            capstan_theme::Appearance::Light
        } else {
            capstan_theme::Appearance::Dark
        };
        let resolved = installed
            .package
            .theme(preview_mode, variant_for_preview)
            .ok();
        let (tokens, geometry) = match resolved {
            Some(t) => (t.tokens, t.geometry),
            None => (
                capstan_theme::ThemeTokens::builtin(preview_mode),
                installed.package.manifest.geometry.clone(),
            ),
        };
        cards.push(CardSpec {
            id: installed.id().as_str().to_owned(),
            name: installed.name().to_owned(),
            meta,
            builtin: false,
            active,
            removable,
            root: Some(installed.package.root().to_path_buf()),
            tokens,
            geometry,
        });
    }

    let cols = if wide { 3 } else { 2 };
    let mut grid = div().w_full().flex().flex_col().gap(px(theme::GAP_MD));
    for chunk in cards.chunks(cols) {
        let mut row = div().w_full().flex().gap(px(theme::GAP_MD));
        for card in chunk {
            row = row.child(theme_card(
                &card.id,
                &card.name,
                &card.meta,
                card.builtin,
                card.active,
                card.removable,
                card.root.as_deref(),
                &card.tokens,
                &card.geometry,
                settings,
                panel,
            ));
        }
        for _ in chunk.len()..cols {
            row = row.child(div().flex_1().min_w_0());
        }
        grid = grid.child(row);
    }

    let mut container = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_MD))
        .child(header)
        .child(grid);
    if let Some(status) = status {
        container = container.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(status.to_owned()),
        );
    }
    container
}

#[allow(clippy::too_many_arguments)]
fn theme_card(
    id: &str,
    name: &str,
    meta: &str,
    builtin: bool,
    active: bool,
    removable: bool,
    root: Option<&std::path::Path>,
    tokens: &capstan_theme::ThemeTokens,
    geometry: &capstan_theme::Geometry,
    settings: &Entity<SettingsEntity>,
    panel: &Entity<SettingsPanel>,
) -> Stateful<Div> {
    let select_settings = settings.clone();
    let select_id = id.to_owned();

    let paper = rgba8_to_gpui(tokens.paper);
    let panel_bg = rgba8_to_gpui(tokens.panel);
    let signal = rgba8_to_gpui(tokens.signal);
    let on_signal = rgba8_to_gpui(tokens.on_signal);
    let ink = rgba8_to_gpui(tokens.ink);
    let rule_soft = rgba8_to_gpui(tokens.rule_soft);

    let corner_cut = geometry.corner_cut.enabled;
    let card_radius = if corner_cut {
        0.0
    } else {
        geometry.radius.md.min(10.0)
    };
    let inner_radius = if corner_cut {
        0.0
    } else {
        geometry.radius.sm.min(5.0)
    };

    // 微型骨架预览区：左侧迷你导航条 + 右侧表面色块与强调色条，直观区分主题色板与圆角/切角特征。
    let mut preview = div()
        .relative()
        .w_full()
        .h(px(74.))
        .overflow_hidden()
        .bg(paper)
        .border_b_1()
        .border_color(rule_soft)
        .flex()
        .child(
            div()
                .w(px(34.))
                .h_full()
                .bg(panel_bg)
                .border_r_1()
                .border_color(rule_soft)
                .p(px(7.))
                .flex()
                .flex_col()
                .gap(px(5.))
                .child(div().h(px(4.)).w_full().rounded(px(inner_radius)).bg(signal))
                .child(
                    div()
                        .h(px(3.))
                        .w(px(16.))
                        .rounded(px(inner_radius))
                        .bg(ink.opacity(0.28)),
                )
                .child(
                    div()
                        .h(px(3.))
                        .w(px(12.))
                        .rounded(px(inner_radius))
                        .bg(ink.opacity(0.16)),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .p(px(8.))
                .flex()
                .flex_col()
                .justify_between()
                .child(
                    div()
                        .w_full()
                        .p(px(6.))
                        .rounded(px(inner_radius))
                        .bg(panel_bg)
                        .border_1()
                        .border_color(rule_soft)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .h(px(4.))
                                        .w(relative(0.65))
                                        .rounded(px(inner_radius))
                                        .bg(ink.opacity(0.45)),
                                )
                                .child(
                                    div()
                                        .h(px(3.))
                                        .w(relative(0.42))
                                        .rounded(px(inner_radius))
                                        .bg(ink.opacity(0.20)),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .w(px(18.))
                                .h(px(8.))
                                .rounded(px(inner_radius))
                                .bg(signal),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(
                            div()
                                .flex_1()
                                .h(px(12.))
                                .rounded(px(inner_radius))
                                .bg(panel_bg)
                                .border_1()
                                .border_color(rule_soft),
                        )
                        .child(
                            div()
                                .w(px(28.))
                                .h(px(12.))
                                .rounded(px(inner_radius))
                                .bg(signal.opacity(0.85)),
                        ),
                ),
        );

    // 切角主题在预览区左上角补三色条与切角特征，一眼区分工业风与圆角风。
    if corner_cut {
        preview = preview
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(2.5))
                    .flex()
                    .child(div().flex_1().h_full().bg(rgb(0xff00f0)))
                    .child(div().flex_1().h_full().bg(signal))
                    .child(div().flex_1().h_full().bg(rgb(0x00ffa2))),
            )
            .child(
                canvas(
                    |_bounds, _window, _cx| (),
                    move |bounds, (), window, _cx| {
                        let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                        let (w, h) = (
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                        );
                        let mut path = Path::new(point(px(x), px(y + h)));
                        path.line_to(point(px(x + w), px(y)));
                        path.line_to(point(px(x + w), px(y + h)));
                        window.paint_path(path, panel_bg);
                    },
                )
                .absolute()
                .bottom_0()
                .right_0()
                .size(px(9.)),
            );
    }

    if active {
        preview = preview.child(
            div()
                .absolute()
                .top(px(6.))
                .right(px(6.))
                .h(px(18.))
                .px(px(6.))
                .rounded(px(inner_radius))
                .bg(signal)
                .text_color(on_signal)
                .flex()
                .items_center()
                .gap(px(3.))
                .text_size(px(10.))
                .font_weight(theme::WEIGHT_TITLE)
                .child(icon(Glyph::Check, 10., on_signal))
                .child("ACTIVE"),
        );
    }

    let mut footer_meta = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::GAP_XS));

    if builtin {
        footer_meta = footer_meta.child(
            div()
                .h(px(18.))
                .px(px(6.))
                .rounded(px(theme::radius_sm()))
                .bg(theme::sunken())
                .border_1()
                .border_color(theme::border())
                .flex()
                .items_center()
                .text_size(px(10.))
                .text_color(theme::text_muted())
                .child("内置"),
        );
    } else {
        footer_meta = footer_meta
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(meta.to_owned()),
            )
            .children(root.map(|root_path| {
                let open_path = root_path.to_path_buf();
                let update_id = id.to_owned();
                let update_panel = panel.clone();
                let uninstall_id = id.to_owned();
                let uninstall_settings = settings.clone();
                let trigger = div()
                    .id(SharedString::from(format!("theme-more-{id}")))
                    .size(px(22.))
                    .rounded(px(theme::radius_sm()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::sunken()))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .tooltip(crate::common::tooltip::builder("管理主题"))
                    .child(icon(Glyph::More, 13., theme::text_muted()));

                crate::common::menu::dropdown(trigger, Anchor::TopRight, move |menu, _window, _cx| {
                    let open_path = open_path.clone();
                    let update_id = update_id.clone();
                    let update_panel = update_panel.clone();
                    let mut menu = menu
                        .item(PopupMenuItem::new("打开目录").on_click(move |_, _, _| {
                            open_theme_dir(&open_path);
                        }))
                        .item(PopupMenuItem::new("检查更新").on_click(move |_, _, cx| {
                            let id = update_id.clone();
                            update_panel.update(cx, |this, cx| this.check_theme_update(&id, cx));
                        }));
                    if removable {
                        let uninstall_id = uninstall_id.clone();
                        let uninstall_settings = uninstall_settings.clone();
                        menu = menu.separator().item(PopupMenuItem::new("卸载").on_click(
                            move |_, _, cx| {
                                let id = uninstall_id.clone();
                                uninstall_settings.update(cx, |this, cx| {
                                    this.uninstall_theme(&id, cx);
                                });
                            },
                        ));
                    }
                    menu
                })
            }));
    }

    div()
        .id(SharedString::from(format!("theme-pack-{id}")))
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(card_radius))
        .border_1()
        .border_color(if active { signal } else { theme::border() })
        .bg(if active {
            signal.opacity(0.08)
        } else {
            theme::raised()
        })
        .cursor_pointer()
        .tab_index(TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .aria_selected(active)
        .hover(move |style| {
            if active {
                style.border_color(signal)
            } else {
                style.border_color(theme::border_strong())
            }
        })
        .on_click(move |_, _, cx| {
            let id = select_id.clone();
            select_settings.update(cx, |this, cx| this.set_theme(id, None, cx));
        })
        .flex()
        .flex_col()
        .child(preview)
        .child(
            div()
                .w_full()
                .px(px(theme::GAP_MD))
                .py(px(theme::GAP_SM))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_size(px(theme::FONT_BODY))
                        .font_weight(if active {
                            theme::WEIGHT_TITLE
                        } else {
                            theme::WEIGHT_BUTTON
                        })
                        .text_color(theme::text())
                        .child(name.to_owned()),
                )
                .child(footer_meta),
        )
}

/// 当前主题配置子卡片：紧跟在主题网格下方，收归「色彩模式（浅色 | 深色 | 跟随系统）」与「主题变体」。
pub(super) fn theme_config_card(
    settings_data: &Settings,
    catalog: &theme::catalog::ThemeCatalog,
    effective_appearance: theme::Appearance,
    settings: &Entity<SettingsEntity>,
) -> Div {
    let active_theme = catalog.find(&settings_data.theme_id);
    let (light_supported, dark_supported, light_label, dark_label) = match active_theme {
        Some(installed) => {
            let manifest = &installed.package.manifest;
            let light_ok = theme::catalog::theme_supports_mode(
                manifest,
                capstan_theme::Appearance::Light,
            );
            let dark_ok = theme::catalog::theme_supports_mode(
                manifest,
                capstan_theme::Appearance::Dark,
            );
            let l = manifest
                .appearance_labels
                .light
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("浅色")
                .to_owned();
            let d = manifest
                .appearance_labels
                .dark
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("深色")
                .to_owned();
            (light_ok, dark_ok, l, d)
        }
        None => (true, true, "浅色".to_owned(), "深色".to_owned()),
    };

    let selected_idx = if settings_data.follow_system {
        2
    } else {
        usize::from(settings_data.appearance.is_dark())
    };

    let mode_options = [
        (
            light_label,
            selected_idx == 0,
            (!light_supported).then_some("当前主题未提供浅色配色"),
        ),
        (
            dark_label,
            selected_idx == 1,
            (!dark_supported).then_some("当前主题未提供深色配色"),
        ),
        ("跟随系统".to_owned(), selected_idx == 2, None),
    ];

    let mode_picker = color_mode_segmented(&mode_options, settings);

    let mut card = div()
        .w_full()
        .rounded(px(theme::radius_md()))
        .bg(theme::sunken())
        .border_1()
        .border_color(theme::border())
        .px(px(theme::GAP_LG))
        .py(px(theme::GAP_MD))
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
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(icon(Glyph::Appearance, 15., theme::text_muted()))
                        .child(
                            div()
                                .text_size(px(theme::FONT_BODY))
                                .text_color(theme::text())
                                .child("色彩模式"),
                        ),
                )
                .child(mode_picker),
        );

    if let Some(installed) = active_theme {
        let variants = &installed.package.manifest.variants;
        if !variants.is_empty() {
            card = card
                .child(div().w_full().h(px(1.)).bg(theme::border()))
                .child(variant_picker(
                    variants,
                    settings_data.theme_variant.as_deref(),
                    effective_appearance,
                    settings,
                ));
        }
    }

    card
}

fn color_mode_segmented(
    options: &[(String, bool, Option<&'static str>); 3],
    settings: &Entity<SettingsEntity>,
) -> Div {
    let shittim = theme::is_textured();
    let radius = theme::radius_controls();
    let inner_radius = (radius - 2.0).max(0.0);

    let mut track = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(3.))
        .h(px(32.))
        .rounded(px(radius))
        .bg(theme::raised())
        .border_1()
        .border_color(theme::border());

    let selected_bg = if shittim {
        theme::sunken()
    } else {
        theme::control()
    };
    let selected_text = if shittim {
        theme::accent()
    } else {
        theme::text_on_control()
    };

    for (index, (label, active, disabled_tip)) in options.iter().enumerate() {
        let settings = settings.clone();
        let disabled = disabled_tip.is_some();
        let tip = disabled_tip.map_or_else(
            || format!("色彩模式：{label}{}", if *active { "（已选中）" } else { "" }),
            str::to_owned,
        );
        let mut btn = div()
            .id(SharedString::from(format!("color-mode-{index}")))
            .h(px(24.))
            .px(px(theme::GAP_MD))
            .rounded(px(inner_radius))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(theme::FONT_CAPTION))
            .font_weight(if *active {
                theme::WEIGHT_BUTTON
            } else {
                theme::WEIGHT_TRACK
            })
            .tooltip(crate::common::tooltip::builder(tip))
            .child(label.clone());

        if disabled {
            btn = btn
                .opacity(0.4)
                .text_color(theme::text_muted())
                .cursor_default();
        } else if *active {
            btn = btn
                .bg(selected_bg)
                .text_color(selected_text)
                .cursor_pointer()
                .tab_index(TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Button)
                .aria_selected(true);
        } else {
            btn = btn
                .text_color(theme::text_muted())
                .cursor_pointer()
                .tab_index(TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Button)
                .aria_selected(false)
                .hover(|s| s.text_color(theme::text()).bg(theme::sunken().opacity(0.6)))
                .on_click(move |_, _, cx| {
                    settings.update(cx, |this, cx| match index {
                        0 => this.set_appearance(theme::Appearance::Light, cx),
                        1 => this.set_appearance(theme::Appearance::Dark, cx),
                        _ => this.set_follow_system(true, cx),
                    });
                });
        }

        track = track.child(btn);
    }

    track
}

/// 主题包声明的子配色变体。紧凑型带主色圆点的 Pill 标签列表。
pub(super) fn variant_picker(
    variants: &[capstan_theme::ThemeVariant],
    current: Option<&str>,
    appearance: theme::Appearance,
    settings: &Entity<SettingsEntity>,
) -> Div {
    let mut pills = div().w_full().flex().flex_wrap().gap(px(theme::GAP_SM));
    for variant in variants {
        let active = current == Some(variant.id.as_str());
        let swatch = variant
            .swatch(to_pkg_appearance(appearance))
            .unwrap_or_else(|| capstan_theme::Rgba8::rgb(0x33, 0x5e, 0xea));
        let accent = rgba8_to_gpui(swatch);
        let label = variant.label.pick("zh").to_owned();
        let id = variant.id.clone();
        let settings = settings.clone();
        pills = pills.child(
            div()
                .id(SharedString::from(format!("theme-variant-{id}")))
                .h(px(28.))
                .px(px(theme::GAP_MD))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(px(theme::radius_pill()))
                .border_1()
                .border_color(if active { accent } else { theme::border() })
                .bg(if active {
                    accent.opacity(0.14)
                } else {
                    theme::raised()
                })
                .cursor_pointer()
                .tab_index(TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Button)
                .aria_selected(active)
                .hover(move |s| {
                    s.border_color(accent).bg(if active {
                        accent.opacity(0.16)
                    } else {
                        accent.opacity(0.06)
                    })
                })
                .on_click(move |_, _, cx| {
                    let id = id.clone();
                    settings.update(cx, |this, cx| this.set_theme_variant(id, cx));
                })
                .child(div().flex_none().size(px(8.)).rounded_full().bg(accent))
                .child(
                    div()
                        .text_size(px(theme::FONT_CAPTION))
                        .font_weight(if active {
                            theme::WEIGHT_BUTTON
                        } else {
                            theme::WEIGHT_TRACK
                        })
                        .text_color(if active { accent } else { theme::text() })
                        .child(label),
                ),
        );
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_SM))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(sub_title("主题变体"))
                .child(
                    div()
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child(format!("{} 个配色", variants.len())),
                ),
        )
        .child(pills)
}

/// 打开「安装主题」轻量弹窗，拆分「本地导入」与「从仓库链接安装」两条路径。
pub(super) fn open_install_theme_dialog(
    panel: &Entity<SettingsPanel>,
    window: &mut Window,
    cx: &mut App,
) {
    let panel = panel.clone();
    let input = panel.read(cx).theme_input.clone();

    window.open_dialog(cx, move |dialog, _window, cx| {
        let panel_state = panel.read(cx);
        let installing = panel_state.installing_theme;
        let status = panel_state.theme_install_status.clone();

        let pick_panel = panel.clone();
        let url_panel = panel.clone();
        let enter_panel = panel.clone();

        let local_btn = button_shell("theme-pick-local", ButtonKind::Ghost)
            .when(installing, |b| b.opacity(0.55))
            .on_click(move |_, window, cx| {
                if !pick_panel.read(cx).installing_theme {
                    pick_panel.update(cx, |this, cx| {
                        this.pick_local_theme(cx);
                    });
                    window.close_dialog(cx);
                }
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(icon(Glyph::Folder, 14., theme::text_muted()))
                    .child("选择目录或 .capstan-theme 文件"),
            );

        let install_btn = button_shell("theme-install-remote", ButtonKind::Primary)
            .when(installing, |b| b.opacity(0.55))
            .on_click(move |_, _, cx| {
                url_panel.update(cx, SettingsPanel::install_theme);
            })
            .child(if installing { "安装中…" } else { "安装" });

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(theme::GAP_SM))
                    .child(sub_title("本地导入"))
                    .child(
                        div()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .child("选择主题包目录或 .capstan-theme 文件，也可直接将文件拖入设置页任意位置安装。"),
                    )
                    .child(div().flex().child(local_btn)),
            )
            .child(div().w_full().h(px(1.)).bg(theme::border()))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(theme::GAP_SM))
                    .child(sub_title("从仓库链接安装"))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(theme::GAP_SM))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(crate::common::button::BTN_H))
                                    .px(px(theme::GAP_SM))
                                    .flex()
                                    .items_center()
                                    .border_1()
                                    .border_color(theme::border())
                                    .rounded(px(theme::radius_sm()))
                                    .child(Input::new(&input).appearance(false).cleanable(false)),
                            )
                            .child(install_btn),
                    ),
            )
            .children(status.map(|msg| {
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(msg)
            }));

        dialog
            .title("安装主题包")
            .child(body)
            .on_ok(move |_, _window, cx| {
                enter_panel.update(cx, SettingsPanel::install_theme);
                false
            })
    });
}

/// 蔚蓝档案风格下的 11 所学院配色选择器。按窗口宽度在两行与三行间折行。
#[allow(dead_code)] // 通用变体选择器已接管设置页，保留旧函数供回退与测试。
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
