//! 多包仓库索引 `capstan-repo.toml`。一个仓库同时托管多个主题或插件时，
//! 用户只粘贴仓库根链接，安装弹窗按这份索引列出全部可选包。

use serde::{Deserialize, Serialize};

use crate::error::PkgError;
use crate::url::PackageKind;

/// 仓库根目录的索引文件名。
pub const REPO_INDEX_FILE: &str = "capstan-repo.toml";
/// 当前索引格式版本。
pub const REPO_INDEX_SCHEMA_VERSION: u32 = 1;

/// 索引里的一个包。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageEntry {
    pub id: String,
    pub kind: PackageKind,
    /// 包在仓库内的目录，正斜杠分隔。
    pub path: String,
    /// Release 资产名，支持一个 `*` 通配。
    #[serde(default)]
    pub release_asset: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// 仓库索引。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoIndex {
    pub schema_version: u32,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub packages: Vec<PackageEntry>,
}

impl RepoIndex {
    /// 解析并校验。错误信息带包 ID，便于作者定位。
    pub fn parse(source: &str) -> Result<Self, PkgError> {
        let index: Self =
            toml::from_str(source).map_err(|error| PkgError::Index(error.to_string()))?;
        index.validate()?;
        Ok(index)
    }

    pub fn validate(&self) -> Result<(), PkgError> {
        if self.schema_version != REPO_INDEX_SCHEMA_VERSION {
            return Err(PkgError::Index(format!(
                "不支持的索引格式版本 {}",
                self.schema_version
            )));
        }
        if self.packages.is_empty() {
            return Err(PkgError::Index("索引没有任何包".to_owned()));
        }
        let mut seen = std::collections::BTreeSet::new();
        for entry in &self.packages {
            if !seen.insert(entry.id.as_str()) {
                return Err(PkgError::Index(format!("包 ID {:?} 重复", entry.id)));
            }
            match entry.kind {
                PackageKind::Theme => {
                    capstan_theme::ThemeId::parse(entry.id.clone())
                        .map_err(|error| PkgError::Index(error.to_string()))?;
                }
                PackageKind::Plugin => {
                    capstan_plugin_api::PluginId::parse(entry.id.clone())
                        .map_err(|error| PkgError::Index(error.to_string()))?;
                }
            }
            if !capstan_theme::is_safe_relative_path(&entry.path) {
                return Err(PkgError::Index(format!(
                    "包 {:?} 的目录 {:?} 不合法",
                    entry.id, entry.path
                )));
            }
            if let Some(asset) = &entry.release_asset {
                let valid = !asset.is_empty()
                    && asset.len() <= 200
                    && !asset.contains('/')
                    && !asset.contains('\\')
                    && asset.matches('*').count() <= 1;
                if !valid {
                    return Err(PkgError::Index(format!(
                        "包 {:?} 的 release_asset {:?} 不合法",
                        entry.id, asset
                    )));
                }
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn find(&self, kind: PackageKind, id: &str) -> Option<&PackageEntry> {
        self.packages
            .iter()
            .find(|entry| entry.kind == kind && entry.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::RepoIndex;
    use crate::url::PackageKind;

    const SAMPLE: &str = r#"
schema_version = 1
name = "Capstan Official Packages"

[[packages]]
id = "official.endfield"
kind = "theme"
path = "packages/themes/endfield"
release_asset = "endfield-*.capstan-theme"

[[packages]]
id = "official.shittim"
kind = "theme"
path = "packages/themes/shittim"
release_asset = "shittim-*.capstan-theme"

[[packages]]
id = "com.example.navidrome"
kind = "plugin"
path = "packages/plugins/navidrome"
"#;

    #[test]
    fn parses_the_official_multi_package_index() {
        let index = RepoIndex::parse(SAMPLE).expect("应能解析");
        assert_eq!(index.packages.len(), 3);
        assert_eq!(
            index
                .find(PackageKind::Theme, "official.shittim")
                .map(|entry| entry.path.as_str()),
            Some("packages/themes/shittim")
        );
    }

    #[test]
    fn rejects_duplicate_ids_and_bad_paths() {
        let duplicate = SAMPLE.replace("official.shittim", "official.endfield");
        assert!(RepoIndex::parse(&duplicate).is_err());

        let escaping = SAMPLE.replace("packages/themes/shittim", "../themes/shittim");
        assert!(RepoIndex::parse(&escaping).is_err());

        let bad_kind = SAMPLE.replace("kind = \"theme\"", "kind = \"wallpaper\"");
        assert!(RepoIndex::parse(&bad_kind).is_err());
    }

    #[test]
    fn rejects_empty_and_future_schemas() {
        assert!(RepoIndex::parse("schema_version = 1\npackages = []").is_err());
        let future = SAMPLE.replace("schema_version = 1", "schema_version = 2");
        assert!(RepoIndex::parse(&future).is_err());
    }

    #[test]
    fn repository_index_points_at_loadable_packages() {
        let temp = tempfile::tempdir().expect("临时目录");
        let theme_dir = temp.path().join("themes/one");
        std::fs::create_dir_all(&theme_dir).expect("建目录");
        std::fs::write(
            theme_dir.join("theme.toml"),
            r#"
schema_version = 1
id = "test.one"
name = "Test One"
version = "1.0.0"
"#,
        )
        .expect("写清单");
        let source = r#"
schema_version = 1
[[packages]]
id = "test.one"
kind = "theme"
path = "themes/one"
"#;
        let index = RepoIndex::parse(source).expect("索引应合法");
        let entry = index
            .find(PackageKind::Theme, "test.one")
            .expect("应有主题");
        let package = capstan_theme::ThemePackage::load_dir(&temp.path().join(&entry.path))
            .expect("索引路径应能加载主题包");
        assert_eq!(package.manifest.id.as_str(), entry.id);
    }
}
