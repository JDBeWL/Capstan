//! 搜索过滤与可见行投影。`visible` 存可见曲目在 `playlist.tracks()` 里的下标，无过滤时为 `None`。
//! 改变曲目集合或作用域的地方都要调 [`LibraryEntity::recompute_visible`]。

use std::rc::Rc;

use capstan_core::{Track, TrackId, artist_matches};

use crate::entities::filter;
use crate::platform::*;

use super::LibraryEntity;
use super::scope::Scope;

/// 把请求区间夹进可见行数以内。投影可能在列表取数据之前刚收窄，两端都要夹。
fn clamp_rows(range: std::ops::Range<usize>, len: usize) -> std::ops::Range<usize> {
    let end = range.end.min(len);
    range.start.min(end)..end
}

/// 这个查询串算不算「用户在搜索」。纯空白不算。`parse_query` 拆出空词表、等价于没搜，两边口径要一致。
pub fn searching(query: &str) -> bool {
    !query.trim().is_empty()
}

impl LibraryEntity {
    pub fn query(&self) -> String {
        self.browse_state.query.borrow().clone()
    }

    /// 投影是否生效（作用域收窄或有搜索词）。名字易误读成「用户在搜索吗」，那个语义用 [`Self::has_query`]。
    pub fn is_filtering(&self) -> bool {
        self.browse_state.visible.borrow().is_some()
    }

    /// 用户是否输入了搜索词。判据是 `query` 而非 `visible`，只进了一张专辑时为 `false`。
    pub fn has_query(&self) -> bool {
        searching(&self.browse_state.query.borrow())
    }

    /// 可见行数；无投影时等于曲库长度。列表用它作 `uniform_list` 的 `item_count`。
    pub fn visible_len(&self) -> usize {
        match &*self.browse_state.visible.borrow() {
            Some(rows) => rows.len(),
            None => self.playlist.len(),
        }
    }

    /// 取可见区间的曲目，只克隆这一段。
    pub fn visible_tracks(&self, range: std::ops::Range<usize>) -> Vec<Track> {
        let std::ops::Range { start, end } = clamp_rows(range, self.visible_len());
        match &*self.browse_state.visible.borrow() {
            Some(rows) => {
                let tracks = self.playlist.tracks();
                rows[start..end]
                    .iter()
                    .filter_map(|index| tracks.get(*index).cloned())
                    .collect()
            }
            None => self.playlist.tracks()[start..end].to_vec(),
        }
    }

    /// 取可见区间的曲目 id（不 clone `Track`）。
    pub fn visible_ids(&self, range: std::ops::Range<usize>) -> Vec<TrackId> {
        let std::ops::Range { start, end } = clamp_rows(range, self.visible_len());
        match &*self.browse_state.visible.borrow() {
            Some(rows) => {
                let tracks = self.playlist.tracks();
                rows[start..end]
                    .iter()
                    .filter_map(|index| tracks.get(*index))
                    .map(|track| track.id)
                    .collect()
            }
            None => self.playlist.tracks()[start..end]
                .iter()
                .map(|track| track.id)
                .collect(),
        }
    }

    /// 可见投影的代次。只在投影重算时前进，渲染路径用它判断要不要清理失效选择。
    pub fn visible_generation(&self) -> u64 {
        self.browse_state.visible_generation.get()
    }

    /// 光标所在的可见行号。
    pub fn focus_row(&self) -> Option<usize> {
        self.browse_state.focus.get().and_then(|id| self.row_of(id))
    }

    /// 某首曲目落在第几行（可见投影内）。无投影时就是曲库下标。
    pub fn row_of(&self, id: TrackId) -> Option<usize> {
        match &*self.browse_state.visible.borrow() {
            Some(_) => self
                .browse_state
                .row_by_id
                .borrow()
                .as_ref()?
                .get(&id)
                .copied(),
            None => self.playlist.index_of(id),
        }
    }

    /// 这首曲目是否在当前可见投影里。无投影时只判断它还在不在曲库。
    pub fn is_visible(&self, id: TrackId) -> bool {
        match &*self.browse_state.visible.borrow() {
            Some(_) => self
                .browse_state
                .row_by_id
                .borrow()
                .as_ref()
                .is_some_and(|rows| rows.contains_key(&id)),
            None => self.playlist.by_id(id).is_some(),
        }
    }

    /// 设置搜索词并重算投影。搜索只改变哪些行可见，不改播放队列。
    /// 追加输入时只在上一批结果里继续收窄，开销跟结果数而不是整库走。
    pub fn set_query(&mut self, query: impl Into<String>, cx: &mut Context<Self>) {
        let query = query.into();
        let current = self.browse_state.query.borrow().clone();
        if current == query {
            return;
        }
        let old_terms = filter::parse_query(&current);
        let new_terms = filter::parse_query(&query);
        let can_narrow =
            self.browse_state.visible.borrow().is_some() && filter::narrows(&old_terms, &new_terms);
        *self.browse_state.query.borrow_mut() = query;

        if can_narrow {
            let fields = self.search_fields();
            let narrowed = filter::narrow_in(
                &fields,
                self.browse_state
                    .visible
                    .borrow()
                    .as_deref()
                    .unwrap_or_default(),
                &new_terms,
            );
            self.install_visible(Some(narrowed), cx);
        } else {
            self.recompute_visible(cx);
        }
        self.emit_browse(cx);
    }

    /// 重算投影（作用域 ∩ 搜索词），并把光标修正到仍然可见的位置。
    /// 没有搜索词时直接复用作用域，不构建整库小写字段。删除、排序、清空都会走到这里，
    /// 而它们绝大多数时候并没有在搜索。
    pub(super) fn recompute_visible(&mut self, cx: &mut Context<Self>) {
        let terms = filter::parse_query(&self.browse_state.query.borrow());
        let scope = self.scope_rows(cx);
        let visible = if terms.is_empty() {
            scope
        } else {
            let fields = self.search_fields();
            filter::project_in_fields(&fields, &terms, scope.as_deref())
        };
        self.install_visible(visible, cx);
    }

    /// 缓存的小写检索字段；曲目集合变化由 [`Self::invalidate`] 置空。
    fn search_fields(&mut self) -> Rc<Vec<filter::SearchFields>> {
        if let Some(fields) = self.browse_state.search_fields.borrow().clone() {
            return fields;
        }
        let fields = Rc::new(
            self.playlist
                .tracks()
                .iter()
                .map(filter::SearchFields::new)
                .collect(),
        );
        *self.browse_state.search_fields.borrow_mut() = Some(Rc::clone(&fields));
        fields
    }

    /// 换上新的可见投影，同步反查表、代次与光标落点。
    fn install_visible(&mut self, visible: Option<Vec<usize>>, cx: &mut Context<Self>) {
        let row_by_id = visible.as_ref().map(|rows| {
            rows.iter()
                .enumerate()
                .filter_map(|(row, index)| {
                    self.playlist
                        .tracks()
                        .get(*index)
                        .map(|track| (track.id, row))
                })
                .collect()
        });
        *self.browse_state.visible.borrow_mut() = visible;
        *self.browse_state.row_by_id.borrow_mut() = row_by_id;
        self.browse_state
            .visible_generation
            .set(self.browse_state.visible_generation.get().wrapping_add(1));

        let still_visible = self
            .browse_state
            .focus
            .get()
            .is_some_and(|id| self.row_of(id).is_some());
        if !still_visible {
            let next = match &*self.browse_state.visible.borrow() {
                Some(rows) => rows
                    .first()
                    .and_then(|index| self.playlist.tracks().get(*index))
                    .map(|t| t.id),
                None => self.playlist.tracks().first().map(|t| t.id),
            };
            self.browse_state.focus.set(None); // 先清掉，否则 `set_focus` 会认为「没变化」而跳过
            if let Some(id) = next {
                self.set_focus(id, cx);
            }
            // 换作用域与改过滤引起的焦点移动由系统决定，并非键盘操作。
            self.browse_state.cursor_visible.set(false);
        }
    }

    /// 作用域圈定的曲目下标，`All` 返回 `None`。专辑按分组缓存里排好的音轨号顺序出下标；
    /// 艺术家判定仍与分组共用 `artist_keys`。
    fn scope_rows(&mut self, cx: &App) -> Option<Vec<usize>> {
        let scope = self.browse_state.scope.borrow().clone();
        match scope {
            Scope::All => None,
            Scope::Album(scope) => {
                let groups = self.albums();
                let rows =
                    if let Some(group) = groups.iter().find(|group| group.scope_key() == scope) {
                        group
                            .tracks
                            .iter()
                            .filter_map(|id| self.playlist.index_of(*id))
                            .collect()
                    } else if capstan_core::split_album_scope(&scope).1.is_none() {
                        // 兼容仅传纯专辑名的入口（旧导航历史、无社团上下文的卡片等），
                        // 与 `album_scope_matches` 口径保持一致，避免点进带社团名的专辑看到空列表。
                        groups
                            .iter()
                            .filter(|group| group.title == scope)
                            .flat_map(|group| group.tracks.iter())
                            .filter_map(|id| self.playlist.index_of(*id))
                            .collect()
                    } else {
                        Vec::new()
                    };
                Some(rows)
            }
            Scope::Artist(name) => Some(
                self.playlist
                    .tracks()
                    .iter()
                    .enumerate()
                    .filter(|(_, track)| artist_matches(track.artist.as_deref(), &name))
                    .map(|(index, _)| index)
                    .collect(),
            ),
            // 歌单按成员顺序出下标，`project_in` 保持传入顺序，拖拽排序的结果就是这里的顺序；
            // 解析不出的成员跳过。
            Scope::Collection(id) => Some(
                self.user
                    .collections
                    .get(id)?
                    .tracks
                    .iter()
                    .filter_map(|track| self.playlist.index_of(*track))
                    .collect(),
            ),
            // 收藏无自身顺序，按曲库当前顺序展示。
            Scope::Favorites => Some(
                self.playlist
                    .tracks()
                    .iter()
                    .enumerate()
                    .filter(|(_, track)| self.is_liked(cx, track.id))
                    .map(|(index, _)| index)
                    .collect(),
            ),
            // 每日推荐自带推荐序，按它出下标，不跟着曲库顺序走。
            Scope::DailyMix => Some(
                self.daily_mix_ids(cx)
                    .into_iter()
                    .filter_map(|id| self.playlist.index_of(id))
                    .collect(),
            ),
        }
    }

    pub fn clear_query(&mut self, cx: &mut Context<Self>) {
        self.set_query(String::new(), cx);
    }

    /// 最近搜索，最近在前。
    pub fn search_history(&self) -> &[String] {
        self.user.history.entries()
    }

    /// 记一条搜索词。调用方只在用户确实停在这个查询上时调用，每次按键都记录会在历史中累积中间态。
    pub fn record_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let before = self.user.history.clone();
        self.user.history.record(query);
        if self.user.history != before {
            self.user.history.save();
            self.emit_browse(cx);
        }
    }

    pub fn clear_search_history(&mut self, cx: &mut Context<Self>) {
        if self.user.history.is_empty() {
            return;
        }
        self.user.history.clear();
        self.user.history.save();
        self.emit_browse(cx);
    }
}

#[cfg(test)]
mod tests {
    // 不写 `use super::*`，`crate::platform::*` 带进来的 gpui `test` 宏会遮蔽内置 `#[test]`。
    use super::{clamp_rows, searching};
    use crate::entities::library::LibraryEntity;
    use crate::platform::{AppContext as _, TestAppContext, test as ui_test};
    use capstan_core::Track;
    use std::path::PathBuf;

    #[test]
    fn clamp_rows_bounds_both_ends_without_inverting() {
        assert_eq!(clamp_rows(0..5, 10), 0..5, "在范围内时原样");
        assert_eq!(clamp_rows(0..99, 10), 0..10, "右端越界时夹到长度");
        assert_eq!(clamp_rows(8..99, 10), 8..10, "左端该保留");
        assert_eq!(
            clamp_rows(50..99, 10),
            10..10,
            "左端也越界时收成空区间，不能反成 10..50"
        );

        let inverted = std::ops::Range { start: 9, end: 3 };
        assert_eq!(clamp_rows(inverted, 10), 3..3, "start > end 时不能 panic");
    }

    #[test]
    fn a_real_query_counts_as_searching() {
        assert!(searching("夜航"));
        assert!(searching("Neon"));
        assert!(searching("陈屿 城市"));
    }

    #[test]
    fn pure_whitespace_is_not_searching() {
        assert!(!searching(""));
        assert!(!searching(" "));
        assert!(!searching("   \t\n "));
    }

    #[ui_test]
    fn clearing_the_query_does_not_rebuild_the_lowercase_index(cx: &mut TestAppContext) {
        let path = PathBuf::from("/music/夜航.flac");
        let mut track = Track::fallback(&path);
        track.title = "夜航西飞".to_owned();
        let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(vec![track])));

        cx.update(|app| {
            library.update(app, |library, cx| {
                *library.browse_state.query.borrow_mut() = "夜".to_owned();
                library.recompute_visible(cx);
            });
        });
        cx.update(|app| {
            assert!(
                library
                    .read(app)
                    .browse_state
                    .search_fields
                    .borrow()
                    .is_some(),
                "有查询词时才应构建小写字段"
            );
        });

        cx.update(|app| {
            library.update(app, |library, cx| {
                library.invalidate();
                library.browse_state.query.borrow_mut().clear();
                library.recompute_visible(cx);
            });
        });
        cx.update(|app| {
            assert!(
                library
                    .read(app)
                    .browse_state
                    .search_fields
                    .borrow()
                    .is_none(),
                "没有查询词时删歌/清空不该重建整库小写字段"
            );
        });
    }

    #[test]
    fn whitespace_around_a_real_query_still_counts() {
        assert!(searching(" 夜航 "));
        assert!(searching("\tNeon\n"));
    }

    #[ui_test]
    fn album_scope_matches_circle_scoped_and_plain_title_entries(cx: &mut TestAppContext) {
        let mut t1 = Track::fallback(&PathBuf::from("/tlmc/a/01.flac"));
        t1.title = "Track A1".to_owned();
        t1.album = Some("東方紅魔郷".to_owned());
        t1.album_artist = Some("Circle Alpha".to_owned());
        t1.track_no = Some(1);

        let mut t2 = Track::fallback(&PathBuf::from("/tlmc/b/01.flac"));
        t2.title = "Track B1".to_owned();
        t2.album = Some("東方紅魔郷".to_owned());
        t2.album_artist = Some("Circle Beta".to_owned());
        t2.track_no = Some(1);

        let id1 = t1.id;
        let id2 = t2.id;
        let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(vec![t1, t2])));

        let scope_a = capstan_core::album_scope_key("東方紅魔郷", Some("Circle Alpha"));
        let scope_b = capstan_core::album_scope_key("東方紅魔郷", Some("Circle Beta"));

        // 1. 通过完整 scope_key 进入社团 A 的同名专辑：只看到 A 的曲目，头图副标题也是 A。
        cx.update(|app| {
            library.update(app, |library, cx| library.enter_album(scope_a.clone(), cx));
        });
        cx.update(|app| {
            let visible = library.read(app).visible_ids(0..10);
            assert_eq!(visible, vec![id1]);
            let hero = library.update(app, |library, cx| {
                let scope = library.scope();
                crate::components::detail::hero_for(library, &scope, cx)
            });
            let hero = hero.expect("detail hero should resolve for scoped album");
            assert_eq!(hero.title, "東方紅魔郷");
            assert_eq!(hero.subtitle, "Circle Alpha");
        });

        // 2. 切到社团 B：只看到 B 的曲目，两者互不串台。
        cx.update(|app| {
            library.update(app, |library, cx| library.enter_album(scope_b.clone(), cx));
        });
        cx.update(|app| {
            let visible = library.read(app).visible_ids(0..10);
            assert_eq!(visible, vec![id2]);
        });

        // 3. 兼容只传纯专辑名的旧入口：仍能看到曲目而不是空页。
        cx.update(|app| {
            library.update(app, |library, cx| library.enter_album("東方紅魔郷", cx));
        });
        cx.update(|app| {
            let visible = library.read(app).visible_ids(0..10);
            assert_eq!(visible.len(), 2);
            assert!(visible.contains(&id1) && visible.contains(&id2));
        });
    }
}
