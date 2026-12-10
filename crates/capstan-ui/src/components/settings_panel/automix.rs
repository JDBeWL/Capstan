use super::*;

pub(super) fn mix_style_row(selected: StylePreference, settings: &Entity<SettingsEntity>) -> Div {
    let trigger = button_shell("settings-mix-style", ButtonKind::Secondary)
        .aria_label(format!("混音风格，当前为{}", selected.label()))
        .child(selected.label())
        .child(icon(Glyph::ChevronDown, 12., theme::text_muted()));
    let settings = settings.clone();
    super::appearance::row()
        .child(
            div()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text())
                .child(icon(Glyph::SmartMix, 15., theme::text_muted()))
                .child(div().truncate().child("混音风格")),
        )
        .child(crate::common::menu::dropdown(
            trigger,
            Anchor::TopRight,
            move |mut menu, _, _| {
                for style in StylePreference::ALL {
                    let settings = settings.clone();
                    menu = menu.item(
                        crate::common::menu::long_item_marked(style.label(), style == selected)
                            .on_click(move |_, _, cx| {
                                settings.update(cx, |this, cx| {
                                    this.edit_auto_mix(cx, |mix| mix.style = style);
                                });
                            }),
                    );
                }
                menu
            },
        ))
}

#[cfg(test)]
mod tests {
    use super::super::appearance::{provider_chip_colors, provider_display_order};
    use super::super::audio::pretty_keys;
    use super::super::{format_cache_usage, format_clear_summary};
    use crate::persist::{CacheScope, CacheUsage, ClearReport};
    use crate::theme;
    use capstan_lyrics::LyricProvider;

    #[test]
    fn modifier_and_arrow_keys_read_as_ui_text() {
        assert_eq!(pretty_keys("ctrl-up"), "Ctrl + ↑");
        assert_eq!(pretty_keys("shift-left"), "Shift + ←");
        assert_eq!(pretty_keys("alt-right"), "Alt + →");
        assert_eq!(pretty_keys("space"), "Space");
        assert_eq!(pretty_keys("escape"), "Esc");
    }

    #[test]
    fn single_character_keys_survive_their_own_hyphen() {
        // `ctrl-,` 切出来是 ["ctrl", ","]，单字符要变大写而不是当键名查表。
        assert_eq!(pretty_keys("ctrl-,"), "Ctrl + ,");
        assert_eq!(pretty_keys("/"), "/");
        assert_eq!(pretty_keys("m"), "M");
    }

    #[test]
    fn lyric_source_chip_colors_match_the_settings_control_language() {
        let (selected_bg, selected_ink, selected_line) = provider_chip_colors(true, true);
        assert_eq!(selected_bg, theme::raised());
        assert_eq!(selected_ink, theme::accent());
        assert_eq!(selected_line, theme::border());

        let (filled_bg, filled_ink, filled_line) = provider_chip_colors(true, false);
        assert_eq!(filled_bg, theme::control());
        assert_eq!(filled_ink, theme::text_on_control());
        assert_eq!(filled_line, theme::border());

        let (idle_bg, idle_ink, idle_line) = provider_chip_colors(false, true);
        assert_eq!(idle_bg, theme::raised());
        assert_eq!(idle_ink, theme::text_muted());
        assert_eq!(idle_line, theme::border());
    }

    #[test]
    fn source_row_displays_configured_priority_then_unselected_sources() {
        use LyricProvider::{Kugou, Netease, QqMusic};
        assert_eq!(
            provider_display_order(&[QqMusic, Netease, Kugou]),
            [QqMusic, Netease, Kugou]
        );
        assert_eq!(
            provider_display_order(&[Kugou, QqMusic, Netease]),
            [Kugou, QqMusic, Netease]
        );
        assert_eq!(
            provider_display_order(&[Netease, Kugou]),
            [Netease, Kugou, QqMusic]
        );
    }

    #[test]
    fn cache_usage_and_clear_summaries_cover_empty_partial_and_skipped_cases() {
        assert_eq!(format_cache_usage(None), "正在计算…");
        assert_eq!(format_cache_usage(Some(CacheUsage::default())), "0 B");
        assert_eq!(
            format_cache_usage(Some(CacheUsage {
                cover_files: 3,
                cover_bytes: 2 * 1024 * 1024,
                stream_files: 1,
                stream_bytes: 10 * 1024 * 1024,
            })),
            "12.0 MB（封面 2.0 MB · 流媒体 10.0 MB）"
        );

        assert_eq!(
            format_clear_summary(CacheScope::Covers, ClearReport::default()),
            "已清空封面缓存（磁盘无缓存文件）"
        );
        assert_eq!(
            format_clear_summary(CacheScope::Streams, ClearReport::default()),
            "流媒体缓存已为空"
        );
        assert_eq!(
            format_clear_summary(
                CacheScope::All,
                ClearReport {
                    removed_files: 5,
                    freed_bytes: 5 * 1024 * 1024,
                    skipped_files: 1,
                }
            ),
            "已清理全部缓存 5 个文件（释放 5.0 MB），1 个使用中的文件已保留"
        );
    }
}
