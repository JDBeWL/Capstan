#[cfg(test)]
use super::*;
#[cfg(test)]
use crate::platform::Rgba;

/// WCAG 2.1 相对亮度。
#[cfg(test)]
fn relative_luminance(color: Rgba) -> f32 {
    fn channel(c: f32) -> f32 {
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

/// 把 `fg` 合成到 `bg` 上。`opacity()` 只改 alpha、不做预乘，故按 source-over 计算。
#[cfg(test)]
fn over(fg: Rgba, bg: Rgba) -> Rgba {
    Rgba {
        r: fg.r * fg.a + bg.r * (1.0 - fg.a),
        g: fg.g * fg.a + bg.g * (1.0 - fg.a),
        b: fg.b * fg.a + bg.b * (1.0 - fg.a),
        a: 1.0,
    }
}

/// WCAG 2.1 对比度，返回 1.0 ~ 21.0。两个参数都允许带透明度，先依次压到 `base` 上再算。
#[cfg(test)]
fn contrast_ratio(foreground: Rgba, background: Rgba, base: Rgba) -> f32 {
    let bg_opaque = over(background, base);
    let fg_opaque = over(foreground, bg_opaque);

    let (l1, l2) = (relative_luminance(fg_opaque), relative_luminance(bg_opaque));
    let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use crate::platform::{Rgba, rgb};

    use crate::theme::{Appearance, Palette, trace_for};

    /// WCAG AA 正文的门槛。
    const AA: f32 = 4.5;
    /// 非文字对比度的门槛，适用于焦点环与当前行底色。
    const NON_TEXT_AA: f32 = 3.0;

    fn color(value: u32) -> Rgba {
        rgb(value)
    }

    fn modes() -> [(Appearance, &'static Palette); 2] {
        [
            (Appearance::Light, super::palette_for(Appearance::Light)),
            (Appearance::Dark, super::palette_for(Appearance::Dark)),
        ]
    }

    fn assert_pass(fg: Rgba, surface: Rgba, base: Rgba, name: &str) {
        let ratio = super::contrast_ratio(fg, surface, base);
        assert!(
            ratio >= AA,
            "{name} 的对比度只有 {ratio:.2}:1，低于 AA 要求的 {AA}:1"
        );
    }

    fn assert_same_color(a: Rgba, b: Rgba, name: &str) {
        for (channel, a, b) in [("r", a.r, b.r), ("g", a.g, b.g), ("b", a.b, b.b)] {
            assert!(
                (a - b).abs() < 0.02,
                "{name} 的 {channel} 通道是 {a:.3}，期望 {b:.3}"
            );
        }
    }

    #[test]
    fn light_palette_keeps_the_established_values() {
        let p = super::palette_for(Appearance::Light);
        assert_eq!(p.paper, 0xf4f4f2);
        assert_eq!(p.panel, 0xffffff);
        assert_eq!(p.ink, 0x161616);
        assert_eq!(p.ink2, 0x3f3f3f);
        assert_eq!(p.faint, 0x5c5c5c);
        assert_eq!(p.rule, 0xd9d9d6);
        assert_eq!(p.chip, 0xe4e4e0);
        assert_eq!(p.signal, 0xfffa00);
        assert_eq!(p.on_control, 0xffffff);
    }

    #[test]
    fn dark_palette_matches_the_second_theme_spec() {
        let light = super::palette_for(Appearance::Light);
        let dark = super::palette_for(Appearance::Dark);

        assert_eq!(dark.paper, 0x191919);
        assert_eq!(dark.panel, 0x222222);
        assert_eq!(dark.ink, 0xededed);
        assert_eq!(dark.rule, 0x353535);
        assert_eq!(dark.chip, 0x2e2e2e);
        assert_eq!(dark.danger, 0xff8a7a);
        // 三级文字。第三级取 ink-2，第二级比它亮一档，否则两级只差 1.09:1。
        assert_eq!(dark.faint, 0xa3a3a3);
        assert_eq!(dark.ink2, 0xc0c0c0);
        // 封面占位是墨块 + 反白字。深色的墨是浅色，字必须跟着翻成深墨，
        // 否则浅墨底压白字，整张占位只剩一块空白色块。
        assert_eq!(
            dark.on_control, 0x161616,
            "深色的封面首字必须与墨底反相，白字压在浅墨上读不出来"
        );

        assert_eq!(light.signal, dark.signal, "强调色两套一致");
        assert_eq!(
            light.on_signal, dark.on_signal,
            "黄块上的字两套都必须是深墨"
        );
        // 黄块悬停档各走各的。浅色压暗，深色提亮。
        assert_eq!(light.accent_hover, 0xe6e100);
        assert_eq!(dark.accent_hover, 0xfff84d);
        // 遮罩两套都是暗的。浅色是墨 50%，深色是纯黑 63%。
        assert_eq!(light.scrim, 0x161616);
        assert_eq!(light.scrim_alpha, 0.50);
        assert_eq!(dark.scrim, 0x000000);
        assert_eq!(dark.scrim_alpha, 0.63);
        // 荧光笔浅色重、深色轻，免得吞掉浅色字。
        assert_eq!(light.mark_alpha, 0.55);
        assert_eq!(dark.mark_alpha, 0.22);

        assert_same_color(trace_for(light), color(light.ink), "浅色的 trace");
        assert_same_color(trace_for(dark), color(dark.signal), "深色的 trace");
        assert_same_color(
            color(light.on_control),
            rgb(0xffffff),
            "浅色封面占位上的字母",
        );
    }

    #[test]
    fn scrim_is_dark_in_both_themes() {
        for (mode, p) in modes() {
            let paper = super::relative_luminance(color(p.paper));
            for (name, veil) in [
                ("scrim", super::veil(p.scrim, p.scrim_alpha)),
                ("scrim_heavy", super::veil(p.scrim, 0.85)),
            ] {
                let under = super::relative_luminance(super::over(veil, color(p.panel)));
                assert!(
                    under < paper,
                    "{mode:?} 的 {name} 把主区留在 {under:.3}，比纸色 {paper:.3} 还亮：\
                     遮罩必须压暗内容，不能跟着墨色翻成浅色"
                );
            }
        }
    }

    #[test]
    fn text_colors_pass_aa_on_every_background_layer() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            let layers = [
                ("bg", color(p.panel)),
                ("panel", color(p.panel)),
                ("elevated", color(p.chip)),
                ("surface", color(p.panel)),
                ("chrome", color(p.paper)),
            ];
            let colors = [
                ("text", color(p.ink)),
                ("text_muted", color(p.ink2)),
                ("text_faint", color(p.faint)),
            ];

            for (layer_name, layer) in layers {
                for (color_name, fg) in colors {
                    assert_pass(
                        fg,
                        layer,
                        base,
                        &format!("{mode:?} {color_name} on {layer_name}"),
                    );
                }
            }
        }
    }

    #[test]
    fn accent_variants_pass_aa_in_their_intended_role() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.on_signal),
                color(p.signal),
                base,
                &format!("{mode:?} 黄块上的字"),
            );
            assert_pass(
                color(p.ink),
                color(p.panel),
                base,
                &format!("{mode:?} 正文 on 板"),
            );
            assert_pass(
                color(p.ink),
                color(p.paper),
                base,
                &format!("{mode:?} 正文 on 纸"),
            );
        }
    }

    #[test]
    fn control_fill_keeps_opposite_glyphs_legible() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.on_control),
                color(p.ink),
                base,
                &format!("{mode:?} glyph on control"),
            );
            assert_pass(
                color(p.on_signal),
                color(p.signal),
                base,
                &format!("{mode:?} glyph on control hover"),
            );
            assert_pass(
                color(p.on_signal),
                color(p.accent_hover),
                base,
                &format!("{mode:?} glyph on accent hover"),
            );
        }
    }

    #[test]
    fn window_close_button_uses_contrast_glyph_on_danger() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.on_danger),
                color(p.danger),
                base,
                &format!("{mode:?} text_on_danger on danger"),
            );
        }
    }

    #[test]
    fn mark_keeps_text_readable_and_stays_yellow() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            let mark = super::veil(p.signal, p.mark_alpha);
            assert_pass(color(p.ink), mark, base, &format!("{mode:?} ink on mark"));
            // 荧光笔是强调色，不是灰色。若哪次改成墨色叠层，红蓝两个通道就会相等。
            let composited = super::over(mark, color(p.panel));
            assert!(
                composited.r > composited.b + 0.15,
                "{mode:?} 的选中高亮退成了灰（r={:.2} b={:.2}）",
                composited.r,
                composited.b
            );
        }
    }

    #[test]
    fn cards_sit_brighter_than_the_gap_around_them() {
        for (mode, p) in modes() {
            let bg = super::relative_luminance(color(p.panel));
            let gap = super::relative_luminance(color(p.paper));
            let chrome = super::relative_luminance(color(p.paper));
            assert!(bg > gap + 1e-6, "{mode:?} 主内容的板必须比纸色外壳亮");
            assert!(bg > chrome + 1e-6, "{mode:?} 主内容的板必须比通栏外壳亮");
        }

        assert_eq!(
            super::panel(),
            super::bg(),
            "侧栏 / 右面板与主区同色：分区交给 1px 细线，不交给明暗差"
        );
        assert_eq!(super::chrome(), super::window_base());
    }

    #[test]
    fn status_colors_pass_aa() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.danger),
                color(p.panel),
                base,
                &format!("{mode:?} danger on panel"),
            );
        }
    }

    #[test]
    fn settings_selection_is_readable_without_color() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.ink2),
                color(p.panel),
                base,
                &format!("{mode:?} 未选中分段文字"),
            );
            assert_pass(
                color(p.on_control),
                color(p.ink),
                base,
                &format!("{mode:?} 选中分段文字"),
            );
        }
    }

    #[test]
    fn hover_row_stays_readable() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            assert_pass(
                color(p.ink),
                color(p.hover),
                base,
                &format!("{mode:?} text on hover"),
            );
            assert_pass(
                color(p.ink2),
                color(p.hover),
                base,
                &format!("{mode:?} text_muted on hover"),
            );
        }
    }

    #[test]
    fn disabled_transport_button_is_readable() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            for (name, fg) in [
                ("text", p.ink),
                ("text_muted", p.ink2),
                ("text_faint", p.faint),
            ] {
                assert_pass(
                    color(fg),
                    color(p.chip),
                    base,
                    &format!("{mode:?} {name} on track"),
                );
            }
        }
    }

    #[test]
    fn cursor_row_is_distinct_from_hover_and_the_page() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            let hover = color(p.hover);
            let cursor = color(p.cursor);
            let hover_l = super::relative_luminance(hover);
            let cursor_l = super::relative_luminance(cursor);

            assert!(
                (cursor_l - hover_l).abs() > 1e-3,
                "{mode:?} 的光标行和悬停行同色，鼠标停 A 行、光标在 B 行就分不出来"
            );

            let separation = super::contrast_ratio(cursor, hover, base);
            assert!(
                separation >= 1.15,
                "{mode:?} 光标行与悬停行只差 {separation:.2}:1"
            );

            let ratio = super::contrast_ratio(cursor, base, base);
            assert!(
                ratio >= 1.2,
                "{mode:?} 光标行底色对列表底只有 {ratio:.2}:1，长列表里找不出是哪一行"
            );

            for (name, fg) in [
                ("text", p.ink),
                ("text_muted", p.ink2),
                ("text_faint", p.faint),
            ] {
                assert_pass(
                    color(fg),
                    cursor,
                    base,
                    &format!("{mode:?} {name} on cursor"),
                );
            }
        }
    }

    #[test]
    fn focus_ring_is_trace_and_visible() {
        let _guard = super::runtime::test_lock();
        super::runtime::set_builtin(
            super::Flavor::Plain,
            Appearance::Light,
            super::ShittimSchool::Schale,
        );
        for (mode, p) in modes() {
            let ring = trace_for(p);
            let base = color(p.panel);
            for (name, surface) in [
                ("bg", color(p.panel)),
                ("elevated", color(p.chip)),
                ("chrome", color(p.paper)),
            ] {
                let ratio = super::contrast_ratio(ring, surface, base);
                assert!(
                    ratio >= NON_TEXT_AA,
                    "{mode:?} 焦点环压在 {name} 上只有 {ratio:.2}:1，\
                     低于非文字对比度的 {NON_TEXT_AA}:1"
                );
            }
        }

        let ring: Rgba = super::focus_ring_color().into();
        assert_same_color(
            ring,
            trace_for(super::palette_for_flavor(
                super::Flavor::Plain,
                Appearance::Light,
                super::ShittimSchool::Schale,
            )),
            "焦点环（默认风格浅色）",
        );
    }

    #[test]
    fn default_palettes_pass_aa_and_active_row_contrast() {
        for mode in [Appearance::Light, Appearance::Dark] {
            let p =
                super::palette_for_flavor(super::Flavor::Plain, mode, super::ShittimSchool::Schale);
            let base = color(p.panel);

            for (layer_name, layer) in [
                ("panel", color(p.panel)),
                ("paper", color(p.paper)),
                ("chip", color(p.chip)),
                ("hover", color(p.hover)),
                ("cursor", color(p.cursor)),
            ] {
                for (fg_name, fg) in [("ink", p.ink), ("ink2", p.ink2), ("faint", p.faint)] {
                    assert_pass(
                        color(fg),
                        layer,
                        base,
                        &format!("默认风格 {mode:?} {fg_name} on {layer_name}"),
                    );
                }
            }

            let separation = super::contrast_ratio(color(p.cursor), color(p.hover), base);
            assert!(
                separation >= 1.15,
                "默认风格 {mode:?} 光标行与悬停行分离度只有 {separation:.2}:1"
            );
            let cursor_ratio = super::contrast_ratio(color(p.cursor), base, base);
            assert!(
                cursor_ratio >= 1.2,
                "默认风格 {mode:?} 光标行对底色只有 {cursor_ratio:.2}:1"
            );

            let (active_surface, active_label) = if mode.is_dark() {
                (rgb(0x26_31_4c), rgb(0x82_a8_ff))
            } else {
                (rgb(0xea_ef_fd), rgb(0x33_5e_ea))
            };
            assert_pass(
                active_label,
                active_surface,
                base,
                &format!("默认风格 {mode:?} active_row_fg on active_row_bg"),
            );
            assert_pass(
                color(p.ink),
                active_surface,
                base,
                &format!("默认风格 {mode:?} ink on active_row_bg"),
            );
            assert_pass(
                color(p.on_signal),
                color(p.signal),
                base,
                &format!("默认风格 {mode:?} on_signal on signal"),
            );
            assert_pass(
                color(p.on_signal),
                color(p.accent_hover),
                base,
                &format!("默认风格 {mode:?} on_signal on accent_hover"),
            );
            assert_pass(
                color(p.on_danger),
                color(p.danger),
                base,
                &format!("默认风格 {mode:?} on_danger on danger"),
            );

            let tag_ratio = super::contrast_ratio(color(p.tag_fg), color(p.tag_bg), base);
            assert!(
                tag_ratio >= 7.0,
                "默认风格 {mode:?} tag 文字只有 {tag_ratio:.2}:1"
            );

            let ring = trace_for(p);
            for (name, surface) in [
                ("bg", color(p.panel)),
                ("elevated", color(p.chip)),
                ("chrome", color(p.paper)),
            ] {
                let ratio = super::contrast_ratio(ring, surface, base);
                assert!(
                    ratio >= NON_TEXT_AA,
                    "默认风格 {mode:?} 焦点环压在 {name} 上只有 {ratio:.2}:1"
                );
            }
        }
    }

    #[test]
    fn tag_text_is_readable_on_its_pill() {
        for (mode, p) in modes() {
            let base = color(p.panel);
            let ratio = super::contrast_ratio(color(p.tag_fg), color(p.tag_bg), base);
            // 标签是 10px 的小字，只满足 4.5 太紧。深色的标签底压到 #3A3A3A 时，
            // 次要墨色正好落在 4.51:1，肉眼已经发虚。小字按 AAA 要求。
            assert!(
                ratio >= 7.0,
                "{mode:?} 格式标签文字只有 {ratio:.2}:1，10px 的小字读不清"
            );
        }
    }

    #[test]
    fn luminance_endpoints_are_sane() {
        let white = rgb(0xffffff);
        let black = rgb(0x000000);
        assert!((super::relative_luminance(white) - 1.0).abs() < 1e-4);
        assert!(super::relative_luminance(black).abs() < 1e-6);
        assert!((super::contrast_ratio(white, black, black) - 21.0).abs() < 0.05);
    }

    #[test]
    fn motion_curves_start_and_end_where_they_should() {
        fn check(curve: impl Fn(f32) -> f32) {
            assert!(curve(0.0).abs() < 0.01, "缓动曲线的起点必须是 0");
            assert!((curve(1.0) - 1.0).abs() < 0.01, "缓动曲线的终点必须是 1");
        }
        check(super::ease_snap());
        check(super::ease_mech());
        check(super::ease_std());
        check(super::ease_shittim());
    }

    #[test]
    fn shittim_palettes_pass_aa_and_have_no_pure_black_across_all_22_variants() {
        for mode in [Appearance::Light, Appearance::Dark] {
            for &school in super::ShittimSchool::ALL {
                let p = super::palette_for_flavor(super::Flavor::Textured, mode, school);
                let ex = super::shittim::extras(mode, school);
                let base = color(p.panel);

                // 禁止纯黑。
                assert_ne!(p.paper, 0x00_00_00, "{mode:?} {school:?} paper 不得为纯黑");
                assert_ne!(p.panel, 0x00_00_00, "{mode:?} {school:?} panel 不得为纯黑");
                assert_ne!(p.scrim, 0x00_00_00, "{mode:?} {school:?} scrim 不得为纯黑");

                // 主内容板必须比纸色外壳亮。
                assert!(
                    super::relative_luminance(color(p.panel))
                        > super::relative_luminance(color(p.paper)) + 1e-6,
                    "{mode:?} {school:?} panel 必须比 paper 亮"
                );

                // 三级文字在所有表面、悬停行与光标行上必须满足 AA（≥ 4.5:1）。
                for (layer_name, layer) in [
                    ("panel", color(p.panel)),
                    ("paper", color(p.paper)),
                    ("chip", color(p.chip)),
                    ("hover", color(p.hover)),
                    ("cursor", color(p.cursor)),
                ] {
                    for (fg_name, fg) in [("ink", p.ink), ("ink2", p.ink2), ("faint", p.faint)] {
                        assert_pass(
                            color(fg),
                            layer,
                            base,
                            &format!("Shittim {mode:?} {school:?} {fg_name} on {layer_name}"),
                        );
                    }
                }

                // 光标行与悬停行分离度，以及与底色的对比度。
                let separation = super::contrast_ratio(color(p.cursor), color(p.hover), base);
                assert!(
                    separation >= 1.15,
                    "Shittim {mode:?} {school:?} 光标行与悬停行分离度只有 {separation:.2}:1"
                );
                let cursor_ratio = super::contrast_ratio(color(p.cursor), base, base);
                assert!(
                    cursor_ratio >= 1.2,
                    "Shittim {mode:?} {school:?} 光标行对底色只有 {cursor_ratio:.2}:1"
                );

                // 学院主色、控件色、战术黄与危险色按钮对比度。
                assert_pass(
                    color(p.on_signal),
                    color(p.signal),
                    base,
                    &format!("Shittim {mode:?} {school:?} on_signal on signal"),
                );
                assert_pass(
                    color(p.on_control),
                    color(p.control),
                    base,
                    &format!("Shittim {mode:?} {school:?} on_control on control"),
                );
                assert_pass(
                    color(p.on_control_hover),
                    color(p.control_hover),
                    base,
                    &format!("Shittim {mode:?} {school:?} on_control_hover on control_hover"),
                );
                assert_pass(
                    color(ex.on_tactical),
                    color(ex.tactical),
                    base,
                    &format!("Shittim {mode:?} {school:?} on_tactical on tactical"),
                );
                assert_pass(
                    color(p.on_danger),
                    color(p.danger),
                    base,
                    &format!("Shittim {mode:?} {school:?} on_danger on danger"),
                );
                assert_pass(
                    color(p.danger),
                    color(p.panel),
                    base,
                    &format!("Shittim {mode:?} {school:?} danger on panel"),
                );

                // 10px 标签文字按 AAA（≥ 7.0:1）检验。
                let tag_ratio = super::contrast_ratio(color(p.tag_fg), color(p.tag_bg), base);
                assert!(
                    tag_ratio >= 7.0,
                    "Shittim {mode:?} {school:?} tag 文字只有 {tag_ratio:.2}:1"
                );

                // 焦点环非文字对比度 ≥ 3.0:1。
                let ring = trace_for(p);
                for (name, surface) in [
                    ("bg", color(p.panel)),
                    ("elevated", color(p.chip)),
                    ("chrome", color(p.paper)),
                ] {
                    let ratio = super::contrast_ratio(ring, surface, base);
                    assert!(
                        ratio >= NON_TEXT_AA,
                        "Shittim {mode:?} {school:?} 焦点环压在 {name} 上只有 {ratio:.2}:1"
                    );
                }

                // 遮罩必须压暗内容。
                let paper_lum = super::relative_luminance(color(p.paper));
                for (name, veil) in [
                    ("scrim", super::veil(p.scrim, p.scrim_alpha)),
                    ("scrim_heavy", super::veil(p.scrim, 0.85)),
                ] {
                    let under = super::relative_luminance(super::over(veil, base));
                    assert!(
                        under < paper_lum,
                        "Shittim {mode:?} {school:?} {name} 未压暗内容"
                    );
                }

                // 荧光笔在浅色保持天蓝、深色保持樱粉且正文可读。
                let mark = super::veil(p.mark_color, p.mark_alpha);
                assert_pass(
                    color(p.ink),
                    mark,
                    base,
                    &format!("Shittim {mode:?} {school:?} ink on mark"),
                );
                let composited = super::over(mark, base);
                if mode.is_dark() {
                    assert!(
                        composited.r > composited.g + 0.04,
                        "Shittim {mode:?} {school:?} 荧光笔偏离樱粉色相（r={:.2} g={:.2}）",
                        composited.r,
                        composited.g
                    );
                } else {
                    assert!(
                        composited.b > composited.r + 0.04,
                        "Shittim {mode:?} {school:?} 荧光笔偏离蓝青色相（r={:.2} b={:.2}）",
                        composited.r,
                        composited.b
                    );
                }

                // MomoTalk 收藏色与羁绊胶囊对比度。
                assert_pass(
                    color(ex.momo_like),
                    base,
                    base,
                    &format!("Shittim {mode:?} {school:?} momo_like on panel"),
                );
                assert_pass(
                    color(ex.momo_bond_fg),
                    color(ex.momo_bond_bg),
                    base,
                    &format!("Shittim {mode:?} {school:?} momo_bond_fg on momo_bond_bg"),
                );
            }
        }
    }
}
