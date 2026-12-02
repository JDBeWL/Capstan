use super::{RootLyricsAction, scope_close_action, toggle_lyrics_action};

#[test]
fn global_toggle_lyrics_is_picker_and_apply_aware() {
    assert_eq!(
        toggle_lyrics_action(true, false),
        RootLyricsAction::ClosePicker
    );
    assert_eq!(
        toggle_lyrics_action(true, true),
        RootLyricsAction::ClosePicker
    );
    assert_eq!(toggle_lyrics_action(false, true), RootLyricsAction::None);
    assert_eq!(
        toggle_lyrics_action(false, false),
        RootLyricsAction::ToggleLyrics
    );
}

#[test]
fn scope_changes_force_close_without_opening_hidden_lyrics() {
    assert_eq!(
        scope_close_action(false, false, false),
        RootLyricsAction::None
    );
    assert_eq!(
        scope_close_action(false, true, false),
        RootLyricsAction::CloseLyrics
    );
    assert_eq!(
        scope_close_action(false, true, true),
        RootLyricsAction::None
    );
    assert_eq!(
        scope_close_action(true, false, false),
        RootLyricsAction::ClosePicker
    );
    assert_eq!(
        scope_close_action(true, true, false),
        RootLyricsAction::ClosePickerAndLyrics
    );
    assert_eq!(
        scope_close_action(true, true, true),
        RootLyricsAction::ClosePicker
    );
}
