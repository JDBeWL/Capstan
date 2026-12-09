//! 浏览实体是作用域、搜索词、可见行投影与键盘光标的状态所有者。
//!
//! 这些状态只影响当前列表怎么画，独立于曲库目录、播放队列和用户数据。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use capstan_core::TrackId;

use crate::entities::filter::SearchFields;
use crate::entities::library::Scope;
use crate::platform::*;

/// 作用域、搜索词、可见投影或键盘焦点变化。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowseEvent {
    Changed,
}

/// 浏览视图状态。字符串、投影与缓存用 `RefCell` 延迟借用。
pub struct BrowseState {
    pub(crate) focus: Cell<Option<TrackId>>,
    pub(crate) cursor_visible: Cell<bool>,
    pub(crate) query: RefCell<String>,
    pub(crate) visible: RefCell<Option<Vec<usize>>>,
    pub(crate) row_by_id: RefCell<Option<HashMap<TrackId, usize>>>,
    pub(crate) search_fields: RefCell<Option<Rc<Vec<SearchFields>>>>,
    pub(crate) visible_generation: Cell<u64>,
    pub(crate) scope: RefCell<Scope>,
}

impl Default for BrowseState {
    fn default() -> Self {
        Self {
            focus: Cell::new(None),
            cursor_visible: Cell::new(false),
            query: RefCell::new(String::new()),
            visible: RefCell::new(None),
            row_by_id: RefCell::new(None),
            search_fields: RefCell::new(None),
            visible_generation: Cell::new(0),
            scope: RefCell::new(Scope::All),
        }
    }
}

/// 浏览视图的独立状态实体。目录、队列与收藏变化不订阅它。
pub struct BrowseEntity {
    state: Rc<BrowseState>,
}

impl EventEmitter<BrowseEvent> for BrowseEntity {}

impl Default for BrowseEntity {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowseEntity {
    pub fn new() -> Self {
        Self {
            state: Rc::new(BrowseState::default()),
        }
    }

    /// 共享给 `LibraryEntity` 的同步读写句柄。
    pub fn state(&self) -> Rc<BrowseState> {
        Rc::clone(&self.state)
    }
}
