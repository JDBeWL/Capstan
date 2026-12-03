//! 最小权限模型：权限枚举、网络域名白名单、权限集合与升级增量。
//!
//! 权限不是装饰性字段：宿主按这里的结果决定是否放行 HTTP、凭据库、插件数据目录与音频槽。
//! 升级时用 [`PermissionSet::delta_from`] 对比新旧清单，新增敏感权限必须二次确认。

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::PluginError;

/// 插件可申请的宿主能力。序列化名与 `manifest.toml`、WIT 中的名字一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Permission {
    Network,
    MediaCdn,
    PrivateNetwork,
    Secrets,
    Storage,
    PlaybackRead,
    PlaybackControl,
    LibraryRead,
    LibraryWrite,
    AudioSource,
    AudioDecoder,
    AudioDsp,
    LyricsProvider,
    MetadataProvider,
    UiNav,
    UiMenu,
    UiSettings,
    Events,
}

impl Permission {
    /// 固定顺序，用于权限卡、日志与测试的稳定输出。
    pub const ALL: [Self; 18] = [
        Self::Network,
        Self::MediaCdn,
        Self::PrivateNetwork,
        Self::Secrets,
        Self::Storage,
        Self::PlaybackRead,
        Self::PlaybackControl,
        Self::LibraryRead,
        Self::LibraryWrite,
        Self::AudioSource,
        Self::AudioDecoder,
        Self::AudioDsp,
        Self::LyricsProvider,
        Self::MetadataProvider,
        Self::UiNav,
        Self::UiMenu,
        Self::UiSettings,
        Self::Events,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::MediaCdn => "media.cdn",
            Self::PrivateNetwork => "network.private",
            Self::Secrets => "secrets",
            Self::Storage => "storage",
            Self::PlaybackRead => "playback.read",
            Self::PlaybackControl => "playback.control",
            Self::LibraryRead => "library.read",
            Self::LibraryWrite => "library.write",
            Self::AudioSource => "audio.source",
            Self::AudioDecoder => "audio.decoder",
            Self::AudioDsp => "audio.dsp",
            Self::LyricsProvider => "lyrics.provider",
            Self::MetadataProvider => "metadata.provider",
            Self::UiNav => "ui.nav",
            Self::UiMenu => "ui.menu",
            Self::UiSettings => "ui.settings",
            Self::Events => "events",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == raw)
    }

    /// 权限卡上的中文说明。
    #[must_use]
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Network => "访问网络 API（仅限声明的域名白名单）",
            Self::MediaCdn => "由宿主拉取公开媒体 CDN 音频流与封面（防内网 SSRF）",
            Self::PrivateNetwork => "访问局域网 / 本机自建服务地址（如 Navidrome / Jellyfin）",
            Self::Secrets => "读写系统凭据库中的账号令牌",
            Self::Storage => "读写本插件专属的数据目录",
            Self::PlaybackRead => "读取当前播放状态与进度",
            Self::PlaybackControl => "控制播放、暂停与切歌",
            Self::LibraryRead => "读取本地曲库、收藏与歌单",
            Self::LibraryWrite => "修改收藏、最近播放与歌单",
            Self::AudioSource => "提供音源与播放地址",
            Self::AudioDecoder => "注册自定义音频解码器",
            Self::AudioDsp => "在非实时混音链路上处理 PCM",
            Self::LyricsProvider => "提供歌词搜索与逐字歌词",
            Self::MetadataProvider => "提供封面与标签补全",
            Self::UiNav => "在侧栏新增页面",
            Self::UiMenu => "在右键菜单与状态栏新增入口",
            Self::UiSettings => "声明插件设置表单",
            Self::Events => "订阅播放与曲库生命周期事件",
        }
    }

    /// 新增这类权限会改变攻击面，升级时必须再次弹窗确认。
    #[must_use]
    pub const fn is_sensitive(self) -> bool {
        matches!(
            self,
            Self::Network
                | Self::MediaCdn
                | Self::PrivateNetwork
                | Self::Secrets
                | Self::Storage
                | Self::LibraryWrite
                | Self::PlaybackControl
                | Self::AudioDsp
        )
    }
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for Permission {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Permission {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!("未知权限 {raw:?}，可选值见 capstan-plugin-api"))
        })
    }
}

/// 域名白名单的一条规则。`*.example.com` 只匹配子域，不匹配裸域。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomainPattern {
    pattern: String,
    wildcard: bool,
}

/// 域名规则解析失败。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DomainError {
    #[error("域名规则为空")]
    Empty,
    #[error("域名规则不得包含协议、路径或端口：{0}")]
    NotAHost(String),
    #[error("通配符只能写成前缀 `*.`：{0}")]
    BadWildcard(String),
    #[error("域名必须至少包含一个点，避免放行整片顶级域：{0}")]
    TooBroad(String),
    #[error("域名分段「{0}」不合法")]
    BadLabel(String),
}

impl DomainPattern {
    /// 解析一条白名单规则。大小写不敏感，不接受协议、路径、端口与 IPv6 字面量。
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(DomainError::Empty);
        }
        if !raw.is_ascii() {
            return Err(DomainError::NotAHost(raw.to_owned()));
        }
        if raw.contains("://")
            || raw.contains('/')
            || raw.contains('?')
            || raw.contains('#')
            || raw.contains(':')
            || raw.contains(char::is_whitespace)
        {
            return Err(DomainError::NotAHost(raw.to_owned()));
        }
        let lowered = raw.to_ascii_lowercase();
        let (wildcard, base) = if let Some(base) = lowered.strip_prefix("*.") {
            (true, base)
        } else {
            if lowered.contains('*') {
                return Err(DomainError::BadWildcard(lowered));
            }
            (false, lowered.as_str())
        };
        if base.is_empty() {
            return Err(DomainError::BadWildcard(raw.to_owned()));
        }
        if !base.contains('.') {
            return Err(DomainError::TooBroad(base.to_owned()));
        }
        if base.starts_with('.') || base.ends_with('.') || base.contains("..") {
            return Err(DomainError::BadLabel(base.to_owned()));
        }
        for label in base.split('.') {
            let valid = !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-');
            if !valid {
                return Err(DomainError::BadLabel(label.to_owned()));
            }
        }
        Ok(Self {
            pattern: base.to_owned(),
            wildcard,
        })
    }

    /// 精确规则比较宽松：忽略大小写与末尾的点。
    #[must_use]
    pub fn matches(&self, host: &str) -> bool {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if self.wildcard {
            host.len() > self.pattern.len()
                && host.ends_with(&self.pattern)
                && host.as_bytes()[host.len() - self.pattern.len() - 1] == b'.'
        } else {
            host == self.pattern
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    #[must_use]
    pub fn is_wildcard(&self) -> bool {
        self.wildcard
    }
}

impl fmt::Display for DomainPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.wildcard {
            f.write_str("*.")?;
        }
        f.write_str(&self.pattern)
    }
}

/// 清单里的权限声明。用结构化的布尔与列表表达，避免手写权限字符串拼错。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PermissionSpec {
    /// 允许 `host-http` 主动访问的 API 域名。空列表表示不申请 API 网络权限。
    pub network: Vec<String>,
    /// 允许宿主音频/封面引擎拉取公开媒体 CDN 地址（强制防 SSRF 拦截回环/私网）。
    pub media_cdn: bool,
    /// 允许宿主音频/封面引擎拉取的显式媒体域名通配列表（与 `media_cdn` 互补）。
    pub media_domains: Vec<String>,
    /// 显式放行局域网 / 本机自建服务（如 Navidrome / Jellyfin），否则一律防 SSRF 拦截。
    pub allow_private_network: bool,
    pub secrets: bool,
    pub storage: bool,
    pub playback: PlaybackSpec,
    pub library: LibrarySpec,
    pub audio: AudioSpec,
    pub lyrics: LyricsSpec,
    pub metadata: MetadataSpec,
    pub ui: UiSpec,
    pub events: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlaybackSpec {
    pub read: bool,
    pub control: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LibrarySpec {
    pub read: bool,
    pub write: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioSpec {
    pub source: bool,
    pub decoder: bool,
    pub dsp: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LyricsSpec {
    pub provider: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetadataSpec {
    pub provider: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiSpec {
    pub nav: bool,
    pub menu: bool,
    pub settings: bool,
}

/// 权限声明转成运行时集合时发现的问题。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PermissionSpecError {
    #[error("网络白名单条目 {entry:?} 不合法：{reason}")]
    Domain { entry: String, reason: String },
}

/// 已解析的权限集合。`network` 与域名列表绑定，单有权限没有域名也不放行。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionSet {
    granted: BTreeSet<Permission>,
    network_domains: Vec<DomainPattern>,
    media_domains: Vec<DomainPattern>,
    public_media_cdn: bool,
}

impl PermissionSet {
    /// 从清单声明构建。
    pub fn from_spec(spec: &PermissionSpec) -> Result<Self, PermissionSpecError> {
        let mut granted = BTreeSet::new();
        let mut domains = Vec::new();
        for raw in &spec.network {
            let parsed =
                DomainPattern::parse(raw).map_err(|error| PermissionSpecError::Domain {
                    entry: raw.clone(),
                    reason: error.to_string(),
                })?;
            domains.push(parsed);
        }
        if !domains.is_empty() {
            granted.insert(Permission::Network);
        }
        let mut media_domains = Vec::new();
        for raw in &spec.media_domains {
            let parsed =
                DomainPattern::parse(raw).map_err(|error| PermissionSpecError::Domain {
                    entry: raw.clone(),
                    reason: error.to_string(),
                })?;
            media_domains.push(parsed);
        }
        if spec.media_cdn || !media_domains.is_empty() {
            granted.insert(Permission::MediaCdn);
        }
        let mut add = |enabled: bool, permission: Permission| {
            if enabled {
                granted.insert(permission);
            }
        };
        add(spec.allow_private_network, Permission::PrivateNetwork);
        add(spec.secrets, Permission::Secrets);
        add(spec.storage, Permission::Storage);
        add(spec.playback.read, Permission::PlaybackRead);
        add(spec.playback.control, Permission::PlaybackControl);
        add(spec.library.read, Permission::LibraryRead);
        add(spec.library.write, Permission::LibraryWrite);
        add(spec.audio.source, Permission::AudioSource);
        add(spec.audio.decoder, Permission::AudioDecoder);
        add(spec.audio.dsp, Permission::AudioDsp);
        add(spec.lyrics.provider, Permission::LyricsProvider);
        add(spec.metadata.provider, Permission::MetadataProvider);
        add(spec.ui.nav, Permission::UiNav);
        add(spec.ui.menu, Permission::UiMenu);
        add(spec.ui.settings, Permission::UiSettings);
        add(spec.events, Permission::Events);
        Ok(Self {
            granted,
            network_domains: domains,
            media_domains,
            public_media_cdn: spec.media_cdn,
        })
    }

    #[must_use]
    pub fn contains(&self, permission: Permission) -> bool {
        self.granted.contains(&permission)
    }

    /// 按 [`Permission::ALL`] 顺序返回，保证权限卡与日志稳定。
    pub fn iter(&self) -> impl Iterator<Item = Permission> + '_ {
        Permission::ALL
            .into_iter()
            .filter(|permission| self.granted.contains(permission))
    }

    #[must_use]
    pub fn network_domains(&self) -> &[DomainPattern] {
        &self.network_domains
    }

    #[must_use]
    pub fn media_domains(&self) -> &[DomainPattern] {
        &self.media_domains
    }

    /// 是否允许宿主拉取任意公网媒体 CDN（防内网 SSRF 由宿主 `PermissionGate` 兜底）。
    #[must_use]
    pub const fn allows_public_media_cdn(&self) -> bool {
        self.public_media_cdn
    }

    /// 是否允许访问局域网 / 本机自建服务。
    #[must_use]
    pub fn allows_private_network(&self) -> bool {
        self.granted.contains(&Permission::PrivateNetwork)
    }

    /// 宿主 HTTP 代理（API 层）的唯一放行判断。
    #[must_use]
    pub fn allows_host(&self, host: &str) -> bool {
        self.network_domains.iter().any(|rule| rule.matches(host))
    }

    /// 宿主媒体引擎（音频流 / 封面层）的域名匹配：命中 API 白名单、媒体白名单或公开 CDN 开关。
    #[must_use]
    pub fn allows_media_host(&self, host: &str) -> bool {
        self.public_media_cdn
            || self.allows_host(host)
            || self.media_domains.iter().any(|rule| rule.matches(host))
    }

    /// 与旧版本对比，返回新增的权限与新增的域名。
    #[must_use]
    pub fn delta_from(&self, older: &Self) -> PermissionDelta {
        let added = self
            .iter()
            .filter(|permission| !older.granted.contains(permission))
            .collect();
        let added_domains = self
            .network_domains
            .iter()
            .filter(|domain| !older.network_domains.contains(domain))
            .cloned()
            .collect();
        let added_media_domains = self
            .media_domains
            .iter()
            .filter(|domain| !older.media_domains.contains(domain))
            .cloned()
            .collect();
        let added_public_media_cdn = self.public_media_cdn && !older.public_media_cdn;
        PermissionDelta {
            added,
            added_domains,
            added_media_domains,
            added_public_media_cdn,
        }
    }

    #[must_use]
    pub fn is_subset_of(&self, other: &Self) -> bool {
        self.granted.is_subset(&other.granted)
            && (!self.public_media_cdn || other.public_media_cdn)
            && self
                .network_domains
                .iter()
                .all(|domain| other.network_domains.contains(domain))
            && self
                .media_domains
                .iter()
                .all(|domain| other.media_domains.contains(domain))
    }
}

impl fmt::Display for PermissionSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for permission in self.iter() {
            if !first {
                f.write_str(", ")?;
            }
            first = false;
            if permission == Permission::Network {
                write!(f, "network(")?;
                for (index, domain) in self.network_domains.iter().enumerate() {
                    if index > 0 {
                        f.write_str("; ")?;
                    }
                    write!(f, "{domain}")?;
                }
                f.write_str(")")?;
            } else if permission == Permission::MediaCdn {
                write!(f, "media.cdn(")?;
                let mut wrote = false;
                if self.public_media_cdn {
                    f.write_str("public")?;
                    wrote = true;
                }
                for domain in &self.media_domains {
                    if wrote {
                        f.write_str("; ")?;
                    }
                    write!(f, "{domain}")?;
                    wrote = true;
                }
                f.write_str(")")?;
            } else {
                write!(f, "{permission}")?;
            }
        }
        if first {
            f.write_str("（无）")?;
        }
        Ok(())
    }
}

/// 升级时新增的权限。新增域名也算敏感变化，即使 `network` 本身早已授予。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionDelta {
    pub added: Vec<Permission>,
    pub added_domains: Vec<DomainPattern>,
    pub added_media_domains: Vec<DomainPattern>,
    pub added_public_media_cdn: bool,
}

impl PermissionDelta {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.added_domains.is_empty()
            && self.added_media_domains.is_empty()
            && !self.added_public_media_cdn
    }

    /// 是否需要二次确认。
    #[must_use]
    pub fn requires_confirmation(&self) -> bool {
        !self.added_domains.is_empty()
            || !self.added_media_domains.is_empty()
            || self.added_public_media_cdn
            || self.added.iter().any(|p| p.is_sensitive())
    }

    /// 权限卡上的一行摘要。
    #[must_use]
    pub fn summary(&self) -> String {
        if self.is_empty() {
            return "无新增权限".to_owned();
        }
        let mut parts: Vec<String> = self.added.iter().map(ToString::to_string).collect();
        if !self.added_domains.is_empty() {
            parts.push(format!(
                "新增 API 域名：{}",
                self.added_domains
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        if self.added_public_media_cdn {
            parts.push("新增公开媒体 CDN 拉取权限".to_owned());
        }
        if !self.added_media_domains.is_empty() {
            parts.push(format!(
                "新增媒体域名：{}",
                self.added_media_domains
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        parts.join("；")
    }
}

impl From<PermissionSpecError> for PluginError {
    fn from(error: PermissionSpecError) -> Self {
        Self::PermissionSpec(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{DomainPattern, Permission, PermissionSet, PermissionSpec};

    #[test]
    fn domain_rules_match_only_their_scope() {
        let wildcard = DomainPattern::parse("*.Example.COM").expect("合法");
        assert!(wildcard.matches("api.example.com"));
        assert!(wildcard.matches("a.b.example.com"));
        assert!(wildcard.matches("API.EXAMPLE.COM."));
        assert!(!wildcard.matches("example.com"), "通配符不吃裸域");
        assert!(!wildcard.matches("badexample.com"));
        assert!(!wildcard.matches("example.com.evil"));

        let exact = DomainPattern::parse("api.example.com").expect("合法");
        assert!(exact.matches("api.example.com"));
        assert!(!exact.matches("x.api.example.com"));
    }

    #[test]
    fn rejects_oversized_or_structured_domain_rules() {
        for raw in [
            "",
            "http://example.com",
            "example.com/api",
            "example.com:443",
            "*.com",
            "*",
            "exa mple.com",
            "*.example.com/path",
            "例子.中国",
        ] {
            assert!(DomainPattern::parse(raw).is_err(), "应拒绝 {raw:?}");
        }
    }

    #[test]
    fn spec_builds_the_expected_set() {
        let spec = PermissionSpec {
            network: vec!["*.example.com".to_owned()],
            library: super::LibrarySpec {
                read: true,
                write: false,
            },
            ..PermissionSpec::default()
        };
        let set = PermissionSet::from_spec(&spec).expect("合法");
        assert!(set.contains(Permission::Network));
        assert!(set.contains(Permission::LibraryRead));
        assert!(!set.contains(Permission::LibraryWrite));
        assert!(set.allows_host("api.example.com"));
        assert!(!set.allows_host("example.org"));
        assert_eq!(
            set.to_string(),
            "network(*.example.com), library.read",
            "权限摘要按固定顺序输出"
        );
    }

    #[test]
    fn upgrade_delta_separates_new_permissions_and_domains() {
        let old = PermissionSet::from_spec(&PermissionSpec {
            network: vec!["api.example.com".to_owned()],
            storage: true,
            ..PermissionSpec::default()
        })
        .expect("合法");
        let new = PermissionSet::from_spec(&PermissionSpec {
            network: vec!["api.example.com".to_owned(), "cdn.example.com".to_owned()],
            storage: true,
            secrets: true,
            ..PermissionSpec::default()
        })
        .expect("合法");

        let delta = new.delta_from(&old);
        assert_eq!(delta.added, vec![Permission::Secrets]);
        assert_eq!(delta.added_domains.len(), 1);
        assert!(delta.requires_confirmation());
        assert!(!new.delta_from(&new).requires_confirmation());
    }

    #[test]
    fn permission_strings_round_trip() {
        for permission in Permission::ALL {
            assert_eq!(Permission::parse(permission.as_str()), Some(permission));
        }
        assert_eq!(Permission::parse("ui.search"), None);
    }
}
