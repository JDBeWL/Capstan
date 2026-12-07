//! 目录形态的主题包加载。`.capstan-theme` 是 ZIP，解压与路径穿越拦截由 `capstan-pkg`
//! 负责；本模块只接收已经落地的目录，校验清单、资产存在性与体积上限，再解析成
//! [`Theme`] 供 UI 使用。ZIP 与目录最终走同一条验收路径。

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ThemeError;
use crate::manifest::{Theme, ThemeManifest, is_safe_relative_path};
use crate::tokens::Appearance;

/// 主题包解压后总体积上限。
pub const MAX_THEME_PACKAGE_BYTES: u64 = 32 * 1024 * 1024;
/// `theme.toml` 体积上限。清单是纯文本，超过这个数一定是坏包。
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

/// 一个已落盘的包内资产。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeAsset {
    /// 相对包根目录的路径，统一正斜杠。
    pub path: String,
    pub bytes: u64,
}

/// 通过验收的主题包。
#[derive(Clone, Debug, PartialEq)]
pub struct ThemePackage {
    root: PathBuf,
    pub manifest: ThemeManifest,
    pub assets: Vec<ThemeAsset>,
    pub total_bytes: u64,
}

impl ThemePackage {
    /// 加载并验收一个目录形态的主题包，按本 crate 编译期的宿主兼容版本校验。
    pub fn load_dir(root: &Path) -> Result<Self, ThemeError> {
        Self::load_dir_with_host(root, crate::THEME_HOST_COMPAT)
    }

    /// 同 [`Self::load_dir`]，但由调用方给出真实宿主版本。
    /// 安装流程（`capstan-pkg`）拿到的 `host_capstan` 必须生效，不能被编译期常量覆盖。
    pub fn load_dir_with_host(root: &Path, host_capstan: &str) -> Result<Self, ThemeError> {
        let root = root.canonicalize().map_err(|source| ThemeError::Io {
            path: root.to_path_buf(),
            source,
        })?;
        let manifest_path = root.join("theme.toml");
        let metadata = fs::metadata(&manifest_path).map_err(|source| ThemeError::Io {
            path: manifest_path.clone(),
            source,
        })?;
        if !metadata.is_file() {
            return Err(ThemeError::MissingManifest(root.display().to_string()));
        }
        if metadata.len() > MAX_MANIFEST_BYTES {
            return Err(ThemeError::TooLarge {
                path: "theme.toml".to_owned(),
                bytes: metadata.len(),
                limit: MAX_MANIFEST_BYTES,
            });
        }
        let source = fs::read_to_string(&manifest_path).map_err(|source| ThemeError::Io {
            path: manifest_path,
            source,
        })?;
        let manifest = ThemeManifest::parse(&source)?;
        manifest.validate()?;
        manifest.check_host_version(host_capstan)?;

        let mut assets = Vec::with_capacity(manifest.asset_paths().len());
        let mut total_bytes = 0u64;
        for relative in manifest.asset_paths() {
            let path = resolve_within(&root, &relative)?;
            // `resolve_within` 已经 canonicalize 并确认落在包根内，符号链接已被解引用；
            // 这里只判断最终目标是不是普通文件即可。
            let metadata =
                fs::metadata(&path).map_err(|_| ThemeError::MissingAsset(relative.clone()))?;
            if !metadata.is_file() {
                return Err(ThemeError::UnsafeAsset(relative));
            }
            total_bytes += metadata.len();
            if total_bytes > MAX_THEME_PACKAGE_BYTES {
                return Err(ThemeError::TooLarge {
                    path: relative,
                    bytes: total_bytes,
                    limit: MAX_THEME_PACKAGE_BYTES,
                });
            }
            assets.push(ThemeAsset {
                path: relative,
                bytes: metadata.len(),
            });
        }

        Ok(Self {
            root,
            manifest,
            assets,
            total_bytes,
        })
    }

    /// 包根目录的绝对路径。
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 解析指定明暗与变体。
    pub fn theme(
        &self,
        appearance: Appearance,
        variant: Option<&str>,
    ) -> Result<Theme, ThemeError> {
        self.manifest.resolve(appearance, variant)
    }

    /// 取一个包内资产的绝对路径，并再次确认没有越界。
    pub fn asset_path(&self, relative: &str) -> Result<PathBuf, ThemeError> {
        if !is_safe_relative_path(relative) {
            return Err(ThemeError::InvalidPath(relative.to_owned()));
        }
        let path = resolve_within(&self.root, relative)?;
        if !path.is_file() {
            return Err(ThemeError::MissingAsset(relative.to_owned()));
        }
        Ok(path)
    }

    /// 设置页卡片的缩略图。
    #[must_use]
    pub fn preview_path(&self) -> Option<PathBuf> {
        let preview = self.manifest.preview.as_ref()?;
        self.asset_path(preview).ok()
    }
}

fn resolve_within(root: &Path, relative: &str) -> Result<PathBuf, ThemeError> {
    if !is_safe_relative_path(relative) {
        return Err(ThemeError::InvalidPath(relative.to_owned()));
    }
    let joined = root.join(relative);
    let canonical = joined
        .canonicalize()
        .map_err(|_| ThemeError::MissingAsset(relative.to_owned()))?;
    if !canonical.starts_with(root) {
        return Err(ThemeError::UnsafeAsset(relative.to_owned()));
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::ThemePackage;
    use crate::tokens::Appearance;

    fn write_package(root: &std::path::Path) {
        fs::create_dir_all(root.join("assets")).expect("建目录");
        fs::write(
            root.join("theme.toml"),
            r##"
schema_version = 1
id = "test.basic"
name = "Test"
version = "0.1.0"
preview = "preview.png"

[palettes.light]
signal = "#335eea"

[slots."window.top_strip"]
kind = "tri_color_strip"
colors = ["#f00", "#0f0", "#00f"]

[slots."nav.active_plate"]
kind = "slice3"
asset = "assets/nav.png"
borders = [8, 0, 8, 0]
"##,
        )
        .expect("写清单");
        fs::write(root.join("preview.png"), b"png").expect("写预览");
        fs::write(root.join("assets/nav.png"), b"png").expect("写贴图");
    }

    #[test]
    fn loads_a_directory_package_and_resolves_themes() {
        let temp = tempfile::tempdir().expect("临时目录");
        write_package(temp.path());
        let package = ThemePackage::load_dir(temp.path()).expect("应能加载");
        assert_eq!(package.assets.len(), 2);
        assert_eq!(package.total_bytes, 6);
        assert!(package.preview_path().is_some());

        let theme = package.theme(Appearance::Light, None).expect("解析主题");
        assert_eq!(
            theme.tokens.signal,
            crate::color::Rgba8::parse("#335eea").expect("颜色")
        );
    }

    #[test]
    fn reports_missing_assets() {
        let temp = tempfile::tempdir().expect("临时目录");
        write_package(temp.path());
        fs::remove_file(temp.path().join("assets/nav.png")).expect("删贴图");
        let error = ThemePackage::load_dir(temp.path()).expect_err("缺资产必须报错");
        assert!(error.to_string().contains("nav.png"), "{error}");
    }

    #[test]
    fn refuses_assets_outside_the_package() {
        let temp = tempfile::tempdir().expect("临时目录");
        write_package(temp.path());
        fs::write(
            temp.path().join("theme.toml"),
            r#"
schema_version = 1
id = "test.escape"
name = "Escape"
version = "0.1.0"

[slots."dialog"]
kind = "slice9"
asset = "../outside.png"
borders = [1, 1, 1, 1]
"#,
        )
        .expect("写清单");
        fs::write(
            temp.path().parent().expect("父目录").join("outside.png"),
            b"png",
        )
        .expect("写越界文件");
        let error = ThemePackage::load_dir(temp.path()).expect_err("越界必须报错");
        assert!(error.to_string().contains("不合法"), "{error}");
    }
}
