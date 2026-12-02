//! 专辑与艺术家的惰性分组缓存。分组是整库 O(n log n) 扫描，只在读时重算。

use std::rc::Rc;

use capstan_core::{AlbumGroup, ArtistGroup, group_by_album, group_by_artist};

use super::LibraryEntity;

impl LibraryEntity {
    /// 专辑分组，带缓存。侧栏计数与网格每帧都要它，而 `group_by_album` 要遍历整库。
    /// 返回 `Rc` 是因为调用方要把它带进 `'static` 的点击闭包，借不出来。
    pub fn albums(&mut self) -> Rc<Vec<AlbumGroup>> {
        if let Some(cached) = self.catalog_state.album_groups.borrow().clone() {
            cached
        } else {
            let computed = Rc::new(group_by_album(self.playlist.tracks()));
            *self.catalog_state.album_groups.borrow_mut() = Some(Rc::clone(&computed));
            computed
        }
    }

    pub fn artists(&mut self) -> Rc<Vec<ArtistGroup>> {
        if let Some(cached) = self.catalog_state.artist_groups.borrow().clone() {
            cached
        } else {
            let computed = Rc::new(group_by_artist(self.playlist.tracks()));
            *self.catalog_state.artist_groups.borrow_mut() = Some(Rc::clone(&computed));
            computed
        }
    }

    pub fn album_count(&self) -> usize {
        // 没算过就回 0，不为一个计数遍历整库。
        self.catalog_state
            .album_groups
            .borrow()
            .as_ref()
            .map_or(0, |g| g.len())
    }

    pub fn artist_count(&self) -> usize {
        self.catalog_state
            .artist_groups
            .borrow()
            .as_ref()
            .map_or(0, |g| g.len())
    }

    /// 让分组缓存失效。曲目集合变化的增删路径都必须走这里，别处不该置空缓存。
    pub(super) fn invalidate(&mut self) {
        *self.catalog_state.album_groups.borrow_mut() = None;
        *self.catalog_state.artist_groups.borrow_mut() = None;
        *self.browse_state.search_fields.borrow_mut() = None;
        self.catalog_state
            .groups_generation
            .set(self.catalog_state.groups_generation.get().wrapping_add(1));
        self.touch_data();
    }

    /// 分组缓存的代次，派生视图（网格行、首页区块）用它做缓存键。
    pub fn groups_generation(&self) -> u64 {
        self.catalog_state.groups_generation.get()
    }
}
