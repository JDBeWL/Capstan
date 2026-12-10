//! Independent, UI-free multi-source lyrics support for Capstan.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum LyricsError {
    #[error("network is offline")]
    Offline,
    #[error("lyrics request timed out")]
    Timeout,
    #[error("lyrics provider rate limited the request")]
    RateLimited,
    #[error("lyrics provider requires authorization")]
    AuthorizationRequired,
    #[error("lyrics provider requires captcha verification")]
    Captcha,
    #[error("no matching song was found")]
    NotFound,
    #[error("the song has no lyrics")]
    NoLyrics,
    #[error("invalid provider payload: {0}")]
    InvalidPayload(String),
    #[error("provider response exceeded the size limit")]
    ResponseTooLarge,
    /// 生成的歌词文档没有通过回读校验。与 [`Self::WriteFailed`] 分开。那是磁盘没写成，
    /// 这里是数据本身有问题，提示用户去查权限只会把人引偏。
    #[error("generated lyrics document is invalid: {0}")]
    InvalidDocument(String),
    #[error("failed to write lyrics sidecar: {0}")]
    WriteFailed(String),
}

mod decompress;
pub mod document;
pub mod http;
mod kugou;
pub mod r#match;
mod netease;
pub mod normalize;
pub mod provider;
mod qq;
mod qrc_des;
pub mod romanize;
pub mod service;
pub mod sidecar;

#[cfg(test)]
mod test_fixtures;
#[cfg(test)]
mod test_support;

pub use document::{DocumentMetadata, LyricDocument};
pub use http::{Endpoints, HttpClient, Limits, RequestControl};
pub use r#match::{auto_candidates, auto_eligible, score};
pub use normalize::has_substantive_lyrics;
pub use provider::{
    DynamicLyricCandidate, ExternalLyricProvider, LyricCandidate, LyricProvider, LyricProviderId,
    SearchQuery, SourceFormat,
};
pub use service::{DynamicSearchResults, LyricProviderRegistry, LyricsService, SearchResults};
pub use sidecar::{
    ReplaceMode, write_sidecar, write_sidecar_for_track, write_sidecar_for_track_with,
    write_sidecar_with,
};
