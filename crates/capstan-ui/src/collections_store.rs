//! 歌单落盘到 SQLite 的 `collections` 表。读不到退回空集，写不进只记日志。

use capstan_core::Collections;

/// 读歌单。首次启动、数据库不可读都退成空集而不是报错。
pub fn load() -> Collections {
    let mut collections: Collections = crate::store::load_collections();
    collections.normalize_next();
    collections
}

pub fn save(persistence: &crate::persist::PersistenceHandle, collections: Collections) {
    persistence.save_collections(collections);
}
