//! 插件包标识。命名空间形态（`com.example.navidrome`）保证社区包不会与内置能力撞名。

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// 标识长度上限，含点号。
pub const MAX_ID_LEN: usize = 128;
/// 单个点分段长度上限。
const MAX_SEGMENT_LEN: usize = 63;

/// 校验失败的原因。错误文案直接面向插件作者，指出具体哪一段不合规。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    #[error("标识为空")]
    Empty,
    #[error("标识超过 {MAX_ID_LEN} 个字符")]
    TooLong,
    #[error("标识必须至少包含两段（命名空间.名称），例如 com.example.navidrome")]
    MissingNamespace,
    #[error("标识分段过多")]
    TooManySegments,
    #[error("标识含空分段（连续的点或首尾点）")]
    EmptySegment,
    #[error("分段「{0}」超过 {MAX_SEGMENT_LEN} 个字符")]
    SegmentTooLong(String),
    #[error("标识只能使用小写字母、数字、点、连字符与下划线：{0}")]
    InvalidChar(String),
    #[error("分段「{0}」必须以字母或数字开头和结尾")]
    BadBoundary(String),
}

/// 插件 ID，已校验的命名空间标识。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PluginId(String);

impl PluginId {
    /// 解析并校验。规则刻意收紧，要求小写 ASCII、点分命名空间、每段首尾为字母或数字。
    pub fn parse(raw: impl Into<String>) -> Result<Self, IdError> {
        let raw = raw.into();
        validate(&raw)?;
        Ok(Self(raw))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn namespace(&self) -> &str {
        self.0.split('.').next().unwrap_or(&self.0)
    }
}

fn validate(raw: &str) -> Result<(), IdError> {
    if raw.is_empty() {
        return Err(IdError::Empty);
    }
    if raw.len() > MAX_ID_LEN {
        return Err(IdError::TooLong);
    }
    let segments: Vec<&str> = raw.split('.').collect();
    if segments.len() < 2 {
        return Err(IdError::MissingNamespace);
    }
    if segments.len() > 8 {
        return Err(IdError::TooManySegments);
    }
    for segment in segments {
        if segment.is_empty() {
            return Err(IdError::EmptySegment);
        }
        if segment.len() > MAX_SEGMENT_LEN {
            return Err(IdError::SegmentTooLong(segment.to_owned()));
        }
        if !segment
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return Err(IdError::InvalidChar(segment.to_owned()));
        }
        let first = segment.as_bytes()[0];
        let last = segment.as_bytes()[segment.len() - 1];
        if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
            return Err(IdError::BadBoundary(segment.to_owned()));
        }
    }
    Ok(())
}

impl fmt::Display for PluginId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for PluginId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for PluginId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::PluginId;

    #[test]
    fn accepts_namespaced_ids() {
        for raw in [
            "com.example.navidrome",
            "official.shittim",
            "a.b",
            "io.github.some-repo",
        ] {
            let id = PluginId::parse(raw).expect("应接受合法标识");
            assert_eq!(id.as_str(), raw);
        }
    }

    #[test]
    fn rejects_malformed_ids() {
        for raw in [
            "",
            "navidrome",
            "Com.Example",
            "com..example",
            ".com.example",
            "com.example.",
            "com.example.",
            "com.example/子目录",
            "com.-example",
            "com.example-",
        ] {
            assert!(PluginId::parse(raw).is_err(), "应拒绝非法标识 {raw:?}");
        }
    }

    #[test]
    fn namespace_is_the_first_segment() {
        let id = PluginId::parse("io.github.demo").expect("合法");
        assert_eq!(id.namespace(), "io");
    }
}
