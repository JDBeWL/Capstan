//! 目录实体：扫描进度、分组缓存、曲库根目录与导入状态的宿主。
//!
//! `Playlist` 仍由 `LibraryEntity` 直接持有，避免把大量借用型曲目查询改成
//! 运行时借用；本实体负责变化频率较低、需要独立通知的目录元数据。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use capstan_core::{AlbumGroup, ArtistGroup, Roots};

use crate::entities::library::ScanProgress;
use crate::platform::*;

/// 曲目目录、标签、分组缓存或扫描进度变化。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogEvent {
    Changed,
}

/// 目录元数据。简单字段用 `Cell` 同步读写，缓存与任务用 `RefCell` 延迟借用。
pub struct CatalogState {
    pub(crate) content_revision: Cell<u64>,
    pub(crate) data_revision: Cell<u64>,
    pub(crate) scanning: RefCell<Option<ScanProgress>>,
    pub(crate) import_invalidate_at: Cell<std::time::Instant>,
    pub(crate) album_groups: RefCell<Option<Rc<Vec<AlbumGroup>>>>,
    pub(crate) artist_groups: RefCell<Option<Rc<Vec<ArtistGroup>>>>,
    pub(crate) groups_generation: Cell<u64>,
    pub(crate) recursive: Cell<bool>,
    pub(crate) roots: RefCell<Roots>,
    pub(crate) scan_cancel: RefCell<Option<Arc<AtomicBool>>>,
    pub(crate) loading: Cell<bool>,
    pub(crate) load_task: RefCell<Option<Task<()>>>,
    pub(crate) _scan: RefCell<Option<Task<()>>>,
    pub(crate) verify_task: RefCell<Option<Task<()>>>,
}

impl Default for CatalogState {
    fn default() -> Self {
        Self {
            content_revision: Cell::new(0),
            data_revision: Cell::new(0),
            scanning: RefCell::new(None),
            import_invalidate_at: Cell::new(std::time::Instant::now()),
            album_groups: RefCell::new(None),
            artist_groups: RefCell::new(None),
            groups_generation: Cell::new(0),
            recursive: Cell::new(true),
            roots: RefCell::new(Roots::default()),
            scan_cancel: RefCell::new(None),
            loading: Cell::new(false),
            load_task: RefCell::new(None),
            _scan: RefCell::new(None),
            verify_task: RefCell::new(None),
        }
    }
}

/// 曲库目录的独立状态实体。收藏与队列变化不订阅它。
pub struct CatalogEntity {
    state: Rc<CatalogState>,
}

impl EventEmitter<CatalogEvent> for CatalogEntity {}

impl Default for CatalogEntity {
    fn default() -> Self {
        Self::new()
    }
}

impl CatalogEntity {
    pub fn new() -> Self {
        Self {
            state: Rc::new(CatalogState::default()),
        }
    }

    /// 共享给 `LibraryEntity` 的同步读写句柄。
    pub fn state(&self) -> Rc<CatalogState> {
        Rc::clone(&self.state)
    }
}
