//! 播放队列的渲染与行绘制。

use super::*;

/// 远程插件队列只承载插件曲目，禁止本地曲目拖入混排，BPM 与过渡信息也不适用。
/// 抽成纯函数，便于不启动窗口直接断言。
pub(super) fn queue_accepts_local_drop(remote_queue: bool) -> bool {
    !remote_queue
}

impl Render for QueuePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_rows(cx);
        let library = self.library.read(cx);
        let playing = library.now_playing();
        let remote_queue = library.is_remote_queue_active();
        let order = if remote_queue && library.order_mode() == OrderMode::SmartMix {
            OrderMode::Sequential
        } else {
            library.order_mode()
        };
        let repeat = library.repeat_mode();
        let overlay = self.shell.read(cx).right_panel_overlays();
        // 待播段不截断。整条队列都要能滚到，列表本身是虚拟化的，多几行不增加渲染成本。
        // 行模型已经缓存，这里只读一个数字。
        let ahead = self.rows.ahead;
        // 「共 N 首」说的是队列，不是曲库。有队列时两者不相等（列着 4 首却写 131 首）。
        let total = library.queue_len();
        let analyzed_in_queue = if order == OrderMode::SmartMix && total > 0 {
            let analysis = self.analysis.read(cx);
            library
                .playlist()
                .order()
                .iter()
                .filter(|id| analysis.is_analyzed(**id))
                .count()
        } else {
            total
        };

        let header = div()
            .flex_none()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM))
            .px(px(theme::GAP_MD))
            .h(px(52.))
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(crate::common::section::eyebrow("Queue"))
                    .child(
                        div()
                            .text_size(px(theme::FONT_SUBTITLE))
                            .font_weight(theme::WEIGHT_TITLE)
                            .text_color(theme::text())
                            .child("播放队列"),
                    ),
            )
            .child(crate::common::section::field(thousands(total)))
            .child(mode_badge(order, repeat, &self.library))
            .when(overlay, |row| {
                row.child(panel_close_button("queue-close", &self.shell))
            });

        let summary_text = if total == 0 {
            "曲库为空".to_owned()
        } else if playing.is_none() {
            format!("共 {} 首 │ 尚未开始播放", thousands(total))
        } else {
            format!(
                "共 {} 首 │ 接下来 {} 首",
                thousands(total),
                thousands(ahead)
            )
        };
        let summary_text = if order == OrderMode::SmartMix && total > 0 && analyzed_in_queue < total
        {
            format!(
                "{summary_text} │ 分析 {}/{}",
                thousands(analyzed_in_queue),
                thousands(total)
            )
        } else {
            summary_text
        };

        let summary = div()
            .flex_none()
            .w_full()
            .min_w_0()
            .truncate()
            .px(px(theme::GAP_MD))
            .py(px(theme::GAP_SM))
            .font(theme::field_font())
            .text_size(px(theme::FONT_CAPTION))
            .text_color(theme::text_muted())
            .child(summary_text);

        let row_count = self.rows.entries().len();
        let rows = Rc::clone(&self.rows.entries);
        let accepts_drop = queue_accepts_local_drop(remote_queue);
        let drop_library = self.library.clone();
        let library_entity = self.library.clone();
        let shell_entity = self.shell.clone();
        let covers_entity = self.covers.clone();
        let analysis_entity = self.analysis.clone();
        let toast_entity = self.toast.clone();
        let plugin_host = self.plugin_host.clone();
        let panel_entity = cx.entity().downgrade();

        let body: AnyElement = if row_count == 0 {
            empty_queue(total)
        } else {
            list(self.scroll.clone(), move |ix, window, cx| {
                let Some(entry) = rows.get(ix) else {
                    return div().into_any_element();
                };
                match entry {
                    QueueEntry::Track { id, kind, number } => {
                        // 查找下一条曲目用于提供「⇄ 编辑过渡」入口与契合度指示点。
                        let next_id = rows.get(ix + 1..).and_then(|tail| {
                            tail.iter().find_map(|next| match next {
                                QueueEntry::Track { id, .. } => Some(*id),
                                QueueEntry::Divider(_) => None,
                            })
                        });
                        // 先拷出曲目、BPM、调性与过渡契合度再放开借用，行回调还要可变借用 `cx`。
                        let (track, bpm, camelot, compat, editable_next) = {
                            let lib = library_entity.read(cx);
                            let analysis = analysis_entity.read(cx);
                            let track = lib.playlist().by_id(*id).cloned();
                            // 远程插件队列不展示 BPM 与调性，也不提供本地过渡编排。
                            let bpm = if remote_queue {
                                None
                            } else {
                                track.as_ref().and_then(|t| lib.effective_bpm(t))
                            };
                            let camelot = if remote_queue {
                                None
                            } else {
                                analysis.camelot(*id)
                            };
                            // 流媒体或插件曲目不支持本地过渡编排，两端均为本地曲才提供过渡编辑与契合度指示。
                            let editable_next =
                                track.as_ref().zip(next_id).and_then(|(cur, next)| {
                                    if next == *id || cur.is_remote() {
                                        return None;
                                    }
                                    let next_track = lib.playlist().by_id(next)?;
                                    (!next_track.is_remote()).then_some(next)
                                });
                            let compat =
                                track.as_ref().zip(editable_next).and_then(|(cur, next)| {
                                    let an_a = analysis.get(*id)?;
                                    let an_b = analysis.get(next)?;
                                    let next_track = lib.playlist().by_id(next)?;
                                    let item_a = capstan_analysis::ArrangeItem::from_analysis(
                                        *id,
                                        &an_a,
                                        cur.artist.as_deref(),
                                        cur.album.as_deref(),
                                    );
                                    let item_b = capstan_analysis::ArrangeItem::from_analysis(
                                        next,
                                        &an_b,
                                        next_track.artist.as_deref(),
                                        next_track.album.as_deref(),
                                    );
                                    Some(capstan_analysis::pair_score(&item_a, &item_b))
                                });
                            (track, bpm, camelot, compat, editable_next)
                        };
                        match track {
                            Some(track) => queue_row(
                                *number,
                                &track,
                                *kind,
                                bpm,
                                camelot,
                                compat,
                                editable_next,
                                accepts_drop,
                                &panel_entity,
                                &library_entity,
                                &shell_entity,
                                &covers_entity,
                                &toast_entity,
                                plugin_host.as_ref(),
                                window,
                                cx,
                            )
                            .into_any_element(),
                            None => div().into_any_element(),
                        }
                    }
                    QueueEntry::Divider(label) => section_divider(label).into_any_element(),
                }
            })
            .size_full()
            .into_any_element()
        };

        div()
            .flex_none()
            .w(px(theme::RIGHT_PANEL_W))
            // 只写 `w()` 压不住内容。flex 默认 `min-width: auto`，长歌名会把面板撑宽，
            // 需要 `min_w` 与 `max_w` 共同约束。
            .min_w(px(theme::RIGHT_PANEL_W))
            .max_w(px(theme::RIGHT_PANEL_W))
            .overflow_hidden()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .child(header)
            .child(summary)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .relative()
                    // 拖到空白处 = 接在当前曲的下一行。行内落点会先处理拖拽，所以这里只在
                    // 没压在任何一行上时才生效。远程插件队列禁止混入本地曲目，不接拖放。
                    .when(accepts_drop, |panel_body| {
                        let library = drop_library.clone();
                        panel_body.on_drop::<DragTrack>(move |drag, _window, cx| {
                            library.update(cx, |library, cx| {
                                let at = library.playlist().cursor() + 1;
                                library.insert_in_queue(&[drag.id], at, cx);
                            });
                        })
                    })
                    .child(body)
                    .child(crate::common::scroll::scrollbar(
                        &self.scroll,
                        "queue-list-scrollbar",
                    )),
            )
    }
}

fn section_divider(label: &'static str) -> impl IntoElement {
    div()
        .flex_none()
        .h(px(DIVIDER_H))
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .px(px(theme::GAP_MD))
        .child(div().flex_1().h(px(1.)).bg(theme::border_soft()))
        .child(
            div()
                .flex_none()
                .child(crate::common::section::section_heading(label)),
        )
        .child(div().flex_1().h(px(1.)).bg(theme::border_soft()))
}

fn empty_queue(total: usize) -> AnyElement {
    let (hint, detail) = if total == 0 {
        ("队列是空的", "先导入音乐，队列才会有内容")
    } else {
        ("尚未开始播放", "在上面挑一首开始，这里就会跟上")
    };

    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(theme::GAP_SM))
        .px(px(theme::GAP_LG))
        .child(icon(Glyph::Queue, 32., theme::text_faint()))
        .child(
            div()
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text_muted())
                .child(hint),
        )
        .child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_faint())
                .child(detail),
        )
        .into_any_element()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowKind {
    Played,
    /// 正在播与按下播放会从这里开始。
    Current,
    Upcoming,
}

fn mode_badge(
    order: OrderMode,
    repeat: RepeatMode,
    library: &Entity<LibraryEntity>,
) -> impl IntoElement {
    let (label, glyph, active) = match (repeat, order) {
        (RepeatMode::One, _) => ("单曲循环", Glyph::RepeatOne, true),
        (_, OrderMode::Shuffle) => ("随机", Glyph::Shuffle, true),
        (_, OrderMode::SmartMix) => ("智能混排", Glyph::SmartMix, true),
        (RepeatMode::All, OrderMode::Sequential) => ("列表循环", Glyph::RepeatAll, true),
        (RepeatMode::Off, OrderMode::Sequential) => ("顺序", Glyph::List, false),
    };

    let mut badge = div()
        .id("queue-mode-badge")
        .flex_none()
        .flex()
        .items_center()
        .gap(px(theme::GAP_XS))
        .px(px(theme::GAP_SM))
        .py(px(3.))
        .when(theme::is_textured(), |el| {
            el.rounded(px(theme::radius_sm()))
        })
        .bg(if active {
            theme::control()
        } else {
            theme::elevated()
        })
        .text_color(if active {
            theme::text_on_control()
        } else {
            theme::text_muted()
        })
        .text_size(px(theme::FONT_CAPTION))
        .font_weight(theme::WEIGHT_BUTTON)
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .child(icon_inherit(glyph, 13.)),
        )
        .child(label);

    if order == OrderMode::SmartMix {
        let library = library.clone();
        badge = badge
            .cursor_pointer()
            .tooltip(crate::common::tooltip::builder("点击重新编排智能混排队列"))
            .hover(|s| s.bg(theme::accent()).text_color(theme::text_on_accent()))
            .on_click(move |_, _, cx| {
                library.update(cx, LibraryEntity::reroll_smart_mix);
            });
    }

    badge
}

/// 行内的半个落点。`below` 为真时插到这一行之后，否则之前。
/// 上半与下半拼起来正好铺满一行，落点线画在哪一半，曲目就插到哪一边。
fn queue_drop_zone(
    number: usize,
    below: bool,
    track_id: TrackId,
    library: &Entity<LibraryEntity>,
) -> AnyElement {
    let library = library.clone();
    div()
        .id((
            if below {
                "queue-drop-below"
            } else {
                "queue-drop-above"
            },
            number,
        ))
        .absolute()
        .left_0()
        .right_0()
        .h(px(ROW_H / 2.0))
        .when(below, |zone| zone.bottom(px(0.)))
        .when(!below, |zone| zone.top(px(0.)))
        .drag_over::<DragTrack>(move |style, _, _, _| {
            let style = style.border_color(theme::control());
            if below {
                style.border_b_2()
            } else {
                style.border_t_2()
            }
        })
        .on_drop::<DragTrack>(move |drag, _window, cx| {
            library.update(cx, |library, cx| {
                let pos = library
                    .playlist()
                    .order()
                    .iter()
                    .position(|id| *id == track_id);
                library.insert_in_queue(&[drag.id], drop_index(pos, below), cx);
            });
        })
        .into_any_element()
}

/// 落点 → `order` 里的插入下标。找不到这一行（曲目刚被删）时按队首算，别把整条队列往后挪。
fn queue_row(
    number: usize,
    track: &Track,
    kind: RowKind,
    bpm: Option<f32>,
    camelot: Option<String>,
    compat: Option<f32>,
    next_id: Option<TrackId>,
    accepts_drop: bool,
    panel: &WeakEntity<QueuePanel>,
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    covers: &Entity<CoverCache>,
    toast: &Entity<ToastEntity>,
    plugin_host: Option<&Arc<PluginHostManager>>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let track_id = track.id;
    let duration = track
        .duration
        .map_or_else(|| "--:--".to_owned(), format_duration);
    let current = kind == RowKind::Current;
    let played = kind == RowKind::Played;
    let hover_id = ElementId::from(("queue-row", number));
    let hover = crate::common::hover::row_progress(hover_id.clone(), window, cx);

    let title_color = match kind {
        RowKind::Played => theme::text_muted(),
        RowKind::Current | RowKind::Upcoming => theme::text(),
    };
    let meta_color = match kind {
        RowKind::Played => theme::text_faint(),
        RowKind::Current | RowKind::Upcoming => theme::text_muted(),
    };

    // 每行独立的 group 名。共用一个的话鼠标进任意一行、所有行都会亮。
    let group: SharedString = format!("queue-row-{number}").into();

    let mut row = div()
        .id(hover_id.clone())
        .group(group.clone())
        .flex_none()
        .relative()
        // `uniform_list` 的行默认按内容定宽。`w_full` 给时长列右对齐的参照系，
        // `min_w_0` 才允许标题列收缩。
        .w_full()
        .min_w_0()
        .h(px(ROW_H))
        .flex()
        .items_center()
        .pl(px(
            theme::ROW_PAD_LEFT + if current { 0.0 } else { 6.0 * hover }
        ))
        .pr(px(theme::GAP_MD))
        .cursor_pointer()
        .border_b_1()
        .border_color(theme::border_soft())
        .bg(theme::transparent())
        .when(!current, |row| {
            row.on_hover(crate::common::hover::bind(hover_id))
        });

    if !current {
        row = row
            .child(
                div()
                    .absolute()
                    .when(theme::wipes_on_hover(), |el| {
                        el.left_0().top_0().bottom_0().w(relative(hover))
                    })
                    .when(!theme::wipes_on_hover(), |el| el.inset_0().opacity(hover))
                    .bg(theme::hover()),
            )
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .w(px(4.))
                    .h(relative(hover))
                    .bg(theme::trace()),
            );
    }

    row = row.on_click({
        let library = library.clone();
        move |_, _, cx| {
            library.update(cx, |library, cx| {
                library.activate(track_id, cx);
            });
        }
    });

    // 上下两半各是一个落点。上半插到这一行之前，下半插到之后。
    // 插入位置在落的那一刻按曲目在 `order` 里的下标算，不能用行号，分段标签也占行号。
    // 远程插件队列禁止拖入本地曲目，连落点都不铺。
    if accepts_drop {
        row = row
            .child(queue_drop_zone(number, false, track_id, library))
            .child(queue_drop_zone(number, true, track_id, library));
    }

    row = row
        .child(index_cell(
            number,
            current,
            group.clone(),
            track_id,
            library,
        ))
        .child(
            div()
                .flex_none()
                .pr(px(theme::GAP_SM))
                .child(crate::common::cover::thumb(
                    covers,
                    library,
                    track_id,
                    COVER,
                    theme::radius_sm(),
                    Glyph::Music,
                    crate::common::cover::initial_of(&track.title),
                    cx,
                )),
        )
        .child(title_cell(number, track, title_color, meta_color));

    // 队列行本身也可拖拽，拖到别的行上就是重排（`queue_insert` 对已在队列里的曲目是挪位）。
    // 远程插件队列不允许拖出混入本地队列，因此不挂拖拽源。
    if accepts_drop {
        row = row.on_drag(
            DragTrack {
                id: track_id,
                title: SharedString::from(track.title.clone()),
            },
            |drag: &DragTrack, _, _, cx| cx.new(|_| DragGhost::new(drag.title.clone())),
        );
    }

    let tag_text = match (bpm, camelot) {
        (Some(v), Some(code)) => Some(format!("{v:.0} · {code}")),
        (Some(v), None) => Some(format!("{v:.0}")),
        (None, Some(code)) => Some(code),
        (None, None) => None,
    };

    // 存在下一首时在 BPM 左侧悬停露出「⇄」过渡编辑入口与和声、速度契合度色点，
    // 保证末曲标签仍与时长列对齐。
    let mut row = row
        .when_some(next_id.filter(|&next| next != track_id), |row, next| {
            let panel = panel.clone();
            let group = group.clone();
            let tip = match compat {
                Some(score) => {
                    let pct = (score.clamp(0.0, 1.0) * 100.0).round() as u32;
                    let level = if score >= 0.72 {
                        "顺滑"
                    } else if score >= 0.48 {
                        "适中"
                    } else {
                        "跨度较大"
                    };
                    format!("与下一首过渡契合度 {pct}%（{level}）· 点击编辑过渡")
                }
                None => "编辑与下一首之间的过渡".to_owned(),
            };
            row.child(
                div()
                    .id(("queue-mix-edit", number))
                    .flex_none()
                    .mr(px(theme::GAP_XS))
                    .px(px(4.))
                    .py(px(1.))
                    .bg(theme::elevated())
                    .text_color(theme::text_muted())
                    .text_size(px(theme::FONT_MICRO))
                    .opacity(0.0)
                    .group_hover(group, |s| s.opacity(1.0))
                    .hover(|s| s.bg(theme::accent()).text_color(theme::text_on_accent()))
                    .tooltip(crate::common::tooltip::builder(tip))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = panel.update(cx, |_, cx| {
                            cx.emit(QueuePanelEvent::EditTransition(track_id, next));
                        });
                    })
                    .child("⇄"),
            )
        })
        .when_some(compat, |row, score| {
            let dot_color = if score >= 0.72 {
                rgb(0x22c55e)
            } else if score >= 0.48 {
                rgb(0xf59e0b)
            } else {
                rgb(0xef4444)
            };
            let pct = (score.clamp(0.0, 1.0) * 100.0).round() as u32;
            let level = if score >= 0.72 {
                "顺滑"
            } else if score >= 0.48 {
                "适中"
            } else {
                "跨度较大"
            };
            row.child(
                div()
                    .id(("queue-compat-dot", number))
                    .flex_none()
                    .mr(px(theme::GAP_XS))
                    .size(px(6.))
                    .rounded(px(theme::radius_pill()))
                    .bg(dot_color)
                    .tooltip(crate::common::tooltip::builder(format!(
                        "与下一首过渡契合度 {pct}%（{level}）"
                    ))),
            )
        })
        .when_some(tag_text, |row, text| {
            row.child(
                div()
                    .flex_none()
                    .mr(px(theme::GAP_XS))
                    .px(px(4.))
                    .py(px(1.))
                    .bg(theme::tag_bg())
                    .text_color(theme::tag_fg())
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_MICRO))
                    .child(text),
            )
        })
        // 时长列固定宽度而不是 `flex_1`，后者的右边界取决于标题长度，会把这一列撑宽。
        .child(
            div()
                .flex_none()
                .w(px(DURATION_W))
                .flex()
                .justify_end()
                .text_size(px(theme::FONT_CAPTION))
                .font(theme::field_font())
                .text_color(if played {
                    theme::text_faint()
                } else {
                    theme::text_muted()
                })
                .child(duration),
        );

    // 引擎解不了的格式照常列出，只压暗并给出原因；队列推进会跳过它们，点击只得到一条提示。
    if let Some(reason) = track.unplayable_reason() {
        row = row
            .opacity(theme::UNPLAYABLE_OPACITY)
            .tooltip(crate::common::tooltip::builder(reason));
    }

    // 这里的「播放」只能跳播、不能重设队列。重设会丢弃当前随机顺序，回到曲库顺序。
    let album_track = track.clone();
    let album_shell = shell.clone();
    let album_lib = library.clone();
    let album_toast = toast.clone();
    let album_host = plugin_host.cloned();
    let artist_track = track.clone();
    let artist_shell = shell.clone();
    let artist_lib = library.clone();
    let artist_toast = toast.clone();
    let artist_host = plugin_host.cloned();
    let hooks = crate::common::menu::TrackMenuHooks::none()
        .in_queue()
        .play({
            let library = library.clone();
            move |id, cx| {
                library.update(cx, |library, cx| {
                    library.activate(id, cx);
                });
            }
        })
        .open_album(move |title, cx| {
            crate::components::plugin_page::open_track_album(
                Some(&album_track),
                &title,
                album_host.clone(),
                &album_shell,
                &album_lib,
                Some(&album_toast),
                cx,
            );
        })
        .open_artist(move |name, cx| {
            crate::components::plugin_page::open_track_artist(
                Some(&artist_track),
                &name,
                artist_host.clone(),
                &artist_shell,
                &artist_lib,
                Some(&artist_toast),
                cx,
            );
        });
    row.context_menu(crate::common::menu::track_context_menu(
        library.clone(),
        track_id,
        hooks,
    ))
}

/// 序号位，平时是序号，悬停时换成 ▶，点一下跳到这一首。
/// 两层重叠在同一格，靠 `group_hover` 切透明度。若逐行记 `hovered`，滑过每行都要 `notify`。
fn index_cell(
    number: usize,
    current: bool,
    group: SharedString,
    track_id: capstan_core::TrackId,
    library: &Entity<LibraryEntity>,
) -> impl IntoElement {
    if current {
        return div()
            .flex_none()
            .w(px(INDEX_W))
            .flex()
            .items_center()
            .justify_end()
            .pr(px(theme::ROW_INDEX_GAP))
            .child(if theme::is_textured() {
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
                            .child(format!("{number}")),
                    )
            } else {
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(24.))
                    .h(px(18.))
                    .bg(theme::accent())
                    .child(crate::common::ornament::cut_br(theme::CUT_SM, theme::bg()))
                    .child(
                        div()
                            .font(theme::field_font())
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_on_accent())
                            .child(format!("{number}")),
                    )
            })
            .into_any_element();
    }

    div()
        .id(("queue-index", number))
        .flex_none()
        .relative()
        .w(px(INDEX_W))
        .flex()
        .items_center()
        .justify_end()
        .pr(px(theme::ROW_INDEX_GAP))
        .cursor_pointer()
        .on_click({
            let library = library.clone();
            move |_, _, cx| {
                // 必须阻断冒泡。整行上已经有一个 `activate` 回调，不阻断的话一次点击会重播两遍。
                cx.stop_propagation();
                library.update(cx, |library, cx| {
                    library.activate(track_id, cx);
                });
            }
        })
        .child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_faint())
                .group_hover(group.clone(), |style| style.opacity(0.0))
                .child(format!("{number}")),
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
                .group_hover(group, |style| style.opacity(1.0))
                .child(icon(Glyph::Play, 10., theme::text())),
        )
        .into_any_element()
}

/// 队列行标题格的副标题。优先艺术家，缺失时退回专辑；专辑等于文件所在文件夹名时视为未填。
/// 队列是有序的行，专辑名不参与辨认，只在没有艺术家时兜底。
fn title_cell(
    number: usize,
    track: &Track,
    title_color: Rgba,
    meta_color: Rgba,
) -> impl IntoElement {
    let subtitle = queue_meta(track);

    let title_line = div()
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .w_full()
        .min_w_0()
        .child(
            div()
                .id(("queue-title", number))
                .min_w_0()
                .truncate()
                .text_size(px(theme::FONT_TRACK))
                .text_color(title_color)
                .tooltip(crate::common::tooltip::builder(track.title.clone()))
                .child(track.title.clone()),
        );

    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(1.))
        .child(title_line)
        .when(!subtitle.is_empty(), |cell| {
            cell.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(meta_color)
                    .truncate()
                    .child(subtitle),
            )
        })
}
