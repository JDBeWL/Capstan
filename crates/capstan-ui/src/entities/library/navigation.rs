//! 键盘光标。`↑↓` 只移动光标，`Enter` 才播；默认跟着播放走（[`LibraryEntity::follow_playback`]）。
//! 光标变动都走 [`LibraryEntity::set_focus`]，
//! 它是 [`super::LibraryEvent::FocusMoved`] 的唯一发出者。

use capstan_core::{Track, TrackId};

use crate::platform::*;

use super::{LibraryEntity, LibraryEvent};

impl LibraryEntity {
    pub fn focus(&self) -> Option<TrackId> {
        self.browse_state.focus.get()
    }

    pub fn shows_cursor(&self) -> bool {
        self.browse_state.cursor_visible.get()
    }

    /// 移动光标（键盘路径）。发 `FocusMoved` 让列表滚过去。事件带的是可见行号而非曲库
    /// 下标，过滤状态下两者不同。换曲引起的光标移动走 `Self::follow_playback`，那条不发事件。
    pub fn set_focus(&mut self, id: TrackId, cx: &mut Context<Self>) {
        let row = self.row_of(id);
        self.set_focus_at(id, row, cx);
    }

    /// 行号已经知道时直接定位，省掉一次 `row_of` 反查。
    fn set_focus_at(&mut self, id: TrackId, row: Option<usize>, cx: &mut Context<Self>) {
        // 要放在早返回之前。首行再按 `↑` 落点没变，但用户在用键盘，底色该亮。
        self.browse_state.cursor_visible.set(true);
        if self.browse_state.focus.get() == Some(id) {
            return;
        }
        self.browse_state.focus.set(Some(id));
        if let Some(row) = row {
            cx.emit(LibraryEvent::FocusMoved(row));
        }
        self.emit_browse(cx);
    }

    /// 换曲时把光标挪到这一首。默认不发 `FocusMoved`。自动换曲不该把列表焦点从用户处移走；
    /// 开着「跟随播放」时才发。那首不在可见列表里就清成 `None`，`↑↓` 与 `Enter` 都有兜底。
    pub(super) fn follow_playback(&mut self, id: TrackId, cx: &mut Context<Self>) {
        // 本次由播放推进引起，而非用户按键操作，底色不应随之出现。
        self.browse_state.cursor_visible.set(false);
        let row = self.row_of(id);
        let target = if row.is_some() { Some(id) } else { None };
        if self.browse_state.focus.get() != target {
            self.browse_state.focus.set(target);
            self.emit_browse(cx);
        }
        // 曲目不在可见列表里时无需滚动，不应退回到列表开头。
        if self.queue_state.list_follows_playback.get()
            && let Some(row) = row
        {
            cx.emit(LibraryEvent::FocusMoved(row));
        }
    }

    /// 自动换曲时列表是否跟着把当前曲滚进视野。手动点选曲目本来就会滚，这个开关只管自动推进。
    pub fn list_follows_playback(&self) -> bool {
        self.queue_state.list_follows_playback.get()
    }

    pub fn set_list_follows_playback(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.queue_state.list_follows_playback.get() != on {
            self.queue_state.list_follows_playback.set(on);
            cx.emit(LibraryEvent::PrefsChanged);
            self.emit_browse(cx);
        }
    }

    /// 光标没初始化时落到第一行，否则按 `delta` 移动并夹在范围内。
    /// 在可见行空间里移动（过滤生效时与曲库下标不同），且不自动播放。
    fn move_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows = self.visible_len();
        if rows == 0 {
            return;
        }

        let next_row = match self.focus_row() {
            // `delta` 是 isize 只为表达方向，行号全程用 usize 饱和运算，避免来回转换。
            Some(current) => {
                let step = delta.unsigned_abs();
                let moved = if delta >= 0 {
                    current.saturating_add(step)
                } else {
                    current.saturating_sub(step)
                };
                moved.min(rows - 1)
            }
            // 没有光标时。向下从第一行开始，向上从最后一行开始。
            None => {
                if delta >= 0 {
                    0
                } else {
                    rows - 1
                }
            }
        };

        let target = self.track_at_row(next_row).map(|t| t.id);
        if let Some(id) = target {
            self.set_focus_at(id, Some(next_row), cx);
        }
    }

    /// 第 `row` 行的曲目（可见投影内）。
    pub fn track_at_row(&self, row: usize) -> Option<&Track> {
        let index = match &*self.browse_state.visible.borrow() {
            Some(rows) => *rows.get(row)?,
            None => row,
        };
        self.playlist.tracks().get(index)
    }

    pub fn focus_next(&mut self, cx: &mut Context<Self>) {
        self.move_focus(1, cx);
    }

    pub fn focus_prev(&mut self, cx: &mut Context<Self>) {
        self.move_focus(-1, cx);
    }

    /// 跳到第一行可见项。过滤生效时不是曲库第一首。
    pub fn focus_first(&mut self, cx: &mut Context<Self>) {
        if let Some(track) = self.track_at_row(0) {
            let id = track.id;
            self.set_focus_at(id, Some(0), cx);
        }
    }

    pub fn focus_last(&mut self, cx: &mut Context<Self>) {
        let last = self.visible_len().saturating_sub(1);
        if let Some(track) = self.track_at_row(last) {
            let id = track.id;
            self.set_focus_at(id, Some(last), cx);
        }
    }

    /// 播放光标所在曲目。返回是否有事发生（供调用方决定要不要处理 `Step`）。
    /// 光标停在一首引擎播不了的曲目上时返回 `None`（并弹一条说明）。
    pub fn play_focused(&mut self, cx: &mut Context<Self>) -> Option<Track> {
        let id = self.browse_state.focus.get()?;
        // 和点击列表行走同一条路。先把队列换成当前可见区，否则从别的分组切过来时无法进入原队列。
        self.activate_in_view(id, cx)
    }

    pub(crate) fn first_playable_id(&self) -> Option<TrackId> {
        (0..self.visible_len()).find_map(|row| {
            self.track_at_row(row)
                .filter(|track| track.is_playable())
                .map(|track| track.id)
        })
    }

    /// 从可见行里挑第一首引擎能播的并开始播放；一首都没有时只提示。
    /// 空格在什么都没装载时走这条，而不是走光标那一首，光标可能停在一首播不了的曲目上。
    pub fn play_first_playable(&mut self, cx: &mut Context<Self>) -> Option<Track> {
        if let Some(id) = self.first_playable_id() {
            // 详情页的播放键同样要先换队列，从别处切进来时旧队列里没有这张专辑与艺术家的曲目。
            return self.activate_in_view(id, cx);
        }

        cx.emit(LibraryEvent::Failed("没有可播放的曲目".to_owned()));
        None
    }
}
