//! 插件页的紧凑曲目表，标题、艺术家、专辑内联显示，点击即按当前页曲目队列播放。

use std::sync::Arc;

use capstan_plugin_api::MediaItem;

use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::theme;

use super::{
    PluginPageView, item_album_id, item_artist_id_for, item_artist_links, open_plugin_album,
    open_plugin_artist, remote_cover_thumb, track_from_plugin_item,
};

impl PluginPageView {
    pub(super) fn track_table(
        &self,
        index: usize,
        plugin_id: &str,
        items: &[MediaItem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if items.is_empty() {
            return div()
                .py(px(theme::GAP_MD))
                .text_color(theme::text_muted())
                .child("没有曲目。")
                .into_any_element();
        }
        let plugin_name = self
            .current(cx)
            .map_or_else(|| plugin_id.to_owned(), |page| page.plugin_name);
        let current_playing = self.library.read(cx).now_playing();
        let all_items = Arc::new(items.to_vec());
        let mut table = div()
            .flex()
            .flex_col()
            .rounded(px(theme::radius_md()))
            .border_1()
            .border_color(theme::border());
        for (row_index, item) in items.iter().enumerate() {
            let plugin_id = plugin_id.to_owned();
            let item = item.clone();
            let track_id = track_from_plugin_item(&plugin_id, &item).id;
            let is_playing = current_playing == Some(track_id);
            let is_liked = self.library.read(cx).is_liked(cx, track_id);
            let title = item.title.clone();
            let artist_text = item.artist.clone().unwrap_or_default();
            let album_text = item.album.clone().unwrap_or_default();
            let album_id = item_album_id(&item);
            let artist_links_data = item_artist_links(&item);
            let meta = item.duration_ms.map_or_else(String::new, |ms| {
                let total = ms / 1000;
                format!("{}:{:02}", total / 60, total % 60)
            });
            let cover = remote_cover_thumb(
                &self.covers,
                Some(plugin_id.as_str()),
                item.cover_url.as_deref(),
                36.0,
                theme::radius_sm(),
                Glyph::Music,
                cx,
            );
            let click_plugin = plugin_id.clone();
            let click_item = item.clone();
            let click_queue = Arc::clone(&all_items);
            let is_live = item.is_live;

            let sub_line: Option<AnyElement> = if !artist_text.is_empty() || !album_text.is_empty()
            {
                let mut line = div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .overflow_x_hidden()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted());
                if !artist_text.is_empty() {
                    let art_shell = self.shell.clone();
                    let art_toast = self.toast.clone();
                    let art_host = self.host.clone();
                    let art_plugin_id = plugin_id.clone();
                    let art_plugin_name = plugin_name.clone();
                    let links = artist_links_data.clone();
                    line = line.child(crate::components::artist_links::artist_links(
                        format!("plugin-table-artists-{index}-{row_index}"),
                        Some(artist_text.as_str()),
                        " / ",
                        move |name, _, _, cx| {
                            cx.stop_propagation();
                            let known_id = links
                                .iter()
                                .find(|(label, _)| label.trim().eq_ignore_ascii_case(name.trim()))
                                .map(|(_, id)| id.clone())
                                .or_else(|| (links.len() == 1).then(|| links[0].1.clone()));
                            open_plugin_artist(
                                art_plugin_id.clone(),
                                art_plugin_name.clone(),
                                &name,
                                known_id,
                                None,
                                art_host.clone(),
                                art_shell.clone(),
                                Some(art_toast.clone()),
                                cx,
                            );
                        },
                    ));
                }
                if !artist_text.is_empty() && !album_text.is_empty() {
                    line = line.child(div().flex_none().text_color(theme::text_faint()).child("·"));
                }
                if !album_text.is_empty() {
                    let alb_shell = self.shell.clone();
                    let alb_toast = self.toast.clone();
                    let alb_host = self.host.clone();
                    let alb_plugin_id = plugin_id.clone();
                    let alb_plugin_name = plugin_name.clone();
                    let alb_name = album_text.clone();
                    let alb_artist = item.artist.clone();
                    let alb_id = album_id.clone();
                    let alb_cover = item.cover_url.clone();
                    let alb_track_id = item.id.as_str().to_owned();
                    line = line.child(
                        div()
                            .id(ElementId::NamedInteger(
                                SharedString::from(format!("plugin-table-album-{index}")),
                                row_index as u64,
                            ))
                            .min_w_0()
                            .truncate()
                            .cursor_pointer()
                            .hover(|style| style.text_color(theme::text()).underline())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                open_plugin_album(
                                    alb_plugin_id.clone(),
                                    alb_plugin_name.clone(),
                                    &alb_name,
                                    alb_artist.clone(),
                                    alb_cover.clone(),
                                    alb_id.clone(),
                                    Some(alb_track_id.clone()),
                                    alb_host.clone(),
                                    alb_shell.clone(),
                                    Some(alb_toast.clone()),
                                    cx,
                                );
                            })
                            .child(album_text.clone()),
                    );
                }
                Some(line.into_any_element())
            } else {
                None
            };

            let heart_plugin = plugin_id.clone();
            let heart_item_id = item.id.as_str().to_owned();
            let heart_btn = div()
                .id(ElementId::NamedInteger(
                    SharedString::from(format!("plugin-table-like-{index}")),
                    row_index as u64,
                ))
                .flex_none()
                .size(px(28.))
                .rounded(px(theme::radius_sm()))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(if is_liked {
                    theme::like_accent()
                } else {
                    theme::text_faint()
                })
                .hover(|style| style.bg(theme::hover()).text_color(theme::like_accent()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.sync_like(heart_plugin.clone(), heart_item_id.clone(), !is_liked, cx);
                }))
                .child(icon_inherit(
                    if is_liked {
                        Glyph::HeartFilled
                    } else {
                        Glyph::Heart
                    },
                    14.0,
                ));

            table = table.child(
                div()
                    .id(ElementId::NamedInteger(
                        SharedString::from(format!("plugin-track-{index}")),
                        row_index as u64,
                    ))
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_MD))
                    .px(px(theme::GAP_MD))
                    .py(px(theme::GAP_SM))
                    .rounded(px(theme::track_row_radius()))
                    .when(is_playing, |row| row.bg(theme::playing_row_bg()))
                    .when(is_playing && theme::is_industrial(), |row| {
                        row.border_l_2()
                            .border_color(theme::trace())
                            .pl(px(theme::GAP_MD - 2.0))
                    })
                    .cursor_pointer()
                    .when(!(is_playing && theme::aligned_track_table()), |row| {
                        row.hover(|style| style.bg(theme::hover()))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.play_in_queue(
                            click_plugin.clone(),
                            &click_item,
                            click_queue.as_slice(),
                            cx,
                        );
                    }))
                    .child(cover)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(theme::GAP_XS))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(theme::FONT_BODY))
                                            .font_weight(if is_playing {
                                                theme::WEIGHT_SUBTITLE
                                            } else {
                                                theme::WEIGHT_TRACK
                                            })
                                            .text_color(if is_playing {
                                                theme::playing_row_fg()
                                            } else {
                                                theme::text()
                                            })
                                            .child(title),
                                    )
                                    .when(is_live, |row| {
                                        row.child(
                                            div()
                                                .flex_none()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded(px(theme::radius_sm()))
                                                .bg(theme::accent())
                                                .text_color(theme::text_on_accent())
                                                .text_size(px(theme::FONT_MICRO))
                                                .font_weight(theme::WEIGHT_BUTTON)
                                                .child("LIVE"),
                                        )
                                    }),
                            )
                            .when_some(sub_line, ParentElement::child),
                    )
                    .child(heart_btn)
                    .when(!meta.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .w(px(44.))
                                .flex()
                                .justify_end()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_faint())
                                .child(meta),
                        )
                    })
                    .context_menu({
                        let entity = self.self_ref.clone();
                        let menu_item = item.clone();
                        let menu_plugin = plugin_id.clone();
                        let menu_plugin_name = plugin_name.clone();
                        let menu_queue = Arc::clone(&all_items);
                        let menu_shell = self.shell.clone();
                        let menu_toast = self.toast.clone();
                        let menu_host = self.host.clone();
                        move |menu, _, _| {
                            let play_entity = entity.clone();
                            let play_item = menu_item.clone();
                            let play_plugin = menu_plugin.clone();
                            let play_queue = Arc::clone(&menu_queue);

                            let like_entity = entity.clone();
                            let like_id = menu_item.id.as_str().to_owned();
                            let like_plugin = menu_plugin.clone();
                            let like_label = if is_liked { "取消喜欢" } else { "喜欢" };

                            let copy_entity = entity.clone();
                            let copy_id = menu_item.id.as_str().to_owned();

                            let mut menu = menu
                                .item(PopupMenuItem::new("播放").on_click(move |_, _, cx| {
                                    play_entity
                                        .update(cx, |this, cx| {
                                            this.play_in_queue(
                                                play_plugin.clone(),
                                                &play_item,
                                                play_queue.as_slice(),
                                                cx,
                                            );
                                        })
                                        .ok();
                                }))
                                .item(PopupMenuItem::new(like_label).on_click(move |_, _, cx| {
                                    like_entity
                                        .update(cx, |this, cx| {
                                            this.sync_like(
                                                like_plugin.clone(),
                                                like_id.clone(),
                                                !is_liked,
                                                cx,
                                            );
                                        })
                                        .ok();
                                }));

                            let has_album = menu_item
                                .album
                                .as_deref()
                                .is_some_and(|s| !s.trim().is_empty());
                            let has_artist = menu_item
                                .artist
                                .as_deref()
                                .is_some_and(|s| !s.trim().is_empty());
                            if has_album || has_artist {
                                menu = menu.item(PopupMenuItem::separator());
                            }
                            if let Some(alb_name) =
                                menu_item.album.clone().filter(|s| !s.trim().is_empty())
                            {
                                let alb_shell = menu_shell.clone();
                                let alb_toast = menu_toast.clone();
                                let alb_host = menu_host.clone();
                                let alb_plugin = menu_plugin.clone();
                                let alb_plugin_name = menu_plugin_name.clone();
                                let alb_artist = menu_item.artist.clone();
                                let alb_id = item_album_id(&menu_item);
                                let alb_cover = menu_item.cover_url.clone();
                                let alb_track_id = menu_item.id.as_str().to_owned();
                                menu = menu.item(PopupMenuItem::new("查看专辑").on_click(
                                    move |_, _, cx| {
                                        open_plugin_album(
                                            alb_plugin.clone(),
                                            alb_plugin_name.clone(),
                                            &alb_name,
                                            alb_artist.clone(),
                                            alb_cover.clone(),
                                            alb_id.clone(),
                                            Some(alb_track_id.clone()),
                                            alb_host.clone(),
                                            alb_shell.clone(),
                                            Some(alb_toast.clone()),
                                            cx,
                                        );
                                    },
                                ));
                            }
                            if let Some(art_name) = menu_item.artist.as_deref().and_then(|s| {
                                crate::components::artist_links::clickable_artists(Some(s))
                                    .into_iter()
                                    .next()
                                    .map(str::to_owned)
                            }) {
                                let art_shell = menu_shell.clone();
                                let art_toast = menu_toast.clone();
                                let art_host = menu_host.clone();
                                let art_plugin = menu_plugin.clone();
                                let art_plugin_name = menu_plugin_name.clone();
                                let art_id = item_artist_id_for(&menu_item, &art_name);
                                menu = menu.item(PopupMenuItem::new("查看艺术家").on_click(
                                    move |_, _, cx| {
                                        open_plugin_artist(
                                            art_plugin.clone(),
                                            art_plugin_name.clone(),
                                            &art_name,
                                            art_id.clone(),
                                            None,
                                            art_host.clone(),
                                            art_shell.clone(),
                                            Some(art_toast.clone()),
                                            cx,
                                        );
                                    },
                                ));
                            }

                            menu.item(PopupMenuItem::separator()).item(
                                PopupMenuItem::new("复制曲目 ID").on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_id.clone(),
                                    ));
                                    copy_entity
                                        .update(cx, |this, cx| {
                                            this.toast.update(cx, |toast, cx| {
                                                toast.show_plain("已复制曲目 ID", cx);
                                            });
                                        })
                                        .ok();
                                }),
                            )
                        }
                    }),
            );
        }
        table.into_any_element()
    }
}
