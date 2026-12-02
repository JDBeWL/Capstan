//! 零 GPUI 的持久化边界：SQLite 曲库、分析缓存与 JSON 数据目录。
//! 上层只依赖本 crate，不再把 `rusqlite` 带进视图 crate。

pub mod persist;
pub mod store;
