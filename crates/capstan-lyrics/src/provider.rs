use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::time::Duration;

pub(crate) fn search_keyword(query: &SearchQuery) -> String {
    std::iter::once(query.title.trim())
        .chain(query.artists.iter().map(String::as_str))
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn string_value(value: &Value, key: &str) -> Option<String> {
    match value.get(key)? {
        Value::String(text) if !text.trim().is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

pub(crate) fn names(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| string_value(item, "name"))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn duration_millis(value: &Value, key: &str) -> Option<Duration> {
    value
        .get(key)?
        .as_i64()
        .filter(|millis| *millis >= 0)
        .and_then(|millis| u64::try_from(millis).ok())
        .map(Duration::from_millis)
}

pub(crate) fn duration_seconds(value: &Value, key: &str) -> Option<Duration> {
    value
        .get(key)?
        .as_i64()
        .filter(|seconds| *seconds >= 0)
        .and_then(|seconds| u64::try_from(seconds).ok())
        .map(Duration::from_secs)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LyricProvider {
    #[serde(rename = "qq_music")]
    QqMusic,
    #[serde(rename = "netease")]
    Netease,
    #[serde(rename = "kugou")]
    Kugou,
}

impl LyricProvider {
    pub const fn all() -> [Self; 3] {
        [Self::QqMusic, Self::Netease, Self::Kugou]
    }

    pub const fn id_str(self) -> &'static str {
        match self {
            Self::QqMusic => "qq_music",
            Self::Netease => "netease",
            Self::Kugou => "kugou",
        }
    }

    pub fn from_id_str(raw: &str) -> Option<Self> {
        match raw {
            "qq_music" => Some(Self::QqMusic),
            "netease" => Some(Self::Netease),
            "kugou" => Some(Self::Kugou),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::QqMusic => "QQ 音乐",
            Self::Netease => "网易云音乐",
            Self::Kugou => "酷狗音乐",
        }
    }
}

/// 动态歌词提供方标识：内置三源沿用原有字符串，插件源可使用任意非空唯一 ID。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LyricProviderId(String);

impl LyricProviderId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn as_builtin(&self) -> Option<LyricProvider> {
        LyricProvider::from_id_str(&self.0)
    }

    #[must_use]
    pub fn builtins() -> Vec<Self> {
        LyricProvider::all().into_iter().map(Self::from).collect()
    }
}

impl From<LyricProvider> for LyricProviderId {
    fn from(provider: LyricProvider) -> Self {
        Self(provider.id_str().to_owned())
    }
}

impl fmt::Display for LyricProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.as_builtin() {
            Some(builtin) => f.write_str(builtin.label()),
            None => f.write_str(&self.0),
        }
    }
}

impl fmt::Display for LyricProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricCandidate {
    pub provider: LyricProvider,
    pub provider_song_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration: Option<Duration>,
    pub score: u8,
}

/// 面向动态注册表（内置 + 插件歌词源）的统一候选结构。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicLyricCandidate {
    pub provider: LyricProviderId,
    pub provider_song_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration: Option<Duration>,
    pub score: u8,
}

impl From<LyricCandidate> for DynamicLyricCandidate {
    fn from(candidate: LyricCandidate) -> Self {
        Self {
            provider: candidate.provider.into(),
            provider_song_id: candidate.provider_song_id,
            title: candidate.title,
            artists: candidate.artists,
            album: candidate.album,
            duration: candidate.duration,
            score: candidate.score,
        }
    }
}

impl DynamicLyricCandidate {
    /// 内置源候选可无损还原为 [`LyricCandidate`]；外部插件源返回 `None`。
    #[must_use]
    pub fn to_builtin(&self) -> Option<LyricCandidate> {
        Some(LyricCandidate {
            provider: self.provider.as_builtin()?,
            provider_song_id: self.provider_song_id.clone(),
            title: self.title.clone(),
            artists: self.artists.clone(),
            album: self.album.clone(),
            duration: self.duration,
            score: self.score,
        })
    }
}

/// 外部/插件歌词提供方契约，通过 [`crate::LyricsService::register_provider`] 动态挂载。
pub trait ExternalLyricProvider: Send + Sync {
    fn id(&self) -> &LyricProviderId;
    fn label(&self) -> &str;
    fn search(
        &self,
        query: &SearchQuery,
        control: &crate::RequestControl,
    ) -> Result<Vec<DynamicLyricCandidate>, crate::LyricsError>;
    fn fetch(
        &self,
        candidate: &DynamicLyricCandidate,
        control: &crate::RequestControl,
    ) -> Result<crate::LyricDocument, crate::LyricsError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceFormat {
    Lrc,
    Qrc,
    Yrc,
    Krc,
    Ass,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_names_and_order_are_stable() {
        assert_eq!(
            LyricProvider::all(),
            [
                LyricProvider::QqMusic,
                LyricProvider::Netease,
                LyricProvider::Kugou
            ]
        );
        assert_eq!(
            serde_json::to_string(&LyricProvider::QqMusic).unwrap(),
            "\"qq_music\""
        );
        assert_eq!(
            serde_json::from_str::<LyricProvider>("\"kugou\"").unwrap(),
            LyricProvider::Kugou
        );
        assert_eq!(LyricProvider::Netease.label(), "网易云音乐");
        assert_eq!(LyricProvider::QqMusic.to_string(), "QQ 音乐");
    }
}
