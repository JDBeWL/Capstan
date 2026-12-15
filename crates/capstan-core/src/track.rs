use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 曲目的稳定标识。对规范化后的路径求 FNV-1a。不使用 `DefaultHasher`，它跨 Rust 版本不保证一致，落盘会换 id。
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct TrackId(pub u64);

/// 路径规范化键。Windows 下剥离 `\\?\` verbatim 前缀、统一分隔符并折叠大小写，
/// 其它平台只统一分隔符。键只用于生成 `TrackId`，不改变真实文件路径。
pub fn normalize_path_key(path: &Path) -> String {
    let mut text = path.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        text = text.replace('/', "\\");
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            text = format!(r"\\{rest}");
        } else if let Some(rest) = text.strip_prefix(r"\\?\") {
            text = rest.to_owned();
        }
        text = text.to_lowercase();
    }
    #[cfg(not(windows))]
    {
        text = text.replace('\\', "/");
    }
    text
}

impl TrackId {
    pub fn from_path(path: &Path) -> Self {
        // 本地曲目保持原有 FNV-1a 口径，确保既有数据库中的收藏、歌单与分析缓存零迁移失效。
        Self::hash("", &normalize_path_key(path))
    }

    /// 外置 `.cue` 子轨的身份。同一份 `.cue` 的第 N 轨永远落在同一个 id 上，
    /// 与音频文件路径无关，重新抓轨换掉 `Album.flac` 时收藏与歌单仍然指得回来。
    pub fn from_cue(cue_path: &Path, track_index: u16) -> Self {
        Self::hash(
            "cue:",
            &format!("{}\0{track_index}", normalize_path_key(cue_path)),
        )
    }

    /// 音频容器内嵌 `CUESHEET` 的子轨身份。没有 `.cue` 文件，只有音频路径可作锚。
    pub fn from_embedded_cue(audio_path: &Path, track_index: u16) -> Self {
        Self::hash(
            "embedcue:",
            &format!("{}\0{track_index}", normalize_path_key(audio_path)),
        )
    }

    /// 远程曲目使用独立命名空间，避免同一字符串在本地路径与 URL 之间冲突。
    pub fn from_remote(url: &str) -> Self {
        Self::hash("remote:", url.trim())
    }

    fn hash(prefix: &str, value: &str) -> Self {
        // FNV-1a 64 位。
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in prefix.bytes().chain(value.bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Self(hash)
    }
}

impl std::fmt::Display for TrackId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

/// 解码前的音频规格，来自容器与流头而不是标签。
/// 三项全可选。读不到就留 `None`，不拿 0 或 44.1kHz 占位。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioInfo {
    /// 采样率，单位 Hz（44100、48000、96000…）。
    pub sample_rate: Option<u32>,
    /// 每样本位数。有损编码没有这个概念，恒为 `None`。
    pub bit_depth: Option<u8>,
    /// 总码率，单位 kbps。
    pub bitrate: Option<u32>,
}

/// 底栏音质徽章的档位。判据见 [`Track::quality`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    /// 有损编码不亮徽章。
    Lossy,
    /// 无损，但采样规格没超过 CD。
    Lossless,
    /// 无损且高于 CD。
    HiRes,
}

/// 无损编码集合。判据是容器与编码而不是采样规格：
/// 16bit/44.1kHz 的 FLAC 仍是无损，24bit 的 mp3 仍是有损。
const LOSSLESS_FORMATS: [&str; 13] = [
    "flac", "wav", "wave", "ape", "alac", "aiff", "aif", "wv", "tta", "tak", "dsf", "dff", "dsdiff",
];

/// 高于 CD 的门槛。≥ 24bit 且 ≥ 96kHz，两个条件都要。只抬采样率而仍是 16bit，量化噪声没变。
const HIRES_BITS: u8 = 24;
const HIRES_RATE: u32 = 96_000;

/// 一个字段的值是从哪来的。落盘，用来保护手改、也用来在界面上说明「这是推断的，不是标签里写着的」。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldSource {
    /// 音频标签里有。
    #[default]
    Tag,
    /// 目录名给的（父目录当专辑、祖父目录当艺术家）。
    Folder,
    /// 文件名推断的。
    Filename,
    /// 用户手动改的。任何自动推断都不许覆盖它。
    Manual,
}

/// 三个文本字段各自的来源。老 `library.json` 里没有这一段，缺省按 [`FieldSource::Tag`] 读。
/// 那些条目的标题确实来自标签，只有读标签失败的那几条会被说成来自标签，影响可忽略。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSources {
    pub title: FieldSource,
    pub artist: FieldSource,
    pub album: FieldSource,
}

/// 文件的时间戳与大小，用来判断重扫时这一首还要不要重读标签。
/// 两项都可能是 `None`；任一边拿不准就一律当「变了」，多读一次标签只是慢，漏读会让旧标签永远留在库里。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    /// 修改时间，Unix 毫秒。
    pub modified: Option<u64>,
    /// 字节数。
    pub size: Option<u64>,
}

impl FileStamp {
    /// 读一次文件的元数据。失败就给全 `None`，不影响入库。
    pub fn of(path: &Path) -> Self {
        let Ok(meta) = std::fs::metadata(path) else {
            return Self::default();
        };
        Self {
            modified: meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|since| since.as_millis() as u64),
            size: Some(meta.len()),
        }
    }

    /// 是否为同一份文件；本方未读到时间戳时恒为 `false`。
    /// 只看修改时间不够，某些文件系统的时间精度是两秒，同一秒内覆盖的文件会漏判；加上大小能排除大部分。
    pub fn matches(&self, other: &Self) -> bool {
        self.modified.is_some() && self.modified == other.modified && self.size == other.size
    }

    /// 确定的「换了一份文件」，两边都读到了时间戳且对不上。与 [`Self::matches`] 的 `false`
    /// 不同，这里不把「拿不准」算成变化。旧存档没有指纹，重读一遍不该把整库分析结果作废，
    /// 而那些结果在下次启动读缓存时会因指纹不符被自然丢弃。
    pub fn replaced_by(&self, other: &Self) -> bool {
        self.modified.is_some() && other.modified.is_some() && !self.matches(other)
    }
}

/// 曲目的来源。本地文件与远程流共用 [`Track`]，但解码入口不同。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TrackSource {
    #[default]
    Local,
    /// CUE 子轨。`Track::path` 仍是真实音频文件，这里是它在这份镜像里的区间。
    Cue {
        /// 外置 `.cue` 文件路径；`None` 表示音频容器内嵌 `CUESHEET`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cue_path: Option<PathBuf>,
        /// CUE 内的 1-based 音轨编号（`TRACK 01 AUDIO` -> 1）。
        track_index: u16,
        /// 播放起点（`INDEX 01`）。75fps CD 帧换算成纳秒精度，见 [`cd_frame_duration`]。
        start: Duration,
        /// 播放终点（同文件下一轨 `INDEX 01`）；`None` 表示播至音频文件尾。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<Duration>,
        /// 可选 `INDEX 00` 起始位置，留作展示与未来间隙策略扩展。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pregap_start: Option<Duration>,
        /// 外置 `.cue` 的文件指纹；只改 `.cue` 文本、音频未变时也要触发刷新。
        #[serde(default)]
        cue_stamp: FileStamp,
    },
    Remote {
        url: String,
        #[serde(default)]
        live: bool,
        #[serde(default)]
        cover_url: Option<String>,
        #[serde(default)]
        plugin_id: Option<String>,
        #[serde(default)]
        item_id: Option<String>,
        #[serde(default)]
        album_id: Option<String>,
        #[serde(default)]
        artist_links: Vec<(String, String)>,
    },
}

impl TrackSource {
    #[must_use]
    pub const fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    #[must_use]
    pub const fn is_live(&self) -> bool {
        matches!(self, Self::Remote { live: true, .. })
    }

    /// 是否为 CUE 子轨（外置或内嵌）。
    #[must_use]
    pub const fn is_cue(&self) -> bool {
        matches!(self, Self::Cue { .. })
    }

    #[must_use]
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Local | Self::Cue { .. } => None,
            Self::Remote { url, .. } => Some(url),
        }
    }

    #[must_use]
    pub fn cover_url(&self) -> Option<&str> {
        match self {
            Self::Local | Self::Cue { .. } => None,
            Self::Remote { cover_url, .. } => cover_url.as_deref(),
        }
    }

    #[must_use]
    pub fn plugin_origin(&self) -> Option<(&str, &str)> {
        match self {
            Self::Remote {
                plugin_id: Some(plugin_id),
                item_id: Some(item_id),
                ..
            } => Some((plugin_id.as_str(), item_id.as_str())),
            Self::Local | Self::Cue { .. } | Self::Remote { .. } => None,
        }
    }

    #[must_use]
    pub fn plugin_album_id(&self) -> Option<&str> {
        match self {
            Self::Remote { album_id, .. } => album_id.as_deref().filter(|s| !s.trim().is_empty()),
            Self::Local | Self::Cue { .. } => None,
        }
    }

    #[must_use]
    pub fn plugin_artist_links(&self) -> &[(String, String)] {
        match self {
            Self::Remote { artist_links, .. } => artist_links.as_slice(),
            Self::Local | Self::Cue { .. } => &[],
        }
    }

    /// 子轨在镜像里的播放区间。非 CUE 曲目返回 `None`。
    #[must_use]
    pub const fn cue_range(&self) -> Option<(Duration, Option<Duration>)> {
        match self {
            Self::Cue { start, end, .. } => Some((*start, *end)),
            Self::Local | Self::Remote { .. } => None,
        }
    }

    /// 子轨所属的 `.cue` 路径（内嵌 `CUESHEET` 为 `None`）。
    #[must_use]
    pub fn cue_path(&self) -> Option<&Path> {
        match self {
            Self::Cue { cue_path, .. } => cue_path.as_deref(),
            Self::Local | Self::Remote { .. } => None,
        }
    }

    /// `.cue` 指纹。非 CUE 曲目为全 `None`。
    #[must_use]
    pub const fn cue_stamp(&self) -> Option<FileStamp> {
        match self {
            Self::Cue { cue_stamp, .. } => Some(*cue_stamp),
            Self::Local | Self::Remote { .. } => None,
        }
    }
}

/// 一 CD 帧（1/75 秒，588 采样 @ 44.1kHz）对应的精确时长。
/// 整数公式 `nanos = frames * 1_000_000_000 / 75`，避免浮点累计误差。
#[must_use]
pub fn cd_frame_duration(frames: u64) -> Duration {
    Duration::from_nanos(frames.saturating_mul(1_000_000_000) / 75)
}

/// 一首曲目的元信息。封面字节不在里面，只记 `has_cover`，按需走 [`crate::metadata::read_cover`]。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub path: PathBuf,
    /// 本地文件或远程流。旧 `library.json` 没有该字段时按本地读取。
    #[serde(default)]
    pub source: TrackSource,
    /// 插件浏览页临时生成的曲目，不应写入曲库。
    #[serde(default)]
    pub temporary: bool,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// 专辑内的音轨序号。标签优先，缺失时取文件名前缀；用于专辑内排序。
    #[serde(default)]
    pub track_no: Option<u32>,
    pub duration: Option<Duration>,
    pub has_cover: bool,
    #[serde(default)]
    pub audio: AudioInfo,
    #[serde(default)]
    pub sources: FieldSources,
    /// 读这一首时的文件指纹。重扫拿它和磁盘上的现值比，一样就跳过整段标签解析。
    #[serde(default)]
    pub stamp: FileStamp,
    /// 标签里写明的 BPM，供节奏分析作先验参考。缺失或超出合理区间时留空。
    #[serde(default)]
    pub bpm_tag: Option<f32>,
    /// 专辑艺术家，即东方同人社团（标签 `ALBUMARTIST`、CUE 顶层 `PERFORMER` 或社团目录）。
    /// 与 `artist` 分开。一张合辑里每轨艺术家不同，但社团是同一个，分组靠它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    /// 碟号（标签 `DISCNUMBER`、CUE `REM DISCNUMBER` 或 `Disc 1` / `CD2` 目录）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc_no: Option<u32>,
    /// 发行年份（标签 `YEAR`/`DATE`、CUE `REM DATE` 或 `[YYYY.MM.DD]` 目录前缀）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    /// 同目录或 `Scans/` 下发现的外置封面；内嵌封面缺失时的后备。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_cover: Option<PathBuf>,
}

impl Track {
    /// 什么都读不到时的兜底。文件名当标题，其余留空。不因一个坏 ID3 标签丢掉整个文件。
    /// 该构造器不作任何推断，即返回「什么都不知道」的结果；目录推断见
    /// [`crate::metadata::read_track`]。
    pub fn fallback(path: &Path) -> Self {
        let title = path.file_stem().map_or_else(
            || path.to_string_lossy().into_owned(),
            |s| s.to_string_lossy().into_owned(),
        );

        Self {
            id: TrackId::from_path(path),
            path: path.to_path_buf(),
            source: TrackSource::Local,
            temporary: false,
            title,
            artist: None,
            album: None,
            track_no: None,
            duration: None,
            has_cover: false,
            audio: AudioInfo::default(),
            sources: FieldSources {
                title: FieldSource::Filename,
                artist: FieldSource::Filename,
                album: FieldSource::Filename,
            },
            stamp: FileStamp::of(path),
            bpm_tag: None,
            album_artist: None,
            disc_no: None,
            year: None,
            external_cover: None,
        }
    }

    /// 远程流曲目。`path` 留空，显示与请求都走 `source`。
    pub fn remote(url: impl Into<String>, title: impl Into<String>, live: bool) -> Self {
        let url = url.into();
        Self {
            id: TrackId::from_remote(&url),
            path: PathBuf::new(),
            source: TrackSource::Remote {
                url,
                live,
                cover_url: None,
                plugin_id: None,
                item_id: None,
                album_id: None,
                artist_links: Vec::new(),
            },
            temporary: true,
            title: title.into(),
            artist: None,
            album: None,
            track_no: None,
            duration: None,
            has_cover: false,
            audio: AudioInfo::default(),
            sources: FieldSources {
                title: FieldSource::Manual,
                artist: FieldSource::Manual,
                album: FieldSource::Manual,
            },
            stamp: FileStamp::default(),
            bpm_tag: None,
            album_artist: None,
            disc_no: None,
            year: None,
            external_cover: None,
        }
    }

    /// 插件来源的远程曲目使用稳定的 `plugin://<plugin_id>/<item_id>` 派生 `TrackId`，
    /// 避免短链签名变化导致队列高亮、封面缓存或歌词缓存错位。
    pub fn remote_plugin(
        plugin_id: impl Into<String>,
        item_id: impl Into<String>,
        url: impl Into<String>,
        title: impl Into<String>,
        live: bool,
    ) -> Self {
        let plugin_id = plugin_id.into();
        let item_id = item_id.into();
        let stable_key = format!("plugin://{plugin_id}/{item_id}");
        let mut track = Self::remote(url, title, live);
        track.id = TrackId::from_remote(&stable_key);
        if let TrackSource::Remote {
            plugin_id: slot_plugin,
            item_id: slot_item,
            ..
        } = &mut track.source
        {
            *slot_plugin = Some(plugin_id);
            *slot_item = Some(item_id);
        }
        track
    }

    #[must_use]
    pub fn plugin_origin(&self) -> Option<(&str, &str)> {
        self.source.plugin_origin()
    }

    /// 构造一条 CUE 子轨。`path` 是真实音频文件，身份由 `.cue` 路径（或内嵌时的音频路径）
    /// 加音轨号决定，见 [`TrackId::from_cue`]。其余字段由调用方随后填充。
    #[must_use]
    pub fn cue(
        audio_path: &Path,
        cue_path: Option<&Path>,
        track_index: u16,
        start: Duration,
        end: Option<Duration>,
        cue_stamp: FileStamp,
    ) -> Self {
        let id = match cue_path {
            Some(cue) => TrackId::from_cue(cue, track_index),
            None => TrackId::from_embedded_cue(audio_path, track_index),
        };
        Self {
            id,
            path: audio_path.to_path_buf(),
            source: TrackSource::Cue {
                cue_path: cue_path.map(Path::to_path_buf),
                track_index,
                start,
                end,
                pregap_start: None,
                cue_stamp,
            },
            temporary: false,
            title: String::new(),
            artist: None,
            album: None,
            track_no: Some(u32::from(track_index)),
            duration: end.map(|end| end.saturating_sub(start)),
            has_cover: false,
            audio: AudioInfo::default(),
            sources: FieldSources {
                title: FieldSource::Tag,
                artist: FieldSource::Tag,
                album: FieldSource::Tag,
            },
            stamp: FileStamp::of(audio_path),
            bpm_tag: None,
            album_artist: None,
            disc_no: None,
            year: None,
            external_cover: None,
        }
    }

    /// 子轨的播放区间。非 CUE 曲目为 `None`。
    #[must_use]
    pub const fn cue_range(&self) -> Option<(Duration, Option<Duration>)> {
        self.source.cue_range()
    }

    #[must_use]
    pub const fn is_cue(&self) -> bool {
        self.source.is_cue()
    }

    /// 这一轨所属的 `.cue` 文件（内嵌 `CUESHEET` 时为 `None`）。
    #[must_use]
    pub fn cue_path(&self) -> Option<&Path> {
        self.source.cue_path()
    }

    #[must_use]
    pub fn plugin_album_id(&self) -> Option<&str> {
        self.source.plugin_album_id()
    }

    #[must_use]
    pub fn plugin_artist_links(&self) -> &[(String, String)] {
        self.source.plugin_artist_links()
    }

    /// 按艺术家名查找插件侧对应的远程艺术家节点 ID（大小写无关匹配）。
    #[must_use]
    pub fn plugin_artist_id_for(&self, name: &str) -> Option<&str> {
        let needle = name.trim();
        if needle.is_empty() {
            return None;
        }
        let links = self.plugin_artist_links();
        if let Some((_, id)) = links
            .iter()
            .find(|(label, id)| !id.trim().is_empty() && label.trim().eq_ignore_ascii_case(needle))
        {
            return Some(id.as_str());
        }
        // 单人字段且插件只返回一条关联时，直接命中该唯一 ID，避免别名差异导致失配。
        if links.len() == 1
            && crate::artist_keys_str(self.artist.as_deref()).len() <= 1
            && !links[0].1.trim().is_empty()
        {
            return Some(links[0].1.as_str());
        }
        None
    }

    /// 为插件远程曲目附带专辑与艺术家远程节点 ID，供底栏、正在播放、歌词与队列直达插件详情页。
    pub fn with_plugin_nav(
        mut self,
        album_id: Option<String>,
        artist_links: Vec<(String, String)>,
    ) -> Self {
        if let TrackSource::Remote {
            album_id: slot_album,
            artist_links: slot_artists,
            ..
        } = &mut self.source
        {
            *slot_album = album_id.filter(|s| !s.trim().is_empty());
            *slot_artists = artist_links
                .into_iter()
                .filter(|(name, id)| !name.trim().is_empty() && !id.trim().is_empty())
                .collect();
        }
        self
    }

    /// 为远程曲目挂上封面 URL 并标记 `has_cover`。本地曲目调用无效果。
    pub fn with_cover_url(mut self, url: impl Into<String>) -> Self {
        if let TrackSource::Remote { cover_url, .. } = &mut self.source {
            let url = url.into();
            if !url.trim().is_empty() {
                *cover_url = Some(url);
                self.has_cover = true;
            }
        }
        self
    }

    #[must_use]
    pub const fn is_remote(&self) -> bool {
        self.source.is_remote()
    }

    #[must_use]
    pub const fn is_live(&self) -> bool {
        self.source.is_live()
    }

    #[must_use]
    pub fn stream_url(&self) -> Option<&str> {
        self.source.url()
    }

    #[must_use]
    pub fn cover_url(&self) -> Option<&str> {
        self.source.cover_url()
    }

    /// 曲目是否有可用封面，来源包括内嵌封面、远程封面与同目录或图包中的外置封面。
    #[must_use]
    pub const fn has_any_cover(&self) -> bool {
        self.has_cover || self.external_cover.is_some()
    }

    #[must_use]
    pub const fn is_temporary(&self) -> bool {
        self.temporary
    }

    /// SQLite `tracks.path` 列的唯一键，本地用路径字符串，远程用 `remote:<url>`，
    /// 避免多首远程曲目因空 `path` 触发 `UNIQUE` 约束冲突。尚未解析出流地址的
    /// 插件曲目回退为 `plugin:<plugin_id>:<item_id>`，否则它们会全部挤到 `remote:`。
    #[must_use]
    pub fn storage_key(&self) -> Cow<'_, str> {
        match &self.source {
            TrackSource::Local => self.path.to_string_lossy(),
            // 子轨共用同一个音频文件，路径不能当唯一键；按 `.cue` + 音轨号区分，
            // 与 `TrackId` 的命名空间严格对应。
            TrackSource::Cue {
                cue_path,
                track_index,
                ..
            } => match cue_path {
                Some(cue) => Cow::Owned(format!("cue:{}#{track_index}", normalize_path_key(cue))),
                None => Cow::Owned(format!(
                    "embedcue:{}#{track_index}",
                    normalize_path_key(&self.path)
                )),
            },
            TrackSource::Remote {
                url,
                plugin_id,
                item_id,
                ..
            } => match (url.trim(), plugin_id.as_deref(), item_id.as_deref()) {
                ("", Some(plugin_id), Some(item_id)) => {
                    Cow::Owned(format!("plugin:{plugin_id}:{item_id}"))
                }
                _ => Cow::Owned(format!("remote:{url}")),
            },
        }
    }

    /// 恢复上一版里手改过的字段。重读标签会用磁盘值原地替换条目，但用户手改过的字段必须保留；
    /// 重扫与重读全部标签都不该抹掉人的修正。
    pub fn keep_manual(&mut self, previous: &Self) {
        if previous.sources.title == FieldSource::Manual {
            self.title.clone_from(&previous.title);
            self.sources.title = FieldSource::Manual;
        }
        if previous.sources.artist == FieldSource::Manual {
            self.artist.clone_from(&previous.artist);
            self.sources.artist = FieldSource::Manual;
        }
        if previous.sources.album == FieldSource::Manual {
            self.album.clone_from(&previous.album);
            self.sources.album = FieldSource::Manual;
        }
    }

    pub fn is_unknown_title(&self) -> bool {
        self.title.is_empty()
    }

    /// 列表副标题。优先「艺术家 · 专辑」，缺失时退化到父目录名。
    pub fn subtitle(&self) -> String {
        match (self.artist.as_deref(), self.album.as_deref()) {
            (Some(a), Some(b)) => format!("{a} · {b}"),
            (Some(a), None) => a.to_string(),
            (None, Some(b)) => b.to_string(),
            (None, None) => self
                .path
                .parent()
                .and_then(|p| p.file_name())
                .map_or_default(|s| s.to_string_lossy().into_owned()),
        }
    }

    /// 小写扩展名，用于格式小标签；无扩展名返回 `None`。远程流只从 URL 路径末段取，
    /// 不能把主机名里的 `.com`/`.fm` 当成音频格式。
    pub fn format(&self) -> Option<String> {
        if let Some(url) = self.stream_url() {
            let path = url.split(['?', '#']).next().unwrap_or(url);
            // 去掉 scheme 后必须还有 `/` 才说明存在路径；`https://radio.example.com`
            // 这类无路径地址没有扩展名。
            let path = path.split_once("://").map_or(path, |(_, rest)| rest);
            let file = path.rsplit_once('/').map_or("", |(_, file)| file);
            let ext = file.rsplit_once('.')?.1;
            return (!ext.is_empty()).then(|| ext.to_ascii_lowercase());
        }
        let ext = self.path.extension()?.to_str()?;
        if ext.is_empty() {
            return None;
        }
        Some(ext.to_ascii_lowercase())
    }

    /// 是否无损编码。判据是容器而不是采样规格，见 `LOSSLESS_FORMATS`。
    pub fn is_lossless(&self) -> bool {
        self.format().is_some_and(|f| {
            LOSSLESS_FORMATS.contains(&f.as_str())
                || (matches!(f.as_str(), "wma" | "asf") && self.audio.bit_depth.is_some())
        })
    }

    /// 当前引擎能否播放该曲目，取决于扩展名对应编码是否有解码实现，
    /// 见 [`crate::scanner::UNSUPPORTED_EXTENSIONS`]；与 [`Self::is_lossless`] 不同。
    /// WMA 由 Windows 系统解码，TAK 需要插件。
    pub fn is_playable(&self) -> bool {
        if self.is_remote() {
            return true;
        }
        self.format().is_none_or(|ext| {
            crate::scanner::is_decodable_extension(&ext)
                || crate::scanner::is_plugin_decodable(&ext)
        })
    }

    /// 同 [`Self::is_playable`]，但把已安装解码插件的格式也算进来。
    /// 未装 TAK 插件时 `.tak` 置灰，装完立刻可播，见 `capstan-plugin-host` 的 `active_decoder_formats`。
    pub fn is_playable_with(&self, extra_decodable: &HashSet<String>) -> bool {
        if self.is_remote() {
            return true;
        }
        self.format().is_none_or(|ext| {
            crate::scanner::is_decodable_extension(&ext) || extra_decodable.contains(ext.as_str())
        })
    }

    /// 播不了的原因，一句话直接给用户看；能播时是 `None`。列表提示与底部通知共用这一句。
    pub fn unplayable_reason(&self) -> Option<String> {
        if self.is_playable() {
            return None;
        }
        Some(self.unplayable_reason_text())
    }

    /// 同 [`Self::unplayable_reason`]，可携带已安装解码插件支持的格式。
    /// 插件缺失时给出的是引导文案，而不是「格式不支持」。
    pub fn unplayable_reason_with(&self, extra_decodable: &HashSet<String>) -> Option<String> {
        if self.is_playable_with(extra_decodable) {
            return None;
        }
        Some(self.unplayable_reason_text())
    }

    fn unplayable_reason_text(&self) -> String {
        let ext = self.format();
        if let Some(ext) = ext.as_deref()
            && crate::scanner::needs_decoder_plugin(ext)
        {
            return format!(
                "《{}》需要安装并启用 {} 解码插件（前往「设置 → 插件」）",
                self.title,
                crate::scanner::decoder_plugin_label(ext)
            );
        }
        match ext {
            Some(ext) => format!("《{}》格式不支持（{}）", self.title, ext),
            None => format!("《{}》格式不支持", self.title),
        }
    }

    /// 底栏徽章该写哪一档。读不到位深或采样率时最多只报 [`Quality::Lossless`]，不许猜 Hi-Res。
    pub fn quality(&self) -> Quality {
        if !self.is_lossless() {
            return Quality::Lossy;
        }
        match (self.audio.bit_depth, self.audio.sample_rate) {
            (Some(bits), Some(rate)) if bits >= HIRES_BITS && rate >= HIRES_RATE => Quality::HiRes,
            _ => Quality::Lossless,
        }
    }
}

impl AudioInfo {
    /// 三项中任意一项非空，徽章点开后就有内容可显示。
    pub fn is_empty(&self) -> bool {
        self.sample_rate.is_none() && self.bit_depth.is_none() && self.bitrate.is_none()
    }

    /// 详情浮层里的「标签与值」行，只收有值的项。
    pub fn details(&self) -> Vec<(&'static str, String)> {
        let mut rows = Vec::new();
        if let Some(rate) = self.sample_rate {
            rows.push(("采样率", format!("{} kHz", kilo(rate))));
        }
        if let Some(bits) = self.bit_depth {
            rows.push(("位深", format!("{bits}-bit")));
        }
        if let Some(bitrate) = self.bitrate {
            rows.push(("码率", format!("{bitrate} kbps")));
        }
        rows
    }
}

/// Hz → kHz 的显示值。44100 要读成 44.1 而不是 44.10，96000 要读成 96 而不是 96.00。
fn kilo(hz: u32) -> String {
    format!("{:.2}", hz as f32 / 1000.0)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

/// 把时长格式化成 `m:ss` 或 `h:mm:ss`。
pub fn format_duration(d: Duration) -> String {
    let total = d.as_secs();
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// 判定两首曲目是否同属一张专辑的连续音轨。
/// 从 UI 混音编辑器下沉到核心，避免协调层反向依赖组件模块。
pub fn same_album_consecutive(a: &Track, b: &Track) -> bool {
    let (Some(album_a), Some(album_b)) = (a.album.as_deref(), b.album.as_deref()) else {
        return false;
    };
    if album_a.trim().is_empty() || !album_a.eq_ignore_ascii_case(album_b) {
        return false;
    }
    // 同名专辑可能属于不同社团；碟号不同更不该连播成一轨。
    if let (Some(artist_a), Some(artist_b)) = (a.album_artist.as_deref(), b.album_artist.as_deref())
        && !artist_a.trim().is_empty()
        && !artist_a.eq_ignore_ascii_case(artist_b)
    {
        return false;
    }
    if let (Some(disc_a), Some(disc_b)) = (a.disc_no, b.disc_no)
        && disc_a != disc_b
    {
        return false;
    }
    match (a.track_no, b.track_no) {
        (Some(na), Some(nb)) => nb == na + 1,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_id_is_stable_for_same_path() {
        let p = Path::new("/music/夜航西飞.flac");
        assert_eq!(TrackId::from_path(p), TrackId::from_path(p));
    }

    #[test]
    fn remote_track_ids_use_a_separate_domain() {
        let url = "https://example.test/stream/夜航西飞.flac";
        let remote = Track::remote(url, "夜航西飞", false);
        assert_eq!(remote.id, TrackId::from_remote(url));
        assert_ne!(remote.id, TrackId::from_path(Path::new(url)));
        assert!(remote.is_remote());
        assert!(remote.is_temporary());
        assert!(!remote.is_live());
        assert_eq!(remote.stream_url(), Some(url));
        assert_eq!(remote.format().as_deref(), Some("flac"));
    }

    #[test]
    fn unresolved_plugin_tracks_use_distinct_storage_keys() {
        let first = Track::remote_plugin("demo", "a", "", "A", false);
        let second = Track::remote_plugin("demo", "b", "", "B", false);
        assert_eq!(first.storage_key(), "plugin:demo:a");
        assert_eq!(second.storage_key(), "plugin:demo:b");
        assert_ne!(
            first.storage_key(),
            second.storage_key(),
            "空 url 的插件曲目不能共用同一个 tracks.path 键"
        );

        let resolved = Track::remote_plugin("demo", "a", "https://cdn.test/a", "A", false);
        assert_eq!(resolved.storage_key(), "remote:https://cdn.test/a");
    }

    #[test]
    fn legacy_local_tracks_default_to_local_source() {
        let track: Track = serde_json::from_str(
            r#"{"id":1,"path":"/m/a.flac","title":"a","duration":null,"has_cover":false}"#,
        )
        .expect("旧 JSON 应兼容");
        assert_eq!(track.source, TrackSource::Local);
        assert!(!track.is_remote());
    }

    #[test]
    fn track_id_differs_across_paths() {
        assert_ne!(
            TrackId::from_path(Path::new("/music/a.flac")),
            TrackId::from_path(Path::new("/music/b.flac"))
        );
    }

    #[test]
    fn fallback_uses_file_stem() {
        let t = Track::fallback(Path::new("/music/纸飞机与旧磁带.mp3"));
        assert_eq!(t.title, "纸飞机与旧磁带");
        assert!(!t.has_cover);
    }

    #[test]
    fn subtitle_degrades_gracefully() {
        let mut t = Track::fallback(Path::new("/music/album/x.mp3"));
        assert_eq!(t.subtitle(), "album");

        t.artist = Some("陈屿".into());
        assert_eq!(t.subtitle(), "陈屿");

        t.album = Some("城市漫游".into());
        assert_eq!(t.subtitle(), "陈屿 · 城市漫游");
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(format_duration(Duration::from_secs(227)), "3:47");
        assert_eq!(format_duration(Duration::from_secs(3725)), "1:02:05");
    }

    #[test]
    fn format_is_lowercased_extension() {
        assert_eq!(
            Track::fallback(Path::new("/music/x.MP3"))
                .format()
                .as_deref(),
            Some("mp3")
        );
        assert_eq!(
            Track::fallback(Path::new("/music/x.Flac"))
                .format()
                .as_deref(),
            Some("flac")
        );
    }

    #[test]
    fn format_is_none_without_an_extension() {
        assert_eq!(Track::fallback(Path::new("/music/无扩展名")).format(), None);
    }

    fn with_audio(path: &str, rate: Option<u32>, bits: Option<u8>, bitrate: Option<u32>) -> Track {
        let mut t = Track::fallback(Path::new(path));
        t.audio = AudioInfo {
            sample_rate: rate,
            bit_depth: bits,
            bitrate,
        };
        t
    }

    #[test]
    fn 无损判定看编码不看采样规格() {
        for f in ["flac", "wav", "ape", "alac", "aiff"] {
            assert!(
                Track::fallback(Path::new(&format!("/m/x.{f}"))).is_lossless(),
                "{f} 是无损编码"
            );
        }
        for f in ["mp3", "m4a", "aac", "ogg", "opus"] {
            assert!(
                !Track::fallback(Path::new(&format!("/m/x.{f}"))).is_lossless(),
                "{f} 是有损编码"
            );
        }
        assert!(!Track::fallback(Path::new("/m/无扩展名")).is_lossless());
    }

    #[test]
    fn 可播性看编码有没有解码实现而不是无损与否() {
        assert_eq!(
            Track::fallback(Path::new("/m/x.wma")).is_playable(),
            cfg!(windows)
        );
        assert!(!Track::fallback(Path::new("/m/x.wma")).is_lossless());
        // 无损且能播。
        assert!(Track::fallback(Path::new("/m/x.ape")).is_playable());
        assert!(Track::fallback(Path::new("/m/x.ape")).is_lossless());

        for f in ["ape", "wv", "opus"] {
            assert!(
                Track::fallback(Path::new(&format!("/m/x.{f}"))).is_playable(),
                "{f} 已经有专门的解码器"
            );
        }
        for f in ["flac", "mp3", "m4a", "aac", "wav", "ogg", "mka", "alac"] {
            assert!(
                Track::fallback(Path::new(&format!("/m/x.{f}"))).is_playable(),
                "{f} 应当能播"
            );
        }
    }

    #[test]
    fn 可播性大小写不敏感() {
        assert_eq!(
            Track::fallback(Path::new("/m/x.WMA")).is_playable(),
            cfg!(windows)
        );
        assert!(Track::fallback(Path::new("/m/x.FLAC")).is_playable());
    }

    #[test]
    fn 播不了的原因点名曲目与格式() {
        assert_eq!(
            Track::fallback(Path::new("/m/x.flac")).unplayable_reason(),
            None,
            "能播的曲目没有原因可讲"
        );

        let reason = Track::fallback(Path::new("/m/夜航西飞.tak"))
            .unplayable_reason()
            .expect("未安装 TAK 插件时应当给出原因");
        assert!(reason.contains("夜航西飞"), "要点名是哪一首：{reason}");
        assert!(reason.contains("TAK"), "要点明是哪个格式：{reason}");
    }

    #[test]
    fn 采样规格够高的无损才算高解析() {
        let cd = with_audio("a.flac", Some(44100), Some(16), Some(900));
        assert_eq!(
            cd.quality(),
            Quality::Lossless,
            "CD 规格的 FLAC 不配 Hi-Res"
        );
        let hires = with_audio("a.flac", Some(96000), Some(24), Some(2834));
        assert_eq!(hires.quality(), Quality::HiRes);
        // 只抬采样率而位深仍是 16bit 时不算 HiRes，两个条件缺一不可。
        assert_eq!(
            with_audio("a.flac", Some(192_000), Some(16), None).quality(),
            Quality::Lossless
        );
        assert_eq!(
            with_audio("a.flac", Some(44100), Some(32), None).quality(),
            Quality::Lossless
        );
        // 有损编码哪怕标着 24bit/96kHz 也不该亮徽章。
        assert_eq!(
            with_audio("a.mp3", Some(96000), Some(24), Some(320)).quality(),
            Quality::Lossy
        );
        // 读不到规格时无损仍是无损，只是不敢报 Hi-Res。
        assert_eq!(
            with_audio("a.wav", None, None, None).quality(),
            Quality::Lossless
        );
    }

    #[test]
    fn 采样率显示去掉无意义的零() {
        assert_eq!(kilo(96000), "96");
        assert_eq!(kilo(44100), "44.1");
        assert_eq!(kilo(48000), "48");
        assert_eq!(kilo(22050), "22.05");
        assert_eq!(kilo(8000), "8");
    }

    #[test]
    fn 详情只列有值的项且顺序稳定() {
        let full = AudioInfo {
            sample_rate: Some(96000),
            bit_depth: Some(24),
            bitrate: Some(2834),
        };
        assert_eq!(
            full.details(),
            vec![
                ("采样率", "96 kHz".to_owned()),
                ("位深", "24-bit".to_owned()),
                ("码率", "2834 kbps".to_owned()),
            ]
        );

        // 有损编码没有位深，那一行就不该出现。
        let lossy = AudioInfo {
            sample_rate: Some(44100),
            bit_depth: None,
            bitrate: Some(320),
        };
        assert_eq!(
            lossy.details(),
            vec![
                ("采样率", "44.1 kHz".to_owned()),
                ("码率", "320 kbps".to_owned()),
            ]
        );

        assert!(AudioInfo::default().is_empty());
        assert!(AudioInfo::default().details().is_empty());
    }

    /// 指纹只回答一个问题，即两次读取是否为同一份文件。
    #[test]
    fn 指纹只认同一次读取() {
        let dir = std::env::temp_dir().join(format!("mp-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let file = dir.join("a.flac");
        std::fs::write(&file, b"abc").expect("写临时文件");

        let first = FileStamp::of(&file);
        assert!(first.modified.is_some(), "文件在就应当读到时间戳");
        assert_eq!(first.size, Some(3));
        assert!(
            first.matches(&FileStamp::of(&file)),
            "没动过的文件两次读到的一样"
        );

        std::fs::write(&file, b"abcdef").expect("改写临时文件");
        assert!(
            !first.matches(&FileStamp::of(&file)),
            "大小变了必须认出来：只比时间戳会被同秒覆写骗过去"
        );

        // 未读到时一律视为「已变更」。宁可多读一遍标签，也不让旧标签长期留在库中。
        assert!(!first.matches(&FileStamp::default()));
        assert!(!FileStamp::default().matches(&first));
        assert!(!FileStamp::default().matches(&FileStamp::default()));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 「换了一份文件」只在两边都有指纹时才成立。拿不准的一律不算变化，
    /// 否则升级后第一次重读标签会把整库的分析结果推倒重算。
    #[test]
    fn 换文件要两边都有指纹才算() {
        let old = FileStamp {
            modified: Some(1_000),
            size: Some(3),
        };
        let same = FileStamp {
            modified: Some(1_000),
            size: Some(3),
        };
        let retagged = FileStamp {
            modified: Some(2_000),
            size: Some(5),
        };
        let no_stamp = FileStamp::default();

        assert!(!old.replaced_by(&same), "同一份文件不算换");
        assert!(old.replaced_by(&retagged), "时间与大小都变了，确实换了");
        assert!(
            !old.replaced_by(&no_stamp),
            "缺指纹只是拿不准，不能当变化处理"
        );
        assert!(!no_stamp.replaced_by(&old), "老条目没有指纹，同样不算");
    }

    #[test]
    fn remote_plugin_track_resolves_per_artist_and_album_ids() {
        let mut track = Track::remote_plugin(
            "com.capstan.netease",
            "song:2001",
            "",
            "Fractured Skies",
            false,
        )
        .with_plugin_nav(
            Some("alb:333".to_owned()),
            vec![
                ("Flay!".to_owned(), "art:111".to_owned()),
                ("yoominel".to_owned(), "art:222".to_owned()),
            ],
        );
        track.artist = Some("Flay! / yoominel".to_owned());
        assert_eq!(track.plugin_album_id(), Some("alb:333"));
        assert_eq!(track.plugin_artist_id_for("Flay!"), Some("art:111"));
        assert_eq!(track.plugin_artist_id_for("yoominel"), Some("art:222"));
        assert_eq!(track.plugin_artist_id_for("YOOMINEL"), Some("art:222"));
        assert_eq!(track.plugin_artist_id_for("unknown"), None);
    }
}
