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

    pub const fn label(self) -> &'static str {
        match self {
            Self::QqMusic => "QQ 音乐",
            Self::Netease => "网易云音乐",
            Self::Kugou => "酷狗音乐",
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
