//! 已激活主题的全局快照。UI 只读这一层，色板、圆角、动效、字体回退与表面槽位都从
//! 这里取。读取路径带线程本地缓存，按代次失效；切换主题只写一次全局状态并推进代次。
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
/// 单次激活最多加载的资产文件数。
const MAX_ASSET_FILES: usize = 256;
/// 资产目录最大递归层级。
const MAX_ASSET_DEPTH: usize = 4;

static ACTIVE: RwLock<Option<Arc<ActiveTheme>>> = RwLock::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static ASSETS: RwLock<BTreeMap<String, Arc<[u8]>>> = RwLock::new(BTreeMap::new());
/// 当前资产表对应的包指纹。根目录、清单大小与修改时间或 assets 目录变化时才重载。
type AssetStamp = (PathBuf, u64, u128, u128);
static ASSET_STAMP: RwLock<Option<AssetStamp>> = RwLock::new(None);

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

/// 一次切换后的完整主题状态。克隆成本很低，令牌是 `Copy`，几何、动效是小结构体。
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

/// 主题包搜索路径，包括用户数据目录与显式指定的开发期目录。正式主题包独立发布，
/// 主仓库不内置 `packages/themes` 约定；本地验收时把 `CAPSTAN_THEME_DEV_ROOT`
/// 指向临时主题根目录即可。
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
    let package = match ThemePackage::load_dir(&root) {
        Ok(package) => package,
        Err(error) => {
            set_builtin(appearance);
            return Err(error.to_string());
        }
    };
    // 存档里的变体可能已被主题更新删除；这时回退到包内第一个变体，
    // 而不是让整套主题降级成 Default。
    let variant = match variant {
        Some(current)
            if package
                .manifest
                .variants
                .iter()
                .any(|variant| variant.id == current) =>
        {
            Some(current.to_owned())
        }
        Some(_) => package.manifest.variants.first().map(|v| v.id.clone()),
        None => None,
    };
    match activate_package(package, variant.as_deref(), appearance) {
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

/// 按包内清单的 ID 定位目录。不能直接拼 `themes/<id>`，因为开发期仓库目录叫
/// `shittim`，包 ID 却是 `official.shittim`；已安装目录又确实叫 ID，两种布局都须兼容。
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
    activate_package(package, variant, appearance)
}

/// 从已加载的包激活。变体失效与明暗不支持都在这里收口，保证落进 `ActiveTheme`
/// 的模式就是 UI 实际使用的模式。
#[allow(clippy::needless_pass_by_value)] // 保持与运行时装配层一致的拥有式调用，不在此处改 API。
fn activate_package(
    package: ThemePackage,
    variant: Option<&str>,
    appearance: Appearance,
) -> Result<(), String> {
    let requested = theme_appearance(appearance);
    let pkg_appearance = if package.manifest.supports_appearance(requested) {
        requested
    } else if requested == capstan_theme::Appearance::Dark {
        capstan_theme::Appearance::Light
    } else {
        capstan_theme::Appearance::Dark
    };
    let theme = package
        .theme(pkg_appearance, variant)
        .map_err(|error| error.to_string())?;
    if theme.tokens.is_pure_black_surface() {
        log::warn!("主题 {} 使用纯黑表面，OLED 上可能与柔和阴影脱节", theme.id);
    }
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
        appearance: if pkg_appearance == capstan_theme::Appearance::Dark {
            Appearance::Dark
        } else {
            Appearance::Light
        },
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
        tokens: builtin_tokens(appearance),
        geometry: spec::geometry(),
        motion: spec::motion(),
        typography: spec::typography(),
        slots: BTreeMap::new(),
        root: None,
    }
}

pub(crate) fn builtin_tokens(mode: Appearance) -> ThemeTokens {
    spec::tokens(mode)
}

pub(crate) fn builtin_geometry() -> Geometry {
    spec::geometry()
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

/// 主题包资产指纹，包含根目录、清单大小与修改时间、assets 目录修改时间。
fn asset_stamp(root: &Path) -> AssetStamp {
    let manifest = root.join("theme.toml");
    let manifest_len = fs::metadata(&manifest).map_or(0, |metadata| metadata.len());
    let modified_nanos = |path: &Path| {
        fs::metadata(path)
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_nanos())
    };
    (
        root.to_path_buf(),
        manifest_len,
        modified_nanos(&manifest),
        modified_nanos(&root.join("assets")),
    )
}

/// 读取主题包 `assets/` 下的全部文件。字节只加载一次，进程内按路径复用。
fn install_assets(root: &Path) {
    let stamp = asset_stamp(root);
    let unchanged = match ASSET_STAMP.read() {
        Ok(guard) => guard.as_ref() == Some(&stamp),
        Err(poison) => poison.into_inner().as_ref() == Some(&stamp),
    };
    // 切变体或明暗会重复调用激活，但资产与这两者无关；包没变化就直接复用，
    // 避免每次重新读盘并让所有贴图缓存失效重建。
    if unchanged {
        return;
    }

    let assets_root = root.join("assets");
    let mut loaded = BTreeMap::new();
    let mut total = 0u64;
    collect_assets(&assets_root, &assets_root, &mut loaded, &mut total);
    match ASSETS.write() {
        Ok(mut guard) => *guard = loaded,
        Err(poison) => *poison.into_inner() = loaded,
    }
    match ASSET_STAMP.write() {
        Ok(mut guard) => *guard = Some(stamp),
        Err(poison) => *poison.into_inner() = Some(stamp),
    }
    GENERATION.fetch_add(1, Ordering::Release);
}

fn collect_assets(root: &Path, dir: &Path, out: &mut BTreeMap<String, Arc<[u8]>>, total: &mut u64) {
    collect_assets_at(root, dir, out, total, 0);
}

fn collect_assets_at(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, Arc<[u8]>>,
    total: &mut u64,
    depth: usize,
) {
    if depth > MAX_ASSET_DEPTH {
        log::warn!("主题包资产目录层级超过 {MAX_ASSET_DEPTH}，更深的内容不再加载");
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_ASSET_FILES {
            log::warn!("主题包资产文件数超过 {MAX_ASSET_FILES}，其余内容不再加载");
            return;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_assets_at(root, &path, out, total, depth + 1);
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        // 先看大小再读文件，避免未引用的大文件先把内存吃满。
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let size = metadata.len();
        if total.saturating_add(size) > MAX_ASSET_BYTES {
            log::warn!(
                "主题包资产超过 {MAX_ASSET_BYTES} 字节，跳过 {}",
                path.display()
            );
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        *total = total.saturating_add(bytes.len() as u64);
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let key = format!("assets/{}", relative.to_string_lossy().replace('\\', "/"));
        out.insert(key, Arc::from(bytes));
    }
}

fn clear_assets() {
    match ASSETS.write() {
        Ok(mut guard) => guard.clear(),
        Err(poison) => poison.into_inner().clear(),
    }
    match ASSET_STAMP.write() {
        Ok(mut guard) => *guard = None,
        Err(poison) => *poison.into_inner() = None,
    }
}

/// 按包内相对路径取资产字节。`shittim_assets` 的绘制原语用它替代 `include_bytes!`。
#[must_use]
pub fn asset_bytes(relative: &str) -> Option<Arc<[u8]>> {
    let key = relative.replace('\\', "/");
    let lookup = |map: &BTreeMap<String, Arc<[u8]>>| {
        map.get(&key)
            .or_else(|| map.get(key.trim_start_matches("assets/")))
            .cloned()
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
    fn plain_packages_keep_their_own_selection_colors() {
        use crate::common::button::ButtonKind;
        use crate::theme;

        let _guard = super::test_lock();
        let previous = theme::mode();
        let temp = tempfile::tempdir().expect("临时目录");
        write_theme(
            temp.path(),
            r##"
schema_version = 1
id = "test.plain"
name = "Plain"
version = "1.0.0"

[palettes.light]
active_row_bg = "#ffeedd"
"##,
        );
        activate_from_dir(temp.path(), None, Appearance::Light).expect("激活普通外部主题");
        assert!(theme::is_plain());
        assert!(!theme::is_builtin_default());
        assert_eq!(theme::playing_row_bg(), theme::active_row_bg());
        assert_eq!(theme::progress_fill(), theme::accent());
        assert!(!theme::aligned_track_table());
        assert_eq!(ButtonKind::Primary.colors().0, theme::active_row_bg());
        assert_eq!(theme::track_row_radius(), theme::radius_md());
        super::set_builtin(previous);
    }

    #[test]
    fn industrial_progress_and_playing_row_remain_distinct_in_both_modes() {
        use crate::theme;

        let _guard = super::test_lock();
        let previous = theme::mode();
        let temp = tempfile::tempdir().expect("临时目录");
        write_theme(
            temp.path(),
            r##"
schema_version = 1
id = "test.industrial"
name = "Industrial"
version = "1.0.0"

[geometry.corner_cut]
enabled = true
size = 8.0

[palettes.light]
signal = "#fffa00"
trace = "#161616"
rule_soft = "#e4e4e0"
active_row_bg = "#00000000"

[palettes.dark]
signal = "#fffa00"
trace = "#fffa00"
rule_soft = "#2a2a2a"
active_row_bg = "#00000000"
"##,
        );
        for mode in [Appearance::Light, Appearance::Dark] {
            activate_from_dir(temp.path(), None, mode).expect("激活工业主题");
            let t = active().tokens;
            assert!(theme::aligned_track_table());
            assert_eq!(theme::progress_fill(), theme::trace());
            assert_eq!(theme::playing_row_fg(), theme::text());
            assert_eq!(
                crate::common::button::chip_colors(true),
                (theme::accent(), theme::text_on_accent())
            );
            assert!(t.trace.contrast_ratio(t.rule_soft) >= 3.0);
            let row = theme::playing_row_bg();
            assert_eq!(row.a, 1.0);
            assert_ne!(row, theme::panel());
            assert_ne!(row, theme::accent());
            assert_ne!(row, theme::cursor());
        }
        super::set_builtin(previous);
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
    fn textured_playback_colors_follow_the_plate_and_appearance() {
        use crate::common::shittim_assets::primary_button;
        use crate::theme;

        let _guard = super::test_lock();
        let previous = theme::mode();
        let temp = tempfile::tempdir().expect("临时目录");
        let body = r##"
schema_version = 1
id = "test.plate"
name = "Plate"
version = "1.0.0"

[palettes.light]
signal = "#0076dc"
on_signal = "#ffffff"
accent_hover = "#005bb2"
active_row_bg = "#dbecfa"
active_row_fg = "#0076dc"
rule_soft = "#e6f2fc"
chip = "#e8f4fe"
cyan = "#38b6ff"

[palettes.dark]
signal = "#f28bb2"
on_signal = "#18131b"
cyan = "#ffadca"

[slots."button.primary"]
kind = "slice3"
asset = "assets/btn_primary_yellow.png"
borders = [1, 0, 1, 0]
bake = "crystal_tint_accent"
"##;
        write_theme(temp.path(), body);
        fs::write(temp.path().join("assets/btn_primary_yellow.png"), b"png").expect("写贴图");
        for mode in [Appearance::Light, Appearance::Dark] {
            activate_from_dir(temp.path(), None, mode).expect("激活贴图主题");
            assert!(theme::aligned_track_table());
            assert_eq!(primary_button().unwrap().1, theme::text_on_accent());
            assert_eq!(theme::active_row_fg(), theme::playing_row_fg());
            assert_eq!(
                crate::common::button::chip_colors(true),
                (theme::accent(), theme::text_on_accent())
            );
            if mode.is_dark() {
                assert_eq!(theme::progress_tip(), theme::cyan());
            } else {
                assert_eq!(theme::playing_row_fg(), theme::accent_hover());
                let t = active().tokens;
                let tip = t.signal.mix(t.cyan, 0.25);
                assert_eq!(theme::progress_tip(), theme::rgba8(tip));
                assert!(tip.contrast_ratio(t.rule_soft) >= 3.0);
                assert!(tip.contrast_ratio(t.chip) >= 3.0);
            }
        }
        write_theme(temp.path(), &body.replace("crystal_tint_accent", "none"));
        activate_from_dir(temp.path(), None, Appearance::Light).expect("激活原色贴图");
        assert_eq!(primary_button().unwrap().1, theme::on_cyan_btn());
        super::set_builtin(previous);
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
