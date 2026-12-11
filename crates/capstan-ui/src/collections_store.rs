//! 歌单落盘到 SQLite 的 `collections` 表。读不到退回空集，写不进只记日志。

use capstan_core::Collections;

pub fn save(persistence: &crate::persist::PersistenceHandle, collections: Collections) {
    persistence.save_collections(collections);
}
