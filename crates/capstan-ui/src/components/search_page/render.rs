//! 组件绘制入口。

use super::*;

impl Render for SearchPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.library.read(cx).query();
        let searching = crate::entities::searching(&query);
        let loading = self.library.read(cx).loading();
        let summary = self.summary(cx);
        let usable = (self.shell.read(cx).center_width().min(theme::CONTENT_MAX_W)
            - theme::PAGE_PAD * 2.0)
            .max(0.0);

        let header_top = if theme::is_plain() {
            theme::GAP_LG
        } else {
            theme::GAP_XL
        };
        // 极窄窗口下顶栏隐藏居中搜索胶囊，此时由搜索页内联挂载同一份搜索输入框。
        let inline_search =
            !crate::components::top_bar::top_bar_shows_search(self.shell.read(cx).width());

        let header = div()
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .items_start()
            .gap(px(6.))
            .pt(px(header_top))
            .pb(px(theme::GAP_MD))
            .px(px(theme::PAGE_PAD))
            .when(theme::is_industrial(), |el| {
                el.child(crate::common::section::eyebrow("Search / 搜索"))
            })
            .child(crate::common::section::page_title("搜索"))
            .child(
                div()
                    .flex_none()
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(if searching {
                        theme::text()
                    } else {
                        theme::text_muted()
                    })
                    .child(summary),
            )
            .when(inline_search, |head| {
                head.child(
                    div().w_full().pt(px(theme::GAP_XS)).child(
                        self.search.clone().cached(
                            StyleRefinement::default()
                                .w(px(usable.min(480.0)))
                                .h(px(theme::SEARCH_H)),
                        ),
                    ),
                )
            });

        // 搜索结果沿用浏览页与详情页的顶部结构，用于标明当前处于搜索页。
        let mut page = div()
            .id("search-page")
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(theme::CONTENT_MAX_W))
            .mx_auto()
            .child(header)
            .child(self.scope_tabs_bar(cx));

        let show_local = self.shows_local_results(cx);
        let embedded = self.prefers_local_track_list(cx);
        page = if searching {
            if show_local {
                page.child(self.results_body(&query, usable, window, cx))
                    .when(!embedded, |el| el.child(self.local_tracks_preview(cx)))
                    .child(self.remote_section(&query, usable, window, cx))
            } else {
                page.child(self.remote_section(&query, usable, window, cx))
            }
        } else if show_local && loading {
            page.child(loading_state(cx.reduce_motion()))
        } else if show_local {
            page.child(self.recent_searches(window, cx))
                .child(self.browse_list(usable, cx))
        } else {
            let source_name = self
                .shell
                .read(cx)
                .active_source_info()
                .map_or_else(|| "流媒体来源".to_owned(), |info| info.name.clone());
            page.child(self.recent_searches(window, cx)).child(
                div()
                    .px(px(theme::PAGE_PAD))
                    .py(px(theme::GAP_LG))
                    .text_size(px(theme::FONT_BODY))
                    .text_color(theme::text_muted())
                    .child(format!("输入关键词并按回车，即可直接搜索 {source_name}。")),
            )
        };

        if embedded {
            return page.into_any_element();
        }

        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("search-page-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(page),
            )
            .child(crate::common::scroll::scrollbar(
                &self.scroll,
                "search-page-scrollbar",
            ))
            .into_any_element()
    }
}

impl SearchPage {
    /// 最近搜索。只在空查询时显示；点击条目回填查询词，右侧「清空」删除全部记录。
    fn recent_searches(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let entries: Vec<String> = self.library.read(cx).search_history().to_vec();
        if entries.is_empty() {
            return div().into_any_element();
        }

        let mut chips = div()
            .flex()
            .flex_wrap()
            .gap(px(theme::GAP_SM))
            .pt(px(theme::GAP_MD));
        for (index, query) in entries.into_iter().enumerate() {
            chips = chips.child(history_chip(index, query, &self.library));
        }

        let library = self.library.clone();

        let endfield = theme::is_industrial();

        div()
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .px(px(theme::PAGE_PAD))
            .pb(px(theme::GAP_XL))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_end()
                    .gap(px(theme::GAP_MD))
                    .pb(px(theme::GAP_SM))
                    .when(endfield, |head| {
                        head.border_b_1().border_color(theme::text())
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .when(endfield, |col| {
                                col.child(crate::common::section::eyebrow("Recent"))
                            })
                            .child(
                                div()
                                    .text_size(px(theme::FONT_TITLE))
                                    .font_weight(FontWeight::EXTRA_BOLD)
                                    .text_color(theme::text())
                                    .child("最近搜索"),
                            ),
                    )
                    .child(crate::common::button::text_button_animated(
                        "search-history-clear",
                        "清空",
                        crate::common::button::ButtonKind::Ghost,
                        window,
                        cx,
                        move |_, _, cx| {
                            library.update(cx, LibraryEntity::clear_search_history);
                        },
                    )),
            )
            .child(chips)
            .into_any_element()
    }

    /// 未输入时的浏览列表，条目从专辑分组派生。曲库没有流派元数据。
    fn browse_list(&self, usable: f32, cx: &mut Context<Self>) -> AnyElement {
        let groups = App::update_entity(cx, &self.library, |library, _| library.albums());
        if groups.is_empty() {
            return div()
                .flex_none()
                .px(px(theme::PAGE_PAD))
                .pb(px(theme::GAP_XL))
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text_muted())
                .child("曲库还是空的。导入一些音乐后，这里会出现可浏览的分类。")
                .into_any_element();
        }

        let columns = browse_columns(usable);
        let tiles: Vec<AlbumGroup> = groups.iter().take(BROWSE_MAX).cloned().collect();
        // 每栏行数取整，两栏的末行才能对齐；01–06 在左栏，07–12 接着在右栏。
        let per_column = tiles.len().div_ceil(columns);
        let mut grid = div()
            .flex_none()
            .w_full()
            .flex()
            .gap(px(theme::GAP_XL))
            .items_start();
        for (chunk_index, chunk) in tiles.chunks(per_column).enumerate() {
            let mut col = div().flex_1().min_w_0().flex().flex_col();
            for (offset, group) in chunk.iter().enumerate() {
                col = col.child(self.browse_row(chunk_index * per_column + offset, group));
            }
            grid = grid.child(col);
        }

        let endfield = theme::is_industrial();

        div()
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .px(px(theme::PAGE_PAD))
            .pb(px(theme::GAP_XL))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(2.))
                    .pb(px(theme::GAP_SM))
                    .when(endfield, |head| {
                        head.border_b_1().border_color(theme::text())
                    })
                    .when(endfield, |head| {
                        head.child(crate::common::section::eyebrow("Browse"))
                    })
                    .child(
                        div()
                            .text_size(px(theme::FONT_TITLE))
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .text_color(theme::text())
                            .child("浏览全部"),
                    ),
            )
            .child(grid)
            .into_any_element()
    }

    /// 浏览列表的一行，依次为编号、名称与数量。
    fn browse_row(&self, index: usize, group: &AlbumGroup) -> AnyElement {
        // 作用域带上社团名，同名不同社团的专辑才能各自进入。
        let album_scope = group.scope_key();
        let id = group.representative;
        let library = self.library.clone();
        let shell = self.shell.clone();
        let endfield = theme::is_industrial();

        div()
            .id(("search-browse", index))
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(theme::GAP_MD))
            .py(px(theme::GAP_SM + 2.))
            .when(endfield, |row| {
                row.border_b_1().border_color(theme::border())
            })
            .when(!endfield, |row| {
                row.px(px(theme::GAP_SM)).rounded(px(theme::radius_md()))
            })
            .cursor_pointer()
            .hover(|style| style.bg(theme::hover()))
            .tooltip(crate::common::tooltip::builder(group.title.clone()))
            .on_click({
                let album_scope = album_scope.clone();
                let library = library.clone();
                let shell = shell.clone();
                move |_, _, cx| {
                    crate::shell::enter_scope_from_here(
                        Scope::Album(album_scope.clone()),
                        &shell,
                        &library,
                        cx,
                    );
                }
            })
            .child(
                div()
                    .flex_none()
                    .w(px(28.))
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_faint())
                    .child(format!("{:02}", index + 1)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(theme::WEIGHT_BUTTON)
                    .text_color(theme::text())
                    .child(group.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_faint())
                    .child(format!("{} 首", group.track_count())),
            )
            .context_menu(crate::common::menu::group_context_menu(
                self.library.clone(),
                crate::common::menu::GroupKind::Album,
                id,
                album_scope.clone(),
                Rc::new(move |cx: &mut App| {
                    crate::shell::enter_scope_from_here(
                        Scope::Album(album_scope.clone()),
                        &shell,
                        &library,
                        cx,
                    );
                }),
            ))
            .into_any_element()
    }

    fn results_body(
        &mut self,
        query: &str,
        usable: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_results(query, cx);
        let Some(cache) = self.results.as_ref() else {
            return div().into_any_element();
        };
        let results = &cache.results;
        let (total, artist_total, album_total, list_total) = (
            results.total,
            results.artist_total,
            results.album_total,
            results.list_total,
        );

        if total == 0 && artist_total == 0 && album_total == 0 && list_total == 0 {
            return no_results(self.library.clone(), window, cx).into_any_element();
        }

        // 只画命中的分组，空分组连同「没有匹配」不再占首屏高度。
        let mut blocks: Vec<AnyElement> = Vec::new();
        if artist_total > 0 {
            let rows = results.artists.iter().map(MiniRow::from_artist).collect();
            blocks.push(self.group_column("艺术家", NavSection::Artists, artist_total, rows, cx));
        }
        if album_total > 0 {
            let rows = results.albums.iter().map(MiniRow::from_album).collect();
            blocks.push(self.group_column("专辑", NavSection::Albums, album_total, rows, cx));
        }
        if list_total > 0 {
            blocks.push(self.list_column(results.lists.clone(), cx));
        }
        let groups_count = blocks.len();
        let groups = if group_columns(usable, groups_count) == 1 {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(theme::GAP_XL))
                .children(blocks)
        } else {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .gap(px(theme::GAP_XL))
                .items_start()
                .children(blocks)
        };

        let pad = |body: Div| {
            body.flex_none()
                .flex()
                .w_full()
                .px(px(theme::PAGE_PAD))
                .pb(px(theme::GAP_MD))
        };

        // 没有命中的曲目时不留空的最佳结果栏，分组栏独占整行。
        let Some(track) = results.top.clone() else {
            return pad(div().flex_col())
                .child(groups.w_full())
                .into_any_element();
        };

        if results_side_by_side(usable, groups_count) {
            return pad(div().gap(px(theme::GAP_XL)).items_start())
                .child(self.top_column(&track, false, cx))
                .child(groups)
                .into_any_element();
        }

        // 放不下时「最佳结果」整行，分组栏在下方；窄屏分组栏还是单列。
        pad(div().flex_col().gap(px(theme::GAP_MD)))
            .child(self.top_column(&track, true, cx))
            .when(groups_count > 0, |body| body.child(groups.w_full()))
            .into_any_element()
    }

    /// 全部来源模式下的本地曲目命中预览（点击播放或切换到本地列表查看全部）。
    fn local_tracks_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let (total, preview_tracks) = App::update_entity(cx, &self.library, |library, _| {
            let total = library.visible_len();
            let preview = if total > 0 {
                library.visible_tracks(0..total.min(8))
            } else {
                Vec::new()
            };
            (total, preview)
        });
        if preview_tracks.is_empty() {
            return div().into_any_element();
        }

        let mut section = div()
            .flex_none()
            .flex()
            .flex_col()
            .w_full()
            .px(px(theme::PAGE_PAD))
            .pb(px(theme::GAP_XL))
            .gap(px(theme::GAP_XS))
            .child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .gap(px(theme::GAP_MD))
                    .pb(px(theme::GAP_XS))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(theme::GAP_SM))
                            .child(plain_header("歌曲"))
                            .child(
                                div()
                                    .font(theme::field_font())
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_faint())
                                    .child(format!("本地 {} 首", thousands(total))),
                            ),
                    )
                    .when(total > preview_tracks.len(), |head| {
                        head.child(
                            div()
                                .id("search-local-tracks-more")
                                .cursor_pointer()
                                .px(px(8.))
                                .py(px(3.))
                                .rounded(px(theme::radius_sm()))
                                .text_size(px(theme::FONT_CAPTION))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .text_color(theme::text())
                                .hover(|style| style.bg(theme::elevated()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.scope_tab = SearchScopeTab::Local;
                                    this.remote_key = None;
                                    cx.notify();
                                }))
                                .child("查看全部本地歌曲"),
                        )
                    }),
            );

        for (index, track) in preview_tracks.into_iter().enumerate() {
            let id = track.id;
            let title = track.title.clone();
            let subtitle = track.subtitle();
            let duration = track.duration.map(format_duration).unwrap_or_default();
            let cover = thumb(
                &self.covers,
                &self.library,
                id,
                ROW_THUMB,
                theme::radius_sm(),
                false,
                &title,
                cx,
            );
            let library = self.library.clone();
            section = section.child(
                div()
                    .id(("search-local-preview-track", index))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_MD))
                    .px(px(theme::GAP_SM))
                    .py(px(theme::GAP_XS))
                    .rounded(px(theme::radius_sm()))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(move |_, _, cx| {
                        library.update(cx, |library, cx| {
                            library.activate_in_view(id, cx);
                        });
                    })
                    .child(cover)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(theme::FONT_BODY))
                                    .text_color(theme::text())
                                    .child(title),
                            )
                            .when(!subtitle.is_empty(), |col| {
                                col.child(
                                    div()
                                        .truncate()
                                        .text_size(px(theme::FONT_CAPTION))
                                        .text_color(theme::text_muted())
                                        .child(subtitle),
                                )
                            }),
                    )
                    .when(!duration.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .font(theme::field_font())
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_faint())
                                .child(duration),
                        )
                    }),
            );
        }

        section.into_any_element()
    }

    /// 歌单区块。只列命中的歌单，没有「查看全部」。调用方保证 `rows` 非空。
    fn list_column(&self, rows: Vec<(Scope, HeroInfo)>, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XS))
            .child(plain_header("歌单"));

        for (index, (scope, info)) in rows.into_iter().enumerate() {
            col = col.child(self.list_row(index, scope, info, cx));
        }
        col.into_any_element()
    }

    fn list_row(&self, index: usize, scope: Scope, info: HeroInfo, cx: &mut App) -> AnyElement {
        let cover = crate::common::cover::list_cover(
            &self.covers,
            &self.library,
            ROW_THUMB,
            theme::radius_md(),
            info.cover_file.as_deref(),
            info.cover_id,
            &info.title,
            cx,
        );
        let library = self.library.clone();
        let shell = self.shell.clone();
        // 只有自建歌单才有可改的地方。收藏的成员由爱心决定，不能改名也不能删。
        let editable = match &scope {
            Scope::Collection(id) => Some(*id),
            _ => None,
        };
        let menu_title = info.title.clone();
        let tip = if info.meta.is_empty() {
            info.title.clone()
        } else {
            format!("{} │ {}", info.title, info.meta)
        };

        let row = div()
            .id(("search-list-row", index))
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
            .on_click(move |_, _, cx| {
                // 跳转前记录历史，使顶栏返回键可回到搜索结果；新作用域会清除搜索词。
                crate::shell::enter_scope_from_here(scope.clone(), &shell, &library, cx);
            })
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
                            .child(info.title),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_faint())
                            .truncate()
                            .child(info.meta),
                    ),
            );

        match editable {
            Some(id) => row
                .context_menu(crate::components::sidebar::collection_menu(
                    self.library.clone(),
                    id,
                    menu_title,
                ))
                .into_any_element(),
            None => row.into_any_element(),
        }
    }

    /// 并排时宽度固定为 `TOP_W`，独占一行时铺满整行，避免右侧留白。
    fn top_column(&self, track: &Track, fill: bool, cx: &mut App) -> AnyElement {
        let mut col = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD))
            .child(plain_header("最佳结果"));
        col = if fill { col.w_full() } else { col.w(px(TOP_W)) };
        col.child(self.top_card(track, cx)).into_any_element()
    }

    fn top_card(&self, track: &Track, cx: &mut App) -> AnyElement {
        let id = track.id;
        let title = track.title.clone();
        let subtitle = track
            .artist
            .clone()
            .filter(|a| !a.trim().is_empty())
            .or_else(|| track.album.clone())
            .unwrap_or_default();
        let tip = if subtitle.is_empty() {
            title.clone()
        } else {
            format!("{title} │ {subtitle}")
        };
        let cover = thumb(
            &self.covers,
            &self.library,
            id,
            TOP_COVER,
            theme::radius_md(),
            false,
            &title,
            cx,
        );
        let library = self.library.clone();

        let play_badge = super::super::play_badge_visual(38.)
            .absolute()
            .right(px(theme::GAP_SM))
            .bottom(px(theme::GAP_SM));

        div()
            .id("search-top-card")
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
            .cursor_pointer()
            .tooltip(crate::common::tooltip::builder(tip))
            .on_click(move |_, _, cx| {
                library.update(cx, |library, cx| {
                    library.activate_in_view(id, cx);
                });
            })
            .child(div().relative().flex_none().child(cover).child(play_badge))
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
                            .child(title),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .truncate()
                            .child(subtitle),
                    ),
            )
            .context_menu(crate::common::menu::track_context_menu(
                self.library.clone(),
                id,
                crate::common::menu::TrackMenuHooks::none(),
            ))
            .into_any_element()
    }

    fn group_column(
        &self,
        title: &'static str,
        section: NavSection,
        total: usize,
        rows: Vec<MiniRow>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XS))
            .child(self.block_header(title, section, total));

        for (index, row) in rows.into_iter().enumerate() {
            col = col.child(self.mini_row(section, index, row, cx));
        }
        col.into_any_element()
    }

    /// `AlbumGrid` 不读搜索词，「查看全部」切过去是全量网格。这里只保证入口可达，不代表已应用过滤。
    fn block_header(&self, title: &'static str, section: NavSection, total: usize) -> AnyElement {
        let mut row = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_MD))
            .child(plain_header(title));

        if total > BLOCK_MAX {
            let shell = self.shell.clone();
            let library = self.library.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("search-all-{title}")))
                    .flex_none()
                    .cursor_pointer()
                    // 悬停只给 chip 底色，不用黄字；黄色在浅色主题下与纸色对比度仅 1.05:1。
                    .mx(px(-4.))
                    .px(px(4.))
                    .text_size(px(theme::FONT_CAPTION))
                    .font_weight(theme::WEIGHT_BUTTON)
                    .text_color(theme::text())
                    .hover(|style| style.bg(theme::elevated()))
                    .on_click(move |_, _, cx| crate::shell::go_to(section, &shell, &library, cx))
                    .child("查看全部"),
            );
        }
        row.into_any_element()
    }

    fn mini_row(
        &self,
        section: NavSection,
        index: usize,
        row: MiniRow,
        cx: &mut App,
    ) -> AnyElement {
        let is_artist = row.is_artist;
        let thumb = thumb(
            &self.covers,
            &self.library,
            row.id,
            ROW_THUMB,
            theme::radius_md(),
            is_artist,
            &row.name,
            cx,
        );
        let library = self.library.clone();
        let shell = self.shell.clone();
        let scope_key = row.scope_key.clone();
        let group_id = row.id;
        let tip = if row.meta.is_empty() {
            row.name.clone()
        } else {
            format!("{} │ {}", row.name, row.meta)
        };

        div()
            .id((section_label(section), index))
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
            .on_click({
                let library = library.clone();
                let shell = shell.clone();
                let scope_key = scope_key.clone();
                move |_, _, cx| {
                    let scope = if is_artist {
                        Scope::Artist(scope_key.clone())
                    } else {
                        Scope::Album(scope_key.clone())
                    };
                    crate::shell::enter_scope_from_here(scope, &shell, &library, cx);
                }
            })
            .child(thumb)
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
                            .child(row.name),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_faint())
                            .truncate()
                            .child(row.meta),
                    ),
            )
            .context_menu(crate::common::menu::group_context_menu(
                self.library.clone(),
                if is_artist {
                    crate::common::menu::GroupKind::Artist
                } else {
                    crate::common::menu::GroupKind::Album
                },
                group_id,
                scope_key.clone(),
                Rc::new(move |cx: &mut App| {
                    let scope = if is_artist {
                        Scope::Artist(scope_key.clone())
                    } else {
                        Scope::Album(scope_key.clone())
                    };
                    crate::shell::enter_scope_from_here(scope, &shell, &library, cx);
                }),
            ))
            .into_any_element()
    }
}

struct MiniRow {
    id: TrackId,
    name: String,
    scope_key: String,
    meta: String,
    is_artist: bool,
}

impl MiniRow {
    fn from_artist(group: &ArtistGroup) -> Self {
        Self {
            id: group.representative,
            name: group.name.clone(),
            scope_key: group.name.clone(),
            meta: format!("{} 张专辑", group.album_count()),
            is_artist: true,
        }
    }

    fn from_album(group: &AlbumGroup) -> Self {
        let artist = group.display_artist();
        let meta = if artist.is_empty() {
            format!("{} 首", group.track_count())
        } else {
            format!("{} │ {} 首", artist, group.track_count())
        };
        Self {
            id: group.representative,
            name: group.title.clone(),
            scope_key: group.scope_key(),
            meta,
            is_artist: false,
        }
    }
}

pub(super) fn plain_header(text: &'static str) -> impl IntoElement {
    let english = match text {
        "最佳结果" => "Best Match",
        "艺术家" => "Artists",
        "专辑" => "Albums",
        "歌单" => "Playlists",
        "歌曲" => "Tracks",
        _ => "Section",
    };
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(1.))
        .pb(px(4.))
        .border_b_1()
        .border_color(theme::border())
        .child(crate::common::section::eyebrow(english))
        .child(
            div()
                .text_size(px(theme::FONT_BODY))
                .font_weight(theme::WEIGHT_SUBTITLE)
                .text_color(theme::text())
                .child(text),
        )
}

/// 区块行的元素 id 前缀。用固定字符串而不是中文标题，避免 id 里出现会变的文案。
fn section_label(section: NavSection) -> &'static str {
    match section {
        NavSection::Artists => "search-artist-row",
        _ => "search-album-row",
    }
}

/// 结果行的行首一格。专辑用标题首字，艺术家（圆）用人形图标。
#[allow(clippy::too_many_arguments)]
fn thumb(
    covers: &Entity<CoverCache>,
    library: &Entity<LibraryEntity>,
    id: TrackId,
    size: f32,
    radius: f32,
    circular: bool,
    label: &str,
    cx: &mut App,
) -> AnyElement {
    let radius = if circular {
        theme::radius_pill()
    } else {
        radius
    };
    let glyph = if circular {
        Glyph::Artist
    } else {
        Glyph::Album
    };
    let initial = (!circular)
        .then(|| crate::common::cover::initial_of(label))
        .flatten();
    crate::common::cover::thumb(covers, library, id, size, radius, glyph, initial, cx)
}

/// 一条最近搜索。点击只回填查询词；输入框由 `SearchBox` 镜像曲库的查询词同步变化。
fn history_chip(index: usize, query: String, library: &Entity<LibraryEntity>) -> AnyElement {
    let library = library.clone();
    let fill = query.clone();
    div()
        .id(("search-history", index))
        .flex_none()
        .flex()
        .items_center()
        .h(px(26.))
        .px(px(theme::GAP_SM))
        .when(theme::is_textured(), |el| {
            el.rounded(px(theme::radius_sm()))
        })
        .bg(theme::elevated())
        .cursor_pointer()
        .text_size(px(theme::FONT_CAPTION))
        .text_color(theme::text_muted())
        .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
        // 长查询词在窄窗口里要截断，全文交给浮层。
        .max_w(px(240.))
        .truncate()
        .tooltip(crate::common::tooltip::builder(fill.clone()))
        .on_click(move |_, _, cx| {
            library.update(cx, |library, cx| library.set_query(fill.clone(), cx));
        })
        .child(query)
        .into_any_element()
}

fn loading_state(reduce: bool) -> impl IntoElement {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_SM))
        .px(px(theme::PAGE_PAD))
        .pb(px(theme::GAP_XL))
        .child(
            div()
                .text_size(px(theme::FONT_TITLE))
                .font_weight(theme::WEIGHT_TITLE)
                .text_color(theme::text())
                .child("正在读取曲库…"),
        )
        .child(
            div()
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text_muted())
                .child("窗口先显示，搜索与分类会在后台核对完成后出现。"),
        )
        .child(
            div()
                .w_full()
                .pt(px(theme::GAP_SM))
                .child(crate::common::anim::unknown_progress_with_motion(reduce)),
        )
}

pub(super) fn no_results(
    library: Entity<LibraryEntity>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let shittim =
        crate::common::shittim_assets::available(crate::common::shittim_assets::AssetId::DialogBg);
    let dark = theme::mode().is_dark();
    div()
        .relative()
        .mt(px(theme::GAP_XL))
        .mx(px(theme::PAGE_PAD))
        .max_w(px(560.))
        .flex()
        .flex_col()
        .items_start()
        .gap(px(theme::GAP_SM))
        .p(px(theme::GAP_XL))
        .when(!shittim, |el| el.border_1().border_color(theme::border()))
        .when(shittim, |el| {
            el.child(crate::common::shittim_assets::slice9(
                crate::common::shittim_assets::AssetId::DialogBg,
                crate::common::shittim_assets::BakeMode::SurfaceAdaptive { dark },
                0.45,
            ))
        })
        .child(crate::common::ornament::hatch_fill(
            theme::text().opacity(0.05),
        ))
        .child(crate::common::section::eyebrow("Empty"))
        .child(
            div()
                .text_size(px(theme::FONT_TITLE))
                .font_weight(theme::WEIGHT_TITLE)
                .text_color(theme::text())
                .child("没有找到结果"),
        )
        .child(
            div()
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text_muted())
                .child("换个关键词试试，或者清空搜索回到浏览页。"),
        )
        .child(
            div()
                .mt(px(theme::GAP_XS))
                .child(crate::common::button::text_button_animated(
                    "search-empty-clear",
                    "清空搜索",
                    crate::common::button::ButtonKind::Primary,
                    window,
                    cx,
                    move |_, _, cx| library.update(cx, LibraryEntity::clear_query),
                )),
        )
}
