//! 组件绘制入口。

use super::*;

impl Render for HomeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 横向区块的箭头点击后要立即重绘，所以取本视图的句柄，而不是 &mut self。
        let view = cx.entity();
        let loading = self.library.read(cx).loading();
        self.sync_data(cx);
        let Some(base) = self.data.as_ref() else {
            // `sync_data` 刚刚填充过；此处只可能是内部状态被破坏，宁可空白一帧也不 panic。
            return div().into_any_element();
        };
        let data = Rc::clone(base);
        let recents = &data.recents;
        let (tracks, albums, artists) = data.counts;
        let recommended = &data.recommended;
        let popular = &data.popular;
        let lists = &data.lists;
        let daily = &data.daily;
        let fm_preview = data.fm_preview;

        let h_pad = if self.shell.read(cx).breakpoint() == crate::shell::Breakpoint::Narrow {
            20.0
        } else {
            40.0
        };
        let mut page = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(theme::CONTENT_MAX_W))
            .mx_auto()
            .px(px(h_pad))
            .pb(px(theme::GAP_XL * 1.5));

        let center_width = self.shell.read(cx).center_width();
        let endfield = theme::is_industrial();

        if endfield {
            let stamp = jiff::ZonedDateTime::now().strftime("%Y.%m.%d").to_string();
            let left_card = div()
                .flex_1()
                .min_w_0()
                .relative()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(theme::GAP_MD))
                .child(crate::common::section::eyebrow("CAPSTAN / ARCHIVE"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .child(anim::drive(
                            "home-wordmark-solid",
                            0,
                            div()
                                .font(theme::label_font())
                                .text_size(px(theme::FONT_WORDMARK))
                                .font_weight(FontWeight::EXTRA_BOLD)
                                .text_color(theme::text())
                                .child("CAPSTAN"),
                        ))
                        .child(anim::drive(
                            "home-wordmark-outline",
                            anim::WORDMARK_STAGGER_MS,
                            div()
                                .font(theme::label_font())
                                .text_size(px(theme::FONT_TITLE + 6.))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .text_color(theme::border())
                                .child(".COLLECTION"),
                        )),
                )
                .child(anim::scramble_content(
                    SharedString::from(format!("home-fields-{tracks}-{albums}-{artists}")),
                    anim::DATA_DELAY_MS + 40,
                    anim::MOTION_SCRAMBLE_MS,
                    div(),
                    move |progress| {
                        let stamp = stamp.clone();
                        crate::common::section::fields([
                            anim::scramble(&format!("{} 首", thousands(tracks)), progress),
                            anim::scramble(&format!("{} 张专辑", thousands(albums)), progress),
                            anim::scramble(&format!("{} 位艺术家", thousands(artists)), progress),
                            stamp,
                        ])
                        .into_any_element()
                    },
                ))
                .child(anim::enter(
                    "home-greeting",
                    420,
                    anim::MOTION_COME_MS,
                    10.0,
                    div()
                        .pt(px(theme::GAP_SM))
                        .text_size(px(theme::FONT_TITLE))
                        .font_weight(theme::WEIGHT_TITLE)
                        .text_color(theme::text())
                        .child(greeting(local_hour())),
                ))
                .child(anim::enter(
                    "home-hint",
                    460,
                    anim::MOTION_COME_MS,
                    10.0,
                    div()
                        .min_w_0()
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text_muted())
                        .child(if loading {
                            "正在读取曲库…".to_owned()
                        } else {
                            greeting_hint(tracks == 0, !recents.is_empty()).to_owned()
                        }),
                ))
                .when(loading, |col| {
                    col.child(crate::common::anim::unknown_progress_with_motion(
                        cx.reduce_motion(),
                    ))
                });

            let mut hero = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(theme::GAP_XL * 2.0))
                .pt(px(theme::GAP_XL))
                .pb(px(theme::GAP_XL))
                .child(left_card);

            if center_width >= 800.0 {
                hero = hero.child(anim::enter(
                    "home-showcase",
                    anim::DATA_DELAY_MS + 40,
                    anim::MOTION_SCRAMBLE_MS,
                    10.0,
                    div().child(showcase_frame(
                        recents.first(),
                        &self.library,
                        &self.covers,
                        cx,
                    )),
                ));
            }
            page = page.child(hero);
        } else {
            page =
                page.child(self.for_you_hero(tracks, loading, daily, fm_preview, center_width, cx));
        }

        // 区块编号按出现顺序从 01 起。最近播放为空时，下一个区块就是 01。
        let mut section_no = 0usize;

        if !recents.is_empty() {
            section_no += 1;
            page = page.child(anim::enter(
                "home-recent-title",
                anim::DATA_DELAY_MS,
                anim::MOTION_COME_MS,
                10.0,
                section_title(section_no, "RECENT", "最近播放"),
            ));
            // gpui 0.3.8 没有 flex_wrap，手工分行。列数与卡宽直接取曲库网格的，
            // 两处封面同宽，最近播放不会比曲库少一列。
            let grid_cols = self.shell.read(cx).grid_columns().max(1);
            let cover_size = self.shell.read(cx).grid_card_width().max(1.0);
            let mut grid = div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(theme::GAP_MD))
                .pt(px(theme::GAP_MD))
                .pb(px(theme::GAP_XL));
            for (row, chunk) in recents.chunks(grid_cols).enumerate() {
                grid = grid.child(div().flex_none().flex().gap(px(theme::GAP_MD)).children(
                    chunk.iter().enumerate().map(|(col, card)| {
                        recent_card(
                            row * grid_cols + col,
                            card,
                            cover_size,
                            &self.library,
                            &self.covers,
                            cx,
                        )
                    }),
                ));
            }
            page = page.child(anim::enter(
                "home-recent-grid",
                anim::DATA_DELAY_MS,
                anim::MOTION_COME_MS,
                10.0,
                grid,
            ));
        }

        if !lists.is_empty() {
            section_no += 1;
            page = page.child(anim::enter(
                "home-lists",
                anim::DATA_DELAY_MS + anim::STAGGER_BLOCK_MS,
                anim::MOTION_COME_MS,
                10.0,
                div().flex_none().flex().flex_col().child(list_section(
                    section_no,
                    "PLAYLISTS",
                    "home-my-lists",
                    "你的歌单",
                    lists,
                    self,
                    view.clone(),
                    window,
                    cx,
                )),
            ));
        }

        if !recommended.is_empty() {
            section_no += 1;
            page = page.child(anim::enter(
                "home-recommend",
                anim::DATA_DELAY_MS + anim::STAGGER_BLOCK_MS * 2,
                anim::MOTION_COME_MS,
                10.0,
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .child(horizontal_section(
                        section_no,
                        "FOR YOU",
                        "home-recommend",
                        "为你推荐",
                        recommended,
                        self,
                        view.clone(),
                        window,
                        cx,
                    )),
            ));
        }

        if !popular.is_empty() {
            section_no += 1;
            page = page.child(anim::enter(
                "home-popular",
                anim::DATA_DELAY_MS + anim::STAGGER_BLOCK_MS * 3,
                anim::MOTION_COME_MS,
                10.0,
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .child(horizontal_section(
                        section_no,
                        "TRENDING",
                        "home-popular",
                        "热门专辑",
                        popular,
                        self,
                        view.clone(),
                        window,
                        cx,
                    )),
            ));
        }

        section_no += 1;
        page = page.child(anim::enter(
            "home-browse-title",
            anim::DATA_DELAY_MS + anim::STAGGER_BLOCK_MS * 4,
            anim::MOTION_COME_MS,
            10.0,
            section_title(section_no, "BROWSE", "浏览"),
        ));
        page = page.child(anim::enter(
            "home-browse-row",
            anim::DATA_DELAY_MS + anim::STAGGER_BLOCK_MS * 4,
            anim::MOTION_COME_MS,
            10.0,
            div()
                .flex_none()
                .flex()
                .gap(px(theme::GAP_MD))
                .pt(px(theme::GAP_MD))
                .children([
                    entry_card(
                        "home-entry-tracks",
                        Glyph::List,
                        "曲目",
                        format!("{} 首", thousands(tracks)),
                        NavSection::Tracks,
                        &self.shell,
                        &self.library,
                    ),
                    entry_card(
                        "home-entry-albums",
                        Glyph::Album,
                        "专辑",
                        format!("{} 张", thousands(albums)),
                        NavSection::Albums,
                        &self.shell,
                        &self.library,
                    ),
                    entry_card(
                        "home-entry-artists",
                        Glyph::Artist,
                        "艺术家",
                        format!("{} 位", thousands(artists)),
                        NavSection::Artists,
                        &self.shell,
                        &self.library,
                    ),
                ]),
        ));

        let _ = window;
        div()
            .id("home-page")
            .size_full()
            .overflow_y_scroll()
            .child(page)
            .into_any_element()
    }
}

impl HomeView {
    fn for_you_hero(
        &mut self,
        tracks: usize,
        loading: bool,
        daily: &[TrackId],
        fm_preview: Option<TrackId>,
        center_width: f32,
        cx: &mut App,
    ) -> AnyElement {
        // 宽窗口并排、窄窗口上下叠。叠放时子项不能再带 `flex_1`，列方向下
        // `flex-basis: 0` 会把整张卡压成 0 高，只剩绝对定位内容的每日推荐会直接消失。
        let wide = center_width >= 760.0;
        let daily_track = daily.first().and_then(|id| {
            App::update_entity(cx, &self.library, |library, _| {
                library.playlist().by_id(*id).cloned()
            })
        });

        let daily_card = if let Some(first) = &daily_track {
            let id = first.id;
            let first_title = first.title.clone();
            let count = daily.len();
            let open_lib = self.library.clone();
            let open_shell = self.shell.clone();
            let play_lib = self.library.clone();
            let badge = crate::entities::today_badge(&jiff::ZonedDateTime::now());
            let bg_cover =
                match crate::common::cover::cover_image(&self.covers, &self.library, id, 360.0, cx)
                {
                    Some(image) => img(ImageSource::Render(image))
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                    None => div()
                        .absolute()
                        .inset_0()
                        .bg(theme::active_row_bg())
                        .into_any_element(),
                };

            div()
                .id("home-for-you-daily")
                .relative()
                .when(wide, Styled::flex_1)
                .when(!wide, Styled::w_full)
                .min_w_0()
                .h(px(196.))
                .rounded(px(theme::radius_lg()))
                .overflow_hidden()
                .shadow(theme::card_shadow())
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    crate::shell::enter_scope_from_here(
                        Scope::DailyMix,
                        &open_shell,
                        &open_lib,
                        cx,
                    );
                })
                .child(bg_cover)
                .child(div().absolute().inset_0().bg(linear_gradient(
                    180.0,
                    linear_color_stop(rgba(0x0000_0010), 0.0),
                    linear_color_stop(rgba(0x0000_00a8), 1.0),
                )))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .p(px(22.))
                        .flex()
                        .items_end()
                        .justify_between()
                        .gap(px(theme::GAP_MD))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .items_start()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex_none()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(theme::radius_sm()))
                                        .bg(rgba(0x0000_0040))
                                        .text_size(px(theme::FONT_MICRO))
                                        .font_weight(theme::WEIGHT_TITLE)
                                        .text_color(rgb(0x00ff_ffff))
                                        .child(badge),
                                )
                                .child(
                                    div()
                                        .text_size(px(24.))
                                        .font_weight(FontWeight::EXTRA_BOLD)
                                        .text_color(rgb(0x00ff_ffff))
                                        .child("每日推荐"),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(theme::FONT_BODY))
                                        .text_color(rgba(0xffff_ffcc))
                                        .child(format!("{count} 首精选 · 含《{first_title}》")),
                                ),
                        )
                        .child(
                            super::super::play_badge_visual(44.)
                                .id("home-daily-play")
                                .flex_none()
                                .cursor_pointer()
                                .hover(|s| s.bg(theme::accent_hover()))
                                .tooltip(crate::common::tooltip::builder("播放今日推荐"))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    play_lib.update(cx, |library, cx| {
                                        library.play_daily_mix(cx);
                                    });
                                }),
                        ),
                )
                .into_any_element()
        } else {
            let import_lib = self.library.clone();
            let (title, hint) = if loading {
                ("正在读取曲库…", "读完就会生成今天的推荐。".to_owned())
            } else if tracks == 0 {
                ("导入本地音乐", greeting_hint(true, false).to_owned())
            } else {
                (
                    "没有可播放的曲目",
                    "当前曲库里的格式引擎都解不了，换一批文件再试。".to_owned(),
                )
            };
            div()
                .id("home-for-you-empty")
                .when(wide, Styled::flex_1)
                .when(!wide, Styled::w_full)
                .min_w_0()
                .h(px(196.))
                .p(px(24.))
                .rounded(px(theme::radius_lg()))
                .bg(theme::active_row_bg())
                .shadow(theme::card_shadow())
                .cursor_pointer()
                .flex()
                .flex_col()
                .justify_between()
                .on_click(move |_, _, cx| {
                    import_lib.update(cx, LibraryEntity::open_dialog);
                })
                .child(
                    div()
                        .text_size(px(24.))
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .text_color(theme::active_row_fg())
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(theme::FONT_BODY))
                        .text_color(theme::text_muted())
                        .child(hint),
                )
                .into_any_element()
        };

        let fm_card = {
            let (fm_active, display, liked) = {
                let library = self.library.read(cx);
                let fm_active = library.is_personal_fm_active();
                // 漫游中就实时显示在播的那首；否则展示一首预览曲。
                let display = if fm_active {
                    self.current.or(fm_preview)
                } else {
                    fm_preview
                };
                let liked = display.is_some_and(|id| library.is_liked(cx, id));
                (fm_active, display, liked)
            };
            let fm_track = display.and_then(|id| {
                App::update_entity(cx, &self.library, |library, _| {
                    library.playlist().by_id(id).cloned()
                })
            });
            // 仅当漫游正在播放卡片曲目时，按钮才表示暂停；其余情况下用于启动漫游。
            let playing_this =
                fm_active && self.playing && display.is_some() && self.current == display;

            let reduce = cx.reduce_motion();
            let (cover_image, cover_pending) = match &fm_track {
                Some(track) => match crate::common::cover::cover_state(
                    &self.covers,
                    &self.library,
                    track.id,
                    148.0,
                    cx,
                ) {
                    crate::common::cover::Cover::Ready(image) => (Some(image), false),
                    crate::common::cover::Cover::Pending => (None, true),
                    crate::common::cover::Cover::Missing => (None, false),
                },
                None => (None, false),
            };
            let placeholder = if cover_pending {
                crate::common::cover::skeleton(148.0, theme::radius_md()).into_any_element()
            } else if let Some(track) = &fm_track {
                crate::common::cover::monogram(
                    crate::common::cover::initial_of(
                        track.album.as_deref().unwrap_or(&track.title),
                    ),
                    148.0,
                    theme::radius_md(),
                )
            } else {
                crate::common::cover::monogram(Some('♪'), 148.0, theme::radius_md())
            };
            self.shown_cover.clone_from(&cover_image);
            let cover = crate::common::anim::cover_crossfade(
                "home-fm-art",
                &mut self.swap,
                cover_image,
                placeholder,
                cover_pending,
                theme::radius_md(),
                reduce,
            );

            let fm_title = fm_track
                .as_ref()
                .map_or_else(|| "私人漫游".to_owned(), |track| track.title.clone());
            let fm_sub = fm_track.as_ref().map_or_else(
                || "按节拍与调性自动编排".to_owned(),
                |track| {
                    let artist = track.artist.as_deref().unwrap_or("").trim();
                    let album = track.album.as_deref().unwrap_or("").trim();
                    match (artist.is_empty(), album.is_empty()) {
                        (false, false) => format!("{artist} · {album}"),
                        (false, true) => artist.to_owned(),
                        (true, false) => album.to_owned(),
                        (true, true) => "未知艺术家".to_owned(),
                    }
                },
            );

            let mut cover_box = div()
                .id("home-fm-cover")
                .flex_none()
                .size(px(148.))
                .rounded(px(theme::radius_md()))
                .overflow_hidden()
                .shadow(theme::card_shadow())
                .child(cover);
            if let Some(album_scope) = fm_track.as_ref().and_then(|track| {
                let album = track.album.as_deref()?.trim();
                (!album.is_empty())
                    .then(|| capstan_core::album_scope_key(album, track.album_artist.as_deref()))
            }) {
                let nav_lib = self.library.clone();
                let nav_shell = self.shell.clone();
                cover_box = cover_box.cursor_pointer().on_click(move |_, _, cx| {
                    crate::shell::enter_scope_from_here(
                        Scope::Album(album_scope.clone()),
                        &nav_shell,
                        &nav_lib,
                        cx,
                    );
                });
            }

            let toggle_playback = self.playback.clone();
            let start_lib = self.library.clone();
            let next_lib = self.library.clone();
            let heart_lib = self.library.clone();
            let reroll_lib = self.library.clone();

            let play_button = div()
                .id("home-fm-play")
                .relative()
                .flex_none()
                .size(px(38.))
                .rounded(px(theme::radius_pill()))
                .bg(theme::active_row_bg())
                .text_color(theme::active_row_fg())
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(theme::accent()).text_color(theme::text_on_accent()))
                .tooltip(crate::common::tooltip::builder(if playing_this {
                    "暂停漫游"
                } else {
                    "开始私人漫游"
                }))
                .on_click(move |_, _, cx| {
                    if playing_this {
                        toggle_playback.update(cx, PlaybackEntity::toggle_play);
                    } else {
                        start_lib.update(cx, |library, cx| {
                            library.start_personal_fm(display, cx);
                        });
                    }
                })
                .child(icon_inherit(
                    if playing_this {
                        Glyph::Pause
                    } else {
                        Glyph::Play
                    },
                    20.,
                ))
                .when(theme::is_industrial(), |el| {
                    el.child(crate::common::ornament::cut_br(
                        theme::CUT_SM,
                        theme::elevated(),
                    ))
                });

            let next_button = fm_control(
                "home-fm-next",
                Glyph::SkipForward,
                "漫游下一首",
                None,
                move |_, _, cx| {
                    next_lib.update(cx, |library, cx| {
                        library.next_personal_fm(cx);
                    });
                },
            );
            let heart_button = fm_control(
                "home-fm-like",
                if liked {
                    Glyph::HeartFilled
                } else {
                    Glyph::Heart
                },
                "收藏当前漫游曲",
                liked.then(theme::like_accent),
                move |_, _, cx| {
                    if let Some(id) = display {
                        heart_lib.update(cx, |library, cx| {
                            library.toggle_like(id, cx);
                        });
                    }
                },
            );
            let reroll_button = fm_control(
                "home-fm-shuffle",
                Glyph::Shuffle,
                "换一首随机起手",
                None,
                move |_, _, cx| {
                    reroll_lib.update(cx, |library, cx| {
                        library.reroll_personal_fm(cx);
                    });
                },
            );

            div()
                .id("home-for-you-fm")
                .when(wide, Styled::flex_1)
                .when(!wide, Styled::w_full)
                .min_w_0()
                .h(px(196.))
                .p(px(22.))
                .rounded(px(theme::radius_lg()))
                .bg(theme::elevated())
                .shadow(theme::card_shadow())
                .flex()
                .items_center()
                .gap(px(20.))
                .child(cover_box)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .justify_between()
                        .child(crate::common::anim::track_swap(
                            "home-fm-info",
                            self.swap.track_seq(),
                            self.swap.dir(),
                            crate::common::anim::SwapMotion {
                                duration_ms: 200,
                                delay_ms: 0,
                                offset: 8.0,
                            },
                            reduce,
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .text_size(px(theme::FONT_CAPTION))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(theme::active_row_fg())
                                                .child("私人漫游"),
                                        )
                                        .when(fm_active, |row| {
                                            row.child(
                                                div()
                                                    .flex_none()
                                                    .size(px(5.))
                                                    .rounded(px(theme::radius_pill()))
                                                    .bg(theme::accent()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(theme::FONT_MICRO))
                                                    .text_color(theme::text_muted())
                                                    .child("漫游中 · 智能混排"),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(20.))
                                        .font_weight(FontWeight::EXTRA_BOLD)
                                        .text_color(theme::text())
                                        .child(fm_title),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(theme::FONT_BODY))
                                        .text_color(theme::text_muted())
                                        .child(fm_sub),
                                ),
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .child(play_button)
                                .child(next_button)
                                .child(heart_button)
                                .child(reroll_button),
                        ),
                )
                .into_any_element()
        };

        let row = if wide {
            div()
                .flex()
                .items_stretch()
                .gap(px(theme::GAP_XL))
                .child(daily_card)
                .child(fm_card)
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(theme::GAP_LG))
                .child(daily_card)
                .child(fm_card)
        };

        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD))
            .pt(px(if theme::is_plain() {
                theme::GAP_LG
            } else {
                theme::GAP_XL
            }))
            .pb(px(theme::GAP_XL))
            .child(
                div()
                    .text_size(px(theme::FONT_TITLE + 2.0))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_color(theme::text())
                    .child("For You"),
            )
            .child(row)
            .into_any_element()
    }
}

/// 漫游卡片上的小圆钮，与主播放键同一尺寸，只有填充更轻。
fn fm_control(
    id: &'static str,
    glyph: Glyph,
    tip: &'static str,
    tint: Option<Rgba>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let ink = tint.unwrap_or_else(theme::text_muted);
    let hover_ink = tint.unwrap_or_else(theme::text);
    div()
        .id(id)
        .flex_none()
        .size(px(38.))
        .rounded(px(theme::radius_pill()))
        .bg(theme::panel())
        .text_color(ink)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(theme::hover()).text_color(hover_ink))
        .tooltip(crate::common::tooltip::builder(tip))
        .on_click(on_click)
        .child(icon_inherit(glyph, 16.))
        .into_any_element()
}
