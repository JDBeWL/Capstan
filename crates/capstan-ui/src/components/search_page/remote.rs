//! 流媒体插件搜索结果的分区渲染：与本地搜索保持一致的「最佳结果 + 艺术家/专辑/歌单 + 歌曲表格」布局。

use super::*;

impl SearchPage {
    pub(super) fn open_remote_detail(
        &self,
        plugin_id: &str,
        plugin_name: &str,
        item: &MediaItem,
        cx: &mut App,
    ) {
        let kind_label = match item.kind {
            MediaKind::Artist => "艺术家",
            MediaKind::Album => "专辑",
            MediaKind::Playlist | MediaKind::Folder => "歌单",
            MediaKind::Track | MediaKind::Radio | MediaKind::Unknown => return,
        };
        let subtitle = match item.kind {
            MediaKind::Album => item.artist.clone().or_else(|| item.subtitle.clone()),
            MediaKind::Artist | MediaKind::Playlist | MediaKind::Folder => item.subtitle.clone(),
            MediaKind::Track | MediaKind::Radio | MediaKind::Unknown => None,
        };
        let detail = PluginDetailRef {
            plugin_id: plugin_id.to_owned(),
            plugin_name: plugin_name.to_owned(),
            node_id: item.id.as_str().to_owned(),
            title: item.title.clone(),
            subtitle,
            cover_url: item.cover_url.clone(),
            kind_label: kind_label.to_owned(),
        };
        self.shell
            .update(cx, |shell, cx| shell.open_plugin_detail(detail, cx));
    }

    pub(super) fn remote_section(
        &mut self,
        query: &str,
        usable: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_remote(query, cx);
        let (all_sources, target_plugin) = self.effective_remote_target(cx);
        if !all_sources && target_plugin.is_none() {
            return div().into_any_element();
        }
        let streaming_primary = target_plugin.is_some();
        let embedded_in_local = self.prefers_local_track_list(cx);
        if self.remote_results.is_empty()
            && !self.remote_loading
            && self.remote_error.is_none()
            && !streaming_primary
        {
            return div().into_any_element();
        }

        if let Some(error) = &self.remote_error {
            return div()
                .flex_none()
                .w_full()
                .px(px(theme::PAGE_PAD))
                .pb(px(theme::GAP_XL))
                .child(
                    div()
                        .p(px(theme::GAP_MD))
                        .rounded(px(theme::radius_md()))
                        .bg(theme::elevated())
                        .border_1()
                        .border_color(theme::border())
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child(format!("搜索失败：{error}")),
                )
                .into_any_element();
        }

        if self.remote_loading && self.remote_results.is_empty() {
            let source_label = target_plugin
                .as_ref()
                .map_or("流媒体来源", |(_, name)| name.as_str());
            return div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(theme::GAP_SM))
                .w_full()
                .px(px(theme::PAGE_PAD))
                .pb(px(theme::GAP_XL))
                .child(
                    div()
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text_muted())
                        .child(format!("正在 {source_label} 中搜索…")),
                )
                .child(div().max_w(px(360.)).child(
                    crate::common::anim::unknown_progress_with_motion(cx.reduce_motion()),
                ))
                .into_any_element();
        }

        if self.remote_results.is_empty() && !self.remote_loading {
            if streaming_primary {
                return render::no_results(self.library.clone(), window, cx).into_any_element();
            }
            return div().into_any_element();
        }

        let groups = self.remote_results.clone();
        if streaming_primary {
            let Some(group) = groups.first() else {
                return div().into_any_element();
            };
            return self.remote_full_group(group, query, usable, false, cx);
        }

        if embedded_in_local {
            return self.remote_embedded_extensions(&groups, query, cx);
        }

        let mut container = div()
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(theme::GAP_XL));
        for group in &groups {
            container = container.child(self.remote_full_group(group, query, usable, true, cx));
        }
        container.into_any_element()
    }

    fn remote_full_group(
        &self,
        group: &PluginSearchGroup,
        query: &str,
        usable: f32,
        show_source_banner: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let partitioned = partition_plugin_items(&group.items, query);
        let mut root = div().flex_none().flex().flex_col().w_full();

        if show_source_banner {
            root = root.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .px(px(theme::PAGE_PAD))
                    .pb(px(theme::GAP_MD))
                    .child(crate::common::section::eyebrow("Streaming"))
                    .child(
                        div()
                            .text_size(px(theme::FONT_TITLE))
                            .font_weight(theme::WEIGHT_TITLE)
                            .text_color(theme::text())
                            .child(group.plugin_name.clone()),
                    ),
            );
        }

        let mut group_blocks: Vec<AnyElement> = Vec::new();
        if !partitioned.artists.is_empty() {
            group_blocks.push(self.remote_group_column(
                &group.plugin_id,
                &group.plugin_name,
                RemoteGroupKind::Artist,
                &partitioned.artists,
                cx,
            ));
        }
        if !partitioned.albums.is_empty() {
            group_blocks.push(self.remote_group_column(
                &group.plugin_id,
                &group.plugin_name,
                RemoteGroupKind::Album,
                &partitioned.albums,
                cx,
            ));
        }
        if !partitioned.playlists.is_empty() {
            group_blocks.push(self.remote_group_column(
                &group.plugin_id,
                &group.plugin_name,
                RemoteGroupKind::Playlist,
                &partitioned.playlists,
                cx,
            ));
        }

        let groups_count = group_blocks.len();
        let groups_el = if group_columns(usable, groups_count) == 1 {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(theme::GAP_XL))
                .children(group_blocks)
        } else {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .gap(px(theme::GAP_XL))
                .items_start()
                .children(group_blocks)
        };

        let top_band = match partitioned.best_match.as_ref() {
            Some(best) if results_side_by_side(usable, groups_count) => div()
                .flex_none()
                .flex()
                .w_full()
                .px(px(theme::PAGE_PAD))
                .pb(px(theme::GAP_XL))
                .gap(px(theme::GAP_XL))
                .items_start()
                .child(self.remote_top_column(
                    &group.plugin_id,
                    &group.plugin_name,
                    best,
                    false,
                    cx,
                ))
                .child(groups_el)
                .into_any_element(),
            Some(best) => div()
                .flex_none()
                .flex()
                .flex_col()
                .w_full()
                .px(px(theme::PAGE_PAD))
                .pb(px(theme::GAP_XL))
                .gap(px(theme::GAP_MD))
                .child(self.remote_top_column(&group.plugin_id, &group.plugin_name, best, true, cx))
                .when(groups_count > 0, |body| body.child(groups_el.w_full()))
                .into_any_element(),
            None if groups_count > 0 => div()
                .flex_none()
                .flex()
                .flex_col()
                .w_full()
                .px(px(theme::PAGE_PAD))
                .pb(px(theme::GAP_XL))
                .child(groups_el.w_full())
                .into_any_element(),
            None => div().into_any_element(),
        };
        root = root.child(top_band);

        if !partitioned.tracks.is_empty() {
            root = root.child(self.remote_tracks_table(
                &group.plugin_id,
                &group.plugin_name,
                &partitioned.tracks,
                cx,
            ));
        }

        root.into_any_element()
    }

    fn remote_top_column(
        &self,
        plugin_id: &str,
        plugin_name: &str,
        item: &MediaItem,
        fill: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut col = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD))
            .child(render::plain_header("最佳结果"));
        col = if fill { col.w_full() } else { col.w(px(TOP_W)) };
        col.child(self.remote_top_card(plugin_id, plugin_name, item, cx))
            .into_any_element()
    }

    fn remote_top_card(
        &self,
        plugin_id: &str,
        plugin_name: &str,
        item: &MediaItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_artist = item.kind == MediaKind::Artist;
        let is_track = is_playable_media(item);
        let cover_radius = if is_artist && !theme::is_industrial() {
            TOP_COVER / 2.0
        } else {
            theme::radius_md()
        };
        let fallback_glyph = match item.kind {
            MediaKind::Artist => Glyph::Artist,
            MediaKind::Album => Glyph::Album,
            MediaKind::Playlist | MediaKind::Folder => Glyph::List,
            MediaKind::Track | MediaKind::Radio | MediaKind::Unknown => Glyph::Music,
        };
        let cover = plugin_page::remote_cover_thumb(
            &self.covers,
            item.cover_url.as_deref(),
            TOP_COVER,
            cover_radius,
            fallback_glyph,
            cx,
        );
        let kind_tag = match item.kind {
            MediaKind::Artist => Some("艺术家"),
            MediaKind::Album => Some("专辑"),
            MediaKind::Playlist | MediaKind::Folder => Some("歌单"),
            MediaKind::Track | MediaKind::Radio | MediaKind::Unknown => None,
        };
        let subtitle = match item.kind {
            MediaKind::Artist => item.subtitle.clone().unwrap_or_else(|| "艺术家".to_owned()),
            MediaKind::Album => item
                .artist
                .clone()
                .or_else(|| item.subtitle.clone())
                .unwrap_or_else(|| "专辑".to_owned()),
            MediaKind::Playlist | MediaKind::Folder => {
                item.subtitle.clone().unwrap_or_else(|| "歌单".to_owned())
            }
            MediaKind::Track | MediaKind::Radio | MediaKind::Unknown => item
                .artist
                .clone()
                .or_else(|| item.album.clone())
                .unwrap_or_default(),
        };
        let tip = if subtitle.is_empty() {
            item.title.clone()
        } else {
            format!("{} │ {subtitle}", item.title)
        };

        let click_plugin = plugin_id.to_owned();
        let click_name = plugin_name.to_owned();
        let click_item = item.clone();

        let cover_box = div()
            .relative()
            .flex_none()
            .child(cover)
            .when(is_track, |box_el| {
                box_el.child(
                    crate::components::play_badge_visual(38.)
                        .absolute()
                        .right(px(theme::GAP_SM))
                        .bottom(px(theme::GAP_SM)),
                )
            });

        div()
            .id(ElementId::Name(SharedString::from(format!(
                "search-remote-top-{plugin_id}-{}",
                item.id
            ))))
            .flex_none()
            .w_full()
            .flex()
            .items_center()
            .gap(px(theme::GAP_MD))
            .p(px(theme::GAP_MD))
            .bg(theme::elevated())
            .when(theme::is_textured(), |el| {
                el.rounded(px(theme::radius_lg()))
                    .border_1()
                    .border_color(theme::border())
                    .shadow(theme::card_shadow())
            })
            .when(!theme::is_textured(), |el| {
                el.rounded(px(theme::radius_md()))
            })
            .cursor_pointer()
            .hover(|style| style.bg(theme::hover()))
            .tooltip(crate::common::tooltip::builder(tip))
            .on_click(cx.listener(move |this, _, _, cx| {
                if is_playable_media(&click_item) {
                    this.play_remote(click_plugin.clone(), &click_item, cx);
                } else {
                    this.open_remote_detail(&click_plugin, &click_name, &click_item, cx);
                }
            }))
            .child(cover_box)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(theme::GAP_XS))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(theme::FONT_TITLE))
                            .font_weight(theme::WEIGHT_TITLE)
                            .text_color(theme::text())
                            .truncate()
                            .child(item.title.clone()),
                    )
                    .when(!subtitle.is_empty(), |col| {
                        col.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .truncate()
                                .child(subtitle),
                        )
                    })
                    .when_some(kind_tag, |col, tag| {
                        col.child(
                            div()
                                .flex_none()
                                .self_start()
                                .mt(px(2.))
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(theme::radius_sm()))
                                .bg(theme::tag_bg())
                                .text_color(theme::tag_fg())
                                .text_size(px(theme::FONT_MICRO))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .child(tag),
                        )
                    }),
            )
            .into_any_element()
    }

    fn remote_group_column(
        &self,
        plugin_id: &str,
        plugin_name: &str,
        kind: RemoteGroupKind,
        items: &[MediaItem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (title, expanded) = match kind {
            RemoteGroupKind::Artist => ("艺术家", self.expanded_artists),
            RemoteGroupKind::Album => ("专辑", self.expanded_albums),
            RemoteGroupKind::Playlist => ("歌单", self.expanded_playlists),
        };
        let mut header = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_MD))
            .child(render::plain_header(title));

        if items.len() > BLOCK_MAX {
            let toggle_id = SharedString::from(format!("search-remote-more-{plugin_id}-{title}"));
            header = header.child(
                div()
                    .id(toggle_id)
                    .flex_none()
                    .cursor_pointer()
                    .mx(px(-4.))
                    .px(px(4.))
                    .text_size(px(theme::FONT_CAPTION))
                    .font_weight(theme::WEIGHT_BUTTON)
                    .text_color(theme::text())
                    .hover(|style| style.bg(theme::elevated()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match kind {
                            RemoteGroupKind::Artist => {
                                this.expanded_artists = !this.expanded_artists;
                            }
                            RemoteGroupKind::Album => {
                                this.expanded_albums = !this.expanded_albums;
                            }
                            RemoteGroupKind::Playlist => {
                                this.expanded_playlists = !this.expanded_playlists;
                            }
                        }
                        cx.notify();
                    }))
                    .child(if expanded { "收起" } else { "查看全部" }),
            );
        }

        let visible_limit = if expanded { items.len() } else { BLOCK_MAX };
        let mut col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XS))
            .child(header);
        for (index, item) in items.iter().take(visible_limit).enumerate() {
            col = col.child(self.remote_group_row(plugin_id, plugin_name, kind, index, item, cx));
        }
        col.into_any_element()
    }

    fn remote_group_row(
        &self,
        plugin_id: &str,
        plugin_name: &str,
        kind: RemoteGroupKind,
        index: usize,
        item: &MediaItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (radius, glyph, prefix, menu_label) = match kind {
            RemoteGroupKind::Artist => (
                theme::radius_pill(),
                Glyph::Artist,
                "search-remote-artist",
                format!("打开艺术家 {}", item.title),
            ),
            RemoteGroupKind::Album => (
                theme::radius_md(),
                Glyph::Album,
                "search-remote-album",
                format!("打开专辑《{}》", item.title),
            ),
            RemoteGroupKind::Playlist => (
                theme::radius_md(),
                Glyph::List,
                "search-remote-playlist",
                format!("打开歌单「{}」", item.title),
            ),
        };
        let cover = plugin_page::remote_cover_thumb(
            &self.covers,
            item.cover_url.as_deref(),
            ROW_THUMB,
            radius,
            glyph,
            cx,
        );
        let meta = item
            .subtitle
            .clone()
            .or_else(|| item.artist.clone())
            .unwrap_or_default();
        let tip = if meta.is_empty() {
            item.title.clone()
        } else {
            format!("{} │ {meta}", item.title)
        };

        let click_plugin = plugin_id.to_owned();
        let click_name = plugin_name.to_owned();
        let click_item = item.clone();

        let menu_entity = self.self_ref.clone();
        let menu_plugin = plugin_id.to_owned();
        let menu_name = plugin_name.to_owned();
        let menu_item = item.clone();

        div()
            .id(ElementId::Name(SharedString::from(format!(
                "{prefix}-{plugin_id}-{index}-{}",
                item.id
            ))))
            .flex_none()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM))
            .p(px(theme::GAP_XS))
            .rounded(px(theme::radius_md()))
            .cursor_pointer()
            .hover(|style| style.bg(theme::hover()))
            .tooltip(crate::common::tooltip::builder(tip))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_remote_detail(&click_plugin, &click_name, &click_item, cx);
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
                            .w_full()
                            .min_w_0()
                            .text_size(px(theme::FONT_BODY))
                            .text_color(theme::text())
                            .truncate()
                            .child(item.title.clone()),
                    )
                    .when(!meta.is_empty(), |col| {
                        col.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_faint())
                                .truncate()
                                .child(meta),
                        )
                    }),
            )
            .context_menu(move |menu, _, _| {
                let entity = menu_entity.clone();
                let pid = menu_plugin.clone();
                let pname = menu_name.clone();
                let target = menu_item.clone();
                menu.item(crate::common::menu::long_item(menu_label.clone()).on_click(
                    move |_, _, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.open_remote_detail(&pid, &pname, &target, cx);
                        });
                    },
                ))
            })
            .into_any_element()
    }

    fn remote_tracks_table(
        &self,
        plugin_id: &str,
        plugin_name: &str,
        tracks: &[MediaItem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let breakpoint = self.shell.read(cx).breakpoint();
        let show_album_col = breakpoint != Breakpoint::Narrow;
        let row_height = self.shell.read(cx).row_height();
        let two_lines = self.shell.read(cx).density() == crate::shell::Density::Comfortable;
        let thumb_size = if two_lines { 38.0 } else { 28.0 };
        let current_playing = self.library.read(cx).now_playing();

        let play_plugin = plugin_id.to_owned();
        let first_track = tracks[0].clone();

        let header = div()
            .flex_none()
            .flex()
            .items_end()
            .justify_between()
            .gap(px(theme::GAP_MD))
            .px(px(theme::PAGE_PAD))
            .pb(px(theme::GAP_SM))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(theme::GAP_SM))
                    .child(render::plain_header("歌曲"))
                    .child(
                        div()
                            .font(theme::field_font())
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_faint())
                            .child(format!("{} 首", thousands(tracks.len()))),
                    ),
            )
            .child(
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "search-remote-play-all-{plugin_id}"
                    ))))
                    .px(px(14.))
                    .py(px(6.))
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::accent())
                    .text_color(theme::text_on_accent())
                    .text_size(px(theme::FONT_CAPTION))
                    .font_weight(theme::WEIGHT_BUTTON)
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .cursor_pointer()
                    .hover(|style| style.opacity(0.9))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.play_remote(play_plugin.clone(), &first_track, cx);
                    }))
                    .child(icon_inherit(Glyph::Play, 12.))
                    .child("播放全部"),
            );

        let columns_bar = remote_columns_header(show_album_col, thumb_size);

        let mut rows = div()
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .px(px(theme::PAGE_PAD - theme::ROW_PAD_LEFT).max(px(0.)))
            .pb(px(theme::GAP_XL * 1.5))
            .child(columns_bar);

        for (index, item) in tracks.iter().enumerate() {
            rows = rows.child(self.remote_track_row(
                index,
                plugin_id,
                plugin_name,
                item,
                current_playing,
                row_height,
                two_lines,
                thumb_size,
                show_album_col,
                cx,
            ));
        }

        div()
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .child(header)
            .child(rows)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_track_row(
        &self,
        index: usize,
        plugin_id: &str,
        plugin_name: &str,
        item: &MediaItem,
        current_playing: Option<TrackId>,
        row_height: f32,
        two_lines: bool,
        thumb_size: f32,
        show_album_col: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let plain = theme::is_plain();
        let industrial = theme::is_industrial();
        let track_id = plugin_page::track_from_plugin_item(plugin_id, item).id;
        let is_playing = current_playing == Some(track_id);
        let is_liked = self.library.read(cx).is_liked(cx, track_id);

        let item_id = item.id.as_str().to_owned();
        let title = item.title.clone();
        let artist = item.artist.clone().unwrap_or_default();
        let album = item.album.clone().unwrap_or_default();
        let album_id = plugin_page::item_album_id(item);
        let item_cover = item.cover_url.clone();
        let duration = item
            .duration_ms
            .map_or_else(String::new, |ms| format_duration(Duration::from_millis(ms)));

        let group: SharedString = format!("search-remote-row-{plugin_id}-{index}").into();
        let row_bg = if is_playing && !industrial {
            theme::active_row_bg()
        } else {
            theme::transparent()
        };
        let title_color = if is_playing && !industrial {
            theme::active_row_fg()
        } else {
            theme::text()
        };
        let title_weight = if is_playing {
            theme::WEIGHT_SUBTITLE
        } else {
            theme::WEIGHT_TRACK
        };

        let cover = plugin_page::remote_cover_thumb(
            &self.covers,
            item_cover.as_deref(),
            thumb_size,
            theme::radius_sm(),
            Glyph::Music,
            cx,
        );

        let index_cell: AnyElement = if is_playing {
            let badge = if plain {
                div()
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::active_row_fg())
                    .child(format!("{}", index + 1))
                    .into_any_element()
            } else if theme::is_textured() {
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(28.))
                    .h(px(20.))
                    .child(crate::common::shittim::skewed_plate(
                        crate::common::shittim::SkewPlateSpec {
                            top: theme::accent(),
                            bottom: theme::accent_hover(),
                            bevel: theme::border_strong(),
                            outline: None,
                            bevel_px: 0.0,
                            specular: false,
                        },
                    ))
                    .child(
                        div()
                            .relative()
                            .font(theme::field_font())
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_on_accent())
                            .child(format!("{}", index + 1)),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(24.))
                    .h(px(18.))
                    .bg(theme::accent())
                    .relative()
                    .child(crate::common::ornament::cut_br(theme::CUT_SM, theme::bg()))
                    .child(
                        div()
                            .font(theme::field_font())
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_on_accent())
                            .child(format!("{}", index + 1)),
                    )
                    .into_any_element()
            };
            div()
                .flex_none()
                .w(px(REMOTE_INDEX_COL_W))
                .flex()
                .justify_end()
                .pr(px(theme::ROW_INDEX_GAP))
                .child(badge)
                .into_any_element()
        } else {
            div()
                .flex_none()
                .relative()
                .w(px(REMOTE_INDEX_COL_W))
                .flex()
                .items_center()
                .justify_end()
                .pr(px(theme::ROW_INDEX_GAP))
                .child(
                    div()
                        .font(theme::field_font())
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text_faint())
                        .group_hover(group.clone(), |style| style.opacity(0.0))
                        .child(format!("{}", index + 1)),
                )
                .child(
                    div()
                        .absolute()
                        .right(px(theme::ROW_INDEX_GAP))
                        .top(relative(0.5))
                        .mt(px(-6.))
                        .size(px(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(0.0)
                        .group_hover(group.clone(), |style| style.opacity(1.0))
                        .child(icon(Glyph::Play, 10., theme::text())),
                )
                .into_any_element()
        };

        let artist_el = (!artist.is_empty()).then(|| {
            let art_shell = self.shell.clone();
            let art_toast = self.toast.clone();
            let art_host = self.plugin_host.clone();
            let art_plugin_id = plugin_id.to_owned();
            let art_plugin_name = plugin_name.to_owned();
            let art_item = item.clone();
            crate::components::artist_links::artist_links(
                format!("search-remote-track-artist-{plugin_id}-{index}"),
                Some(&artist),
                " / ",
                move |name, _, _, cx| {
                    let known_id = plugin_page::item_artist_id_for(&art_item, &name);
                    plugin_page::open_plugin_artist(
                        art_plugin_id.clone(),
                        art_plugin_name.clone(),
                        &name,
                        known_id,
                        Some(art_item.id.as_str().to_owned()),
                        art_host.clone(),
                        art_shell.clone(),
                        Some(art_toast.clone()),
                        cx,
                    );
                },
            )
            .text_size(px(theme::FONT_CAPTION))
            .text_color(theme::text_muted())
            .into_any_element()
        });

        let title_block = if two_lines {
            div()
                .flex_1()
                .min_w_0()
                .pr(px(theme::GAP_MD))
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_XS))
                        .min_w_0()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme::FONT_TRACK))
                                .font_weight(title_weight)
                                .text_color(title_color)
                                .child(title),
                        )
                        .when(item.is_live, |line| {
                            line.child(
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
                .when_some(artist_el, ParentElement::child)
        } else {
            div()
                .flex_1()
                .min_w_0()
                .pr(px(theme::GAP_MD))
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink(1.0)
                        .truncate()
                        .text_size(px(theme::FONT_TRACK))
                        .font_weight(title_weight)
                        .text_color(title_color)
                        .child(title),
                )
                .when_some(artist_el, |line, artist_node| {
                    line.child(div().min_w_0().flex_shrink(2.0).child(artist_node))
                })
        };

        let album_cell = show_album_col.then(|| {
            let mut cell = div()
                .flex_none()
                .w(px(REMOTE_ALBUM_COL_W))
                .pl(px(theme::GAP_MD))
                .pr(px(theme::GAP_MD))
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted());
            if album.is_empty() {
                cell = cell.child(div().min_w_0().truncate().child("—"));
            } else {
                let alb_shell = self.shell.clone();
                let alb_toast = self.toast.clone();
                let alb_host = self.plugin_host.clone();
                let alb_plugin_id = plugin_id.to_owned();
                let alb_plugin_name = plugin_name.to_owned();
                let alb_title = album.clone();
                let alb_artist = (!artist.is_empty()).then(|| artist.clone());
                let alb_cover = item_cover.clone();
                let alb_known_id = album_id.clone();
                let alb_track_id = item_id.clone();
                cell = cell.child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "search-remote-track-album-{plugin_id}-{index}"
                        ))))
                        .min_w_0()
                        .truncate()
                        .cursor_pointer()
                        .hover(|style| style.text_color(theme::text()).underline())
                        .tooltip(crate::common::tooltip::builder(format!(
                            "打开专辑《{album}》"
                        )))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            plugin_page::open_plugin_album(
                                alb_plugin_id.clone(),
                                alb_plugin_name.clone(),
                                &alb_title,
                                alb_artist.clone(),
                                alb_cover.clone(),
                                alb_known_id.clone(),
                                Some(alb_track_id.clone()),
                                alb_host.clone(),
                                alb_shell.clone(),
                                Some(alb_toast.clone()),
                                cx,
                            );
                        })
                        .child(album.clone()),
                );
            }
            cell
        });

        let like_plugin = plugin_id.to_owned();
        let like_item_id = item_id.clone();
        let like_cell = div()
            .flex_none()
            .w(px(REMOTE_LIKE_COL_W))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "search-remote-track-like-{plugin_id}-{index}"
                    ))))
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
                    .hover(|style| {
                        style.bg(theme::elevated()).text_color(if is_liked {
                            theme::like_accent()
                        } else {
                            theme::text()
                        })
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.sync_remote_like(
                            like_plugin.clone(),
                            like_item_id.clone(),
                            !is_liked,
                            cx,
                        );
                    }))
                    .child(icon_inherit(
                        if is_liked {
                            Glyph::HeartFilled
                        } else {
                            Glyph::Heart
                        },
                        14.,
                    )),
            );

        let click_plugin = plugin_id.to_owned();
        let click_item = item.clone();

        let menu_entity = self.self_ref.clone();
        let menu_plugin_id = plugin_id.to_owned();
        let menu_plugin_name = plugin_name.to_owned();
        let menu_item = item.clone();
        let menu_shell = self.shell.clone();
        let menu_toast = self.toast.clone();
        let menu_host = self.plugin_host.clone();
        let menu_album = (!album.is_empty()).then_some((album, album_id, item_cover));
        let first_artist = crate::components::artist_links::clickable_artists(Some(&artist))
            .into_iter()
            .next()
            .map(str::to_owned);
        let menu_artist = first_artist.map(|name| {
            let known_id = plugin_page::item_artist_id_for(item, &name);
            (name, known_id)
        });
        let menu_track_id = item_id;

        div()
            .id(ElementId::Name(SharedString::from(format!(
                "search-remote-{plugin_id}-{index}-{}",
                item.id
            ))))
            .group(group)
            .relative()
            .h(px(row_height))
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .pl(px(theme::ROW_PAD_LEFT))
            .pr(px(theme::GAP_MD))
            .when(plain, |el| el.rounded(px(theme::radius_md())))
            .when(!plain, |el| {
                el.border_b_1().border_color(theme::border_soft())
            })
            .bg(row_bg)
            .cursor_pointer()
            .hover(move |style| {
                if is_playing && !industrial {
                    style.bg(theme::active_row_bg())
                } else {
                    style.bg(theme::hover())
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.play_remote(click_plugin.clone(), &click_item, cx);
            }))
            .child(index_cell)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_MD))
                    .child(cover)
                    .child(title_block),
            )
            .children(album_cell)
            .child(like_cell)
            .child(
                div()
                    .flex_none()
                    .w(px(theme::COLUMN_TIME_W))
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(duration),
            )
            .context_menu(move |menu, _, _| {
                let play_entity = menu_entity.clone();
                let play_item = menu_item.clone();
                let play_plugin = menu_plugin_id.clone();

                let like_entity = menu_entity.clone();
                let like_id = menu_track_id.clone();
                let like_plugin = menu_plugin_id.clone();

                let mut menu = menu
                    .item(PopupMenuItem::new("播放").on_click(move |_, _, cx| {
                        play_entity
                            .update(cx, |this, cx| {
                                this.play_remote(play_plugin.clone(), &play_item, cx);
                            })
                            .ok();
                    }))
                    .item(
                        PopupMenuItem::new(if is_liked { "取消喜欢" } else { "喜欢" }).on_click(
                            move |_, _, cx| {
                                like_entity
                                    .update(cx, |this, cx| {
                                        this.sync_remote_like(
                                            like_plugin.clone(),
                                            like_id.clone(),
                                            !is_liked,
                                            cx,
                                        );
                                    })
                                    .ok();
                            },
                        ),
                    );

                if menu_album.is_some() || menu_artist.is_some() {
                    menu = menu.separator();
                }
                if let Some((alb_title, al_id, alb_cover)) = menu_album.clone() {
                    let alb_shell = menu_shell.clone();
                    let alb_toast = menu_toast.clone();
                    let alb_host = menu_host.clone();
                    let pid = menu_plugin_id.clone();
                    let pname = menu_plugin_name.clone();
                    let subtitle = menu_artist.as_ref().map(|(name, _)| name.clone());
                    let tid = menu_track_id.clone();
                    menu = menu.item(
                        crate::common::menu::long_item(format!("查看专辑《{alb_title}》"))
                            .on_click(move |_, _, cx| {
                                plugin_page::open_plugin_album(
                                    pid.clone(),
                                    pname.clone(),
                                    &alb_title,
                                    subtitle.clone(),
                                    alb_cover.clone(),
                                    al_id.clone(),
                                    Some(tid.clone()),
                                    alb_host.clone(),
                                    alb_shell.clone(),
                                    Some(alb_toast.clone()),
                                    cx,
                                );
                            }),
                    );
                }
                if let Some((art_title, aid)) = menu_artist.clone() {
                    let art_shell = menu_shell.clone();
                    let art_toast = menu_toast.clone();
                    let art_host = menu_host.clone();
                    let pid = menu_plugin_id.clone();
                    let pname = menu_plugin_name.clone();
                    let tid = menu_track_id.clone();
                    menu = menu.item(
                        crate::common::menu::long_item(format!("查看艺术家 {art_title}")).on_click(
                            move |_, _, cx| {
                                plugin_page::open_plugin_artist(
                                    pid.clone(),
                                    pname.clone(),
                                    &art_title,
                                    aid.clone(),
                                    Some(tid.clone()),
                                    art_host.clone(),
                                    art_shell.clone(),
                                    Some(art_toast.clone()),
                                    cx,
                                );
                            },
                        ),
                    );
                }
                menu
            })
            .into_any_element()
    }

    /// 嵌在本地曲目列表上方的精简插件扩展区块：展示命中的艺术家/专辑/歌单入口与前 5 首曲目。
    fn remote_embedded_extensions(
        &self,
        groups: &[PluginSearchGroup],
        query: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut section = div()
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .px(px(theme::PAGE_PAD))
            .pb(px(theme::GAP_LG))
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::GAP_SM))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme::GAP_SM))
                            .child(crate::common::section::eyebrow("Extensions"))
                            .child(
                                div()
                                    .text_size(px(theme::FONT_TITLE))
                                    .font_weight(theme::WEIGHT_TITLE)
                                    .child("插件来源"),
                            ),
                    )
                    .child(
                        div()
                            .id("search-extensions-expand-all")
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(theme::radius_sm()))
                            .bg(theme::elevated())
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.scope_tab = SearchScopeTab::AllSources;
                                this.remote_key = None;
                                this.scroll.set_offset(point(px(0.), px(0.)));
                                cx.notify();
                            }))
                            .child("查看全部来源"),
                    ),
            );

        for group in groups {
            let partitioned = partition_plugin_items(&group.items, query);
            let mut block = div().flex().flex_col().gap(px(theme::GAP_XS)).child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(group.plugin_name.clone()),
            );

            let highlights: Vec<(RemoteGroupKind, &MediaItem)> = partitioned
                .artists
                .iter()
                .take(2)
                .map(|item| (RemoteGroupKind::Artist, item))
                .chain(
                    partitioned
                        .albums
                        .iter()
                        .take(2)
                        .map(|item| (RemoteGroupKind::Album, item)),
                )
                .chain(
                    partitioned
                        .playlists
                        .iter()
                        .take(1)
                        .map(|item| (RemoteGroupKind::Playlist, item)),
                )
                .collect();

            if !highlights.is_empty() {
                let mut chips = div().flex().flex_wrap().gap(px(theme::GAP_SM));
                for (index, (kind, item)) in highlights.into_iter().enumerate() {
                    let (radius, glyph, badge) = match kind {
                        RemoteGroupKind::Artist => (theme::radius_pill(), Glyph::Artist, "艺术家"),
                        RemoteGroupKind::Album => (theme::radius_sm(), Glyph::Album, "专辑"),
                        RemoteGroupKind::Playlist => (theme::radius_sm(), Glyph::List, "歌单"),
                    };
                    let cover = plugin_page::remote_cover_thumb(
                        &self.covers,
                        item.cover_url.as_deref(),
                        26.0,
                        radius,
                        glyph,
                        cx,
                    );
                    let pid = group.plugin_id.clone();
                    let pname = group.plugin_name.clone();
                    let target = item.clone();
                    chips = chips.child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "search-ext-chip-{}-{index}-{}",
                                group.plugin_id, item.id
                            ))))
                            .flex()
                            .items_center()
                            .gap(px(theme::GAP_XS))
                            .px(px(theme::GAP_SM))
                            .py(px(4.))
                            .rounded(px(theme::radius_md()))
                            .bg(theme::elevated())
                            .border_1()
                            .border_color(theme::border())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::hover()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_remote_detail(&pid, &pname, &target, cx);
                            }))
                            .child(cover)
                            .child(
                                div()
                                    .max_w(px(160.))
                                    .truncate()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text())
                                    .child(item.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::FONT_MICRO))
                                    .text_color(theme::text_faint())
                                    .child(badge),
                            ),
                    );
                }
                block = block.child(chips);
            }

            for (index, item) in partitioned.tracks.iter().take(5).enumerate() {
                block = block.child(self.remote_track_row(
                    index,
                    &group.plugin_id,
                    &group.plugin_name,
                    item,
                    self.library.read(cx).now_playing(),
                    44.0,
                    true,
                    32.0,
                    false,
                    cx,
                ));
            }
            section = section.child(block);
        }
        section.into_any_element()
    }
}

fn remote_columns_header(show_album_col: bool, thumb_size: f32) -> Div {
    let mut header = div()
        .flex_none()
        .w_full()
        .h(px(30.))
        .pl(px(theme::ROW_PAD_LEFT))
        .pr(px(theme::GAP_MD))
        .border_b_1()
        .border_color(theme::border())
        .flex()
        .items_center()
        .font(theme::field_font())
        .text_size(px(theme::FONT_CAPTION))
        .text_color(theme::text_faint())
        .child(
            div()
                .flex_none()
                .w(px(REMOTE_INDEX_COL_W))
                .pr(px(theme::ROW_INDEX_GAP))
                .flex()
                .justify_end()
                .child("序号"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pl(px(thumb_size + theme::GAP_MD))
                .child("标题"),
        );

    if show_album_col {
        header = header.child(
            div()
                .flex_none()
                .w(px(REMOTE_ALBUM_COL_W))
                .pl(px(theme::GAP_MD))
                .pr(px(theme::GAP_MD))
                .child("专辑"),
        );
    }

    header
        .child(
            div()
                .flex_none()
                .w(px(REMOTE_LIKE_COL_W))
                .flex()
                .items_center()
                .justify_center()
                .child("喜欢"),
        )
        .child(
            div()
                .flex_none()
                .w(px(theme::COLUMN_TIME_W))
                .flex()
                .items_center()
                .justify_start()
                .child("时长"),
        )
}
