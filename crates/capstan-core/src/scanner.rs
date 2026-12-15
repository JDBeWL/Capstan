use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::filename::{FolderContext, Siblings};
use crate::metadata::{infer, read_track_in};
use crate::track::{FileStamp, Track, TrackId};

/// 扫得到的音频扩展名。进这一份只代表「这是个音频文件」，能不能播见 [`UNSUPPORTED_EXTENSIONS`]。
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "wave", "ogg", "oga", "opus", "m4a", "m4b", "aac", "mp4", "aiff", "aif",
    "alac", "wma", "mka", "mp1", "mp2", "caf", "aifc", "webm", "mkv", "dsf", "dff", "dsdiff",
    "mpc", "mpp", "mp+", "asf", "ape", "wv", "tta", "tak",
];

/// 扫得到的歌本扩展名。
pub const CUE_EXTENSION: &str = "cue";

/// 引擎解不出声的扩展名。标签、时长、采样率都读得到，但没有解码器，入库后点播放只会报错。
/// WMA 依赖 Windows Media Foundation；`tak` 需要用户安装 `capstan-plugin-tak` 解码插件，
/// 未安装时置灰并给出引导文案，见 [`needs_decoder_plugin`]。
pub const UNSUPPORTED_EXTENSIONS: &[&str] = &[
    #[cfg(not(windows))]
    "wma",
    #[cfg(not(windows))]
    "asf",
    "tak",
];

/// 只有装上外部解码插件才可播的扩展名，以及引导文案里点名的解码器。
const PLUGIN_DECODABLE: [(&str, &str); 1] = [("tak", "TAK")];

/// 判定魔数需读取的字节数。最长签名为 Ogg 偏移 28 处的 `OpusHead`，需容纳至此，故 ≥ 36；
/// 32 会将其截断为 4 字节前缀，永远无法匹配。
pub const SIGNATURE_PROBE_LEN: usize = 40;

/// Ogg 首页里数据包起始的偏移，27 字节的页头 + 1 字节的段表。
const OGG_FIRST_PACKET_OFFSET: usize = 28;

/// ASF（WMA 的容器）的文件头 GUID。
const ASF_HEADER_GUID: [u8; 16] = [
    0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];

/// 文件头能认出来的格式。扩展名可以修改，魔数不变，因此它是路由与可播性判定的共同依据。
/// `capstan-audio` 据此选择解码器，认出的格式均不交给通用引擎。
/// `head` 是文件开头至多 [`SIGNATURE_PROBE_LEN`] 字节，短于该长度也能判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signature {
    Ape,
    WavPack,
    Opus,
    /// ASF 容器，WMA 各版本都在里面。
    Wma,
    Dsd,
    Musepack,
    /// True Audio（`TTA1`），内置纯 Rust 解码器。
    Tta,
    /// TAK（`tBaK`），需要 `capstan-plugin-tak` 外部解码插件。
    Tak,
}

impl Signature {
    /// 面向用户的格式名，用于错误文案。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ape => "APE",
            Self::WavPack => "WavPack",
            Self::Opus => "Opus",
            Self::Dsd => "DSD",
            Self::Musepack => "Musepack",
            Self::Wma => "WMA / ASF",
            Self::Tta => "TTA",
            Self::Tak => "TAK",
        }
    }
}

pub fn signature_of(head: &[u8]) -> Option<Signature> {
    if head.starts_with(b"DSD ") || (head.starts_with(b"FRM8") && head.get(12..16) == Some(b"DSD "))
    {
        return Some(Signature::Dsd);
    }
    if head.starts_with(b"MPCK") || head.starts_with(b"MP+") {
        return Some(Signature::Musepack);
    }
    if head.starts_with(b"MAC ") {
        return Some(Signature::Ape);
    }
    if head.starts_with(b"wvpk") {
        return Some(Signature::WavPack);
    }
    if head.starts_with(b"TTA1") {
        return Some(Signature::Tta);
    }
    if head.starts_with(b"tBaK") {
        return Some(Signature::Tak);
    }
    if head.starts_with(&ASF_HEADER_GUID) {
        return Some(Signature::Wma);
    }
    // 容器是 Ogg 且包体是 OpusHead 才判 Opus，单看 `OpusHead` 会误伤 Ogg 里的 Vorbis / FLAC。
    let opus_packet = head
        .get(OGG_FIRST_PACKET_OFFSET..)
        .is_some_and(|packet| packet.starts_with(b"OpusHead"));
    if head.starts_with(b"OggS") && opus_packet {
        return Some(Signature::Opus);
    }
    None
}

/// `ID3v2` 头长度（含 10 字节头，不含可选 footer）。
/// `10 + syncsafe(size) [+ 10 footer]`。头不完整或长度字段非法时返回 `None`。
fn id3v2_len(head: &[u8]) -> Option<u64> {
    if head.len() < 10 || !head.starts_with(b"ID3") {
        return None;
    }
    let flags = head[5];
    // syncsafe，每字节只用低 7 位。
    let size = head
        .get(6..10)?
        .iter()
        .fold(0u64, |acc, byte| (acc << 7) | u64::from(byte & 0x7f));
    let footer = u64::from(flags & 0x10 != 0) * 10;
    Some(10 + size + footer)
}

/// 读文件头识别格式；前 3 字节是 `ID3` 时按 `ID3v2` 头跳过标签再读魔数。
///
/// TLMC 的 `.tta` 常在 `TTA1` 之前挂一整块 ID3v2（含封面）。不跳过的话，
/// 签名探测拿到的永远是 `ID3`，文件会被丢给通用引擎并按 MP3 帧同步放出噪声。
pub fn probe_file_signature(path: &Path) -> std::io::Result<Option<Signature>> {
    let mut file = File::open(path)?;
    let mut prefix = [0u8; 10];
    let read = file.read(&mut prefix)?;
    let head = &prefix[..read];
    let skip = id3v2_len(head).unwrap_or(0);
    if skip > 0 {
        file.seek(SeekFrom::Start(skip))?;
    } else {
        file.seek(SeekFrom::Start(0))?;
    }
    let mut head = vec![0u8; SIGNATURE_PROBE_LEN];
    let read = file.read(&mut head)?;
    head.truncate(read);
    Ok(signature_of(&head))
}

fn has_extension(ext: &str, list: &[&str]) -> bool {
    list.iter().any(|known| known.eq_ignore_ascii_case(ext))
}

/// 扩展名是不是音频文件（不看引擎放不放得出来）。
pub fn is_audio_extension(ext: &str) -> bool {
    has_extension(ext, AUDIO_EXTENSIONS)
}

/// 扩展名对应的编码引擎解不解得出来。不认识的扩展名按「能解」算。
/// 能进曲库的都已经被 [`AUDIO_EXTENSIONS`] 筛过一遍，这里只负责挑出已知解不了的那几个。
pub fn is_decodable_extension(ext: &str) -> bool {
    !has_extension(ext, UNSUPPORTED_EXTENSIONS)
}

/// 扩展名是否只有装上外部解码插件才可播（当前只有 `tak`）。
pub fn needs_decoder_plugin(ext: &str) -> bool {
    PLUGIN_DECODABLE
        .iter()
        .any(|(known, _)| known.eq_ignore_ascii_case(ext))
}

/// 进程级的「插件能解的格式」集合。
///
/// 可播性判定散落在列表行、队列、首页、分析入口等十几处，逐处传参会让调用链全部改签名。
/// 插件启停本来就是进程级状态，放在这里比穿参更诚实；读路径只是一次 `RwLock` 读。
fn plugin_decodable_slot() -> &'static std::sync::RwLock<HashSet<String>> {
    static SLOT: std::sync::OnceLock<std::sync::RwLock<HashSet<String>>> =
        std::sync::OnceLock::new();
    SLOT.get_or_init(|| std::sync::RwLock::new(HashSet::new()))
}

/// 由装配层在插件启用或停用后刷新。空集合表示没有任何解码插件可用。
pub fn install_plugin_decodable(formats: impl IntoIterator<Item = String>) {
    if let Ok(mut slot) = plugin_decodable_slot().write() {
        *slot = formats
            .into_iter()
            .map(|format| format.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|format| !format.is_empty())
            .collect();
    }
}

/// 扩展名是否由已启用的解码插件覆盖。
#[must_use]
pub fn is_plugin_decodable(ext: &str) -> bool {
    plugin_decodable_slot()
        .read()
        .is_ok_and(|slot| slot.contains(&ext.to_ascii_lowercase()))
}

/// 当前已启用的插件解码格式快照，供测试与日志使用。
#[must_use]
pub fn plugin_decodable_snapshot() -> HashSet<String> {
    plugin_decodable_slot()
        .read()
        .map_or_default(|slot| slot.clone())
}

/// 引导文案里点名的解码器名。未收录的扩展名回退为常见写法的大写形式。
pub fn decoder_plugin_label(ext: &str) -> String {
    PLUGIN_DECODABLE
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(ext))
        .map_or_else(
            || ext.to_ascii_uppercase(),
            |(_, label)| (*label).to_owned(),
        )
}

/// 扩展名是不是歌本文件。
pub fn is_cue_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(CUE_EXTENSION))
}

pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(is_audio_extension)
}

/// 折成绝对且词法规范的路径。必须做在入库之前。`TrackId` 是路径哈希，相对路径落盘之后
/// 换个目录启动会把整个曲库当成失效剔掉。规范失败退回原值。
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 把选中的路径摊平成音频文件列表。目录递归展开，结果排序去重，扫描顺序稳定。
pub fn collect_audio_paths(inputs: &[PathBuf]) -> Vec<PathBuf> {
    collect_audio_paths_with(inputs, true)
}

/// 可选不递归。导入「待整理」目录时只收直接子项，不带子目录。
pub fn collect_audio_paths_with(inputs: &[PathBuf], recursive: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    // `WalkDir` 的深度以 0 为基。0 表示输入目录本身（由下文 `is_file()` 排除），1 表示其直接子项。
    let depth = if recursive { usize::MAX } else { 1 };

    for input in inputs {
        let input = &absolute(input);
        if input.is_dir() {
            for entry in WalkDir::new(input)
                .follow_links(false)
                .max_depth(depth)
                .into_iter()
                .filter_map(Result::ok)
            {
                if entry.file_type().is_file() && is_audio_file(entry.path()) {
                    out.push(entry.into_path());
                }
            }
        } else if input.is_file() && is_audio_file(input) {
            out.push(input.clone());
        }
    }

    out.sort();
    out.dedup();
    out
}

/// 逐首读元数据、按 `chunk` 分批回调，让 UI 先显示前一批；阻塞函数，调用方负责放到后台线程。
/// 单首失败退化成按路径推断，不中断整批；串行是刻意的，机械硬盘并发读取会争用磁头。
pub fn scan_into_tracks<F>(paths: Vec<PathBuf>, chunk: usize, on_chunk: F) -> usize
where
    F: FnMut(Vec<Track>),
{
    scan_into_tracks_with(paths, chunk, ScanContext::default(), on_chunk)
}

/// 一次扫描的输入清单。未被 `.cue` 认领的音频文件、歌本文件，以及被认领的音频路径。
///
/// 认领必须在扫描前算清楚。一份 `.cue` 与其镜像音频是两个文件，但只应产出 N 条子轨，
/// 不能再额外产出「整轨」那一首。
#[derive(Clone, Debug, Default)]
pub struct ScanPlan {
    pub audio: Vec<PathBuf>,
    pub cues: Vec<PathBuf>,
    /// 已被有效 `.cue` 认领的音频文件（绝对路径）。
    pub claimed: HashSet<PathBuf>,
}

/// 目录级扫描清单。单次 `WalkDir` 同时收集音频与 `.cue`，按文件父目录分组后解析歌本。
///
/// `.cue` 与音频的配对用同一套四级容错匹配（见 [`crate::cue::resolve_audio`]），
/// 认领成功的音频从 [`ScanPlan::audio`] 里剔除。孤儿 `.cue`（解压了歌本却没音频）
/// 只记日志，不进曲库。
#[must_use]
pub fn plan_scan(inputs: &[PathBuf], recursive: bool) -> ScanPlan {
    let mut audio: Vec<PathBuf> = Vec::new();
    let mut cues: Vec<PathBuf> = Vec::new();
    let depth = if recursive { usize::MAX } else { 1 };

    for input in inputs {
        let input = &absolute(input);
        if input.is_dir() {
            for entry in WalkDir::new(input)
                .follow_links(false)
                .max_depth(depth)
                .into_iter()
                .filter_map(Result::ok)
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.into_path();
                if is_audio_file(&path) {
                    audio.push(path);
                } else if is_cue_file(&path) {
                    cues.push(path);
                }
            }
        } else if input.is_file() {
            if is_audio_file(input) {
                audio.push(input.clone());
            } else if is_cue_file(input) {
                cues.push(input.clone());
            }
        }
    }

    audio.sort();
    audio.dedup();
    cues.sort();
    cues.dedup();

    let mut claimed: HashSet<PathBuf> = HashSet::new();
    for cue in &cues {
        let Ok(sheet) = crate::cue::read(cue) else {
            continue;
        };
        // 只有能展开出子轨的歌本才算认领。坏歌本不得把音频从曲库里藏起来。
        let entries = crate::cue::expand(cue, &sheet);
        if entries.is_empty() {
            log::debug!("跳过无法展开的歌本：{}", cue.display());
            continue;
        }
        for entry in entries {
            claimed.insert(entry.audio);
        }
    }

    audio.retain(|path| !claimed.contains(path));
    ScanPlan {
        audio,
        cues,
        claimed,
    }
}

/// 扫描时用得上的三份外部信息。
#[derive(Clone, Copy, Default)]
pub struct ScanContext<'a> {
    /// 库内已有的艺术家名单，名字对得上时文件名推断的方向会稳得多。
    pub known_artists: Option<&'a HashSet<String>>,
    /// 已在库的曲目及其指纹。指纹没变的整段跳过，不再解析标签。
    pub cached: Option<&'a HashMap<TrackId, CachedStamp>>,
    /// 全目录重复段统计，见 [`sibling_index`]。调用方预切路径分批调用时注入，
    /// 不注入则按本次调用的 paths 自算，预切片或只传新增文件都会割裂同目录信号。
    pub siblings: Option<&'a HashMap<PathBuf, Siblings>>,
}

/// 一条已入库曲目的指纹组合。CUE 子轨要同时比对音频与 `.cue`：
/// 只改歌本、音频一个字节没动，也必须刷新。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CachedStamp {
    pub audio: FileStamp,
    /// 子轨所属 `.cue` 的指纹；非 CUE 曲目为 `None`。
    pub cue: Option<FileStamp>,
}

impl CachedStamp {
    /// 与磁盘现值比对。任一侧指纹缺失都视为「变了」，宁可多读一遍。
    #[must_use]
    pub fn matches(&self, audio: &FileStamp, cue: Option<&FileStamp>) -> bool {
        if !self.audio.matches(audio) {
            return false;
        }
        match (self.cue.as_ref(), cue) {
            (None, None) => true,
            (Some(cached), Some(current)) => cached.matches(current),
            _ => false,
        }
    }
}

/// 见 [`scan_into_tracks`]。返回实际读取的曲目数，与扫描到的文件数不是一回事。
#[allow(clippy::implicit_hasher)]
pub fn scan_into_tracks_with<F>(
    paths: Vec<PathBuf>,
    chunk: usize,
    scan: ScanContext<'_>,
    mut on_chunk: F,
) -> usize
where
    F: FnMut(Vec<Track>),
{
    let chunk = chunk.max(1);
    // 分组统计只处理字符串，不访问磁盘。先全算完再读，避免为「同目录一致性」重扫每批目录。
    // 调用方预切 paths 时必须注入覆盖全目录的索引，否则各片自行统计会切散同目录信号。
    let owned_siblings;
    let siblings = if let Some(injected) = scan.siblings {
        injected
    } else {
        owned_siblings = sibling_index(&paths);
        &owned_siblings
    };
    let mut buffer = Vec::with_capacity(chunk);
    let mut total = 0;

    for path in paths {
        // 文件一个字节都没变时，标签解析整段可以省掉。一次 stat 换一次完整的容器解析。
        // 指纹缺失（旧版本写入的存档，或 stat 失败）一律视为「已变更」，宁可多读一遍。
        let untouched = scan
            .cached
            .and_then(|cached| cached.get(&TrackId::from_path(&path)))
            .is_some_and(|cached| cached.matches(&FileStamp::of(&path), None));
        if untouched {
            continue;
        }

        let folder = FolderContext {
            known_artists: scan.known_artists,
            siblings: siblings.get(parent_of(&path)),
        };
        let track = read_track_in(&path, &folder).unwrap_or_else(|_| infer(&path, &folder));
        buffer.push(track);
        total += 1;

        if buffer.len() >= chunk {
            on_chunk(std::mem::take(&mut buffer));
            buffer.reserve(chunk);
        }
    }

    if !buffer.is_empty() {
        on_chunk(buffer);
    }

    total
}

/// 按 [`ScanPlan`] 扫描。先展开歌本，再收剩余音频。
///
/// 外置 `.cue` 认领的音频不再产出整轨那一首；未被认领的音频先尝试内嵌 `CUESHEET`，
/// 没有才按单文件读；每首产出前比对 `(音频指纹, cue 指纹)`，都没变就跳过。
/// 返回实际读出的曲目数。
#[allow(clippy::implicit_hasher)]
pub fn scan_plan_into_tracks_with<F>(
    plan: &ScanPlan,
    chunk: usize,
    scan: ScanContext<'_>,
    mut on_chunk: F,
) -> usize
where
    F: FnMut(Vec<Track>),
{
    let chunk = chunk.max(1);
    let mut buffer = Vec::with_capacity(chunk);
    let mut total = 0usize;

    let mut sink = |tracks: Vec<Track>, buffer: &mut Vec<Track>, total: &mut usize| {
        for track in tracks {
            if let Some(cached) = scan.cached.and_then(|cached| cached.get(&track.id)) {
                let cue_stamp = track.source.cue_stamp();
                if cached.matches(&track.stamp, cue_stamp.as_ref()) {
                    continue;
                }
            }
            buffer.push(track);
            *total += 1;
            if buffer.len() >= chunk {
                on_chunk(std::mem::take(buffer));
                buffer.reserve(chunk);
            }
        }
    };

    // 歌本先扫。同一目录的 `.cue` 有时比音频还多，先让它们占好位置。
    for cue in &plan.cues {
        let folder = FolderContext {
            known_artists: scan.known_artists,
            siblings: scan.siblings.and_then(|index| index.get(parent_of(cue))),
        };
        let tracks = crate::metadata::read_cue_tracks(cue, &folder);
        if tracks.is_empty() {
            // 孤儿或畸形歌本。音频回退为普通单文件，不在这里报错。
            log::debug!("歌本未能展开出子轨：{}", cue.display());
            continue;
        }
        sink(tracks, &mut buffer, &mut total);
    }

    for path in &plan.audio {
        // 已缓存且未变动的单轨文件无需再扫内嵌 `CUESHEET`，避免重扫时重复打开大量普通 FLAC。
        let untouched = scan
            .cached
            .and_then(|cached| cached.get(&TrackId::from_path(path)))
            .is_some_and(|cached| cached.matches(&FileStamp::of(path), None));
        if untouched {
            continue;
        }
        let folder = FolderContext {
            known_artists: scan.known_artists,
            siblings: scan.siblings.and_then(|index| index.get(parent_of(path))),
        };
        // 内嵌 `CUESHEET` 优先于「整轨一首」，但低于外置 `.cue`（已被 `plan.claimed` 剔除）。
        let embedded = crate::metadata::read_embedded_cue_tracks(path, &folder);
        if !embedded.is_empty() {
            sink(embedded, &mut buffer, &mut total);
            continue;
        }
        let track = read_track_in(path, &folder).unwrap_or_else(|_| infer(path, &folder));
        sink(vec![track], &mut buffer, &mut total);
    }

    if !buffer.is_empty() {
        on_chunk(buffer);
    }
    total
}

/// 按父目录分组，算出每个目录里「首段与次段」的重复情况，供文件名推断定方向。
fn parent_of(path: &Path) -> &Path {
    path.parent().unwrap_or_else(|| Path::new(""))
}

/// 按父目录预计算重复段统计。调用方预切路径分批扫描时先对**全部**路径算一次，
/// 再经 [`ScanContext::siblings`] 注入每一片；补扫只传新增文件时也要用含已知文件的全量索引。
pub fn sibling_index(paths: &[PathBuf]) -> HashMap<PathBuf, Siblings> {
    let mut groups: HashMap<&Path, Vec<&str>> = HashMap::new();
    for path in paths {
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        groups.entry(parent_of(path)).or_default().push(stem);
    }
    groups
        .into_iter()
        .map(|(dir, stems)| (dir.to_path_buf(), Siblings::of(stems)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_common_containers() {
        assert!(is_audio_file(Path::new("/a/b/song.MP3")));
        assert!(is_audio_file(Path::new("/a/b/song.flac")));
        assert!(is_audio_file(Path::new("/a/b/song.m4a")));
        assert!(!is_audio_file(Path::new("/a/b/cover.jpg")));
        assert!(!is_audio_file(Path::new("/a/b/noextension")));
    }

    /// 解不了的格式仍然是音频文件。要能进库、出现在列表里（置灰），只是不能播。
    #[test]
    fn unsupported_formats_are_still_audio_files() {
        for ext in UNSUPPORTED_EXTENSIONS {
            let path = format!("/a/b/song.{ext}");
            assert!(is_audio_file(Path::new(&path)), "{ext} 应当仍能入库");
            assert!(!is_decodable_extension(ext), "{ext} 不该被判成能播");
        }
    }

    #[test]
    fn every_unsupported_extension_is_one_we_say_we_recognise() {
        let strays: Vec<&&str> = UNSUPPORTED_EXTENSIONS
            .iter()
            .filter(|ext| !is_audio_extension(ext))
            .collect();
        assert!(
            strays.is_empty(),
            "这些扩展名既不在 AUDIO_EXTENSIONS 里，写进 UNSUPPORTED_EXTENSIONS 就没有意义：{strays:?}"
        );
    }

    #[test]
    fn the_unsupported_set_matches_what_the_engine_lacks() {
        assert_eq!(
            UNSUPPORTED_EXTENSIONS,
            if cfg!(windows) {
                &["tak"][..]
            } else {
                &["wma", "asf", "tak"][..]
            },
            "改这张表之前先确认解码链路（见 UNSUPPORTED_EXTENSIONS 的文档）。\
             新增解码器后要同时把它从这里去掉"
        );
    }

    #[test]
    fn extension_lookup_ignores_case() {
        for ext in ["MP1", "mp2", "CaF", "aifc", "WebM", "mkv"] {
            assert!(is_audio_extension(ext) && is_decodable_extension(ext));
        }
        assert!(!is_audio_extension("wvc"));
        assert!(is_audio_extension("FLAC"));
        assert!(is_audio_extension("Wma"));
        assert_eq!(is_decodable_extension("WMA"), cfg!(windows));
        for ext in ["dsf", "dff", "dsdiff", "mpc", "mpp", "mp+"] {
            assert!(is_audio_extension(ext) && is_decodable_extension(ext));
        }
        assert!(is_decodable_extension("APE"));
        assert!(is_decodable_extension("Wv"));
        assert!(is_decodable_extension("Opus"));
        assert!(is_decodable_extension("Mp3"));
        assert!(is_decodable_extension("mka"), "Matroska 有格式解析器");
        assert!(is_decodable_extension("alac"), "ALAC 有解码器");
        assert!(
            is_decodable_extension("aac"),
            "ADTS 有格式解析器 + AAC 解码器"
        );
    }

    /// 魔数表要认全四类，少认一类就等于放过改了名的文件。
    /// 它们会被通用引擎的探测当成能播，结果不是报错，是噪声。
    #[test]
    fn the_signature_table_covers_every_format_we_special_case() {
        let mut ogg_opus = b"OggS".to_vec();
        ogg_opus.resize(OGG_FIRST_PACKET_OFFSET, 0);
        ogg_opus.extend_from_slice(b"OpusHead");

        for (head, want) in [
            (b"MAC \x0a\x0b".to_vec(), Signature::Ape),
            (b"wvpk\x04\x05".to_vec(), Signature::WavPack),
            (ASF_HEADER_GUID.to_vec(), Signature::Wma),
            (b"DSD ".to_vec(), Signature::Dsd),
            (b"FRM812345678DSD ".to_vec(), Signature::Dsd),
            (b"MPCK".to_vec(), Signature::Musepack),
            (b"MP+".to_vec(), Signature::Musepack),
            (ogg_opus, Signature::Opus),
        ] {
            let read = &head[..head.len().min(SIGNATURE_PROBE_LEN)];
            assert_eq!(
                signature_of(read),
                Some(want),
                "这份文件头应当被认成 {want:?}"
            );
        }
    }

    #[test]
    fn every_signature_has_a_label() {
        for (signature, want) in [
            (Signature::Ape, "APE"),
            (Signature::WavPack, "WavPack"),
            (Signature::Opus, "Opus"),
            (Signature::Wma, "WMA / ASF"),
        ] {
            assert_eq!(signature.label(), want);
        }
    }

    #[test]
    fn the_probe_length_covers_the_longest_signature() {
        assert!(
            SIGNATURE_PROBE_LEN >= OGG_FIRST_PACKET_OFFSET + b"OpusHead".len(),
            "读进来的文件头要装得下偏移 {OGG_FIRST_PACKET_OFFSET} 处的 OpusHead"
        );
    }

    /// 调用方按 chunk 预切路径再分批调用时，注入全目录索引后推断必须与整批一致。
    /// 65 首「标题 - 艺术家」命名的无标签文件里，第 65 首单独成片时仍应依据全目录
    /// 统计认出尾段是艺术家，而不是退回位置先验把标题当艺术家。
    #[test]
    fn pre_slicing_paths_must_not_change_filename_inference() {
        let dir =
            std::env::temp_dir().join(format!("capstan-sibling-repro-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建复现目录");
        let mut paths = Vec::new();
        for i in 0..65 {
            let name = if i == 64 {
                "65 - NewA - SameArtist.wav".to_owned()
            } else {
                format!("{:02} - Song{:02} - SameArtist.wav", i + 1, i)
            };
            let path = dir.join(name);
            std::fs::write(&path, wav_bytes()).expect("写复现 WAV");
            paths.push(path);
        }

        let mut whole = Vec::new();
        scan_into_tracks_with(paths.clone(), 64, ScanContext::default(), |chunk| {
            whole.extend(chunk);
        });
        let index = sibling_index(&paths);
        let mut sliced = Vec::new();
        for slice in paths.chunks(64) {
            let context = ScanContext {
                siblings: Some(&index),
                ..ScanContext::default()
            };
            scan_into_tracks_with(slice.to_vec(), 64, context, |chunk| {
                sliced.extend(chunk);
            });
        }
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(whole.len(), 65);
        assert_eq!(sliced.len(), 65);
        let whole_last = whole.last().expect("整批末首");
        let sliced_last = sliced.last().expect("切片末首");
        assert_eq!(
            whole_last.artist.as_deref(),
            Some("SameArtist"),
            "全目录统计应当认出尾段是艺术家"
        );
        assert_eq!(
            (sliced_last.artist.as_deref(), sliced_last.title.as_str()),
            (whole_last.artist.as_deref(), whole_last.title.as_str()),
            "预切片不该改变同一目录的推断结果"
        );
    }

    /// 补扫只传新增文件时，注入含已知文件的全量索引后，新增曲目的推断必须与
    /// 「整目录都在 paths 里、已知曲目按指纹跳过」一致，因为重复信号来自已有文件。
    #[test]
    fn rescan_with_injected_index_matches_whole_directory_inference() {
        let dir = std::env::temp_dir().join(format!("capstan-rescan-repro-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建复现目录");
        let names = [
            "01 - Song00 - SameArtist.wav",
            "02 - Song01 - SameArtist.wav",
            "03 - NewA - SameArtist.wav",
        ];
        let paths: Vec<PathBuf> = names.iter().map(|name| dir.join(name)).collect();
        for path in &paths {
            std::fs::write(path, wav_bytes()).expect("写复现 WAV");
        }
        let cached: HashMap<TrackId, CachedStamp> = paths[..2]
            .iter()
            .map(|path| {
                (
                    TrackId::from_path(path),
                    CachedStamp {
                        audio: FileStamp::of(path),
                        cue: None,
                    },
                )
            })
            .collect();

        let mut whole = Vec::new();
        let context = ScanContext {
            cached: Some(&cached),
            ..ScanContext::default()
        };
        scan_into_tracks_with(paths.clone(), 8, context, |chunk| whole.extend(chunk));

        let index = sibling_index(&paths);
        let mut fresh_only = Vec::new();
        let context = ScanContext {
            cached: Some(&cached),
            siblings: Some(&index),
            ..ScanContext::default()
        };
        scan_into_tracks_with(vec![paths[2].clone()], 8, context, |chunk| {
            fresh_only.extend(chunk);
        });
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(whole.len(), 1, "已知曲目靠指纹跳过，只应读新增那一首");
        assert_eq!(fresh_only.len(), 1);
        assert_eq!(
            (
                fresh_only[0].artist.as_deref(),
                fresh_only[0].title.as_str()
            ),
            (whole[0].artist.as_deref(), whole[0].title.as_str()),
            "补扫注入全量索引后推断应与整目录一致"
        );
        assert_eq!(whole[0].artist.as_deref(), Some("SameArtist"));
    }

    /// 极短静音 WAV，仅需 lofty 能解析容器；用例只关心文件名推断。
    fn wav_bytes() -> Vec<u8> {
        let data = 1600u32;
        let mut buf = Vec::with_capacity(44 + data as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&8000u32.to_le_bytes());
        buf.extend_from_slice(&16000u32.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data.to_le_bytes());
        buf.resize(44 + data as usize, 0);
        buf
    }

    #[test]
    fn normal_headers_are_never_recognised() {
        let mut ogg_vorbis = b"OggS".to_vec();
        ogg_vorbis.resize(OGG_FIRST_PACKET_OFFSET, 0);
        ogg_vorbis.push(0x01); // 段表，包长
        ogg_vorbis.extend_from_slice(b"vorbis");

        for head in [
            b"RIFF\x24\x08\x00\x00WAVEfmt ".to_vec(),
            b"fLaC\x00\x00\x00\x22".to_vec(),
            b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec(),
            b"FORM\x00\x00\x08\x00AIFF".to_vec(),
            ogg_vorbis,
        ] {
            assert!(
                signature_of(&head).is_none(),
                "这份文件头该交给通用引擎：{head:?}"
            );
        }
    }

    /// 只有 `OpusHead` 不够，必须同时是 Ogg 容器；短头与空头都不该 panic。
    #[test]
    fn opus_needs_both_the_ogg_container_and_the_packet() {
        let mut lone = b"XXXX".to_vec();
        lone.resize(OGG_FIRST_PACKET_OFFSET, 0);
        lone.extend_from_slice(b"OpusHead");
        assert!(
            signature_of(&lone).is_none(),
            "不是 Ogg 容器就不该按 Opus 认"
        );

        assert!(signature_of(b"OggS").is_none(), "太短不该 panic");
        assert!(signature_of(b"").is_none(), "空文件头不该 panic");
    }

    #[test]
    fn scan_chunks_are_complete_and_counted() {
        let paths: Vec<PathBuf> = (0..7)
            .map(|i| PathBuf::from(format!("/nonexistent/{i}.flac")))
            .collect();

        let mut chunks: Vec<usize> = Vec::new();
        let total = scan_into_tracks(paths, 3, |c| chunks.push(c.len()));

        assert_eq!(total, 7);
        assert_eq!(chunks, vec![3, 3, 1], "分批应当覆盖全部且不重不漏");
    }

    #[test]
    fn missing_files_fall_back_instead_of_failing() {
        let paths = vec![PathBuf::from("/nonexistent/夜航西飞.flac")];
        let mut titles = Vec::new();
        scan_into_tracks(paths, 10, |c| titles.extend(c.into_iter().map(|t| t.title)));
        assert_eq!(titles, vec!["夜航西飞"], "读不出标签时应当用文件名兜底");
    }

    /// 一个目录里十首都是「标题 - 艺术家」写法时，根据重复出现的一侧重置方向判定。
    /// 单个文件无法提供这一信号，因此分批扫描不能割裂目录统计。
    #[test]
    fn 同目录里重复的那一侧被认成艺术家() {
        let dir = std::env::temp_dir().join("mp-scan-direction");
        let mut tracks = Vec::new();
        let paths: Vec<PathBuf> = ["七里香 - 周杰伦", "十年 - 周杰伦", "富士山下 - 周杰伦"]
            .iter()
            .map(|name| dir.join(format!("{name}.flac")))
            .collect();

        // 分三批处理。目录统计必须在分批之前完成，否则每批仅有一个文件，无法判定哪一侧重复。
        scan_into_tracks(paths, 1, |chunk| tracks.extend(chunk));

        for track in &tracks {
            assert_eq!(
                track.artist.as_deref(),
                Some("周杰伦"),
                "《{}》的歌手认错了",
                track.title
            );
        }
        assert_eq!(tracks[0].title, "七里香");
    }

    /// 反过来写的时候不能被同一条规则带偏。
    #[test]
    fn 常规写法不会被一致性规则反过来() {
        let dir = std::env::temp_dir().join("mp-scan-direction-2");
        let mut tracks = Vec::new();
        let paths: Vec<PathBuf> = ["周杰伦 - 七里香", "周杰伦 - 十年"]
            .iter()
            .map(|name| dir.join(format!("{name}.flac")))
            .collect();

        scan_into_tracks(paths, 8, |chunk| tracks.extend(chunk));

        assert_eq!(tracks[0].artist.as_deref(), Some("周杰伦"));
        assert_eq!(tracks[0].title, "七里香");
    }

    /// 文件一个字节都没变时，整段标签解析都该省掉。这是重导大目录时避免界面卡顿的关键。
    #[test]
    fn 指纹没变的文件不再读标签() {
        let dir = std::env::temp_dir().join(format!("mp-scan-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let file = dir.join("a.flac");
        std::fs::write(&file, b"not really audio").expect("建临时文件");

        // 第一次读。内容不是音频，会退化成按路径推断，但指纹照样记得下来。
        let mut first = Vec::new();
        scan_into_tracks(vec![file.clone()], 8, |chunk| first.extend(chunk));
        assert_eq!(first.len(), 1);

        let cached: HashMap<TrackId, CachedStamp> = first
            .iter()
            .map(|track| {
                (
                    track.id,
                    CachedStamp {
                        audio: track.stamp,
                        cue: None,
                    },
                )
            })
            .collect();
        assert!(
            cached.values().any(|stamp| stamp.audio.modified.is_some()),
            "文件在就应当记下时间戳"
        );

        // 第二次。指纹没变，一首都不该读。
        let context = ScanContext {
            known_artists: None,
            cached: Some(&cached),
            siblings: None,
        };
        let mut second = Vec::new();
        let total =
            scan_into_tracks_with(vec![file.clone()], 8, context, |chunk| second.extend(chunk));
        assert_eq!(total, 0, "指纹没变却还是把标签读了一遍");
        assert!(second.is_empty());

        // 内容变了，必须重读。
        std::fs::write(&file, b"definitely not the same bytes").expect("改写临时文件");
        let total = scan_into_tracks_with(vec![file.clone()], 8, context, |_| {});
        assert_eq!(total, 1, "文件变了却没重读");

        // 不传指纹（=「重读全部标签」）时，即使文件没动过也要读。
        let forced = ScanContext {
            known_artists: None,
            cached: None,
            siblings: None,
        };
        let total = scan_into_tracks_with(vec![file], 8, forced, |_| {});
        assert_eq!(total, 1, "不看指纹时每一首都得重读");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn collect_ignores_missing_paths() {
        assert!(collect_audio_paths(&[PathBuf::from("/definitely/not/here")]).is_empty());
    }

    #[test]
    fn collected_paths_are_absolute_and_normalised() {
        let dir = std::env::temp_dir().join(format!("mp-scan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let file = dir.join("song.flac");
        std::fs::write(&file, b"").expect("建临时文件");

        let detour = dir.join(".").join("sub").join("..").join("song.flac");
        assert_ne!(
            detour, file,
            "绕路写法在字面上必须确实不同，否则这条测试什么都没测"
        );

        let found = collect_audio_paths(&[detour, file.clone()]);
        assert_eq!(
            found,
            vec![file],
            "绕路写法应与直接路径折成同一条：{found:?}"
        );
        assert!(found[0].is_absolute());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn relative_inputs_expand_against_the_cwd() {
        let abs = absolute(Path::new("song.flac"));
        assert!(abs.is_absolute(), "相对路径必须被展开：{abs:?}");
        assert_eq!(abs.file_name().unwrap(), "song.flac");
        assert!(!abs.to_string_lossy().contains(".."));
    }
}
