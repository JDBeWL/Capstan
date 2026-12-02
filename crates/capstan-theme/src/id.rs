//! 主题包标识。规则与插件 ID 一致：小写 ASCII、点分命名空间。

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

const MAX_ID_LEN: usize = 128;
const MAX_SEGMENT_LEN: usize = 63;

/// 主题 ID 不合法。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ThemeIdError {
    #[error("主题 ID 为空")]
    Empty,
    #[error("主题 ID 超过 {MAX_ID_LEN} 个字符")]
    TooLong,
    #[error("主题 ID 必须至少两段，例如 official.shittim")]
    MissingNamespace,
    #[error("主题 ID 分段过多")]
    TooManySegments,
    #[error("主题 ID 含空分段")]
    EmptySegment,
    #[error("主题 ID 分段「{0}」过长")]
    SegmentTooLong(String),
    #[error("主题 ID 只能使用小写字母、数字、点、连字符与下划线：{0}")]
    InvalidChar(String),
    #[error("主题 ID 分段「{0}」必须以字母或数字开头和结尾")]
    BadBoundary(String),
}

/// 已校验的主题包 ID。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThemeId(String);

impl ThemeId {
    pub fn parse(raw: impl Into<String>) -> Result<Self, ThemeIdError> {
        let raw = raw.into();
        if raw.is_empty() {
            return Err(ThemeIdError::Empty);
        }
        if raw.len() > MAX_ID_LEN {
            return Err(ThemeIdError::TooLong);
        }
        let segments: Vec<&str> = raw.split('.').collect();
        if segments.len() < 2 {
            return Err(ThemeIdError::MissingNamespace);
        }
        if segments.len() > 8 {
            return Err(ThemeIdError::TooManySegments);
        }
        for segment in segments {
            if segment.is_empty() {
                return Err(ThemeIdError::EmptySegment);
            }
            if segment.len() > MAX_SEGMENT_LEN {
                return Err(ThemeIdError::SegmentTooLong(segment.to_owned()));
            }
            if !segment
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
            {
                return Err(ThemeIdError::InvalidChar(segment.to_owned()));
            }
            let first = segment.as_bytes()[0];
            let last = segment.as_bytes()[segment.len() - 1];
            if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
                return Err(ThemeIdError::BadBoundary(segment.to_owned()));
            }
        }
        Ok(Self(raw))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ThemeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for ThemeId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ThemeId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::ThemeId;

    #[test]
    fn accepts_official_and_community_ids() {
        for raw in [
            "official.shittim",
            "official.endfield",
            "builtin.default",
            "me.blue-archive",
        ] {
            assert!(ThemeId::parse(raw).is_ok(), "{raw}");
        }
    }

    #[test]
    fn rejects_malformed_ids() {
        for raw in ["", "shittim", "Official.Shittim", "a..b", "-a.b", "a.b-"] {
            assert!(ThemeId::parse(raw).is_err(), "{raw}");
        }
    }
}
