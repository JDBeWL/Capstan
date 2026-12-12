//! 组件绘制入口。

use super::*;

impl Render for TrackList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.cover_watch.begin(window);
        // 查询、作用域、删除曲目都会让可见投影换代；只有这时才需要清掉看不见的勾选。
        let generation = self.library.read(cx).visible_generation();
        let content_revision = self.library.read(cx).content_revision();
        self.track_cache
            .borrow_mut()
            .sync(generation, content_revision);
        if generation != self.selection_generation {
            self.selection_generation = generation;
            self.prune_selection(cx);
        }
        if generation != self.stagger_generation {
            self.stagger_generation = generation;
            self.schedule_stagger(cx);
        }
        let stagger = self.stagger_started.and_then(|started| {
            (started.elapsed() < Duration::from_millis(anim::STAGGER_WINDOW_MS))
                .then_some(self.stagger_seq)
        });

        // 删除动画。一次渲染只采样一次，所有行共用同一个进度。
        let removal = self.removing;
        let remove_progress = removal.map_or(0.0, |row| {
            motion::transition(
                (
                    ElementId::named_usize("row-remove", row.generation as usize),
                    "progress",
                ),
                1.0,
                motion::Transition::new(Duration::from_millis(theme::MOTION_ROW_MS))
                    .ease(theme::ease_mech()),
                window,
                cx,
            )
        });

        let (
            count,
            total,
            playing,
            focus,
            filtering,
            sort_key,
            scanning,
            scoped,
            scope,
            from_list,
            loading,
        ) = {
            let library = self.library.read(cx);
            (
                library.visible_len(),
                library.len(),
                // 用 `now_playing` 而不是队列光标 `current_id`，后者导入完成时
                // 就指向第一首，会把第 1 行误标成播放中。
                library.now_playing(),
                // 光标的值一直在（`Enter` / `Delete` 要它），底色只在键盘真的动过之后才画。
                library.focus().filter(|_| library.shows_cursor()),
                // 用 `has_query()` 而不是 `is_filtering()`，后者在「只进了一张
                // 专辑、没搜索」时也是 `true`。
                library.has_query(),
                library.sort_key(),
                library.scanning(),
                library.scope().is_scoped(),
                library.scope_label(),
                matches!(library.scope(), Scope::Collection(_) | Scope::Favorites),
                library.loading(),
            )
        };
        let (kind, collection) = {
            let library = self.library.read(cx);
            let scope = library.scope();
            (
                scope.kind(),
                match scope {
                    Scope::Collection(id) => Some(id),
                    _ => None,
                },
            )
        };
        let reorderable = toolbar::can_reorder(collection.is_some(), filtering, count);

        // `in_search` 判的是「停在搜索页」而不是「有搜索词」，曲库页用顶栏过滤时仍算曲库页。
        let in_search = self.shell.read(cx).nav_section() == crate::shell::NavSection::Search;
        let headed_elsewhere = scoped || in_search;

        // 搜索页不提供多选；在曲库开着多选再搜进来时，选择状态留着，界面先按单选画。
        let chosen_count = self.selected.len();
        let selecting = self.selecting && !in_search;
        let selected = Rc::clone(&self.selected);

        let center_width = self.shell.read(cx).center_width().min(theme::CONTENT_MAX_W);
        let breakpoint = self.shell.read(cx).breakpoint();
        let current_scope = self.library.read(cx).scope().clone();
        let hero: Option<HeroInfo> = if self.shell.read(cx).nav_section() == NavSection::Tracks {
            App::update_entity(cx, &self.library, |library, app| {
                detail::hero_for(library, &current_scope, app)
            })
        } else {
            None
        };
        let album_detail =
            theme::aligned_track_table() && kind == ScopeKind::Album && hero.is_some();
        let hide_thumb = album_detail
            && hero
                .as_ref()
                .and_then(|info| info.cover_id)
                .is_some_and(|id| {
                    self.track_cache
                        .borrow_mut()
                        .shares_album_cover(self.library.read(cx), id)
                });
        let row_extras = theme::ROW_PAD_LEFT
            + theme::GAP_MD
            + if selecting { CHECK_W } else { 0.0 }
            + if reorderable { HANDLE_W } else { 0.0 };
        let show_bpm = breakpoint != Breakpoint::Narrow
            && (self.settings.read(cx).settings().auto_mix.enabled
                || sort_key == capstan_core::SortKey::Bpm
                || self.library.read(cx).is_smart_mix());
        let bpm_w = if show_bpm { BPM_W } else { 0.0 };
        let width = (center_width - row_extras - bpm_w).max(0.0);
        let inset = if album_detail {
            detail::album_inset(width - self.columns.index - LIKE_W - theme::COLUMN_TIME_W)
        } else {
            0.0
        };
        let content_width = width - 2.0 * inset;
        let available =
            (content_width - self.columns.index - LIKE_W - theme::COLUMN_TIME_W - self.columns.gap)
                .max(0.0);
        self.columns.album =
            shared_album_width(available, self.columns.album, &mut self.album_ratio);
        let fit = column_fit(
            self.columns,
            content_width,
            row::show_album_column(breakpoint.shows_album_column(), kind),
        );

        let env = RowEnv {
            inset,
            hide_thumb,
            row_height: self.shell.read(cx).row_height(),
            show_album: fit.album.is_some(),
            show_bpm,
            title_width: fit.title,
            album_width: fit.album.unwrap_or(0.0),
            gap: fit.gap,
            kind,
            reorderable,
            selectable: selecting,
            columns: self.columns,
        };

        // 页头并入滚动区只发生在两种页面，即搜索结果与专辑或艺术家详情。
        // 曲库页没有页头，工具条固定、只滚行。
        let page_head = if in_search && filtering && count > 0 {
            Some(PageHead::Search)
        } else if hero.is_some() {
            Some(PageHead::Scope(current_scope))
        } else {
            None
        };
        let query = self.library.read(cx).query();

        let list_weak = Self::weak(cx);
        let track_cache = Rc::clone(&self.track_cache);
        let toolbar_state = toolbar::ToolbarState {
            count,
            total,
            filtering,
            sort_key,
            scanning,
            scoped,
            kind,
            from_list,
            scope: scope.clone(),
            headed_elsewhere,
            in_search,
            selecting,
            follow: self.library.read(cx).list_follows_playback(),
        };

        if let Some(head) = page_head {
            // 页头是列表项 0，整页共用一个滚动条。
            let overdraw = px(env.row_height * 4.0);
            if self.page_head.as_ref() == Some(&head) {
                if count != self.page_rows {
                    self.page.splice(1..self.page_rows + 1, count);
                    // 新行给统一高度提示，否则滚到没渲染过的区域时滚动条长度会缩水。
                    self.page = self
                        .page
                        .clone()
                        .with_uniform_item_height(px(env.row_height));
                    self.page_rows = count;
                    if head == PageHead::Search {
                        // 搜索结果增减会让分组的显隐变化，页头高度跟着变。
                        self.page.remeasure_items(0..1);
                    }
                }
                if query != self.page_query {
                    if head == PageHead::Search {
                        // 结果摘要的高度随命中项变化，页头要重新量。
                        self.page.remeasure_items(0..1);
                    }
                    self.page.scroll_to(ListOffset {
                        item_ix: 0,
                        offset_in_item: px(0.),
                    });
                    self.page_query.clone_from(&query);
                }
                if breakpoint != self.page_breakpoint {
                    // 断点变化后页头会重排；保留旧高度当提示，等它可见时重新量。
                    self.page.remeasure_items(0..1);
                    self.page_breakpoint = breakpoint;
                }
                if head == PageHead::Search && (center_width - self.page_center_width).abs() >= 0.5
                {
                    // 面板开合与拖动窗口会换分组列数或并排方式，页头高度必须重新量。
                    self.page.remeasure_items(0..1);
                    self.page_center_width = center_width;
                }
                if selecting != self.page_selecting {
                    // 批量操作条出现与消失会改变页头高度。
                    self.page.remeasure_items(0..1);
                    self.page_selecting = selecting;
                }
            } else {
                self.page = ListState::new(count + 1, ListAlignment::Top, overdraw)
                    .with_uniform_item_height(px(env.row_height));
                self.page_rows = count;
                self.page_query.clone_from(&query);
                self.page_breakpoint = breakpoint;
                self.page_center_width = center_width;
                self.page_selecting = selecting;
            }
            self.page_head = Some(head.clone());

            let page = self.page.clone();
            let track_cache = Rc::clone(&track_cache);
            let library = self.library.clone();
            let covers = self.covers.clone();
            let cover_watch = self.cover_watch.clone();
            let analysis = self.analysis.clone();
            let shell = self.shell.clone();
            let search_page = self.search_page.clone();
            let list_weak = list_weak.clone();
            let selected = Rc::clone(&selected);
            let toolbar = toolbar_state.clone();
            let page_query = query.clone();
            let scope_label = scope.clone();
            let page_body = list(page.clone(), move |ix, window, cx| {
                if ix == 0 {
                    let mut header = div().relative().flex_none().flex().flex_col().w_full();
                    match &head {
                        PageHead::Search => header = header.child(search_page.clone()),
                        PageHead::Scope(_) => {
                            if let Some(info) = hero.as_ref() {
                                if let Some(path) = info.cover_file.as_deref() {
                                    header = header.child(cover_watch.file(path));
                                } else if let Some(id) = info.cover_id {
                                    header = header.child(cover_watch.track(id));
                                }
                                // 多选开关进头图的「更多操作」菜单，不再单独占一行。
                                let multi_select = (count > 0).then(|| detail::MultiSelectAction {
                                    selecting,
                                    on_toggle: Rc::new({
                                        let list = list_weak.clone();
                                        move |cx: &mut App| {
                                            list.update(cx, TrackList::toggle_selection_mode).ok();
                                        }
                                    }),
                                });
                                header = header.child(detail::hero(
                                    info,
                                    library.clone(),
                                    &covers,
                                    shell.clone(),
                                    multi_select,
                                    window,
                                    cx,
                                ));
                            }
                        }
                    }
                    header = header.child(chrome(
                        &library,
                        &shell,
                        list_weak.clone(),
                        env,
                        &toolbar,
                        selecting,
                        chosen_count,
                        Rc::clone(&selected),
                        count,
                        collection,
                        window,
                        cx,
                    ));
                    if count == 0 {
                        header = header.child(empty_body(
                            loading,
                            total,
                            0,
                            &library,
                            &page_query,
                            scope_label.clone(),
                            from_list,
                            window,
                            cx,
                        ));
                    }
                    return header.into_any_element();
                }

                let index = ix - 1;
                let Some(track) =
                    visible_tracks_cached(&library, &track_cache, index..index + 1, cx)
                        .into_iter()
                        .next()
                else {
                    return div().into_any_element();
                };
                let state = row::RowState::of(track.id, playing, focus);
                let picked = selected.contains(&track.id);
                let motion = row_motion(index, removal, remove_progress, env.row_height);
                let enter = stagger.and_then(|seq| stagger_enter(seq, index));
                let item = row::row(
                    index,
                    track.as_ref(),
                    state,
                    picked,
                    env,
                    &library,
                    &list_weak,
                    &covers,
                    &cover_watch,
                    &analysis,
                    motion,
                    enter,
                    window,
                    cx,
                );
                detail::inset_item(item, env.inset)
            })
            .size_full()
            .into_any_element();

            return div()
                .relative()
                .size_full()
                .min_h_0()
                .child(
                    div()
                        .w_full()
                        .max_w(px(theme::CONTENT_MAX_W))
                        .h_full()
                        .mx_auto()
                        .flex()
                        .flex_col()
                        .child(div().flex_1().min_h_0().child(page_body)),
                )
                .child(crate::common::scroll::scrollbar(
                    &self.page,
                    "track-page-scrollbar",
                ))
                .into_any_element();
        }

        self.page_head = None;
        let header = chrome(
            &self.library,
            &self.shell,
            list_weak.clone(),
            env,
            &toolbar_state,
            selecting,
            chosen_count,
            Rc::clone(&self.selected),
            count,
            collection,
            window,
            cx,
        );

        let body: AnyElement = if count == 0 {
            empty_body(
                loading,
                total,
                0,
                &self.library,
                &query,
                scope,
                from_list,
                window,
                cx,
            )
        } else {
            let library = self.library.clone();
            let covers = self.covers.clone();
            let cover_watch = self.cover_watch.clone();
            let analysis = self.analysis.clone();
            let list = Self::weak(cx);
            let track_cache = Rc::clone(&track_cache);
            uniform_list("track-list", count, move |range, window, cx| {
                // 走可见投影而不是曲库本体，只取可视区那几首；已画过的行直接复用投影。
                let tracks = visible_tracks_cached(&library, &track_cache, range.clone(), cx);
                tracks
                    .into_iter()
                    .enumerate()
                    .map(|(offset, track)| {
                        let index = range.start + offset;
                        let state = row::RowState::of(track.id, playing, focus);
                        let picked = selected.contains(&track.id);
                        let motion = row_motion(index, removal, remove_progress, env.row_height);
                        let enter = stagger.and_then(|seq| stagger_enter(seq, index));
                        row::row(
                            index,
                            track.as_ref(),
                            state,
                            picked,
                            env,
                            &library,
                            &list,
                            &covers,
                            &cover_watch,
                            &analysis,
                            motion,
                            enter,
                            window,
                            cx,
                        )
                    })
                    .collect::<Vec<AnyElement>>()
            })
            .size_full()
            .track_scroll(&self.scroll)
            .into_any_element()
        };

        div()
            .relative()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .w_full()
                    .max_w(px(theme::CONTENT_MAX_W))
                    .h_full()
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(div().flex_1().min_h_0().child(body)),
            )
            .child(crate::common::scroll::scrollbar(
                &self.scroll,
                "track-list-scrollbar",
            ))
            .into_any_element()
    }
}

/// 工具条、批量操作条与列头，纯列表模式固定在顶部，合成页里属于页头那一项。
#[allow(clippy::too_many_arguments)]
fn chrome(
    library: &Entity<LibraryEntity>,
    shell: &Entity<ShellEntity>,
    list: WeakEntity<TrackList>,
    env: RowEnv,
    state: &toolbar::ToolbarState,
    selecting: bool,
    chosen_count: usize,
    selected: Rc<HashSet<TrackId>>,
    rows: usize,
    collection: Option<CollectionId>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let toolbar_visible = !state.headed_elsewhere || state.scanning.is_some();

    let mut column = div().flex_none().flex().flex_col();
    if toolbar_visible {
        column = column.child(toolbar::toolbar(
            library,
            shell,
            list.clone(),
            state.clone(),
            window,
            cx,
        ));
    }

    if selecting {
        column = column.child(batch::batch_bar(batch::BatchBar {
            chosen_count,
            selected,
            rows,
            collection,
            library: library.clone(),
            list: list.clone(),
        }));
    }

    column
        .child(row::column_header(&env, list))
        .into_any_element()
}

fn empty_body(
    loading: bool,
    total: usize,
    count: usize,
    library: &Entity<LibraryEntity>,
    query: &str,
    scope: Option<String>,
    from_list: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if loading {
        empty::loading_library(cx.reduce_motion()).into_any_element()
    } else if total == 0 {
        empty::empty_library(library.clone(), window, cx).into_any_element()
    } else if count == 0 {
        if query.trim().is_empty() {
            empty::empty_scope(library.clone(), scope, from_list, window, cx).into_any_element()
        } else {
            empty::no_matches(library.clone(), total, query, window, cx).into_any_element()
        }
    } else {
        div().into_any_element()
    }
}

pub(super) fn row_motion(
    index: usize,
    removal: Option<Removal>,
    progress: f32,
    row_height: f32,
) -> row::RowMotion {
    match removal {
        Some(row) if index == row.visible_index => row::RowMotion {
            remove: progress,
            shift: 0.0,
        },
        Some(row) if index > row.visible_index => row::RowMotion {
            remove: 0.0,
            shift: -row_height * progress,
        },
        _ => row::RowMotion::default(),
    }
}

/// 本轮逐行入场的延迟。只照顾首屏前 `STAGGER_ROWS` 行，延迟按行号累加但不超过 6 行。
pub(super) fn stagger_enter(seq: u64, index: usize) -> Option<(u64, u64)> {
    (index < anim::STAGGER_ROWS).then_some((seq, (index.min(6) as u64) * anim::STAGGER_ROW_MS))
}

/// 列宽在当前主区宽度下的实际布局。
/// 标题列永远是剩余宽度（窗口变宽就变宽），所以不存它；
/// 放不下时先扣掉空白，再压专辑，专辑到下限还不行就收起。
pub(super) struct ColumnFit {
    pub(super) title: f32,
    pub(super) album: Option<f32>,
    pub(super) gap: f32,
}

/// 窗口伸缩时，专辑按上一次的占比跟着标题一起缩放；占比在拖动分隔线后重新取样。
pub(super) fn shared_album_width(available: f32, album: f32, ratio: &mut Option<f32>) -> f32 {
    let share = *ratio.get_or_insert_with(|| {
        if available > 0.0 {
            (album / available).clamp(0.0, 1.0)
        } else {
            0.0
        }
    });
    if available <= 0.0 || share <= 0.0 {
        return album;
    }
    (available * share).clamp(ALBUM_MIN_W, 480.0)
}

pub(super) fn column_fit(
    columns: TrackColumns,
    content_width: f32,
    album_allowed: bool,
) -> ColumnFit {
    let fixed = columns.index + LIKE_W + theme::COLUMN_TIME_W;
    let mut gap = columns.gap.max(0.0);
    let mut album = album_allowed.then(|| columns.album.max(ALBUM_MIN_W));
    let mut title = content_width - fixed - album.unwrap_or(0.0) - gap;

    if title < TITLE_MIN_W {
        // 标题先占用空白，再压缩专辑，保住下限。
        gap = (gap - (TITLE_MIN_W - title)).max(0.0);
        title = content_width - fixed - album.unwrap_or(0.0) - gap;
    }
    if let Some(width) = album
        && title < TITLE_MIN_W
    {
        let room = content_width - fixed - gap - TITLE_MIN_W;
        album = (room >= ALBUM_MIN_W).then(|| width.min(room));
        title = content_width - fixed - album.unwrap_or(0.0) - gap;
    }
    let title = title.max(0.0);

    ColumnFit { title, album, gap }
}

/// 行与列头共用的布局与作用域参数。
#[derive(Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
pub(super) struct RowEnv {
    pub(super) inset: f32,
    pub(super) hide_thumb: bool,
    /// 行高，来自密度设置；`uniform_list` 用它算每一项的位置。
    pub(super) row_height: f32,
    pub(super) show_album: bool,
    pub(super) show_bpm: bool,
    /// 标题列的实际宽度（剩余宽度）。
    pub(super) title_width: f32,
    /// 专辑列的实际宽度。主区窄时小于用户拖出来的值，见 [`column_fit`]。
    pub(super) album_width: f32,
    /// 能借用的空白，落在时长右侧。拖宽某列时最多放到这里。
    pub(super) gap: f32,
    /// 作用域种类，决定副标题省哪段、列头第二段写谁。
    pub(super) kind: ScopeKind,
    /// 行首拖拽手柄 + 行内落点区。
    pub(super) reorderable: bool,
    pub(super) selectable: bool,
    /// 编号、空白与专辑的存储值；标题宽度不存，时长是常量。
    pub(super) columns: TrackColumns,
}

impl RowEnv {
    /// 与 `cells::title_cell` 同一判据，列头据此让出缩略图的宽度。
    pub(super) fn two_lines(self) -> bool {
        self.row_height >= TWO_LINE_MIN
    }

    pub(super) fn title_inset(self) -> f32 {
        if self.hide_thumb {
            // 保持文字与序号列拖动手柄之间的留白。
            theme::GAP_SM
        } else {
            self.thumb_size() + theme::GAP_MD
        }
    }

    pub(super) fn thumb_size(self) -> f32 {
        if self.two_lines() {
            THUMB
        } else {
            THUMB_COMPACT
        }
    }
}
