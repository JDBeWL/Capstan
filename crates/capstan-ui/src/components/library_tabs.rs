use crate::entities::LibraryEntity;
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};
use crate::theme::{self, Appearance, ShittimSchool, UiStyle};

fn hover_fill(style: UiStyle, mode: Appearance, school: ShittimSchool) -> u32 {
    let palette = theme::palette_for_style(style, mode, school);
    if style == UiStyle::Endfield {
        palette.hover
    } else {
        palette.cursor
    }
}

pub(crate) fn library_tabs(
    active: NavSection,
    id_prefix: &'static str,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
) -> Div {
    let labels = NavSection::LIBRARY;
    let max_chars = labels
        .iter()
        .map(|section| section.label().chars().count())
        .max()
        .unwrap_or(1);
    let seg_w = max_chars as f32 * theme::FONT_BODY + 2.0 * theme::GAP_MD;
    let hover = rgb(hover_fill(theme::style(), theme::mode(), theme::school()));

    let mut tabs = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(3.))
        .h(px(32.))
        .rounded(px(theme::radius_controls()))
        .bg(theme::sunken())
        .border_1()
        .border_color(theme::border());

    for target in labels.iter().copied() {
        let selected = target == active;
        let nav_shell = shell.clone();
        let nav_library = library.clone();
        tabs = tabs.child(
            div()
                .id(SharedString::from(format!("{id_prefix}-{target:?}")))
                .w(px(seg_w))
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(theme::radius_controls()))
                .border_1()
                .border_color(theme::transparent())
                .cursor_pointer()
                .text_size(px(theme::FONT_BODY))
                .font_weight(if selected {
                    theme::WEIGHT_TITLE
                } else {
                    theme::WEIGHT_TRACK
                })
                .text_color(if selected {
                    theme::trace()
                } else {
                    theme::text_muted()
                })
                .tab_index(crate::common::button::TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Tab)
                .aria_selected(selected)
                .when(selected, |tab| {
                    tab.bg(theme::raised()).shadow(vec![BoxShadow {
                        color: rgba(0x0000_0022).into(),
                        offset: point(px(0.0), px(1.0)),
                        blur_radius: px(3.0),
                        spread_radius: px(0.0),
                        inset: false,
                    }])
                })
                .when(!selected, |tab| {
                    tab.hover(move |style| {
                        style
                            .bg(hover)
                            .border_color(theme::border_strong())
                            .text_color(theme::text())
                    })
                })
                .on_click(move |_, _, cx| {
                    if !selected {
                        crate::shell::go_to(target, &nav_shell, &nav_library, cx);
                    }
                })
                .child(target.label()),
        );
    }
    tabs
}

#[cfg(test)]
mod tests {
    use super::hover_fill;
    use crate::theme::{Appearance, ShittimSchool, UiStyle};

    #[test]
    fn hover_fill_is_visible_against_the_track_in_every_theme() {
        for style in [UiStyle::Default, UiStyle::Endfield, UiStyle::Shittim] {
            for mode in [Appearance::Light, Appearance::Dark] {
                for school in ShittimSchool::ALL {
                    let palette = crate::theme::palette_for_style(style, mode, *school);
                    let track = if mode.is_dark() {
                        palette.panel
                    } else {
                        palette.chip
                    };
                    let hover = hover_fill(style, mode, *school);
                    let distance = ((hover >> 16) & 0xff).abs_diff((track >> 16) & 0xff)
                        + ((hover >> 8) & 0xff).abs_diff((track >> 8) & 0xff)
                        + (hover & 0xff).abs_diff(track & 0xff);
                    assert!(
                        distance >= 24,
                        "{style:?} {mode:?} {school:?} hover 与轨道色差仅 {distance}"
                    );
                }
            }
        }
    }
}
