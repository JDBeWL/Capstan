//! 组件绘制入口。

use super::*;

impl Render for NowPlaying {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = self.shell.read(cx).right_panel_overlays();
        let (track, prev_track, duration, error, is_mixing, mix_progress) = {
            let playback = self.playback.read(cx);
            (
                playback.current().cloned(),
                playback.previous_track().cloned(),
                playback.duration(),
                playback.error().map(ToOwned::to_owned),
                // 暂停时合成画面停在半透明中间态，按常规态显示。
                playback.is_mixing() && playback.is_playing(),
                playback.mix_progress(),
            )
        };
        let Derived { artists, next } = self.derived(track.as_ref(), cx);
        let (cur_analysis, prev_analysis, next_analysis) = {
            let analysis = self.analysis.read(cx);
            (
                track.as_ref().and_then(|t| analysis.get(t.id)),
                prev_track.as_ref().and_then(|t| analysis.get(t.id)),
                next.as_ref().and_then(|t| analysis.get(t.id)),
            )
        };

        let shittim = theme::is_textured();
        let cover_radius = theme::radius_lg();
        let canvas = div()
            .relative()
            .flex_none()
            .size(px(COVER_SIZE))
            .rounded(px(cover_radius))
            .overflow_hidden()
            .when(shittim, |el| {
                el.border_1()
                    .border_color(theme::border_strong())
                    .shadow(theme::card_shadow())
            })
            .bg(theme::elevated())
            .flex()
            .items_center()
            .justify_center();

        let reduce = cx.reduce_motion();
        let (cover_image, cover_pending) = match track.as_ref() {
            Some(track) => match crate::common::cover::cover_state_for_track(
                &self.covers,
                track,
                COVER_SIZE,
                cx,
            ) {
                crate::common::cover::Cover::Ready(image) => (Some(image), false),
                crate::common::cover::Cover::Pending => (None, true),
                crate::common::cover::Cover::Missing => (None, false),
            },
            None => (None, false),
        };
        let placeholder = if cover_pending {
            crate::common::cover::skeleton(COVER_SIZE, cover_radius).into_any_element()
        } else if let Some(track) = track.as_ref() {
            crate::common::cover::monogram(track.title.chars().next(), COVER_SIZE, cover_radius)
        } else {
            crate::common::cover::monogram(None, COVER_SIZE, cover_radius)
        };
        let prev_cover = prev_track
            .as_ref()
            .filter(|_| is_mixing)
            .and_then(|track| self.covers.read(cx).ready(track.id, COVER_SIZE));
        let cover_layer = if is_mixing {
            crate::common::anim::mix_blend_cover(
                prev_cover,
                cover_image,
                placeholder,
                cover_radius,
                crate::common::anim::MixBlend {
                    progress: mix_progress,
                    drift: 16.0,
                    size: COVER_SIZE,
                    reduce,
                },
            )
        } else {
            crate::common::anim::cover_crossfade(
                "np-cover",
                &mut self.swap,
                cover_image,
                placeholder,
                cover_pending,
                cover_radius,
                reduce,
            )
        };
        let capsule_visible = self.mix_capsule.visible(is_mixing, 200);
        let mut canvas = canvas
            .child(cover_layer)
            .child(crate::common::ornament::cut_br(14., theme::bg()));
        if capsule_visible {
            let info = crate::common::anim::MixInfo {
                prev: prev_track.as_ref().map_or("上一首", |t| t.title.as_str()),
                next: track.as_ref().map_or("未在播放", |t| t.title.as_str()),
                prev_bpm: prev_analysis.as_deref().map(|a| a.bpm),
                next_bpm: cur_analysis.as_deref().map(|a| a.bpm),
            };
            let capsule =
                crate::common::anim::mix_capsule("np-mix", info, false, reduce, is_mixing)
                    .absolute()
                    .left(px(12.))
                    .bottom(px(12.));
            canvas = canvas.child(crate::common::anim::mix_capsule_fade(
                "np-mix", is_mixing, reduce, capsule,
            ));
        }

        let title = match track.as_ref() {
            Some(track) => track.title.clone(),
            None => "未在播放".to_owned(),
        };

        // 宽度撑满才能截断长标题。
        let mut hero = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::GAP_LG))
            .child(canvas)
            .child(crate::common::anim::track_swap(
                "np-info",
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
                    .items_center()
                    .gap(px(theme::GAP_XS))
                    .w_full()
                    .child(crate::common::section::eyebrow("Now Playing"))
                    .child(
                        div()
                            .id("np-title")
                            .w_full()
                            .text_center()
                            .text_size(px(theme::FONT_TITLE))
                            .font_weight(theme::WEIGHT_TITLE)
                            .text_color(theme::text())
                            .truncate()
                            .tooltip(crate::common::tooltip::builder(title.clone()))
                            .child(title),
                    )
                    .child(hero_subtitle(
                        track.as_ref(),
                        &self.library,
                        &self.shell,
                        &self.toast,
                        self.plugin_host.as_ref(),
                    )),
            ));

        if track.as_ref().is_some_and(|t| t.duration.is_some()) {
            hero = hero.child(crate::common::section::field(format_duration(duration)));
        }

        // 换曲。只让封面 + 标题这一块重新入场，下面的关于与制作信息直接换。
        let track_key = track.as_ref().map_or(0, |track| track.id.0);

        if let Some(error) = error {
            let notice = div()
                .relative()
                .w(px(COVER_SIZE))
                .flex()
                .items_start()
                .gap(px(theme::GAP_SM))
                .bg(theme::elevated())
                .border_l(px(4.))
                .border_color(theme::text())
                .p(px(theme::GAP_SM))
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text())
                .child(
                    div()
                        .flex_none()
                        .mt(px(3.))
                        .size(px(8.))
                        .bg(theme::accent()),
                )
                .child(error.clone());
            hero = hero.child(notice.with_animation(
                SharedString::from(format!("np-error-{track_key}-{error}")),
                Animation::new(Duration::from_millis(280)).with_easing(theme::ease_mech()),
                |notice, t| {
                    notice.child(
                        // 纸色盖板从右往左退开，左侧先露出提示，前缘随进度移动。
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(COVER_SIZE * (1.0 - t)))
                            .bg(theme::panel()),
                    )
                },
            ));
        }

        let hero = crate::common::anim::enter(
            SharedString::from(format!("np-hero-{track_key}")),
            0,
            crate::common::anim::MOTION_COME_MS,
            10.0,
            hero,
        );

        let mut body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_LG))
            .child(hero);

        if !artists.is_empty() {
            body = body.child(about_artist(
                artists,
                track.as_ref(),
                &self.library,
                &self.shell,
                &self.toast,
                self.plugin_host.as_ref(),
            ));
        }

        if let Some(track) = track.as_ref() {
            body = body.child(credits(track, cur_analysis.as_deref()));
        }

        if let Some(next) = next {
            let pair_a = track.as_ref().map(|t| t.id);
            let current_remote = track.as_ref().is_some_and(Track::is_remote);
            let self_weak = cx.entity().downgrade();
            body = body.child(up_next(
                &next,
                pair_a,
                current_remote,
                next_analysis.as_deref(),
                &self_weak,
                &self.covers,
                &self.library,
                cx,
            ));
        }

        div()
            .flex_none()
            .relative()
            .w(px(theme::RIGHT_PANEL_W))
            // flex 默认 `min-width: auto`，长标题会撑宽面板。
            // 宽度须由 `min_w` 与 `max_w` 共同约束，单靠 `w()` 无法限制内容。
            .min_w(px(theme::RIGHT_PANEL_W))
            .max_w(px(theme::RIGHT_PANEL_W))
            .overflow_hidden()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .child(
                div()
                    .id("now-playing-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(theme::GAP_XL))
                    .child(body),
            )
            // 浮层覆盖主区时没有独立标题栏，关闭键浮于封面之外的右上角。
            .when(overlay, |panel| {
                panel.child(
                    div()
                        .absolute()
                        .top(px(theme::GAP_SM))
                        .right(px(theme::GAP_SM))
                        .child(panel_close_button("np-close", &self.shell)),
                )
            })
    }
}

fn hero_subtitle(
    track: Option<&Track>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    toast: &Entity<ToastEntity>,
    plugin_host: Option<&Arc<PluginHostManager>>,
) -> AnyElement {
    let Some(track) = track else {
        return div().into_any_element();
    };
    let full = track.subtitle();
    let mut row = div()
        .id("np-subtitle")
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .text_size(px(theme::FONT_CAPTION))
        .text_color(theme::text_muted())
        .tooltip(crate::common::tooltip::builder(full.clone()));
    let artist = track.artist.as_deref();
    let has_artists = !crate::components::artist_links::clickable_artists(artist).is_empty();
    let album = track
        .album
        .as_deref()
        .map(str::trim)
        .filter(|album| !album.is_empty());
    if !has_artists && album.is_none() {
        return row.child(full).into_any_element();
    }

    if has_artists {
        let nav_library = library.clone();
        let nav_shell = shell.clone();
        let nav_toast = toast.clone();
        let nav_host = plugin_host.cloned();
        let nav_track = track.clone();
        row = row.child(crate::components::artist_links::artist_links(
            "np-subtitle-artist",
            artist,
            " / ",
            move |name, _, _, cx| {
                crate::components::plugin_page::open_track_artist(
                    Some(&nav_track),
                    &name,
                    nav_host.clone(),
                    &nav_shell,
                    &nav_library,
                    Some(&nav_toast),
                    cx,
                );
            },
        ));
    }
    if let Some(album) = album {
        if has_artists {
            row = row.child(" · ");
        }
        let nav_library = library.clone();
        let nav_shell = shell.clone();
        let nav_toast = toast.clone();
        let nav_host = plugin_host.cloned();
        let nav_track = track.clone();
        let album_target = album.to_owned();
        let album_label = album_target.clone();
        row = row.child(
            div()
                .id("np-subtitle-album")
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .hover(|style| style.text_color(theme::text()).underline())
                .tooltip(crate::common::tooltip::builder(format!(
                    "打开专辑《{album_target}》"
                )))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    crate::components::plugin_page::open_track_album(
                        Some(&nav_track),
                        &album_target,
                        nav_host.clone(),
                        &nav_shell,
                        &nav_library,
                        Some(&nav_toast),
                        cx,
                    );
                })
                .child(album_label),
        );
    }
    row.into_any_element()
}

fn card() -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_SM))
        .rounded(px(theme::radius_md()))
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .when(theme::is_textured(), |el| el.shadow(theme::card_shadow()))
        .p(px(theme::GAP_MD))
}

/// 这一栏要列的艺术家。标签按「/」「,」拆成单个人，并剔掉「未知艺术家」。
/// 该位艺术家既无主页也无统计，列出仅为一行噪声，此时整张卡片不予绘制。
/// 拆分口径必须与 [`capstan_core::artist_keys`] 一致，否则点进去的组与这里的名字对不上。
pub(super) fn shown_artists(artist: Option<&str>) -> Vec<&str> {
    artist_keys_str(artist)
        .into_iter()
        .filter(|name| *name != UNKNOWN_ARTIST)
        .collect()
}

/// 「关于艺术家」卡。纸色底 + 1px 细线，不引入第二套色相。
/// 一首曲目挂了几位艺术家就画几行。标签里的「甲/乙」是两个人，不是一个人名，
/// 关注与曲目数都必须各算各的，因此没有合并条目。
fn about_artist(
    artists: Vec<ArtistLine>,
    track: Option<&Track>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    toast: &Entity<ToastEntity>,
    plugin_host: Option<&Arc<PluginHostManager>>,
) -> AnyElement {
    let shittim = theme::is_textured();
    let mut card = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_SM))
        .rounded(px(theme::radius_md()))
        .bg(if shittim {
            theme::surface()
        } else {
            theme::window_base()
        })
        .border_1()
        .border_color(theme::border())
        .when(shittim, |el| el.shadow(theme::card_shadow()))
        .p(px(theme::GAP_MD))
        .child(crate::common::section::eyebrow("Artist"));

    for (index, line) in artists.into_iter().enumerate() {
        // 第二位起先压一条细线。不留缝隙时多位艺术家的名字会连成一段，无法辨为两人。
        if index > 0 {
            card = card.child(div().w_full().h(px(1.)).bg(theme::border()));
        }
        card = card.child(artist_row(
            index,
            line,
            track,
            library,
            shell,
            toast,
            plugin_host,
        ));
    }

    card.into_any_element()
}

/// 一位艺术家。名字 + 关注按钮，下面是这位名下的曲目数与专辑数。
fn artist_row(
    index: usize,
    line: ArtistLine,
    track: Option<&Track>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    toast: &Entity<ToastEntity>,
    plugin_host: Option<&Arc<PluginHostManager>>,
) -> AnyElement {
    let ArtistLine {
        name,
        stats,
        following,
    } = line;

    // id 必须带序号。同一个卡里出现两枚同 id 的按钮，悬停与点击状态会串。
    let follow = crate::common::button::bond_chip_on(
        SharedString::from(format!("np-follow-{index}")),
        if following {
            Glyph::HeartFilled
        } else {
            Glyph::Heart
        },
        if following { "已关注" } else { "关注" },
        following,
        theme::window_base(),
    )
    .tooltip(crate::common::tooltip::builder(if following {
        format!("取消关注 {name}")
    } else {
        format!("关注 {name}")
    }))
    .on_click({
        let name = name.clone();
        // 关注与跳转两处都要这个名字的句柄，各自持一份，避免先绑定的闭包占用后绑定者的借用。
        let library = library.clone();
        move |_, _, cx| {
            library.update(cx, |library, cx| {
                library.toggle_follow(name.clone(), cx);
            });
        }
    });

    let mut row = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_SM))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(theme::FONT_BODY))
                        .font_weight(theme::WEIGHT_SUBTITLE)
                        .text_color(theme::text())
                        .child(artist_link(
                            index,
                            &name,
                            track,
                            library,
                            shell,
                            toast,
                            plugin_host,
                        )),
                )
                .child(follow),
        );

    if let Some((tracks, albums)) = stats {
        row = row.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(format!(
                    "{} 首 │ {} 张专辑",
                    thousands(tracks),
                    thousands(albums)
                )),
        );
    }

    row.into_any_element()
}

/// 这一栏里的人名也能点进艺术家页。跳转前记一行历史，顶栏 ← 才能原样退回来。
fn artist_link(
    index: usize,
    name: &str,
    track: Option<&Track>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    toast: &Entity<ToastEntity>,
    plugin_host: Option<&Arc<PluginHostManager>>,
) -> AnyElement {
    let target = name.to_owned();
    let library = library.clone();
    let shell = shell.clone();
    let toast = toast.clone();
    let host = plugin_host.cloned();
    let track = track.cloned();
    crate::common::link::text_link(
        SharedString::from(format!("np-artist-{index}")),
        name.to_owned(),
        format!("打开 {name} 的艺术家页"),
        move |_, _, cx| {
            crate::components::plugin_page::open_track_artist(
                track.as_ref(),
                &target,
                host.clone(),
                &shell,
                &library,
                Some(&toast),
                cx,
            );
        },
    )
}

/// 「制作人员」。曲目标签里只有艺术家、专辑与格式，没有词曲、制作人，只列可得的字段。
/// 艺术家逐行列（第二行起不重复标签）。一行只写一个人，不把「甲/乙」当成一个人名。
fn credits(track: &Track, analysis: Option<&TrackAnalysis>) -> AnyElement {
    let format = track.format().unwrap_or_else(|| "未知".to_owned());
    let artists = shown_artists(track.artist.as_deref());

    let mut card = card()
        .child(crate::common::section::eyebrow("Credits"))
        .child(crate::common::section::section_heading("制作人员"));

    if artists.is_empty() {
        card = card.child(credit_row("艺术家", "未知"));
    } else {
        for (index, name) in artists.into_iter().enumerate() {
            card = card.child(credit_row(if index == 0 { "艺术家" } else { "" }, name));
        }
    }

    card = card
        .child(credit_row("专辑", track.album.as_deref().unwrap_or("未知")))
        .child(credit_row("格式", format.as_str()));

    if let Some(a) = analysis {
        card = card.child(credit_row("BPM", &format!("{:.1}", a.bpm)));
        if let Some(key) = a.key {
            card = card.child(credit_row("调性", &key.label()));
        }
        card = card.child(credit_row("响度", &format!("{:.1} LUFS", a.loudness_lufs)));
    }

    card.into_any_element()
}

fn credit_row(label: &'static str, value: &str) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .child(
            div()
                .flex_none()
                .w(px(48.))
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_faint())
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text())
                .child(value.to_owned()),
        )
}

#[allow(clippy::too_many_arguments)]
fn up_next(
    next: &Track,
    current_id: Option<TrackId>,
    current_remote: bool,
    next_analysis: Option<&TrackAnalysis>,
    panel: &WeakEntity<NowPlaying>,
    covers: &Entity<CoverCache>,
    library: &Entity<LibraryEntity>,
    cx: &mut App,
) -> AnyElement {
    let id = next.id;
    let state = crate::common::cover::cover_state_for_track(covers, next, UP_NEXT_COVER, cx);

    let thumb = div()
        .flex_none()
        .size(px(UP_NEXT_COVER))
        .rounded(px(theme::radius_sm()))
        .overflow_hidden()
        .bg(theme::elevated())
        .flex()
        .items_center()
        .justify_center();

    let note = || {
        div()
            .text_size(px(theme::FONT_BODY))
            .text_color(theme::text_faint())
            .child("♪")
    };

    let thumb: AnyElement = match state {
        crate::common::cover::Cover::Ready(image) => {
            let cell = thumb.child(
                img(ImageSource::Render(std::sync::Arc::clone(&image)))
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            );
            crate::common::cover::fade_in(&image, cell).into_any_element()
        }
        crate::common::cover::Cover::Missing => thumb.child(note()).into_any_element(),
        crate::common::cover::Cover::Pending => thumb
            .child(crate::common::cover::skeleton(
                UP_NEXT_COVER,
                theme::radius_sm(),
            ))
            .into_any_element(),
    };

    let subtitle = next.subtitle();
    let activate = library.clone();
    let bpm_text = next_analysis.map(|a| format!("{:.0} BPM", a.bpm));
    let can_edit = !current_remote && !next.is_remote() && current_id.is_some_and(|cur| cur != id);
    let edit_panel = panel.clone();

    let heading_row = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::GAP_SM))
        .child(crate::common::section::section_heading("下一首"))
        .when(can_edit, |row| {
            let from_id = current_id.unwrap_or(id);
            row.child(
                div()
                    .id("np-edit-mix")
                    .px(px(theme::GAP_SM))
                    .py(px(2.))
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::elevated())
                    .text_size(px(theme::FONT_MICRO))
                    .text_color(theme::text_muted())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::accent()).text_color(theme::text_on_accent()))
                    .tooltip(crate::common::tooltip::builder(
                        "编辑这两首曲目之间的过渡曲线",
                    ))
                    .on_click(move |_, _, cx| {
                        let _ = edit_panel.update(cx, |_, cx| {
                            cx.emit(NowPlayingEvent::EditTransition(from_id, id));
                        });
                    })
                    .child("⇄ 过渡"),
            )
        });

    div()
        .w_full()
        .child(crate::common::section::eyebrow("Next"))
        .child(heading_row)
        .child(
            div()
                .id("np-up-next")
                .w_full()
                .mt(px(theme::GAP_SM))
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .cursor_pointer()
                .rounded(px(theme::radius_md()))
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
                                .truncate()
                                .text_size(px(theme::FONT_BODY))
                                .text_color(theme::text())
                                .child(next.title.clone()),
                        )
                        .when(!subtitle.is_empty(), |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_muted())
                                    .child(subtitle),
                            )
                        }),
                )
                .when_some(bpm_text, |row, label| {
                    row.child(
                        div()
                            .flex_none()
                            .px(px(4.))
                            .py(px(1.))
                            .bg(theme::tag_bg())
                            .text_color(theme::tag_fg())
                            .font(theme::field_font())
                            .text_size(px(theme::FONT_MICRO))
                            .child(label),
                    )
                })
                .on_click(move |_, _, cx| {
                    activate.update(cx, |library, cx| {
                        library.activate(id, cx);
                    });
                }),
        )
        .into_any_element()
}
