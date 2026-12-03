//! 已安装主题包的只读目录扫描。
//!
//! 设置页只依赖这一层：它把 `themes/` 下每个子目录验收成 [`ThemePackage`]，
//! 单个坏包只记录错误、不影响其它主题；内置 `Default` 不在这里，由 UI 直接提供。

use std::fs;
use std::path::{Path, PathBuf};

use capstan_theme::{ThemeId, ThemePackage};

/// 一个可用主题包及其预览图路径。
#[derive(Clone, Debug)]
pub struct InstalledTheme {
    pub package: ThemePackage,
    pub preview: Option<PathBuf>,
}

impl InstalledTheme {
    #[must_use]
    pub fn id(&self) -> &ThemeId {
        &self.package.manifest.id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.package.manifest.name
    }

    #[must_use]
    pub fn version(&self) -> String {
        self.package.manifest.version.to_string()
    }

    #[must_use]
    pub fn variant_count(&self) -> usize {
        self.package.manifest.variants.len()
    }
}

/// 扫描失败的一个目录。保留原因，设置页可展开查看。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeLoadError {
    pub path: PathBuf,
    pub message: String,
}

/// 一次扫描的结果。坏包不会中断扫描。
#[derive(Clone, Debug, Default)]
pub struct ThemeCatalog {
    themes: Vec<InstalledTheme>,
    errors: Vec<ThemeLoadError>,
}

impl ThemeCatalog {
    /// 扫描 `<root>/<theme-id>/theme.toml`。目录不存在时返回空目录而不是错误：
    /// 首次启动还没有安装任何主题包，这是正常状态。
    #[must_use]
    pub fn scan(root: &Path) -> Self {
        let mut catalog = Self::default();
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return catalog,
            Err(error) => {
                catalog.errors.push(ThemeLoadError {
                    path: root.to_path_buf(),
                    message: error.to_string(),
                });
                return catalog;
            }
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .is_none_or(|name| !name.to_string_lossy().starts_with('.'))
            })
            .collect();
        paths.sort();

        for path in paths {
            match ThemePackage::load_dir(&path) {
                Ok(package) => {
                    let id = package.manifest.id.clone();
                    if catalog.themes.iter().any(|theme| theme.id() == &id) {
                        catalog.errors.push(ThemeLoadError {
                            path,
                            message: format!("主题 ID {id} 重复，后安装的包被忽略"),
                        });
                        continue;
                    }
                    let preview = package.preview_path();
                    catalog.themes.push(InstalledTheme { package, preview });
                }
                Err(error) => catalog.errors.push(ThemeLoadError {
                    path,
                    message: error.to_string(),
                }),
            }
        }
        catalog
    }

    #[must_use]
    pub fn themes(&self) -> &[InstalledTheme] {
        &self.themes
    }

    /// 依次扫描多个根目录，按 ID 去重，先出现的优先。
    #[must_use]
    pub fn scan_many(roots: &[PathBuf]) -> Self {
        let mut catalog = Self::default();
        for root in roots {
            let mut scanned = Self::scan(root);
            for theme in scanned.themes.drain(..) {
                if catalog
                    .themes
                    .iter()
                    .any(|existing| existing.id() == theme.id())
                {
                    continue;
                }
                catalog.themes.push(theme);
            }
            catalog.errors.append(&mut scanned.errors);
        }
        catalog
    }

    #[must_use]
    pub fn errors(&self) -> &[ThemeLoadError] {
        &self.errors
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.themes.is_empty()
    }

    #[must_use]
    pub fn find(&self, id: &str) -> Option<&InstalledTheme> {
        self.themes.iter().find(|theme| theme.id().as_str() == id)
    }

    /// 卸载或删除后刷新用：只保留仍然存在的目录。
    pub fn retain_existing(&mut self) {
        self.themes.retain(|theme| theme.package.root().is_dir());
    }
}

/// 判断主题包是否支持指定明暗模式。
/// 若主题未显式配置任何浅/深覆写（纯几何/动效主题），则两者均视为支持；
/// 若仅配置了其中一侧色板，则另一侧视为不支持。
#[must_use]
pub fn theme_supports_mode(
    manifest: &capstan_theme::ThemeManifest,
    mode: capstan_theme::Appearance,
) -> bool {
    let has_light = !manifest.palettes.light.is_empty()
        || manifest.variants.iter().any(|v| !v.light.is_empty());
    let has_dark = !manifest.palettes.dark.is_empty()
        || manifest.variants.iter().any(|v| !v.dark.is_empty());
    match mode {
        capstan_theme::Appearance::Light => has_light || !has_dark,
        capstan_theme::Appearance::Dark => has_dark || !has_light,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::ThemeCatalog;

    const THEME: &str = r##"
schema_version = 1
id = "test.catalog"
name = "Catalog"
version = "1.0.0"

[palettes.light]
signal = "#335eea"
"##;

    fn write_theme(root: &Path, dir: &str, id: &str) {
        let package = root.join(dir);
        fs::create_dir_all(&package).expect("建目录");
        fs::write(
            package.join("theme.toml"),
            THEME.replace("test.catalog", id),
        )
        .expect("写清单");
    }

    #[test]
    fn scans_repository_packages() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/themes");
        let catalog = ThemeCatalog::scan(&root);
        assert!(catalog.errors().is_empty(), "{:?}", catalog.errors());
        assert_eq!(catalog.themes().len(), 2);
        let shittim = catalog.find("official.shittim").expect("应有蔚蓝档案");
        assert_eq!(shittim.variant_count(), 11);
        let endfield = catalog.find("official.endfield").expect("应有终末地");
        assert_eq!(endfield.variant_count(), 0);
    }

    #[test]
    fn a_broken_package_does_not_hide_the_others() {
        let temp = tempfile::tempdir().expect("临时目录");
        write_theme(temp.path(), "good", "test.good");
        let broken = temp.path().join("broken");
        fs::create_dir_all(&broken).expect("建目录");
        fs::write(broken.join("theme.toml"), "schema_version = 1").expect("写坏清单");

        let catalog = ThemeCatalog::scan(temp.path());
        assert_eq!(catalog.themes().len(), 1);
        assert_eq!(catalog.themes()[0].id().as_str(), "test.good");
        assert_eq!(catalog.errors().len(), 1);
        assert!(catalog.errors()[0].path.ends_with("broken"));
    }

    #[test]
    fn missing_root_is_an_empty_catalog() {
        let catalog = ThemeCatalog::scan(Path::new("this/path/does/not/exist"));
        assert!(catalog.is_empty());
        assert!(catalog.errors().is_empty());
    }

    #[test]
    fn duplicate_ids_keep_the_first_and_report_the_second() {
        let temp = tempfile::tempdir().expect("临时目录");
        write_theme(temp.path(), "a", "test.same");
        write_theme(temp.path(), "b", "test.same");
        let catalog = ThemeCatalog::scan(temp.path());
        assert_eq!(catalog.themes().len(), 1);
        assert_eq!(catalog.errors().len(), 1);
        assert!(catalog.errors()[0].message.contains("重复"));
    }
}
