//! 已激活主题的全局快照。
//!
//! UI 只读这一层：色板、圆角、动效、字体回退与表面槽位都从这里取。
//! 读取路径带线程本地缓存，按代次失效；切换主题只写一次全局状态并推进代次。
//! 内置 `Default` 是唯一编译进二进制的主题，其余主题包从用户数据目录加载。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use capstan_theme::{Geometry, Motion, Slot, ThemePackage, ThemeTokens, Typography};

use super::spec;
use super::{Appearance, Flavor};

/// 唯一内置主题 ID。
pub const BUILTIN_ID: &str = "builtin.default";
/// 主题包解压后总体积上限，与安装器一致。
const MAX_ASSET_BYTES: u64 = 32 * 1024 * 1024;

static ACTIVE: RwLock<Option<Arc<ActiveTheme>>> = RwLock::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static ASSETS: RwLock<BTreeMap<String, &'static [u8]>> = RwLock::new(BTreeMap::new());

thread_local! {
    static CACHE: RefCell<Option<(u64, Arc<ActiveTheme>)>> = const { RefCell::new(None) };
}

#[cfg(test)]
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 测试期间串行化全局主题状态。主题是进程级单例，并行测试会互相覆盖。
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 一次切换后的完整主题状态。克隆成本很低：令牌是 `Copy`，几何/动效是小结构体。
#[derive(Clone, Debug)]
pub struct ActiveTheme {
    pub id: String,
    pub name: String,
    pub variant: Option<String>,
    pub variant_label: Option<String>,
    pub appearance: Appearance,
    /// 兼容旧组件布局的视觉家族；由几何与槽位推导，不来自主题名。
    pub flavor: Flavor,
    pub tokens: ThemeTokens,
    pub geometry: Geometry,
    pub motion: Motion,
    pub typography: Typography,
    pub slots: BTreeMap<String, Slot>,
    /// 主题包根目录；内置主题为 `None`。
    pub root: Option<PathBuf>,
}

impl ActiveTheme {
    #[must_use]
    pub fn is_textured(&self) -> bool {
        self.slots.values().any(|slot| {
            matches!(
                slot,
                Slot::Slice3 { .. } | Slot::Slice9 { .. } | Slot::Image { .. } | Slot::Stack { .. }
            )
        })
    }
}

/// 当前主题快照。未初始化时返回内置浅色 `Default`。
#[must_use]
pub fn active() -> Arc<ActiveTheme> {
    let generation = GENERATION.load(Ordering::Acquire);
    let cached = CACHE.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|(cached, _)| *cached == generation)
            .map(|(_, theme)| Arc::clone(theme))
    });
    if let Some(theme) = cached {
        return theme;
    }
    let theme = match ACTIVE.read() {
        Ok(guard) => guard.clone(),
        Err(poison) => poison.into_inner().clone(),
    }
    .unwrap_or_else(|| Arc::new(builtin(Appearance::Light)));
    CACHE.with(|cell| *cell.borrow_mut() = Some((generation, Arc::clone(&theme))));
    theme
}

/// 当前代次。贴图烘焙缓存与字体缓存用它判断是否需要重建。
#[must_use]
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// 激活内置 `Default`。保留给启动兜底与「主题包缺失」回退。
pub fn set_builtin(appearance: Appearance) {
    store(Arc::new(builtin(appearance)));
    clear_assets();
}

/// 扫描用户数据目录的 `themes/`。
#[must_use]
pub fn themes_dir() -> Option<PathBuf> {
    capstan_store::persist::data_dir().map(|dir| dir.join("themes"))
}

/// 主题包搜索路径：用户数据目录，以及显式指定的开发期目录。
///
/// 正式主题包独立发布；主仓库不内置 `packages/themes` 约定。
/// 本地验收时设置 `CAPSTAN_THEME_DEV_ROOT` 指向临时主题根目录即可。
#[must_use]
pub fn theme_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = themes_dir() {
        roots.push(dir);
    }
    if cfg!(debug_assertions)
        && let Some(root) = std::env::var_os("CAPSTAN_THEME_DEV_ROOT")
    {
        roots.push(PathBuf::from(root));
    }
    roots
}

/// 从已安装目录加载主题包并激活。
///
/// 失败时回退 `builtin.default` 并返回原因；调用方负责提示用户。
pub fn activate(id: &str, variant: Option<&str>, appearance: Appearance) -> Result<(), String> {
    if id == BUILTIN_ID {
        set_builtin(appearance);
        return Ok(());
    }
    let Some(root) = locate_package(id) else {
        set_builtin(appearance);
        return Err(format!("主题 {id} 未安装"));
    };
    match activate_from_dir(&root, variant, appearance) {
        Ok(()) => Ok(()),
        Err(error) => {
            set_builtin(appearance);
            Err(error)
        }
    }
}

/// 判断主题包是否位于用户数据目录，只有这类安装副本允许在应用内卸载。
#[must_use]
pub fn is_managed(root: &Path) -> bool {
    let Some(themes) = themes_dir() else {
        return false;
    };
    let themes = themes.canonicalize().unwrap_or(themes);
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    root.starts_with(themes)
}

/// 卸载一个已安装主题包。返回是否卸载的是当前激活主题。
pub fn uninstall(id: &str) -> Result<bool, String> {
    if id == BUILTIN_ID {
        return Err("内置 Default 主题不能卸载".to_owned());
    }
    let root = locate_package(id).ok_or_else(|| format!("主题 {id} 未安装"))?;
    if !is_managed(&root) {
        return Err("开发期/外部目录的主题包不能在应用内卸载".to_owned());
    }
    fs::remove_dir_all(&root).map_err(|error| format!("删除 {} 失败：{error}", root.display()))?;
    let was_active = active().id == id;
    if was_active {
        set_builtin(active().appearance);
    }
    Ok(was_active)
}

/// 按包内清单的 ID 定位目录。
///
/// 不能直接拼 `themes/<id>`：开发期仓库目录叫 `shittim`，而包 ID 是
/// `official.shittim`；已安装目录又确实叫 ID。两种布局都要兼容。
fn locate_package(id: &str) -> Option<PathBuf> {
    for root in theme_roots() {
        let direct = root.join(id);
        if direct.join("theme.toml").is_file() {
            return Some(direct);
        }
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect();
        dirs.sort();
        for dir in dirs {
            let manifest = dir.join("theme.toml");
            if !manifest.is_file() {
                continue;
            }
            let Ok(source) = fs::read_to_string(&manifest) else {
                continue;
            };
            let Ok(parsed) = capstan_theme::ThemeManifest::parse(&source) else {
                continue;
            };
            if parsed.id.as_str() == id {
                return Some(dir);
            }
        }
    }
    None
}

/// 直接从一个目录激活主题包。测试与开发期热重载都走这里。
pub fn activate_from_dir(
    root: &Path,
    variant: Option<&str>,
    appearance: Appearance,
) -> Result<(), String> {
    let package = ThemePackage::load_dir(root).map_err(|error| error.to_string())?;
    let theme = package
        .theme(theme_appearance(appearance), variant)
        .map_err(|error| error.to_string())?;
    let flavor = if theme.geometry.corner_cut.enabled {
        Flavor::Industrial
    } else if theme.slots.values().any(|slot| {
        matches!(
            slot,
            Slot::Slice3 { .. } | Slot::Slice9 { .. } | Slot::Image { .. } | Slot::Stack { .. }
        )
    }) {
        Flavor::Textured
    } else {
        Flavor::Plain
    };
    let variant_label = theme.variant_id.as_deref().and_then(|variant_id| {
        package
            .manifest
            .variants
            .iter()
            .find(|variant| variant.id == variant_id)
            .map(|variant| variant.label.pick("zh").to_owned())
    });
    let active = ActiveTheme {
        id: theme.id.as_str().to_owned(),
        name: theme.name,
        variant: theme.variant_id,
        variant_label,
        appearance,
        flavor,
        tokens: theme.tokens,
        geometry: theme.geometry,
        motion: theme.motion,
        typography: theme.typography,
        slots: theme.slots,
        root: Some(package.root().to_path_buf()),
    };
    install_assets(package.root());
    store(Arc::new(active));
    Ok(())
}

fn builtin(appearance: Appearance) -> ActiveTheme {
    ActiveTheme {
        id: BUILTIN_ID.to_owned(),
        name: "Default".to_owned(),
        variant: None,
        variant_label: None,
        appearance,
        flavor: Flavor::Plain,
        tokens: spec::tokens(appearance),
        geometry: spec::geometry(),
        motion: spec::motion(),
        typography: spec::typography(),
        slots: BTreeMap::new(),
        root: None,
    }
}

fn store(theme: Arc<ActiveTheme>) {
    match ACTIVE.write() {
        Ok(mut guard) => *guard = Some(theme),
        Err(poison) => *poison.into_inner() = Some(theme),
    }
    GENERATION.fetch_add(1, Ordering::Release);
}

fn theme_appearance(mode: Appearance) -> capstan_theme::Appearance {
    if mode.is_dark() {
        capstan_theme::Appearance::Dark
    } else {
        capstan_theme::Appearance::Light
    }
}

/// 读取主题包 `assets/` 下的全部文件。字节只加载一次，进程内按路径复用。
fn install_assets(root: &Path) {
    let assets_root = root.join("assets");
    let mut loaded = BTreeMap::new();
    let mut total = 0u64;
    collect_assets(&assets_root, &assets_root, &mut loaded, &mut total);
    match ASSETS.write() {
        Ok(mut guard) => *guard = loaded,
        Err(poison) => *poison.into_inner() = loaded,
    }
    GENERATION.fetch_add(1, Ordering::Release);
}

fn collect_assets(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, &'static [u8]>,
    total: &mut u64,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_assets(root, &path, out, total);
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        *total = total.saturating_add(bytes.len() as u64);
        if *total > MAX_ASSET_BYTES {
            log::warn!("主题包资产超过 {MAX_ASSET_BYTES} 字节，后续资产不再加载");
            return;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let key = format!("assets/{}", relative.to_string_lossy().replace('\\', "/"));
        out.insert(key, Box::leak(bytes.into_boxed_slice()));
    }
}

fn clear_assets() {
    match ASSETS.write() {
        Ok(mut guard) => guard.clear(),
        Err(poison) => poison.into_inner().clear(),
    }
}

/// 按包内相对路径取资产字节。`shittim_assets` 的绘制原语用它替代 `include_bytes!`。
#[must_use]
pub fn asset_bytes(relative: &str) -> Option<&'static [u8]> {
    let key = relative.replace('\\', "/");
    let lookup = |map: &BTreeMap<String, &'static [u8]>| {
        map.get(&key)
            .or_else(|| map.get(key.trim_start_matches("assets/")))
            .copied()
    };
    match ASSETS.read() {
        Ok(guard) => lookup(&guard),
        Err(poison) => lookup(&poison.into_inner()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{activate_from_dir, active};
    use crate::theme::{Appearance, Flavor};

    fn write_theme(root: &std::path::Path, body: &str) {
        fs::create_dir_all(root.join("assets")).expect("建目录");
        fs::write(root.join("theme.toml"), body).expect("写清单");
    }

    #[test]
    fn activates_an_industrial_package_from_its_geometry() {
        let _guard = super::test_lock();
        let temp = tempfile::tempdir().expect("临时目录");
        write_theme(
            temp.path(),
            r#"
schema_version = 1
id = "test.industrial"
name = "Test Industrial"
version = "1.0.0"

[geometry.corner_cut]
enabled = true
size = 8.0
"#,
        );
        activate_from_dir(temp.path(), None, Appearance::Dark).expect("应能激活");
        let theme = active();
        assert_eq!(theme.id, "test.industrial");
        assert_eq!(theme.flavor, Flavor::Industrial);
        assert!(theme.geometry.corner_cut.enabled);
        assert!(!theme.is_textured());
    }

    #[test]
    fn activates_a_textured_package_and_reads_its_variant() {
        let _guard = super::test_lock();
        let temp = tempfile::tempdir().expect("临时目录");
        write_theme(
            temp.path(),
            r#"
schema_version = 1
id = "test.textured"
name = "Test Textured"
version = "1.0.0"

[slots."nav.tab"]
kind = "slice3"
asset = "assets/tab.png"
borders = [1, 0, 1, 0]

[[variants]]
id = "alpha"
label = "Alpha"
"#,
        );
        fs::write(temp.path().join("assets/tab.png"), b"png").expect("写贴图");
        activate_from_dir(temp.path(), Some("alpha"), Appearance::Light).expect("应能激活");
        let theme = active();
        assert_eq!(theme.flavor, Flavor::Textured);
        assert_eq!(theme.variant.as_deref(), Some("alpha"));
        assert_eq!(theme.variant_label.as_deref(), Some("Alpha"));
        assert!(theme.is_textured());
        assert!(super::asset_bytes("assets/tab.png").is_some());
    }

    #[test]
    fn falls_back_to_builtin_default() {
        let _guard = super::test_lock();
        super::activate("missing.theme", None, Appearance::Light).expect_err("缺包应报错");
        assert_eq!(active().id, super::BUILTIN_ID);
        assert_eq!(active().flavor, Flavor::Plain);
    }

    #[test]
    fn loads_development_packages_from_an_explicit_root() {
        let Some(root) = std::env::var_os("CAPSTAN_THEME_TEST_ROOT") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        let entries = std::fs::read_dir(&root).expect("开发主题根目录应可读");
        let mut loaded = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.join("theme.toml").is_file() {
                continue;
            }
            let package = capstan_theme::ThemePackage::load_dir(&path)
                .unwrap_or_else(|error| panic!("{} 加载失败：{error}", path.display()));
            for mode in [Appearance::Light, Appearance::Dark] {
                let pkg_mode = if mode.is_dark() {
                    capstan_theme::Appearance::Dark
                } else {
                    capstan_theme::Appearance::Light
                };
                package.theme(pkg_mode, None).expect("默认变体应可解析");
                for variant in &package.manifest.variants {
                    package
                        .theme(pkg_mode, Some(&variant.id))
                        .expect("包内变体应可解析");
                }
            }
            loaded += 1;
        }
        assert!(loaded > 0, "CAPSTAN_THEME_TEST_ROOT 下没有主题包");
    }
}
