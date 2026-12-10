//! Capstan 的扩展契约层，包含包 ID、权限模型、插件清单、媒体与事件 DTO，以及 WIT
//! 定义。本 crate 只有数据与纯函数，不依赖 GPUI 与 `wasmtime`；宿主和插件共用同一份
//! 契约，避免 ABI、字段名与权限语义在两侧各写一遍后漂移。

pub mod error;
pub mod events;
pub mod id;
pub mod manifest;
pub mod media;
pub mod permission;
pub mod ui;
pub mod version;

pub use error::PluginError;
pub use events::{HostEvent, PlaybackState};
pub use id::{IdError, MAX_ID_LEN, PluginId};
pub use manifest::{
    CommandContribution, Contributions, LocalizedText, NavContribution, PluginKind, PluginManifest,
    SettingKind, SettingSchema, SettingValue,
};
pub use media::{
    BrowseNode, CustomByteStream, HlsStream, HttpStream, ItemRef, MediaItem, MediaItemId,
    MediaKind, Page, QualityPreference, ResolvedStream, SearchQuery, SearchScope, StreamSpec,
    TrackRef,
};
pub use permission::{
    DomainPattern, Permission, PermissionDelta, PermissionSet, PermissionSpec, PermissionSpecError,
};
pub use ui::{
    Block, Card, CardAction, CardGrid, CompositeBlocks, DetailHero, DetailView, NavPage, PageModel,
    PageRequest, SourceStatus, Tab, TrackTable,
};
pub use version::{
    API_VERSION, DECODER_WIT_VERSION, PLUGIN_WIT_VERSION, check_api_compat, check_host_version,
};

/// 编译进宿主的常规插件 WIT 契约（`capstan:plugin@0.2.0`）。
pub const WIT_SOURCE: &str = include_str!("../wit/capstan-plugin.wit");

/// 编译进宿主的解码插件 WIT 契约（`capstan:decoder@0.3.0`）。
pub const DECODER_WIT_SOURCE: &str = include_str!("../wit/capstan-decoder-v3.wit");

/// 契约自检要求 WIT 文件包含计划的六个扩展接口与宿主能力接口。
///
/// 单独抽成函数，既能在测试里断言，也能在宿主启动诊断里复用。
#[must_use]
pub fn wit_contract_issues() -> Vec<&'static str> {
    const REQUIRED: [&str; 14] = [
        "interface media-source",
        "interface audio-decoder",
        "interface dsp",
        "interface lyrics-provider",
        "interface metadata-provider",
        "interface ui-contribution",
        "record source-status",
        "status: func()",
        "interface events",
        "interface host-http",
        "interface host-settings",
        "interface host-storage",
        "interface host-secrets",
        "read-stream:",
    ];
    REQUIRED
        .into_iter()
        .filter(|needle| !WIT_SOURCE.contains(needle))
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn wit_contract_declares_every_planned_interface() {
        let issues = super::wit_contract_issues();
        assert!(issues.is_empty(), "WIT 契约缺少接口：{issues:?}");
    }

    #[test]
    fn wit_package_version_matches_the_rust_constant() {
        assert!(
            super::WIT_SOURCE.contains(&format!(
                "package capstan:plugin@{};",
                super::PLUGIN_WIT_VERSION
            )),
            "常规 WIT 包版本必须与 PLUGIN_WIT_VERSION 一致"
        );
        assert!(
            super::DECODER_WIT_SOURCE.contains(&format!(
                "package capstan:decoder@{};",
                super::DECODER_WIT_VERSION
            )),
            "解码 WIT 包版本必须与 DECODER_WIT_VERSION 一致"
        );
        assert!(
            super::check_api_compat(
                super::API_VERSION,
                Some(&semver::Version::parse(super::PLUGIN_WIT_VERSION).expect("0.2.0"))
            )
            .is_ok(),
            "宿主 API_VERSION 必须向后兼容 0.2.0 插件"
        );
    }
}
