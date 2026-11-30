use capstan_core::{UNKNOWN_ARTIST, VARIOUS_ARTISTS, artist_keys_str};

use crate::common::{button::TAB_STOP, tooltip};
use crate::platform::*;
use crate::theme;

pub(crate) fn clickable_artists(artist: Option<&str>) -> Vec<&str> {
    artist_keys_str(artist)
        .into_iter()
        .filter(|name| *name != UNKNOWN_ARTIST && *name != VARIOUS_ARTISTS)
        .collect()
}

pub(crate) fn artist_links(
    id: impl Into<SharedString>,
    artist: Option<&str>,
    separator: &'static str,
    on_open: impl Fn(String, &ClickEvent, &mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let id_base = id.clone();
    let names = clickable_artists(artist);
    if names.is_empty() {
        let label = if artist.unwrap_or_default().trim() == VARIOUS_ARTISTS {
            VARIOUS_ARTISTS
        } else {
            UNKNOWN_ARTIST
        };
        return div()
            .id(id)
            .min_w_0()
            .flex_shrink(1.0)
            .overflow_hidden()
            .child(label);
    }

    let mut row = div()
        .id(id)
        .min_w_0()
        .flex_shrink(1.0)
        .flex()
        .items_center()
        .overflow_x_scroll();
    for (index, name) in names.into_iter().enumerate() {
        if index > 0 {
            row = row.child(div().flex_none().child(separator));
        }
        let target = name.to_owned();
        let callback = on_open.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("{id_base}-artist-{index}")))
                .min_w_0()
                .flex_none()
                .min_w(px(24.))
                .max_w(px(180.))
                .truncate()
                .cursor_pointer()
                .hover(|style| style.text_color(theme::text()).underline())
                .tab_index(TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Button)
                .aria_label(format!("打开 {name} 的艺术家页"))
                .tooltip(tooltip::builder(format!("打开 {name} 的艺术家页")))
                .on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    callback(target.clone(), event, window, cx);
                })
                .child(name.to_owned()),
        );
    }
    row
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::{artist_links, clickable_artists};
    use crate::platform::{
        Context, InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
        ParentElement, Render, StatefulInteractiveElement, Styled, TestAppContext, Window, div,
        point, px, test as ui_test,
    };
    use capstan_core::{UNKNOWN_ARTIST, VARIOUS_ARTISTS};

    struct Harness {
        artist: String,
        opened: Rc<RefCell<Vec<String>>>,
        parent_clicks: Rc<RefCell<usize>>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let opened = Rc::clone(&self.opened);
            let parent_clicks = Rc::clone(&self.parent_clicks);
            div()
                .id("artist-harness")
                .tab_group()
                .w(px(240.))
                .h(px(40.))
                .flex()
                .items_center()
                .on_click(move |_, _, _| {
                    *parent_clicks.borrow_mut() += 1;
                })
                .child(
                    artist_links("links", Some(&self.artist), " / ", move |name, _, _, _| {
                        opened.borrow_mut().push(name);
                    })
                    .w(px(240.)),
                )
        }
    }

    #[ui_test]
    fn artist_links_open_exact_names_and_stop_parent_clicks(cx: &mut TestAppContext) {
        cx.update(crate::platform::init);
        let opened = Rc::new(RefCell::new(Vec::new()));
        let parent_clicks = Rc::new(RefCell::new(0));
        let (_, visual) = cx.add_window_view({
            let opened = Rc::clone(&opened);
            let parent_clicks = Rc::clone(&parent_clicks);
            move |_, _| Harness {
                artist: "A/B".into(),
                opened,
                parent_clicks,
            }
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.update(Window::focus_next);
        for _ in 0..2 {
            let keystroke = Keystroke::parse("enter").unwrap();
            visual.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            visual.simulate_event(KeyUpEvent { keystroke });
            visual.update(Window::focus_next);
        }
        assert_eq!(*opened.borrow(), vec!["A", "B"]);
        assert_eq!(*parent_clicks.borrow(), 0);

        opened.borrow_mut().clear();
        visual.simulate_click(point(px(4.), px(20.)), Modifiers::default());
        assert_eq!(*opened.borrow(), vec!["A"]);
        assert_eq!(*parent_clicks.borrow(), 0);
    }

    #[ui_test]
    fn long_artist_lists_keep_every_name_in_the_tab_order(cx: &mut TestAppContext) {
        cx.update(crate::platform::init);
        let artist = (0..48)
            .map(|index| format!("artist{index}"))
            .collect::<Vec<_>>()
            .join("/");
        let opened = Rc::new(RefCell::new(Vec::new()));
        let parent_clicks = Rc::new(RefCell::new(0));
        let (_, visual) = cx.add_window_view({
            let opened = Rc::clone(&opened);
            let parent_clicks = Rc::clone(&parent_clicks);
            move |_, _| Harness {
                artist: artist.clone(),
                opened,
                parent_clicks,
            }
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.update(Window::focus_next);
        for _ in 0..48 {
            let keystroke = Keystroke::parse("enter").unwrap();
            visual.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            visual.simulate_event(KeyUpEvent { keystroke });
            visual.update(Window::focus_next);
        }

        let opened = opened.borrow();
        assert_eq!(opened.len(), 48);
        assert_eq!(opened.first().map(String::as_str), Some("artist0"));
        assert_eq!(opened.last().map(String::as_str), Some("artist47"));
        assert_eq!(*parent_clicks.borrow(), 0);
    }

    #[test]
    fn collaboration_fields_split_only_on_supported_separators() {
        assert_eq!(
            clickable_artists(Some("picco/どーばみん, KMNZ")),
            vec!["picco", "どーばみん", "KMNZ"]
        );
        assert_eq!(
            clickable_artists(Some("カンザキイオリ/25時、ナイトコードで。")),
            vec!["カンザキイオリ", "25時、ナイトコードで。"]
        );
    }

    #[test]
    fn placeholder_and_empty_fields_do_not_create_artist_links() {
        for artist in [
            None,
            Some(""),
            Some(" / , "),
            Some(UNKNOWN_ARTIST),
            Some(VARIOUS_ARTISTS),
        ] {
            assert!(clickable_artists(artist).is_empty(), "{artist:?}");
        }
    }

    #[test]
    fn long_collaboration_lists_keep_every_artist_clickable() {
        let artist = (0..48)
            .map(|index| format!("artist{index}"))
            .collect::<Vec<_>>()
            .join("/");
        let names = clickable_artists(Some(&artist));
        assert_eq!(names.len(), 48);
        assert_eq!(names.first().copied(), Some("artist0"));
        assert_eq!(names.last().copied(), Some("artist47"));
    }
}
