//! 媒体源 DTO。字段与 `wit/capstan-plugin.wit` 的 `types` 接口一一对应。
//!
//! 这些类型只描述「插件说什么」，不描述「宿主怎么播」：
//! 宿主拿到 [`StreamSpec`] 后由原生 Rust 数据面完成 Range 拉流、缓存与解码。

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::id::PluginId;

/// 插件内稳定的条目 ID。允许任意 UTF-8，落到 URI 时统一百分号编码。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaItemId(String);

/// 条目 ID 不合法（空、过长或含控制字符）。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MediaItemIdError {
    #[error("条目 ID 为空")]
    Empty,
    #[error("条目 ID 超过 512 个字符")]
    TooLong,
    #[error("条目 ID 含控制字符")]
    Control,
}

impl MediaItemId {
    pub fn parse(raw: impl Into<String>) -> Result<Self, MediaItemIdError> {
        let raw = raw.into();
        if raw.is_empty() {
            return Err(MediaItemIdError::Empty);
        }
        if raw.len() > 512 {
            return Err(MediaItemIdError::TooLong);
        }
        if raw.chars().any(char::is_control) {
            return Err(MediaItemIdError::Control);
        }
        Ok(Self(raw))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MediaItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for MediaItemId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for MediaItemId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

/// 插件归属的曲目引用。宿主用它生成域分离的 `TrackId` 与 `capstan-plugin://` URI。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemRef {
    pub plugin_id: PluginId,
    pub item_id: MediaItemId,
}

impl ItemRef {
    /// 稳定 URI。条目 ID 中的 `/`、空格与中文都会被百分号编码，避免与路径分隔符混淆。
    #[must_use]
    pub fn to_uri(&self) -> String {
        format!(
            "capstan-plugin://{}/{}",
            self.plugin_id,
            encode_component(self.item_id.as_str())
        )
    }

    /// 从 [`Self::to_uri`] 生成的 URI 还原。缺失或非法时返回 `None`，由调用方回退到临时曲目。
    #[must_use]
    pub fn from_uri(uri: &str) -> Option<Self> {
        let rest = uri.strip_prefix("capstan-plugin://")?;
        let (plugin, item) = rest.split_once('/')?;
        let plugin_id = PluginId::parse(plugin).ok()?;
        let item_id = MediaItemId::parse(decode_component(item)?).ok()?;
        Some(Self { plugin_id, item_id })
    }
}

/// RFC 3986 unreserved 之外的字节一律百分号编码，保序且可逆。
fn encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            out.push(char::from(*byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn decode_component(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = raw.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// 条目类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Track,
    Album,
    Artist,
    Playlist,
    Folder,
    Radio,
    #[default]
    Unknown,
}

/// 插件返回的统一媒体条目。不同来源的专辑、歌单与电台都压成这一种结构。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: MediaItemId,
    #[serde(default)]
    pub kind: MediaKind,
    pub title: String,
    pub subtitle: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub cover_url: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub year: Option<u16>,
    pub format_hint: Option<String>,
    pub bitrate_kbps: Option<u32>,
    #[serde(default)]
    pub is_live: bool,
    /// 插件自定义字段。宿主原样保存并回传，不参与渲染。
    #[serde(default)]
    pub extra: BTreeMap<String, String>,
}

/// 浏览树的一个节点。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseNode {
    pub id: String,
    pub title: String,
    pub kind: MediaKind,
    #[serde(default)]
    pub has_children: bool,
}

/// 游标分页。`next_cursor` 为 `None` 表示到底。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

/// 搜索范围。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchScope {
    #[default]
    All,
    Tracks,
    Albums,
    Artists,
    Playlists,
}

/// 搜索请求。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub text: String,
    #[serde(default)]
    pub scope: SearchScope,
    #[serde(default = "default_page_limit")]
    pub limit: u32,
}

const fn default_page_limit() -> u32 {
    50
}

/// 音质偏好。插件据此挑选码率或无损档。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QualityPreference {
    pub max_bitrate_kbps: Option<u32>,
    pub prefer_lossless: bool,
}

impl Default for QualityPreference {
    fn default() -> Self {
        Self {
            max_bitrate_kbps: None,
            prefer_lossless: true,
        }
    }
}

/// 直接 HTTP 流。宿主负责 Range 探测、预读与磁盘分块缓存。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpStream {
    pub url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub format_hint: Option<String>,
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub seekable: bool,
    #[serde(default)]
    pub is_live: bool,
    /// Unix 秒。`None` 表示不过期；过期后宿主回调插件刷新一次。
    #[serde(default)]
    pub expires_at_unix: Option<u64>,
}

/// HLS 播放列表。宿主内置轻量 `.m3u8` 解析与分片拼接。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HlsStream {
    pub playlist_url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub is_live: bool,
}

/// 插件侧自定义字节流。宿主按块拉取，可用于需要插件解密或私有协议的场景。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomByteStream {
    pub handle: u64,
    #[serde(default)]
    pub format_hint: Option<String>,
    pub total_len: Option<u64>,
    #[serde(default)]
    pub seekable: bool,
}

/// 播放地址的三种形态。`tag` 与 WIT 的 `stream-spec` 变体同名。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamSpec {
    Http(HttpStream),
    Hls(HlsStream),
    CustomByteStream(CustomByteStream),
}

impl StreamSpec {
    /// 展示在播放器缓冲态与调试日志里的来源类型。
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Http(_) => "http",
            Self::Hls(_) => "hls",
            Self::CustomByteStream(_) => "custom",
        }
    }

    #[must_use]
    pub fn is_live(&self) -> bool {
        match self {
            Self::Http(stream) => stream.is_live,
            Self::Hls(stream) => stream.is_live,
            Self::CustomByteStream(_) => false,
        }
    }
}

/// 插件解析播放地址后的完整结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedStream {
    pub spec: StreamSpec,
    #[serde(default)]
    pub format_hint: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
    #[serde(default)]
    pub seekable: bool,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub expires_at_unix: Option<u64>,
}

/// 事件里的曲目引用。本地曲目的插件字段为 `None`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackRef {
    pub track_id: String,
    #[serde(default)]
    pub plugin_id: Option<PluginId>,
    #[serde(default)]
    pub item_id: Option<MediaItemId>,
}

#[cfg(test)]
mod tests {
    use super::{HttpStream, ItemRef, MediaItemId, StreamSpec};
    use crate::id::PluginId;

    #[test]
    fn item_uri_round_trips_through_percent_encoding() {
        let reference = ItemRef {
            plugin_id: PluginId::parse("com.example.navidrome").expect("合法"),
            item_id: MediaItemId::parse("艺人/专辑 曲目#1").expect("合法"),
        };
        let uri = reference.to_uri();
        assert!(uri.starts_with("capstan-plugin://com.example.navidrome/"));
        assert!(!uri.contains(' '));
        assert!(!uri.contains('#'));
        assert_eq!(ItemRef::from_uri(&uri), Some(reference));
    }

    #[test]
    fn rejects_foreign_or_malformed_uris() {
        assert!(ItemRef::from_uri("file:///music/a.flac").is_none());
        assert!(ItemRef::from_uri("capstan-plugin://bad/xyz").is_none());
        assert!(ItemRef::from_uri("capstan-plugin://com.example/x/%zz").is_none());
    }

    #[test]
    fn stream_kind_and_live_flags_are_exposed() {
        let spec = StreamSpec::Http(HttpStream {
            url: "https://example.com/a.flac".to_owned(),
            headers: Vec::new(),
            format_hint: Some("flac".to_owned()),
            bitrate_kbps: Some(1411),
            duration_ms: Some(180_000),
            seekable: true,
            is_live: false,
            expires_at_unix: None,
        });
        assert_eq!(spec.kind(), "http");
        assert!(!spec.is_live());
    }
}
