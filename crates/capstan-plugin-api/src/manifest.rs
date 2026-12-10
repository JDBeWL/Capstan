//! `manifest.toml` 的强类型模型。宿主只认这一份 Schema：
//! 权限、入口文件、声明式设置项与 UI 贡献都在这里定义并校验。

use std::collections::BTreeSet;

use semver::Version;
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::PluginError;
use crate::id::PluginId;
use crate::permission::{PermissionSet, PermissionSpec};
use crate::version::{check_api_compat, check_host_version};

/// 当前清单格式版本。
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
/// 默认入口文件名。
const DEFAULT_ENTRYPOINT: &str = "plugin.wasm";

fn default_entrypoint() -> String {
    DEFAULT_ENTRYPOINT.to_owned()
}

/// 可本地化文本。清单里既可写 `"服务器地址"`，也可写 `{ zh = "...", en = "..." }`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LocalizedText {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zh: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub en: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ja: Option<String>,
}

impl LocalizedText {
    #[must_use]
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            zh: Some(text.into()),
            en: None,
            ja: None,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.zh.is_none() && self.en.is_none() && self.ja.is_none()
    }

    /// 按界面语言取文案；缺该语言时退回中文、英文、日文，再退回空串。
    #[must_use]
    pub fn pick(&self, locale: &str) -> &str {
        let lower = locale.to_ascii_lowercase();
        let preferred = if lower.starts_with("ja") {
            self.ja.as_deref()
        } else if lower.starts_with("zh") {
            self.zh.as_deref()
        } else {
            self.en.as_deref()
        };
        preferred
            .or(self.zh.as_deref())
            .or(self.en.as_deref())
            .or(self.ja.as_deref())
            .unwrap_or_default()
    }
}

impl<'de> Deserialize<'de> for LocalizedText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Plain(String),
            Table {
                #[serde(default)]
                zh: Option<String>,
                #[serde(default)]
                en: Option<String>,
                #[serde(default)]
                ja: Option<String>,
            },
        }
        match Repr::deserialize(deserializer)? {
            Repr::Plain(text) => Ok(Self::plain(text)),
            Repr::Table { zh, en, ja } => Ok(Self { zh, en, ja }),
        }
    }
}

/// 选择项。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectOption {
    pub value: String,
    pub label: LocalizedText,
}

/// 设置控件类型。`type` 字段决定设置页渲染哪一个原生控件。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SettingKind {
    Toggle,
    Select {
        options: Vec<SelectOption>,
    },
    Text {
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default = "default_text_max_len")]
        max_len: usize,
    },
    Secret,
    Number {
        min: f64,
        max: f64,
        #[serde(default = "default_step")]
        step: f64,
        #[serde(default)]
        unit: Option<String>,
    },
    ActionButton {
        action: String,
        #[serde(default)]
        style: ActionStyle,
    },
}

const fn default_text_max_len() -> usize {
    256
}

const fn default_step() -> f64 {
    1.0
}

/// 按钮语气。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionStyle {
    #[default]
    Default,
    Primary,
    Danger,
}

/// 设置项默认值。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SettingValue {
    Bool(bool),
    Number(f64),
    Text(String),
}

/// 一条声明式设置项。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SettingSchema {
    pub key: String,
    pub label: LocalizedText,
    #[serde(default)]
    pub description: Option<LocalizedText>,
    /// 插件客制化页面里的分组名称，缺省归入默认分组。
    #[serde(default)]
    pub group: Option<LocalizedText>,
    #[serde(flatten)]
    pub kind: SettingKind,
    #[serde(default)]
    pub default: Option<SettingValue>,
}

impl SettingSchema {
    /// 校验单条设置项的键名、默认值类型、选项与数值范围。
    fn validate(&self) -> Result<(), PluginError> {
        if !is_setting_key(&self.key) {
            return Err(PluginError::Manifest(format!(
                "设置键 {:?} 不合法：只允许小写字母、数字与下划线，且以字母开头",
                self.key
            )));
        }
        if self.label.is_empty() {
            return Err(PluginError::Manifest(format!(
                "设置项 {} 缺少标签",
                self.key
            )));
        }
        match &self.kind {
            SettingKind::Toggle => {
                if let Some(default) = &self.default
                    && !matches!(default, SettingValue::Bool(_))
                {
                    return Err(PluginError::Manifest(format!(
                        "设置项 {} 是开关，默认值必须是布尔",
                        self.key
                    )));
                }
            }
            SettingKind::Select { options } => {
                if options.is_empty() {
                    return Err(PluginError::Manifest(format!(
                        "设置项 {} 没有可选项",
                        self.key
                    )));
                }
                let mut seen = BTreeSet::new();
                for option in options {
                    if option.value.is_empty() || option.label.is_empty() {
                        return Err(PluginError::Manifest(format!(
                            "设置项 {} 的选项缺少值或标签",
                            self.key
                        )));
                    }
                    if !seen.insert(option.value.as_str()) {
                        return Err(PluginError::Manifest(format!(
                            "设置项 {} 的选项值 {:?} 重复",
                            self.key, option.value
                        )));
                    }
                }
                if let Some(default) = &self.default {
                    let SettingValue::Text(default) = default else {
                        return Err(PluginError::Manifest(format!(
                            "设置项 {} 是下拉框，默认值必须是字符串",
                            self.key
                        )));
                    };
                    if !seen.contains(default.as_str()) {
                        return Err(PluginError::Manifest(format!(
                            "设置项 {} 的默认值 {default:?} 不在选项内",
                            self.key
                        )));
                    }
                }
            }
            SettingKind::Text { max_len, .. } => {
                if !(1..=4096).contains(max_len) {
                    return Err(PluginError::Manifest(format!(
                        "设置项 {} 的 max_len 必须在 1..=4096",
                        self.key
                    )));
                }
                if let Some(default) = &self.default {
                    let SettingValue::Text(text) = default else {
                        return Err(PluginError::Manifest(format!(
                            "设置项 {} 是文本框，默认值必须是字符串",
                            self.key
                        )));
                    };
                    if text.chars().count() > *max_len {
                        return Err(PluginError::Manifest(format!(
                            "设置项 {} 的默认值超过 max_len",
                            self.key
                        )));
                    }
                }
            }
            SettingKind::Secret => {
                if self.default.is_some() {
                    return Err(PluginError::Manifest(format!(
                        "设置项 {} 是凭据，不得在清单里写默认值",
                        self.key
                    )));
                }
            }
            SettingKind::Number { min, max, step, .. } => {
                if !min.is_finite()
                    || !max.is_finite()
                    || !step.is_finite()
                    || min > max
                    || *step <= 0.0
                {
                    return Err(PluginError::Manifest(format!(
                        "设置项 {} 的数值范围或步长不合法",
                        self.key
                    )));
                }
                if let Some(default) = &self.default {
                    let SettingValue::Number(value) = default else {
                        return Err(PluginError::Manifest(format!(
                            "设置项 {} 是数字，默认值必须是数字",
                            self.key
                        )));
                    };
                    // `NaN` 与任何数比较都为 false，只用 `<`/`>` 会被它绕过；
                    // 必须先拒绝非有限值，避免 NaN/Inf 进入配置并污染播放参数。
                    if !value.is_finite() || *value < *min || *value > *max {
                        return Err(PluginError::Manifest(format!(
                            "设置项 {} 的默认值越界或不是有限数",
                            self.key
                        )));
                    }
                }
            }
            SettingKind::ActionButton { action, .. } => {
                if !is_setting_key(action) {
                    return Err(PluginError::Manifest(format!(
                        "设置项 {} 的动作 ID {:?} 不合法",
                        self.key, action
                    )));
                }
                if self.default.is_some() {
                    return Err(PluginError::Manifest(format!(
                        "设置项 {} 是按钮，不能有默认值",
                        self.key
                    )));
                }
            }
        }
        Ok(())
    }
}

fn is_setting_key(raw: &str) -> bool {
    let mut bytes = raw.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && raw.len() <= 64
}

/// 侧栏导航贡献。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NavContribution {
    pub id: String,
    pub title: LocalizedText,
    #[serde(default)]
    pub icon: Option<String>,
}

/// 全局命令贡献，可绑定快捷键。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandContribution {
    pub id: String,
    pub title: LocalizedText,
    #[serde(default)]
    pub default_shortcut: Option<String>,
}

/// 状态栏徽章贡献，例如音质档位或连接状态。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusBadge {
    pub id: String,
    pub title: LocalizedText,
}

/// 插件对宿主 UI 的声明式贡献。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Contributions {
    pub nav: Vec<NavContribution>,
    pub commands: Vec<CommandContribution>,
    pub status_badges: Vec<StatusBadge>,
    /// 该插件提供解码支持的音频格式（小写 ASCII 扩展名，如 `["tak"]`）。
    /// 只有声明了 `permissions.audio.decoder` 的插件才会被计入可播性判定。
    pub decoder_formats: Vec<String>,
}

/// 插件在宿主里的角色分类。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    /// 按权限自动归类，声明 `audio.source` 时作为音乐来源展示。
    #[default]
    Auto,
    /// 音乐来源插件，出现在「音乐来源」切换器并驱动顶栏、侧栏与搜索。
    MusicSource,
    /// 功能扩展插件，不出现在音乐来源切换器中。
    Extension,
}

/// 插件清单根结构。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub schema_version: u32,
    pub id: PluginId,
    pub name: String,
    pub version: Version,
    #[serde(default)]
    pub kind: PluginKind,
    #[serde(default)]
    pub min_capstan_version: Option<Version>,
    /// 插件编译时使用的 `capstan-plugin-api` 版本。
    #[serde(default)]
    pub api_version: Option<Version>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    /// 包内品牌图标相对路径，支持 PNG、WebP 或 JPEG。
    #[serde(default)]
    pub icon: Option<String>,
    /// 可选十六进制品牌强调色（`#RRGGBB`），用于图标占位与标识。
    #[serde(default)]
    pub accent_color: Option<String>,
    #[serde(default = "default_entrypoint")]
    pub entrypoint: String,
    #[serde(default)]
    pub permissions: PermissionSpec,
    #[serde(default)]
    pub settings: Vec<SettingSchema>,
    #[serde(default)]
    pub contributions: Contributions,
}

impl PluginManifest {
    /// 判断插件是否属于可切换的音乐来源。
    #[must_use]
    pub fn is_music_source(&self, permissions: &PermissionSet) -> bool {
        match self.kind {
            PluginKind::MusicSource => true,
            PluginKind::Extension => false,
            PluginKind::Auto => permissions.contains(crate::permission::Permission::AudioSource),
        }
    }

    /// 解析 `manifest.toml`。TOML 语法错误直接转成带行号的清单错误。
    pub fn parse(source: &str) -> Result<Self, PluginError> {
        toml::from_str(source).map_err(|error| PluginError::Manifest(error.to_string()))
    }

    /// 完整校验并返回权限集合。宿主安装与启动各调用一次，后者用于发现被手改的清单。
    pub fn validate(
        &self,
        host_api: &str,
        host_capstan_version: &str,
    ) -> Result<PermissionSet, PluginError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(PluginError::Manifest(format!(
                "清单格式版本 {} 不受支持，当前只认 {MANIFEST_SCHEMA_VERSION}",
                self.schema_version
            )));
        }
        if self.name.trim().is_empty() {
            return Err(PluginError::Manifest("插件名称为空".to_owned()));
        }
        let is_wasm = std::path::Path::new(&self.entrypoint)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("wasm"));
        if !is_safe_relative_path(&self.entrypoint) || !is_wasm {
            return Err(PluginError::Manifest(format!(
                "入口文件 {:?} 必须是包内的 .wasm 相对路径",
                self.entrypoint
            )));
        }
        if let Some(icon) = &self.icon {
            let allowed_ext = std::path::Path::new(icon)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "png" | "webp" | "jpg" | "jpeg"
                    )
                });
            if !is_safe_relative_path(icon) || !allowed_ext {
                return Err(PluginError::Manifest(format!(
                    "图标路径 {icon:?} 必须是包内的 png、webp 或 jpg 相对路径"
                )));
            }
        }
        if let Some(color) = &self.accent_color
            && !is_hex_rgb(color)
        {
            return Err(PluginError::Manifest(format!(
                "品牌色 {color:?} 必须是 #RRGGBB 格式"
            )));
        }
        check_api_compat(host_api, self.api_version.as_ref())?;
        check_host_version(self.min_capstan_version.as_ref(), host_capstan_version)?;

        let mut keys = BTreeSet::new();
        let mut actions = BTreeSet::new();
        for setting in &self.settings {
            setting.validate()?;
            if !keys.insert(setting.key.as_str()) {
                return Err(PluginError::Manifest(format!(
                    "设置键 {:?} 重复",
                    setting.key
                )));
            }
            if let SettingKind::ActionButton { action, .. } = &setting.kind
                && !actions.insert(action.as_str())
            {
                return Err(PluginError::Manifest(format!("动作 ID {action:?} 重复")));
            }
        }

        let mut nav_ids = BTreeSet::new();
        for nav in &self.contributions.nav {
            if nav.id.is_empty() || !nav_ids.insert(nav.id.as_str()) {
                return Err(PluginError::Manifest(format!(
                    "导航贡献 ID {:?} 为空或重复",
                    nav.id
                )));
            }
            if nav.title.is_empty() {
                return Err(PluginError::Manifest(format!(
                    "导航贡献 {} 缺少标题",
                    nav.id
                )));
            }
        }
        let mut command_ids = BTreeSet::new();
        for command in &self.contributions.commands {
            if command.id.is_empty() || !command_ids.insert(command.id.as_str()) {
                return Err(PluginError::Manifest(format!(
                    "命令贡献 ID {:?} 为空或重复",
                    command.id
                )));
            }
        }
        // 声明了解码格式却没有 `audio.decoder` 权限属于越权，宿主不会把该格式算作可播。
        for format in &self.contributions.decoder_formats {
            let valid = !format.is_empty()
                && format.len() <= 16
                && format
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
            if !valid {
                return Err(PluginError::Manifest(format!(
                    "解码格式 {format:?} 非法：只允许小写 ASCII 字母与数字"
                )));
            }
        }
        if !self.contributions.decoder_formats.is_empty() && !self.permissions.audio.decoder {
            return Err(PluginError::Manifest(
                "声明 decoder_formats 需要 permissions.audio.decoder = true".to_owned(),
            ));
        }

        PermissionSet::from_spec(&self.permissions).map_err(Into::into)
    }
}

fn is_hex_rgb(raw: &str) -> bool {
    let Some(hex) = raw.strip_prefix('#') else {
        return false;
    };
    hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 包内相对路径必须非空、以正斜杠分隔，且不含 `..`、盘符、前导斜杠与控制字符。
/// 主题包与插件包共用同一套判定。主题 crate 不依赖插件契约，因此 `capstan-theme`
/// 里保留一份等价的纯字符串实现，两侧语义不会漂移。
#[must_use]
pub fn is_safe_relative_path(raw: &str) -> bool {
    if raw.is_empty() || raw.starts_with('/') || raw.starts_with('\\') || raw.contains(':') {
        return false;
    }
    if raw.chars().any(char::is_control) || raw.contains('\\') {
        return false;
    }
    raw.split('/').all(|segment| {
        !segment.is_empty() && segment != "." && segment != ".." && !segment.ends_with('.')
    })
}

#[cfg(test)]
mod tests {
    use super::{LocalizedText, PluginManifest};

    const SAMPLE: &str = r#"
schema_version = 1
id = "com.example.navidrome"
name = "Navidrome"
version = "1.0.0"
min_capstan_version = "0.9.0"
api_version = "0.1.0"
author = "Example"

[permissions]
network = ["*.example.com"]
secrets = true

[permissions.library]
read = true
write = true

[permissions.ui]
nav = true
settings = true

[[settings]]
key = "server"
label = "服务器地址"
type = "text"
placeholder = "https://music.example.com"
max_len = 200

[[settings]]
key = "password"
label = { zh = "密码", en = "Password" }
type = "secret"

[[settings]]
key = "quality"
label = "默认音质"
type = "select"
options = [
  { value = "auto", label = "自动" },
  { value = "lossless", label = "无损" },
]
default = "auto"

[[contributions.nav]]
id = "navidrome"
title = "Navidrome"
icon = "music"
"#;

    #[test]
    fn parses_a_full_manifest_and_grants_permissions() {
        let manifest = PluginManifest::parse(SAMPLE).expect("应能解析");
        assert_eq!(manifest.settings.len(), 3);
        assert_eq!(manifest.settings[2].label.pick("zh-CN"), "默认音质");
        let set = manifest.validate("0.1.0", "0.9.0").expect("应通过校验");
        assert!(set.allows_host("api.example.com"));
        assert!(set.contains(crate::permission::Permission::Secrets));
        assert!(set.contains(crate::permission::Permission::LibraryWrite));
    }

    #[test]
    fn localized_text_accepts_plain_and_table_forms() {
        #[derive(serde::Deserialize)]
        struct Wrapper {
            label: LocalizedText,
        }
        let plain = toml::from_str::<Wrapper>("label = \"密码\"").expect("纯字符串");
        assert_eq!(plain.label.pick("en-US"), "密码", "缺英文时退回中文");
        let table = toml::from_str::<Wrapper>("label = { en = \"Password\" }").expect("表");
        assert_eq!(table.label.pick("en"), "Password");
        assert_eq!(table.label.pick("zh"), "Password");
    }

    #[test]
    fn rejects_secret_defaults_and_bad_entrypoints() {
        let secret_default = SAMPLE.replace(
            "key = \"password\"\nlabel = { zh = \"密码\", en = \"Password\" }\ntype = \"secret\"",
            "key = \"password\"\nlabel = \"密码\"\ntype = \"secret\"\ndefault = \"hunter2\"",
        );
        let manifest = PluginManifest::parse(&secret_default).expect("语法应合法");
        let error = manifest
            .validate("0.1.0", "0.9.0")
            .expect_err("必须拒绝凭据默认值");
        assert!(error.to_string().contains("不得在清单里写默认值"));

        for entrypoint in [
            "../escape.wasm",
            "/abs/plugin.wasm",
            "plugin.dll",
            "a/../b.wasm",
        ] {
            let source = SAMPLE.replace(
                "author = \"Example\"",
                &format!("author = \"Example\"\nentrypoint = \"{entrypoint}\""),
            );
            let manifest = PluginManifest::parse(&source).expect("语法应合法");
            assert!(
                manifest.validate("0.1.0", "0.9.0").is_err(),
                "入口 {entrypoint:?} 必须被拒绝"
            );
        }
    }

    #[test]
    fn rejects_duplicate_setting_keys() {
        let source = SAMPLE.replace("key = \"quality\"", "key = \"server\"");
        let manifest = PluginManifest::parse(&source).expect("语法应合法");
        let error = manifest
            .validate("0.1.0", "0.9.0")
            .expect_err("重复键必须拒绝");
        assert!(error.to_string().contains("重复"));
    }

    #[test]
    fn rejects_api_and_host_incompatibility() {
        let manifest = PluginManifest::parse(SAMPLE).expect("解析");
        assert!(
            manifest.validate("0.0.9", "0.9.0").is_err(),
            "插件 API 次版本超前"
        );
        assert!(
            manifest.validate("1.0.0", "0.9.0").is_err(),
            "API 主版本不同"
        );
        assert!(manifest.validate("0.1.0", "0.8.9").is_err(), "宿主过旧");
        assert!(manifest.validate("0.1.0", "0.9.0").is_ok(), "同版本应通过");
        assert!(
            manifest.validate("0.2.0", "0.9.0").is_ok(),
            "宿主次版本更新应兼容"
        );
    }

    #[test]
    fn validates_music_source_kind_icon_accent_and_setting_groups() {
        let source = r##"
schema_version = 1
id = "community.netease"
name = "网易云音乐"
version = "0.2.0"
kind = "music_source"
api_version = "0.2.0"
icon = "assets/icon.png"
accent_color = "#EC4141"

[permissions.audio]
source = true

[[settings]]
key = "show_hero"
label = "显示顶部精选"
group = { zh = "首页客制化", en = "Home" }
type = "toggle"
default = true
"##;
        let manifest = PluginManifest::parse(source).expect("解析");
        let perms = manifest.validate("0.2.0", "0.9.0").expect("校验");
        assert!(manifest.is_music_source(&perms));
        assert_eq!(manifest.icon.as_deref(), Some("assets/icon.png"));
        assert_eq!(manifest.accent_color.as_deref(), Some("#EC4141"));
        assert_eq!(
            manifest.settings[0].group.as_ref().map(|g| g.pick("zh-CN")),
            Some("首页客制化")
        );

        let bad_icon = source.replace("assets/icon.png", "../icon.png");
        assert!(
            PluginManifest::parse(&bad_icon)
                .expect("解析")
                .validate("0.2.0", "0.9.0")
                .is_err()
        );
        let bad_color = source.replace("#EC4141", "red");
        assert!(
            PluginManifest::parse(&bad_color)
                .expect("解析")
                .validate("0.2.0", "0.9.0")
                .is_err()
        );
    }

    #[test]
    fn rejects_non_text_select_defaults_and_non_finite_numbers() {
        let select_bad = SAMPLE.replace("default = \"auto\"", "default = true");
        let error = PluginManifest::parse(&select_bad)
            .expect("语法应合法")
            .validate("0.1.0", "0.9.0")
            .expect_err("下拉框默认值不是字符串时必须拒绝");
        assert!(error.to_string().contains("必须是字符串"), "{error}");

        for invalid in ["nan", "inf", "-inf"] {
            let source = format!(
                r#"
schema_version = 1
id = "com.example.number"
name = "Number"
version = "1.0.0"

[[settings]]
key = "volume"
label = "音量"
type = "number"
min = 0.0
max = 100.0
default = {invalid}
"#
            );
            let error = PluginManifest::parse(&source)
                .expect("语法应合法")
                .validate("0.1.0", "0.9.0")
                .expect_err("NaN/Inf 默认值必须拒绝");
            assert!(error.to_string().contains("有限数"), "{invalid}: {error}");
        }
    }
}
