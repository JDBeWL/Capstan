//! 队列实体：播放队列的偏好、种子与切歌方向的状态所有者。
//!
//! 队列顺序与游标仍由 `capstan_core::Playlist` 维护，这里只持有 UI 层的
//! 播放模式、排序、随机种子与切歌方向。字段用 `Cell` 共享给 `LibraryEntity`
//! 做同步读写，事件只由本实体发出。

use std::cell::Cell;
use std::rc::Rc;

use capstan_core::{SortKey, TrackId};

use crate::entities::library::RepeatState;
use crate::platform::*;

/// 队列结构、顺序或游标变化。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueEvent {
    Changed,
}

/// 可在 `LibraryEntity` 中同步读写的队列状态。
///
/// UI 单线程，`Cell` 只用于避免每次读取都拿 `Entity` 的 `App` 引用；
/// 状态本身由 [`QueueEntity`] 持有，`LibraryEntity` 只保存共享句柄。
pub struct QueueState {
    pub(crate) now_playing: Cell<Option<TrackId>>,
    pub(crate) seed: Cell<u64>,
    pub(crate) shuffle: Cell<bool>,
    pub(crate) smart_mix: Cell<bool>,
    pub(crate) repeat: Cell<RepeatState>,
    pub(crate) sort: Cell<SortKey>,
    pub(crate) fm_active: Cell<bool>,
    pub(crate) switch_dir: Cell<i8>,
    pub(crate) list_follows_playback: Cell<bool>,
}

impl Default for QueueState {
    fn default() -> Self {
        Self {
            now_playing: Cell::new(None),
            seed: Cell::new(0x2545_f491_4f6c_dd1d),
            shuffle: Cell::new(false),
            smart_mix: Cell::new(false),
            repeat: Cell::new(RepeatState::Off),
            sort: Cell::new(SortKey::ImportOrder),
            fm_active: Cell::new(false),
            switch_dir: Cell::new(1),
            list_follows_playback: Cell::new(false),
        }
    }
}

/// 播放队列的独立状态实体。目录/扫描与收藏变化不订阅它。
pub struct QueueEntity {
    state: Rc<QueueState>,
}

impl EventEmitter<QueueEvent> for QueueEntity {}

impl Default for QueueEntity {
    fn default() -> Self {
        Self::new()
    }
}

impl QueueEntity {
    pub fn new() -> Self {
        Self {
            state: Rc::new(QueueState::default()),
        }
    }

    /// 共享给 `LibraryEntity` 的同步读写句柄。
    pub fn state(&self) -> Rc<QueueState> {
        Rc::clone(&self.state)
    }
}
