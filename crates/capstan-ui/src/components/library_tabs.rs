use crate::entities::LibraryEntity;
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};
use crate::theme::{self};

fn hover_fill() -> Rgba {
    if theme::flavor() == theme::Flavor::Industrial {
        theme::hover()
    } else {
        theme::cursor()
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
    let hover = hover_fill();
    let (fill, ink) = if theme::is_plain() {
        (theme::raised(), theme::trace())
    } else {
        crate::common::button::chip_colors(true)
    };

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
                .text_color(if selected { ink } else { theme::text_muted() })
                .tab_index(crate::common::button::TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Tab)
                .aria_selected(selected)
                .when(selected, |tab| tab.bg(fill))
                .when(selected && theme::is_plain(), |tab| {
                    tab.shadow(vec![BoxShadow {
                        color: theme::shadow_color().into(),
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
