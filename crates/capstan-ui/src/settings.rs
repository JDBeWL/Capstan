//! 可持久化的界面偏好，落盘在用户数据目录的 `settings.json`。
//! 读不到退回默认值，写不进只记日志。不弹窗、不阻塞启动。

use std::collections::BTreeMap;

use capstan_analysis::AutoMixPrefs;
use capstan_core::SortKey;
use capstan_lyrics::LyricProvider;
use serde::{Deserialize, Serialize};

use crate::components::sidebar::Listing;
use crate::entities::RepeatState;
use crate::persist;
use crate::shell::{Density, MusicSource, NavSection, PanelTab, SidebarState};
use crate::theme::{Appearance, Flavor};

const FILE: &str = "settings.json";

/// 窗口尺寸的下限，与开窗时传的 `window_min_size` 同源。
pub const MIN_WINDOW_W: f32 = 560.0;
pub const MIN_WINDOW_H: f32 = 400.0;
/// 首次启动的窗口尺寸。
pub const DEFAULT_WINDOW_W: f32 = 1280.0;
pub const DEFAULT_WINDOW_H: f32 = 720.0;
/// 存档里的窗口至少要在某块屏幕上露出这么宽、这么高的一条，否则当作位置已失效。
const KEEP_VISIBLE: f32 = 120.0;

/// 上次退出时的窗口位置与尺寸，逻辑像素。原点是窗口左上角。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowRect {
    /// 与某块屏幕的可见区域（已扣掉任务栏）交叠得够多时返回自身，否则返回 `None`。
    /// 显示器被拔掉、分辨率变小都会让存档落到屏幕外，此时调用方应当退回居中开窗。
    /// `areas` 是每块屏幕的 (x, y, width, height)。
    pub fn fit(self, areas: &[(f32, f32, f32, f32)]) -> Option<Self> {
        let width = self.width.max(MIN_WINDOW_W);
        let height = self.height.max(MIN_WINDOW_H);
        let reachable = areas.iter().any(|(ax, ay, aw, ah)| {
            let overlap_w = (self.x + width).min(ax + aw) - self.x.max(*ax);
            let overlap_h = (self.y + height).min(ay + ah) - self.y.max(*ay);
            overlap_w >= KEEP_VISIBLE && overlap_h >= KEEP_VISIBLE
        });
        reachable.then_some(Self {
            x: self.x,
            y: self.y,
            width,
            height,
        })
    }
}

/// 统一缓存预算（涵盖封面位图内存 LRU、封面磁盘缩略图与远程流媒体磁盘缓存）。
/// 取值 1..=16 GB，默认 1 GB，避免封面与流媒体缓存频繁淘汰重刷。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CacheBudget(u32);

impl Default for CacheBudget {
    fn default() -> Self {
        Self(Self::DEFAULT_GB)
    }
}

impl CacheBudget {
    pub const MIN_GB: u32 = 1;
    pub const MAX_GB: u32 = 16;
    pub const DEFAULT_GB: u32 = 1;

    #[must_use]
    pub const fn from_gb(gb: u32) -> Self {
        if gb < Self::MIN_GB {
            Self(Self::MIN_GB)
        } else if gb > Self::MAX_GB {
            Self(Self::MAX_GB)
        } else {
            Self(gb)
        }
    }

    #[must_use]
    pub const fn gb(self) -> u32 {
        self.0
    }

    #[must_use]
    pub fn label(self) -> String {
        format!("{} GB", self.0)
    }

    #[must_use]
    pub const fn total_bytes(self) -> u64 {
        (self.0 as u64) * 1024 * 1024 * 1024
    }

    /// 封面内存 LRU 预算（避免网络曲目 + 本地曲库同屏时反复淘汰闪烁，同时给内存设上限）。
    #[must_use]
    pub const fn cover_memory_bytes(self) -> usize {
        match self.0 {
            0..=1 => 256 * 1024 * 1024,
            2 => 384 * 1024 * 1024,
            _ => 512 * 1024 * 1024,
        }
    }

    /// 封面磁盘二级缓存预算（占总缓存预算 25%）。
    #[must_use]
    pub const fn cover_disk_bytes(self) -> u64 {
        self.total_bytes() / 4
    }

    /// 流媒体音频磁盘缓存预算（占总缓存预算 75%）。
    #[must_use]
    pub const fn stream_disk_bytes(self) -> u64 {
        self.total_bytes() - self.cover_disk_bytes()
    }
}

impl Serialize for CacheBudget {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u32(self.0)
    }
}

impl<'de> Deserialize<'de> for CacheBudget {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Gb(u32),
            Legacy(String),
        }

        match Repr::deserialize(deserializer)? {
            Repr::Gb(gb) => Ok(Self::from_gb(gb)),
            Repr::Legacy(name) => match name.as_str() {
                "Mb512" | "Gb1" => Ok(Self::from_gb(1)),
                "Gb2" => Ok(Self::from_gb(2)),
                "Gb4" => Ok(Self::from_gb(4)),
                other => Err(serde::de::Error::unknown_variant(
                    other,
                    &["Mb512", "Gb1", "Gb2", "Gb4"],
                )),
            },
        }
    }
}

/// 歌词正文字号档位。整列共用一个基准，不再随窗口宽度自动降档：
/// 窄窗口里放不下的长句折行，而不是把整屏的字一起缩小。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LyricSize {
    Small,
    #[default]
    Normal,
    Large,
    Huge,
}

impl LyricSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Normal, Self::Large, Self::Huge];

    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "小",
            Self::Normal => "标准",
            Self::Large => "大",
            Self::Huge => "特大",
        }
    }

    /// 当前句的基准字号。邻行和译文分别按原文字号缩放。
    /// `Large` 与主题的 `FONT_HERO` 同高，`Huge` 再上一档，再往上就不像歌词、更像海报了。
    pub fn base(self) -> f32 {
        match self {
            Self::Small => 26.0,
            Self::Normal => 30.0,
            Self::Large => 34.0,
            Self::Huge => 38.0,
        }
    }
}

/// 曲库列表的列宽（逻辑像素）。
/// 编号与「空白」固定；标题和专辑分摊剩余宽度，窗口伸缩时按最后的比例一起变。
/// 拖某一列的分隔线只改那一列与空白，专辑占比随后重新取样。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackColumns {
    pub index: f32,
    /// 时长列右侧、窗口右缘之前的空白。拖窄某列时它会变宽，拖宽时先占用它。
    pub gap: f32,
    /// 专辑列宽；窗口伸缩时按当前占比跟着标题一起变。
    pub album: f32,
}

impl Default for TrackColumns {
    fn default() -> Self {
        Self {
            index: crate::theme::ROW_INDEX_W,
            // 默认不留空白，标题占满可用宽度。
            gap: 0.0,
            album: crate::theme::COLUMN_ALBUM_W,
        }
    }
}

impl TrackColumns {
    /// 拖过头或存档被改坏时把宽度收回可用区间。索引列再窄会切掉三位数，
    /// 专辑列允许拖到很窄，空白不能为负。
    pub fn clamped(self) -> Self {
        Self {
            index: self.index.clamp(36.0, 88.0),
            gap: self.gap.clamp(0.0, 4000.0),
            album: self.album.clamp(64.0, 480.0),
        }
    }
}

/// 插件导航页的轻量化启动缓存条目，仅用于首帧直落上次插件页，不含任何凭据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedPluginPage {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

/// 音源插件的轻量化启动缓存（页面列表与上次状态摘要），启动首帧据此播种侧栏与主区，
/// 消除「先画本地页、再动画跳回插件页」的闪切，后台探测完成后以实时结果静默替换。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CachedPluginSource {
    pub pages: Vec<CachedPluginPage>,
    pub connected: bool,
    pub supports_auth: bool,
    pub status_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

/// 可持久化的界面偏好。进度、光标、滚动位置这类一过性状态不在这里。
/// 音量、播放模式与窗口几何是例外。它们描述「用户上次期望的状态」，而不是「这一次的位置」。
// `#[serde(default)]`。缺字段用默认值补齐，否则新增设置项会让老配置文件整体失效。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 浅色与深色。旧存档没有这个字段时按默认的浅色补齐。
    pub appearance: Appearance,
    /// 是否跟随系统明暗变化。
    pub follow_system: bool,
    /// 当前主题包 ID。`builtin.default` 是唯一内置主题。
    pub theme_id: String,
    /// 主题包的子配色变体（例如蔚蓝档案的学院）。
    pub theme_variant: Option<String>,
    /// 旧版视觉风格，仅用于迁移旧存档；不再写入新存档，避免每次启动重复迁移。
    #[serde(alias = "ui_style", skip_serializing)]
    pub flavor: Flavor,
    /// 旧版学院配色，仅用于迁移；新存档写入 `theme_variant`。
    #[serde(default, alias = "shittim_school", skip_serializing)]
    pub legacy_shittim_school: Option<String>,
    pub density: Density,
    pub default_view: NavSection,
    /// 上次使用的音乐来源，启动加载音源插件后若仍可用则自动恢复。
    pub active_source: MusicSource,
    /// 每个插件来源上次停留的子页 ID（例如 `"community.netease" -> "library"`）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_last_pages: BTreeMap<String, String>,
    /// 插件音源的轻量化启动缓存，供首帧直接渲染插件来源与上次子页。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_source_cache: BTreeMap<String, CachedPluginSource>,
    pub recursive_import: bool,
    /// 启动时右面板停在哪一页，`None` 表示收起。窄一档一律收起，断点优先于偏好。
    pub default_panel: Option<PanelTab>,
    /// 启动时侧栏的形态，`None` 表示跟随窗口宽度。拖窗口仍会自动调整。
    pub default_sidebar: Option<SidebarState>,
    /// 歌词正文的字号档位。改动立即作用于正在显示的歌词页。
    pub lyric_size: LyricSize,
    /// 本地缺失时是否自动从已选来源查找严格匹配的歌词。
    pub lyrics_auto_fetch: bool,
    /// 自动或手动搜索的来源，顺序也是自动查找的优先级。
    pub lyrics_providers: Vec<LyricProvider>,
    /// 下载的歌词是否保存为音频旁的侧文件。
    pub lyrics_save_to_disk: bool,
    /// 是否显示可用时的罗马音。
    pub lyrics_show_romaji: bool,
    /// 记住上次播放的位置，下次启动装回同一首的同一秒（落盘见 [`crate::resume`]）。
    pub resume_position: bool,
    /// 统一缓存上限（封面内存与磁盘缓存 + 远程流媒体缓存），默认 1 GB。
    pub cache_budget: CacheBudget,
    /// 缓存根目录。`None` 表示跟随数据目录；改动时旧位置上的封面与流媒体缓存整体迁移过去。
    pub cache_dir: Option<std::path::PathBuf>,
    /// 网络请求是否跟随系统代理。默认开启；关闭后所有客户端显式直连。
    /// 仅在客户端构建时读取，切换后需重启生效。
    pub follow_system_proxy: bool,
    /// 用户要的音量，取值 0..=1。静音时这里存的仍是静音前的值，见 [`Settings::muted`]。
    pub volume: f32,
    /// 退出时是否处于静音。
    pub muted: bool,
    /// 输出设备的稳定标识（见 `capstan_audio::AudioDeviceInfo::id`）；`None` 表示跟随系统默认。
    /// 标识是机器绑定的，换机器或重装驱动后可能失效，那时静默回退默认设备。
    pub preferred_device: Option<String>,
    /// 换设备时交叉淡化新旧输出流，掩盖链路重建造成的短暂静音。
    /// 默认关。两路短暂并存时可能产生相位抵消，此时直接切换更合适。
    pub smooth_device_switch: bool,
    /// 用 WASAPI 独占输出。默认关。独占会占住设备，其它程序一起听不到声音。
    pub exclusive_output: bool,
    #[serde(default)]
    pub dop_device: Option<String>,
    /// 自动混音偏好，默认关闭，保持原有无缝直连口径。
    pub auto_mix: AutoMixPrefs,
    /// 曲库列表 NO. 与专辑两列的宽度及列尾空白。标题列占用剩余宽度，不单独存。
    pub track_columns: TrackColumns,
    /// 「你的音乐库」卡片上次手动点选的粒度（歌单、艺术家与专辑）。`None` 表示跟随主区区段。
    pub library_listing: Option<Listing>,
    /// 随机播放轴。与 `smart_mix` 互斥，和 `repeat` 合起来才是用户看到的播放模式。
    pub shuffle: bool,
    /// 智能混排轴。开启后按 BPM、调性与能量主动编排播放队列，与 `shuffle` 互斥。
    pub smart_mix: bool,
    /// 循环轴，关、列表循环与单曲循环。
    pub repeat: RepeatState,
    /// 曲库列表的排序键。曲目顺序本身随 `library.json` 落盘，这里记住的是用户选的是哪一档。
    pub sort_key: SortKey,
    /// 自动换曲时列表是否把当前曲滚进视野（曲库工具条的「跟随播放」）。
    pub follow_playback: bool,
    /// 上次退出时的窗口位置与尺寸。`None` 表示首次启动，按默认尺寸居中。
    pub window: Option<WindowRect>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            appearance: Appearance::Light,
            follow_system: false,
            theme_id: crate::theme::runtime::BUILTIN_ID.to_owned(),
            theme_variant: None,
            flavor: Flavor::Plain,
            legacy_shittim_school: None,
            density: Density::Comfortable,
            default_view: NavSection::Home,
            active_source: MusicSource::Local,
            plugin_last_pages: BTreeMap::new(),
            plugin_source_cache: BTreeMap::new(),
            recursive_import: true,
            default_panel: None,
            default_sidebar: None,
            lyric_size: LyricSize::Normal,
            lyrics_auto_fetch: false,
            lyrics_providers: LyricProvider::all().to_vec(),
            lyrics_save_to_disk: true,
            lyrics_show_romaji: false,
            resume_position: true,
            cache_budget: CacheBudget::default(),
            cache_dir: None,
            follow_system_proxy: true,
            volume: 1.0,
            muted: false,
            preferred_device: None,
            smooth_device_switch: false,
            exclusive_output: false,
            dop_device: None,
            auto_mix: AutoMixPrefs::default(),
            track_columns: TrackColumns::default(),
            library_listing: None,
            shuffle: false,
            smart_mix: false,
            repeat: RepeatState::Off,
            sort_key: SortKey::ImportOrder,
            follow_playback: false,
            window: None,
        }
    }
}

impl Settings {
    /// 读不到（首次启动、文件损坏、目录不可读）或字段缺失时退回默认值。
    pub fn load() -> Self {
        let mut settings: Self = persist::load_or_default(FILE);
        settings.default_view = settings.default_view.as_default_view();
        settings.normalize_lyrics();
        settings.migrate_theme();
        settings
    }

    /// 结合系统明暗解析当前实际生效的明暗档。
    #[must_use]
    pub const fn effective_appearance(&self, system: Appearance) -> Appearance {
        if self.follow_system {
            system
        } else {
            self.appearance
        }
    }

    /// 旧存档只有 `ui_style` / `shittim_school`。首次读取时映射成主题包 ID，
    /// 原字段保留一版用于回退，保存后不再写旧值。
    fn migrate_theme(&mut self) {
        if self.theme_id.is_empty() {
            self.theme_id = crate::theme::runtime::BUILTIN_ID.into();
        }
        if self.theme_id != crate::theme::runtime::BUILTIN_ID {
            return;
        }
        match self.flavor {
            Flavor::Plain => {}
            Flavor::Industrial => self.theme_id = "official.endfield".into(),
            Flavor::Textured => {
                self.theme_id = "official.shittim".into();
                if self.theme_variant.is_none() {
                    self.theme_variant = self
                        .legacy_shittim_school
                        .as_deref()
                        .and_then(Self::legacy_variant_slug)
                        .map(str::to_owned)
                        .or_else(|| Some("schale".to_owned()));
                }
            }
        }
    }

    /// 旧存档里的学院名映射到主题包变体 slug。
    fn legacy_variant_slug(raw: &str) -> Option<&'static str> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "schale" => Some("schale"),
            "abydos" => Some("abydos"),
            "gehenna" => Some("gehenna"),
            "millennium" => Some("millennium"),
            "trinity" => Some("trinity"),
            "hyakkiyako" => Some("hyakkiyako"),
            "shanhaijing" => Some("shanhaijing"),
            "redwinter" | "red-winter" => Some("red-winter"),
            "valkyrie" => Some("valkyrie"),
            "srt" => Some("srt"),
            "arius" => Some("arius"),
            _ => None,
        }
    }

    /// 设置变更与旧配置兼容共用同一套约束。来源去重保序，自动获取不能没有来源。
    pub(crate) fn normalize_lyrics(&mut self) {
        let mut seen = std::collections::HashSet::new();
        self.lyrics_providers
            .retain(|provider| seen.insert(*provider));
        if self.lyrics_auto_fetch && self.lyrics_providers.is_empty() {
            self.lyrics_auto_fetch = false;
        }
    }

    pub(crate) fn set_lyric_providers(&mut self, providers: Vec<LyricProvider>) {
        self.lyrics_providers = providers;
        self.normalize_lyrics();
    }

    pub(crate) fn rotate_lyric_provider(&mut self, provider: LyricProvider, up: bool) {
        let Some(index) = self
            .lyrics_providers
            .iter()
            .position(|item| *item == provider)
        else {
            return;
        };
        let target = if up {
            index.saturating_sub(1)
        } else {
            (index + 1).min(self.lyrics_providers.len() - 1)
        };
        self.lyrics_providers.swap(index, target);
    }

    pub fn save(&self) {
        persist::save_lossy(FILE, self.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::{LyricSize, Settings, TrackColumns, WindowRect};
    use crate::entities::RepeatState;
    use crate::shell::{Density, NavSection, PanelTab, SidebarState};
    use crate::theme::{Appearance, Flavor};
    use capstan_core::SortKey;
    use capstan_lyrics::LyricProvider;

    #[test]
    fn old_settings_gain_lyrics_defaults_without_losing_other_values() {
        let old = r#"{"volume":0.37,"lyric_size":"Large"}"#;
        let settings: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(settings.volume, 0.37);
        assert!(settings.plugin_last_pages.is_empty());
        assert!(settings.plugin_source_cache.is_empty());
        assert!(!settings.lyrics_auto_fetch);
        assert!(settings.lyrics_save_to_disk);
        assert!(!settings.lyrics_show_romaji);
        assert_eq!(
            settings.lyrics_providers,
            vec![
                LyricProvider::QqMusic,
                LyricProvider::Netease,
                LyricProvider::Kugou
            ]
        );
    }

    #[test]
    fn lyrics_provider_changes_deduplicate_preserve_order_and_guard_auto() {
        let mut settings = Settings {
            lyrics_auto_fetch: true,
            ..Settings::default()
        };
        settings.set_lyric_providers(vec![
            LyricProvider::Kugou,
            LyricProvider::QqMusic,
            LyricProvider::Kugou,
        ]);
        assert_eq!(
            settings.lyrics_providers,
            vec![LyricProvider::Kugou, LyricProvider::QqMusic]
        );
        settings.set_lyric_providers(Vec::new());
        assert!(!settings.lyrics_auto_fetch);
        assert!(settings.lyrics_providers.is_empty());
    }

    #[test]
    fn lyrics_source_rotation_is_bounded() {
        let mut settings = Settings::default();
        settings.set_lyric_providers(vec![LyricProvider::QqMusic, LyricProvider::Netease]);
        settings.rotate_lyric_provider(LyricProvider::QqMusic, true);
        assert_eq!(
            settings.lyrics_providers,
            vec![LyricProvider::QqMusic, LyricProvider::Netease]
        );
        settings.rotate_lyric_provider(LyricProvider::Netease, true);
        assert_eq!(
            settings.lyrics_providers,
            vec![LyricProvider::Netease, LyricProvider::QqMusic]
        );
        settings.rotate_lyric_provider(LyricProvider::Netease, true);
        assert_eq!(
            settings.lyrics_providers,
            vec![LyricProvider::Netease, LyricProvider::QqMusic]
        );
        settings.rotate_lyric_provider(LyricProvider::QqMusic, false);
        assert_eq!(
            settings.lyrics_providers,
            vec![LyricProvider::Netease, LyricProvider::QqMusic]
        );
    }

    #[test]
    fn loaded_lyrics_settings_reject_duplicates_and_invalid_auto() {
        let mut settings: Settings = serde_json::from_str(
            r#"{"lyrics_auto_fetch":true,"lyrics_providers":["kugou","kugou","qq_music"]}"#,
        )
        .unwrap();
        settings.normalize_lyrics();
        assert_eq!(
            settings.lyrics_providers,
            vec![LyricProvider::Kugou, LyricProvider::QqMusic]
        );
        let mut settings: Settings =
            serde_json::from_str(r#"{"lyrics_auto_fetch":true,"lyrics_providers":[]}"#).unwrap();
        settings.normalize_lyrics();
        assert!(!settings.lyrics_auto_fetch);
    }

    #[test]
    fn defaults_are_the_conservative_choice() {
        let settings = Settings::default();
        assert_eq!(settings.appearance, Appearance::Light, "默认浅色");
        assert_eq!(settings.flavor, Flavor::Plain, "默认风格");
        assert_eq!(settings.legacy_shittim_school, None, "新存档不写旧学院字段");
        assert_eq!(settings.density, Density::Comfortable);
        assert_eq!(settings.default_view, NavSection::Home);
        assert!(
            settings.recursive_import,
            "递归导入是默认，因为音乐目录几乎总是分层的"
        );
        assert_eq!(settings.default_panel, None);
        assert_eq!(settings.default_sidebar, None, "默认跟随窗口断点");
        assert_eq!(
            settings.lyric_size,
            LyricSize::Normal,
            "默认标准字号，与加这个字段之前的观感接近"
        );
        assert!(settings.resume_position, "接着上次播是大多数人想要的");
        assert_eq!(
            settings.volume, 1.0,
            "默认满音量，与加这个字段之前的行为一致"
        );
        assert!(!settings.muted);
        assert_eq!(settings.preferred_device, None, "默认跟随系统默认设备");
        assert!(
            !settings.smooth_device_switch,
            "默认硬切，与加这个字段之前的行为一致"
        );
        assert!(
            !settings.exclusive_output,
            "默认共享输出，因为独占会占住设备，不能默认打开"
        );
        assert!(
            !settings.auto_mix.enabled,
            "自动混音默认关闭，保持原有无缝直连行为"
        );
        assert_eq!(settings.track_columns, TrackColumns::default());
        assert_eq!(settings.track_columns.index, crate::theme::ROW_INDEX_W);
        assert_eq!(settings.track_columns.gap, 0.0, "默认不留空白，标题吃满");
        assert_eq!(settings.track_columns.album, crate::theme::COLUMN_ALBUM_W);
        assert_eq!(
            settings.library_listing, None,
            "默认跟随主区区段，与加这个字段之前的行为一致"
        );
        assert!(!settings.shuffle, "默认不随机");
        assert!(!settings.smart_mix, "默认不开启智能混排");
        assert_eq!(settings.repeat, RepeatState::Off, "默认不循环");
        assert_eq!(settings.sort_key, SortKey::ImportOrder, "默认按导入顺序");
        assert!(!settings.follow_playback, "默认不跟随播放滚动");
        assert_eq!(settings.window, None, "首次启动按默认尺寸居中");
        assert_eq!(settings.cache_dir, None, "默认缓存跟随数据目录");
    }

    #[test]
    fn column_widths_are_pulled_back_into_range() {
        let wild = TrackColumns {
            index: 2.0,
            gap: -10.0,
            album: 900.0,
        }
        .clamped();
        assert_eq!(wild.index, 36.0);
        assert_eq!(wild.gap, 0.0);
        assert_eq!(wild.album, 480.0);

        let tiny = TrackColumns {
            album: 10.0,
            ..TrackColumns::default()
        }
        .clamped();
        assert_eq!(tiny.album, 64.0, "专辑列要能拖到很窄");

        // 合法值原样保留，钳制不应修改用户手动调好的宽度。
        let fine = TrackColumns {
            index: 48.0,
            gap: 120.0,
            album: 300.0,
        };
        assert_eq!(fine.clamped(), fine);
    }

    #[test]
    fn legacy_ui_style_migrates_to_theme_packages() {
        let mut settings: Settings =
            serde_json::from_str(r#"{"ui_style":"Shittim","shittim_school":"Millennium"}"#)
                .unwrap();
        settings.migrate_theme();
        assert_eq!(settings.theme_id, "official.shittim");
        assert_eq!(settings.theme_variant.as_deref(), Some("millennium"));

        let mut settings: Settings = serde_json::from_str(r#"{"ui_style":"Endfield"}"#).unwrap();
        settings.migrate_theme();
        assert_eq!(settings.theme_id, "official.endfield");
        assert_eq!(settings.theme_variant, None);

        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        settings.migrate_theme();
        assert_eq!(settings.theme_id, crate::theme::runtime::BUILTIN_ID);
    }

    #[test]
    fn round_trips_through_json() {
        let settings = Settings {
            appearance: Appearance::Dark,
            follow_system: true,
            theme_id: "official.shittim".to_owned(),
            theme_variant: Some("millennium".to_owned()),
            flavor: Flavor::Plain,
            legacy_shittim_school: None,
            density: Density::Comfortable,
            default_view: NavSection::Albums,
            active_source: crate::shell::MusicSource::Plugin {
                plugin_id: "community.netease".to_owned(),
            },
            plugin_last_pages: std::collections::BTreeMap::from([(
                "community.netease".to_owned(),
                "library".to_owned(),
            )]),
            plugin_source_cache: std::collections::BTreeMap::new(),
            recursive_import: false,
            default_panel: Some(PanelTab::Queue),
            default_sidebar: Some(SidebarState::Icons),
            lyric_size: LyricSize::Large,
            lyrics_auto_fetch: true,
            lyrics_providers: vec![LyricProvider::Kugou, LyricProvider::QqMusic],
            lyrics_save_to_disk: false,
            lyrics_show_romaji: true,
            cache_budget: super::CacheBudget::from_gb(8),
            cache_dir: Some(std::path::PathBuf::from("/tmp/capstan-cache")),
            follow_system_proxy: false,
            resume_position: false,
            volume: 0.35,
            muted: true,
            preferred_device: Some("wasapi:{0.0.0.00000000}.{abc}".to_owned()),
            smooth_device_switch: true,
            exclusive_output: true,
            dop_device: Some("wasapi:test".into()),
            track_columns: TrackColumns {
                index: 48.0,
                gap: 120.0,
                album: 300.0,
            },
            library_listing: Some(crate::components::sidebar::Listing::Collections),
            shuffle: true,
            smart_mix: true,
            repeat: RepeatState::One,
            sort_key: SortKey::Bpm,
            follow_playback: true,
            window: Some(WindowRect {
                x: -120.0,
                y: 48.0,
                width: 1280.0,
                height: 860.0,
            }),
            auto_mix: capstan_analysis::AutoMixPrefs {
                enabled: true,
                style: capstan_analysis::StylePreference::Rise,
                ..capstan_analysis::AutoMixPrefs::default()
            },
        };
        let text = serde_json::to_string(&settings).expect("序列化不该失败");
        let back: Settings = serde_json::from_str(&text).expect("反序列化不该失败");
        assert_eq!(settings, back);
    }

    #[test]
    fn an_old_file_still_parses_and_behaves_as_before() {
        // 老配置里显式写出的字段按原值保留，缺的字段补成当前默认值。
        let old = r#"{"density":"Compact","default_view":"Tracks","recursive_import":true}"#;
        let back: Settings = serde_json::from_str(old).expect("老文件不该因为多出来的字段读不回来");
        assert_eq!(back.density, Density::Compact);
        assert_eq!(back.default_view, NavSection::Tracks);
        assert!(back.recursive_import);
        assert_eq!(back.flavor, Flavor::Plain);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let back: Settings = serde_json::from_str(r#"{"density":"Compact"}"#)
            .expect("缺字段时应当用默认值补齐而不是报错");
        assert_eq!(back.density, Density::Compact);
        assert_eq!(back.default_view, NavSection::Home);
        assert!(back.recursive_import);
    }

    #[test]
    fn corrupt_file_yields_defaults() {
        let back: Settings = serde_json::from_str("这不是 JSON").unwrap_or_default();
        assert_eq!(back, Settings::default());
    }

    /// 显示器被拔掉后，存档里的窗口会落在屏幕外。这种位置必须被拒掉，否则下次开窗看不见。
    #[test]
    fn a_window_off_every_screen_is_rejected() {
        let primary = [(0.0, 0.0, 1920.0, 1040.0)];

        let inside = WindowRect {
            x: 100.0,
            y: 80.0,
            width: 1200.0,
            height: 800.0,
        };
        assert_eq!(inside.fit(&primary), Some(inside));

        // 副屏被拔掉，坐标落在不存在的区域里。
        let gone = WindowRect {
            x: 3000.0,
            y: 200.0,
            width: 1200.0,
            height: 800.0,
        };
        assert_eq!(gone.fit(&primary), None);

        // 只露出很窄的一条边，拖不回来。
        let sliver = WindowRect {
            x: -1180.0,
            y: 80.0,
            width: 1200.0,
            height: 800.0,
        };
        assert_eq!(sliver.fit(&primary), None);

        // 一块屏幕都没有（远程会话）时一律回退默认。
        assert_eq!(inside.fit(&[]), None);
    }

    /// 存档里的尺寸可能来自更小的屏幕，开窗时至少扩展到窗口下限。
    #[test]
    fn a_tiny_saved_window_grows_to_the_minimum() {
        let rect = WindowRect {
            x: 10.0,
            y: 10.0,
            width: 200.0,
            height: 120.0,
        };
        let fitted = rect.fit(&[(0.0, 0.0, 1920.0, 1040.0)]).expect("位置有效");
        assert_eq!(fitted.width, super::MIN_WINDOW_W);
        assert_eq!(fitted.height, super::MIN_WINDOW_H);
    }

    #[test]
    fn cache_budget_clamps_range_and_reads_legacy_variants() {
        use super::CacheBudget;

        assert_eq!(CacheBudget::from_gb(0).gb(), 1);
        assert_eq!(CacheBudget::from_gb(1).gb(), 1);
        assert_eq!(CacheBudget::from_gb(12).gb(), 12);
        assert_eq!(CacheBudget::from_gb(16).gb(), 16);
        assert_eq!(CacheBudget::from_gb(64).gb(), 16);

        let legacy_512: Settings = serde_json::from_str(r#"{"cache_budget":"Mb512"}"#).unwrap();
        assert_eq!(legacy_512.cache_budget, CacheBudget::from_gb(1));
        let legacy_2: Settings = serde_json::from_str(r#"{"cache_budget":"Gb2"}"#).unwrap();
        assert_eq!(legacy_2.cache_budget, CacheBudget::from_gb(2));
        let legacy_4: Settings = serde_json::from_str(r#"{"cache_budget":"Gb4"}"#).unwrap();
        assert_eq!(legacy_4.cache_budget, CacheBudget::from_gb(4));

        let numeric: Settings = serde_json::from_str(r#"{"cache_budget":10}"#).unwrap();
        assert_eq!(numeric.cache_budget, CacheBudget::from_gb(10));
        let clamped_high: Settings = serde_json::from_str(r#"{"cache_budget":99}"#).unwrap();
        assert_eq!(clamped_high.cache_budget, CacheBudget::from_gb(16));
    }

    #[test]
    fn plugin_last_pages_and_source_cache_round_trip() {
        use super::{CachedPluginPage, CachedPluginSource};

        let mut settings = Settings::default();
        settings
            .plugin_last_pages
            .insert("community.netease".to_owned(), "library".to_owned());
        settings.plugin_source_cache.insert(
            "community.netease".to_owned(),
            CachedPluginSource {
                pages: vec![
                    CachedPluginPage {
                        id: "home".to_owned(),
                        title: "首页".to_owned(),
                        icon: Some("home".to_owned()),
                    },
                    CachedPluginPage {
                        id: "library".to_owned(),
                        title: "我的歌单".to_owned(),
                        icon: None,
                    },
                ],
                connected: true,
                supports_auth: true,
                status_summary: "已登录".to_owned(),
                account_name: Some("测试账号".to_owned()),
                avatar_url: Some("https://example.com/avatar.jpg".to_owned()),
            },
        );

        let Ok(json) = serde_json::to_string(&settings) else {
            panic!("序列化 Settings 失败");
        };
        let Ok(decoded) = serde_json::from_str::<Settings>(&json) else {
            panic!("反序列化 Settings 失败");
        };
        assert_eq!(decoded.plugin_last_pages, settings.plugin_last_pages);
        assert_eq!(decoded.plugin_source_cache, settings.plugin_source_cache);
    }
}
