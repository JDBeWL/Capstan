//! 旧版侧栏列表粒度枚举，保留以便既有 `settings.json` 无损反序列化。

/// 历史配置字段 `Settings::library_listing` 的枚举类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Listing {
    Albums,
    Artists,
    Collections,
}
