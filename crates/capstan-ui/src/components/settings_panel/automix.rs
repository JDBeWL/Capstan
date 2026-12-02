#[cfg(test)]
mod tests {
    use super::super::appearance::{provider_chip_colors, provider_display_order};
    use super::super::audio::pretty_keys;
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
}
