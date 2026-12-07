//! 声明式设置值的持久化。开关、文本、数字与下拉选项按清单校验；
//! `secret` 项不进配置文件，只写凭据保险箱。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use capstan_plugin_api::{SettingKind, SettingSchema, SettingValue};
use serde::{Deserialize, Serialize};

use crate::error::HostError;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PluginConfig {
    #[serde(default)]
    values: BTreeMap<String, SettingValue>,
}

impl PluginConfig {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load(path: &Path) -> Result<Self, HostError> {
        match fs::read_to_string(path) {
            Ok(source) => {
                serde_json::from_str(&source).map_err(|error| HostError::Config(error.to_string()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::new()),
            Err(source) => Err(HostError::io(path, source)),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), HostError> {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|source| HostError::io(parent, source))?;
        let json = serde_json::to_vec_pretty(self)
            .map_err(|error| HostError::Config(error.to_string()))?;
        let name = path.file_name().map_or_else(
            || "config".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        // 临时文件名必须带目标文件名与进程内序号：只用 PID 时，同一父目录下并发保存
        // 两份配置会写同一个 `.tmp`，互相 rename 后产生 ENOENT 或半截文件。
        let tmp = parent.join(format!(".{name}.{}.tmp", crate::temp_suffix()));
        fs::write(&tmp, json).map_err(|source| HostError::io(&tmp, source))?;
        // 直接 rename 原子替换旧配置，避免先删后改名在崩溃时丢失原文件。
        fs::rename(&tmp, path).map_err(|source| {
            let _ = fs::remove_file(&tmp);
            HostError::io(path, source)
        })
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&SettingValue> {
        self.values.get(key)
    }

    /// 面向 WIT `host-settings` 的只读字符串视图。布尔值返回 `"true"`/`"false"`，数字返回十进制字符串。
    #[must_use]
    pub fn get_string(&self, key: &str) -> Option<String> {
        match self.values.get(key)? {
            SettingValue::Bool(value) => Some(if *value { "true" } else { "false" }.to_owned()),
            SettingValue::Number(value) => Some(value.to_string()),
            SettingValue::Text(value) => Some(value.clone()),
        }
    }

    #[must_use]
    pub fn keys(&self) -> Vec<String> {
        self.values.keys().cloned().collect()
    }

    /// 按清单里的默认值补齐缺省项。
    pub fn apply_defaults(&mut self, schemas: &[SettingSchema]) {
        for schema in schemas {
            if self.values.contains_key(&schema.key) {
                continue;
            }
            if let Some(default) = &schema.default {
                self.values.insert(schema.key.clone(), default.clone());
            }
        }
    }

    pub fn set(&mut self, schema: &SettingSchema, value: SettingValue) -> Result<(), HostError> {
        validate_value(schema, &value)?;
        self.values.insert(schema.key.clone(), value);
        Ok(())
    }

    pub fn set_many(
        &mut self,
        schemas: &[SettingSchema],
        values: &BTreeMap<String, SettingValue>,
    ) -> Result<(), HostError> {
        for (key, value) in values {
            let schema = schemas
                .iter()
                .find(|schema| schema.key == *key)
                .ok_or_else(|| HostError::Config(format!("清单里没有设置项 {key:?}")))?;
            validate_value(schema, value)?;
        }
        self.values.extend(values.clone());
        Ok(())
    }
}

fn validate_value(schema: &SettingSchema, value: &SettingValue) -> Result<(), HostError> {
    match (&schema.kind, value) {
        (SettingKind::Toggle, SettingValue::Bool(_)) => Ok(()),
        (SettingKind::Text { max_len, .. }, SettingValue::Text(text))
            if text.chars().count() <= *max_len =>
        {
            Ok(())
        }
        (SettingKind::Secret, _) => Err(HostError::Config(format!(
            "设置项 {} 是凭据，必须写入凭据保险箱",
            schema.key
        ))),
        (SettingKind::Select { options }, SettingValue::Text(text))
            if options.iter().any(|option| option.value == *text) =>
        {
            Ok(())
        }
        (SettingKind::Number { min, max, .. }, SettingValue::Number(number))
            if number.is_finite() && *number >= *min && *number <= *max =>
        {
            Ok(())
        }
        _ => Err(HostError::Config(format!(
            "设置项 {} 的值类型或范围不合法",
            schema.key
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use capstan_plugin_api::{PluginManifest, SettingValue};

    use super::PluginConfig;

    const MANIFEST: &str = r#"
schema_version = 1
id = "com.example.test"
name = "Test"
version = "1.0.0"

[[settings]]
key = "server"
label = "服务器"
type = "text"
default = "https://example.test"

[[settings]]
key = "quality"
label = "音质"
type = "select"
options = [
  { value = "auto", label = "自动" },
  { value = "lossless", label = "无损" },
]
default = "auto"

[[settings]]
key = "password"
label = "密码"
type = "secret"
"#;

    #[test]
    fn applies_defaults_and_validates_against_the_manifest() {
        let manifest = PluginManifest::parse(MANIFEST).expect("清单");
        let mut config = PluginConfig::new();
        config.apply_defaults(&manifest.settings);
        assert_eq!(
            config.get("quality"),
            Some(&SettingValue::Text("auto".to_owned()))
        );

        config
            .set(
                &manifest.settings[1],
                SettingValue::Text("lossless".to_owned()),
            )
            .expect("合法选项");
        assert!(
            config
                .set(&manifest.settings[1], SettingValue::Text("bad".to_owned()))
                .is_err()
        );
        assert!(
            config
                .set(
                    &manifest.settings[2],
                    SettingValue::Text("plaintext".to_owned())
                )
                .is_err(),
            "凭据不能进入配置文件"
        );
    }

    #[test]
    fn set_many_rejects_unknown_keys_atomically() {
        let manifest = PluginManifest::parse(MANIFEST).expect("清单");
        let mut config = PluginConfig::new();
        let mut values = BTreeMap::new();
        values.insert(
            "server".to_owned(),
            SettingValue::Text("https://new.test".to_owned()),
        );
        values.insert("unknown".to_owned(), SettingValue::Text("x".to_owned()));
        assert!(config.set_many(&manifest.settings, &values).is_err());
        assert!(config.get("server").is_none(), "失败时不能部分写入");
    }
}
