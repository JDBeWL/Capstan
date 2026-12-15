use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::time::Duration;

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::prelude::Accessor;
use lofty::probe::Probe;
use lofty::tag::ItemKey;

use crate::cover_scan;
use crate::cue::{self, CueEntry};
use crate::error::{CoreError, Result};
use crate::filename::{self, FolderContext};
use crate::tag_lite::{self, LiteTag};
use crate::tak_meta;
use crate::track::{AudioInfo, FieldSource, FieldSources, FileStamp, Track, TrackId, TrackSource};
use crate::tta_meta;

/// 内嵌封面的原始字节。解码成位图是渲染层的事，内核只负责把字节拿出来。
#[derive(Clone, Debug)]
pub struct Cover {
    pub data: Vec<u8>,
    pub mime: Option<String>,
}

/// 读一首曲目。没有同目录上下文时走这条。目录提示仍然生效（它只依赖路径），
/// 但无法取得「同目录内哪一侧重复」这一信号。
pub fn read_track(path: &Path) -> Result<Track> {
    read_track_in(path, &FolderContext::default())
}

/// 读取一首曲目及同目录上下文。字段按「标签 → 文件名 → 目录名」三级依次后备，
/// 标签优先，标签缺失的字段才从文件名推断；三级均无结果时留空，不使用占位值。
pub fn read_track_in(path: &Path, folder: &FolderContext<'_>) -> Result<Track> {
    // lofty 不认识 TTA 与 TAK。这两个容器的头与标签由本 crate 直接读，
    // 既避免扫描时把整份文件交给通用探测，也让「插件未装也能入库」成立。
    match extension_of(path).as_deref() {
        Some("wma" | "asf") => {
            let mut track = infer(path, folder);
            if let Some(meta) = crate::asf::read(path) {
                track.audio = meta.info;
                track.duration = meta.duration;
                apply_lite_tag(&mut track, &meta.tag);
            }
            track.external_cover = external_cover_for(path, false);
            return Ok(track);
        }
        // DSF 交由 lofty 读取，保留内嵌 ID3 标签和封面。
        Some("dff" | "dsdiff") => {
            let mut track = infer(path, folder);
            if let Some((audio, duration)) = dsd_info(path) {
                track.audio = audio;
                track.duration = Some(duration);
            }
            track.external_cover = external_cover_for(path, false);
            return Ok(track);
        }
        Some("tta") => return Ok(read_tta_track(path, folder)),
        Some("tak") => return Ok(read_tak_track(path, folder)),
        _ => {}
    }

    let tagged = Probe::open(path)
        .map_err(|source| CoreError::Tag {
            path: path.to_path_buf(),
            source,
        })?
        .read()
        .map_err(|source| CoreError::Tag {
            path: path.to_path_buf(),
            source,
        })?;

    // 采样规格来自容器与流头而不是标签。`> 0` 的过滤是把「库返回 0」当成「没读到」。
    let props = tagged.properties();
    let duration: Duration = props.duration();
    let audio = AudioInfo {
        sample_rate: props.sample_rate().filter(|rate| *rate > 0),
        bit_depth: props.bit_depth().filter(|bits| *bits > 0),
        bitrate: props.overall_bitrate().filter(|rate| *rate > 0),
    };
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());

    // 先以路径与文件名填充，再用标签覆盖；标签缺失的字段保留推断值。
    let mut track = infer(path, folder);

    if let Some(title) = clean(tag.and_then(Accessor::title)) {
        title.clone_into(&mut track.title);
        track.sources.title = FieldSource::Tag;
    }
    if let Some(artist) = clean(tag.and_then(Accessor::artist)) {
        track.artist = Some(artist);
        track.sources.artist = FieldSource::Tag;
    }
    if let Some(album) = clean(tag.and_then(Accessor::album)) {
        track.album = Some(album);
        track.sources.album = FieldSource::Tag;
    }
    track.track_no = pick_track_no(tag.and_then(Accessor::track), track.track_no);

    if let Some(tag) = tag {
        track.album_artist = clean_ref(tag.get_string(ItemKey::AlbumArtist));
        track.disc_no = tag.get_string(ItemKey::DiscNumber).and_then(leading_number);
        track.year = tag
            .get_string(ItemKey::Year)
            .or_else(|| tag.get_string(ItemKey::RecordingDate))
            .and_then(leading_year);
    }
    track.album_artist = track.album_artist.or_else(|| folder_album_artist(path));

    track.duration = Some(duration).filter(|d| !d.is_zero());
    track.has_cover = tag.is_some_and(|tag| !tag.pictures().is_empty());
    track.audio = audio;
    track.bpm_tag = tag.and_then(read_bpm_tag);
    track.external_cover = external_cover_for(path, track.has_cover);

    Ok(track)
}

/// 完全不读文件内容，只按路径与文件名造一条曲目。
/// 两条路会用到它。标签读失败（坏 ID3、整块标签缺失），以及 [`read_track_in`] 的初始稿。
pub fn infer(path: &Path, folder: &FolderContext<'_>) -> Track {
    let dirs = filename::hints_for(path);
    let stem = stem_of(path);
    let guess = filename::guess(&stem, dirs, folder);

    let (title, title_source) = match &guess {
        Some(guess) => (guess.title.clone(), FieldSource::Filename),
        None => (stem, FieldSource::Filename),
    };

    let (artist, artist_source) = match guess.as_ref().and_then(|guess| guess.artist.clone()) {
        Some(artist) => (Some(artist), FieldSource::Filename),
        None => (dirs.artist.map(ToOwned::to_owned), FieldSource::Folder),
    };
    let track_no = guess.as_ref().and_then(|guess| guess.track_no);

    let (mut album, mut album_source) = match guess.as_ref().and_then(|guess| guess.album.clone()) {
        Some(album) => (Some(album), FieldSource::Filename),
        None => (dirs.album.map(ToOwned::to_owned), FieldSource::Folder),
    };

    // 父目录同时被推断为艺术家和专辑，说明它是艺术家目录而非专辑目录，
    // 如 `周杰伦/周杰伦 - 七里香.flac`。据此构造同名专辑没有意义。
    if album == artist {
        album = None;
    }

    // TLMC 目录名里的社团、年份与干净专辑名。只在看起来像 TLMC 命名时才覆盖，
    // 普通曲库目录保持原有推断，见 [`filename::tlmc_hints`]。
    let tlmc = filename::tlmc_hints(path);
    if let Some(cleaned) = tlmc.album {
        album = Some(cleaned);
        album_source = FieldSource::Folder;
    }

    Track {
        id: TrackId::from_path(path),
        path: path.to_path_buf(),
        source: TrackSource::Local,
        temporary: false,
        title,
        artist,
        album,
        track_no,
        duration: None,
        has_cover: false,
        audio: AudioInfo::default(),
        sources: FieldSources {
            title: title_source,
            artist: artist_source,
            album: album_source,
        },
        // 读这一首时的指纹。唯一一次 stat 在这里做，扫描器只负责拿它和现值比。
        stamp: FileStamp::of(path),
        bpm_tag: None,
        album_artist: tlmc.album_artist,
        disc_no: tlmc.disc_no,
        year: tlmc.year,
        external_cover: None,
    }
}

/// 目录名给的社团名，供标签缺 `ALBUMARTIST` 时兜底。
fn folder_album_artist(path: &Path) -> Option<String> {
    filename::tlmc_hints(path).album_artist
}

/// 内嵌封面缺失时才找外置图。同名图优先，其次正面关键字，最后浅扫图包目录。
fn external_cover_for(path: &Path, has_embedded: bool) -> Option<std::path::PathBuf> {
    external_cover_for_cue(path, None, has_embedded)
}

/// 为普通音轨或 CUE 子轨查找外置封面。先匹配音频同名图，其次 `.cue` 同名图，
/// 再按封面关键字、图包目录与分碟上级目录回退。
fn external_cover_for_cue(
    audio_path: &Path,
    cue_path: Option<&Path>,
    has_embedded: bool,
) -> Option<std::path::PathBuf> {
    if has_embedded {
        return None;
    }
    let dir = audio_path.parent()?;
    let audio_stem = audio_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned());
    let cue_stem = cue_path
        .and_then(Path::file_stem)
        .map(|stem| stem.to_string_lossy().into_owned());
    let mut stems: Vec<&str> = Vec::with_capacity(2);
    if let Some(stem) = audio_stem.as_deref() {
        stems.push(stem);
    }
    if let Some(stem) = cue_stem.as_deref()
        && audio_stem
            .as_deref()
            .is_none_or(|existing| !existing.eq_ignore_ascii_case(stem))
    {
        stems.push(stem);
    }
    cover_scan::detect_for(dir, &stems)
}

fn dsd_info(path: &Path) -> Option<(AudioInfo, Duration)> {
    let file = std::fs::File::open(path).ok()?;
    let bytes = file.metadata().ok()?.len();
    let reader = dsd_file::DsdReader::new(std::io::BufReader::new(file)).ok()?;
    let rate = reader.sample_rate();
    let secs = reader.sample_count() as f64 / f64::from(rate);
    let duration = Duration::try_from_secs_f64(secs)
        .ok()
        .filter(|d| !d.is_zero())?;
    Some((
        AudioInfo {
            sample_rate: Some(rate),
            bit_depth: Some(1),
            bitrate: Some((bytes as f64 * 8.0 / secs / 1000.0).round() as u32),
        },
        duration,
    ))
}

fn read_tta_track(path: &Path, folder: &FolderContext<'_>) -> Track {
    let mut track = infer(path, folder);
    let Ok(meta) = tta_meta::read_meta(path) else {
        track.external_cover = external_cover_for(path, false);
        return track;
    };
    apply_lite_tag(&mut track, &meta.tag);
    track.audio = AudioInfo {
        sample_rate: Some(meta.info.sample_rate).filter(|rate| *rate > 0),
        bit_depth: u16_to_u8(meta.info.bit_depth),
        bitrate: meta.info.bitrate(meta.file_bytes),
    };
    track.duration = meta.info.duration();
    track.has_cover = meta.tag.cover.is_some();
    track.external_cover = external_cover_for(path, track.has_cover);
    track
}

fn read_tak_track(path: &Path, folder: &FolderContext<'_>) -> Track {
    let mut track = infer(path, folder);
    let Ok(meta) = tak_meta::read(path) else {
        track.external_cover = external_cover_for(path, false);
        return track;
    };
    apply_lite_tag(&mut track, &meta.tag);
    track.audio = AudioInfo {
        sample_rate: Some(meta.info.sample_rate).filter(|rate| *rate > 0),
        bit_depth: u16_to_u8(meta.info.bit_depth),
        bitrate: meta.info.bitrate(meta.file_bytes),
    };
    track.duration = meta.info.duration();
    track.has_cover = meta.tag.cover.is_some();
    track.external_cover = external_cover_for(path, track.has_cover);
    track
}

fn apply_lite_tag(track: &mut Track, tag: &LiteTag) {
    if let Some(title) = tag
        .title
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        title.clone_into(&mut track.title);
        track.sources.title = FieldSource::Tag;
    }
    if let Some(artist) = tag
        .artist
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        track.artist = Some(artist.to_owned());
        track.sources.artist = FieldSource::Tag;
    }
    if let Some(album) = tag
        .album
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        track.album = Some(album.to_owned());
        track.sources.album = FieldSource::Tag;
    }
    if let Some(no) = tag.track_no {
        track.track_no = Some(no);
    }
    if let Some(value) = tag
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        track.album_artist = Some(value.to_owned());
    }
    if let Some(disc) = tag.disc_no {
        track.disc_no = Some(disc);
    }
    if let Some(year) = tag.year {
        track.year = Some(year);
    }
}

const fn u16_to_u8(value: u16) -> Option<u8> {
    if value == 0 {
        return None;
    }
    Some(if value > u8::MAX as u16 {
        u8::MAX
    } else {
        value as u8
    })
}

/// 只读容器与流头，不解码。给 CUE 子轨统一套规格用。
#[must_use]
pub fn probe_audio_info(path: &Path) -> AudioInfo {
    match extension_of(path).as_deref() {
        Some("wma" | "asf") => crate::asf::read(path).map_or_default(|meta| meta.info),
        Some("dsf" | "dff" | "dsdiff") => dsd_info(path).map_or_default(|info| info.0),
        Some("tta") => tta_meta::read_meta(path).map_or_default(|meta| AudioInfo {
            sample_rate: Some(meta.info.sample_rate).filter(|rate| *rate > 0),
            bit_depth: u16_to_u8(meta.info.bit_depth),
            bitrate: meta.info.bitrate(meta.file_bytes),
        }),
        Some("tak") => {
            tak_meta::read_head(path).map_or_default(|(info, file_bytes, _)| AudioInfo {
                sample_rate: Some(info.sample_rate).filter(|rate| *rate > 0),
                bit_depth: u16_to_u8(info.bit_depth),
                bitrate: info.bitrate(file_bytes),
            })
        }
        _ => Probe::open(path)
            .and_then(lofty::probe::Probe::read)
            .map_or_default(|tagged| {
                let props = tagged.properties();
                AudioInfo {
                    sample_rate: props.sample_rate().filter(|rate| *rate > 0),
                    bit_depth: props.bit_depth().filter(|bits| *bits > 0),
                    bitrate: props.overall_bitrate().filter(|rate| *rate > 0),
                }
            }),
    }
}

/// 容器与流头给出的总时长，不解码。
#[must_use]
pub fn probe_duration(path: &Path) -> Option<Duration> {
    match extension_of(path).as_deref() {
        Some("wma" | "asf") => crate::asf::read(path).and_then(|meta| meta.duration),
        Some("dsf" | "dff" | "dsdiff") => dsd_info(path).map(|info| info.1),
        Some("tta") => tta_meta::read_meta(path)
            .ok()
            .and_then(|meta| meta.info.duration()),
        Some("tak") => tak_meta::read_info(path)
            .ok()
            .and_then(|info| info.duration()),
        _ => Probe::open(path)
            .and_then(lofty::probe::Probe::read)
            .ok()
            .map(|tagged| tagged.properties().duration())
            .filter(|duration| !duration.is_zero()),
    }
}

/// 按需读取封面字节。只在真正需要显示时调用（当前曲目 + 列表可视区）。
pub fn read_cover(path: &Path) -> Result<Option<Cover>> {
    if matches!(extension_of(path).as_deref(), Some("tta" | "tak")) {
        let tag = tag_lite::read(path);
        return Ok(tag.cover.map(|(data, mime)| Cover { data, mime }));
    }

    let tagged = Probe::open(path)
        .map_err(|source| CoreError::Tag {
            path: path.to_path_buf(),
            source,
        })?
        .read()
        .map_err(|source| CoreError::Tag {
            path: path.to_path_buf(),
            source,
        })?;

    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return Ok(None);
    };

    let picture = tag
        .get_picture_type(lofty::picture::PictureType::CoverFront)
        .or_else(|| tag.pictures().first());

    let Some(picture) = picture else {
        return Ok(None);
    };

    Ok(Some(Cover {
        data: picture.data().to_vec(),
        mime: picture.mime_type().map(ToString::to_string),
    }))
}

/// 把一份外置 `.cue` 展开成子轨。`.cue` 读不到、没有对应音频或区间倒挂时返回空，
/// 调用方据此把音频回退成普通单文件。
#[must_use]
pub fn read_cue_tracks(cue_path: &Path, folder: &FolderContext<'_>) -> Vec<Track> {
    if !cue_path.is_file() {
        return Vec::new();
    }
    let Ok(sheet) = cue::read(cue_path) else {
        return Vec::new();
    };
    let entries = cue::expand(cue_path, &sheet);
    build_cue_tracks(cue_path, &sheet, &entries, folder)
}

/// 内嵌文本 `CUESHEET` 展开成子轨。优先级低于外置 `.cue`，见 `cue` 模块文档。
#[must_use]
pub fn read_embedded_cue_tracks(audio_path: &Path, folder: &FolderContext<'_>) -> Vec<Track> {
    let Some(text) = read_embedded_cuesheet(audio_path) else {
        return Vec::new();
    };
    let sheet = cue::parse(&text);
    let entries = cue::embedded_entries(audio_path, &text);
    build_cue_tracks(audio_path, &sheet, &entries, folder)
}

/// 容器内嵌的歌本文本。FLAC 读 `Vorbis Comment`，APE/WavPack/TTA/TAK 读 `APEv2`。
#[must_use]
pub fn read_embedded_cuesheet(path: &Path) -> Option<String> {
    let ext = extension_of(path)?;
    let text = match ext.as_str() {
        "flac" => vorbis_cuesheet(path)?,
        _ => tag_lite::read(path).cuesheet?,
    };
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// 一次探测整轨镜像的音频头、总时长与是否带内嵌封面，供 CUE 展开复用，避免重复打开文件。
#[derive(Clone, Copy, Debug, Default)]
struct AudioHead {
    duration: Option<Duration>,
    info: AudioInfo,
    has_cover: bool,
}

fn probe_audio_head(path: &Path) -> AudioHead {
    match extension_of(path).as_deref() {
        Some("wma" | "asf") => crate::asf::read(path).map_or_default(|meta| AudioHead {
            duration: meta.duration,
            info: meta.info,
            has_cover: false,
        }),
        Some("dff" | "dsdiff") => dsd_info(path).map_or_default(|(info, duration)| AudioHead {
            duration: Some(duration),
            info,
            has_cover: false,
        }),
        Some("tta") => tta_meta::read_meta(path).map_or_default(|meta| AudioHead {
            duration: meta.info.duration(),
            info: AudioInfo {
                sample_rate: Some(meta.info.sample_rate).filter(|rate| *rate > 0),
                bit_depth: u16_to_u8(meta.info.bit_depth),
                bitrate: meta.info.bitrate(meta.file_bytes),
            },
            has_cover: meta.tag.cover.is_some(),
        }),
        Some("tak") => tak_meta::read(path).map_or_default(|meta| AudioHead {
            duration: meta.info.duration(),
            info: AudioInfo {
                sample_rate: Some(meta.info.sample_rate).filter(|rate| *rate > 0),
                bit_depth: u16_to_u8(meta.info.bit_depth),
                bitrate: meta.info.bitrate(meta.file_bytes),
            },
            has_cover: meta.tag.cover.is_some(),
        }),
        _ => Probe::open(path)
            .and_then(lofty::probe::Probe::read)
            .map_or_default(|tagged| {
                let props = tagged.properties();
                let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
                AudioHead {
                    duration: Some(props.duration()).filter(|duration| !duration.is_zero()),
                    info: AudioInfo {
                        sample_rate: props.sample_rate().filter(|rate| *rate > 0),
                        bit_depth: props.bit_depth().filter(|bits| *bits > 0),
                        bitrate: props.overall_bitrate().filter(|rate| *rate > 0),
                    },
                    has_cover: tag.is_some_and(|tag| !tag.pictures().is_empty()),
                }
            }),
    }
}

/// FLAC 的 Vorbis Comment 里找 `CUESHEET=`。只顺序跳过元数据块头，不读音频帧，
/// 避免扫描大体积整轨 FLAC 时把几百 MB 整文件读进内存；超大块（>512 KiB）直接放弃。
fn vorbis_cuesheet(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).ok()?;
    if &magic != b"fLaC" {
        return None;
    }
    // 元数据块链，1 字节（末块标记 | 类型）+ 3 字节大端长度。
    for _ in 0..64 {
        let mut header = [0u8; 4];
        file.read_exact(&mut header).ok()?;
        let last = header[0] & 0x80 != 0;
        let kind = header[0] & 0x7f;
        let len =
            usize::from(header[1]) << 16 | usize::from(header[2]) << 8 | usize::from(header[3]);
        if kind == 4 {
            if len > 512 * 1024 {
                return None;
            }
            let mut body = vec![0u8; len];
            file.read_exact(&mut body).ok()?;
            return parse_vorbis_cuesheet(&body);
        }
        if last {
            return None;
        }
        file.seek(SeekFrom::Current(i64::try_from(len).ok()?))
            .ok()?;
    }
    None
}

fn parse_vorbis_cuesheet(body: &[u8]) -> Option<String> {
    if body.len() > 512 * 1024 {
        return None;
    }
    let vendor_len = read_u32_le(body, 0)? as usize;
    let mut offset = 4 + vendor_len;
    let count = read_u32_le(body, offset)?;
    offset += 4;
    for _ in 0..count.min(4096) {
        let len = read_u32_le(body, offset)? as usize;
        offset += 4;
        let entry = body.get(offset..offset + len)?;
        offset += len;
        let split = entry.iter().position(|byte| *byte == b'=')?;
        let key = entry.get(..split)?;
        let value = entry.get(split + 1..)?;
        if key.eq_ignore_ascii_case(b"cuesheet") {
            let text = String::from_utf8_lossy(value);
            return Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        }
    }
    None
}

fn read_u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn build_cue_tracks(
    cue_path: &Path,
    sheet: &cue::CueSheet,
    entries: &[CueEntry],
    folder: &FolderContext<'_>,
) -> Vec<Track> {
    if entries.is_empty() {
        return Vec::new();
    }
    let embedded = !crate::scanner::is_cue_file(cue_path);
    let cue_stamp = FileStamp::of(cue_path);
    // 一份镜像只探一次容器头（时长、规格、内嵌封面），N 轨共用 1 次 IO。
    let mut heads: HashMap<&Path, AudioHead> = HashMap::new();
    let mut tracks = Vec::with_capacity(entries.len());

    for entry in entries {
        let audio = entry.audio.as_path();
        let head = *heads
            .entry(audio)
            .or_insert_with(|| probe_audio_head(audio));

        let cue_source = if embedded { None } else { Some(cue_path) };
        let mut track = Track::cue(
            audio,
            cue_source,
            entry.number,
            entry.start,
            entry.end,
            cue_stamp,
        );
        track.duration = match entry.end {
            Some(end) => Some(end.saturating_sub(entry.start)),
            None => head.duration.map(|total| total.saturating_sub(entry.start)),
        };
        track.audio = head.info;
        track.has_cover = head.has_cover;
        track.external_cover = external_cover_for_cue(audio, cue_source, head.has_cover);
        // `INDEX 00` 只作展示与未来间隙策略，不参与实际切分。
        if let TrackSource::Cue { pregap_start, .. } = &mut track.source {
            *pregap_start = entry.pregap_start;
        }

        // 标题与艺术家优先取音轨自身标签，其次专辑级，最后退回文件名。
        let stem = audio
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned());
        track.title = entry
            .title
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                sheet
                    .title
                    .as_deref()
                    .map(|album| format!("{album} - {:02}", entry.number))
            })
            .or_else(|| stem.map(|stem| format!("{stem} #{:02}", entry.number)))
            .unwrap_or_else(|| format!("Track {:02}", entry.number));
        track.artist = entry
            .performer
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| sheet.performer.clone());
        track.album = sheet
            .title
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                audio
                    .parent()
                    .and_then(|dir| dir.file_name())
                    .map(|name| name.to_string_lossy().into_owned())
            });
        track.album_artist.clone_from(&sheet.performer);
        track.disc_no = sheet.disc_number;
        track.year = sheet.year();
        track.track_no = Some(u32::from(entry.number));
        track.sources = FieldSources {
            title: FieldSource::Tag,
            artist: FieldSource::Tag,
            album: FieldSource::Tag,
        };
        let _ = folder;
        tracks.push(track);
    }
    tracks
}

fn clean(value: Option<std::borrow::Cow<'_, str>>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn clean_ref(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
}

/// 标签里的音轨号优先；0 视为未填，退回文件名给的编号。
fn pick_track_no(tagged: Option<u32>, filename: Option<u32>) -> Option<u32> {
    tagged.filter(|no| *no > 0).or(filename)
}

/// 解析标签里的 BPM。优先读浮点标签，缺失时退回整数标签；超出合理区间视为无效。
fn read_bpm_tag(tag: &lofty::tag::Tag) -> Option<f32> {
    tag.get_string(ItemKey::Bpm)
        .and_then(parse_bpm)
        .or_else(|| tag.get_string(ItemKey::IntegerBpm).and_then(parse_bpm))
}

fn parse_bpm(raw: &str) -> Option<f32> {
    let trimmed = raw
        .trim()
        .trim_end_matches("BPM")
        .trim_end_matches("bpm")
        .trim();
    let value: f32 = trimmed.parse().ok()?;
    (value.is_finite() && (30.0..=300.0).contains(&value)).then_some(value)
}

/// `3/12` / `3` 取前导数字。碟号也用同一条。
fn leading_number(raw: &str) -> Option<u32> {
    let digits: String = raw
        .chars()
        .skip_while(|ch| !ch.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok().filter(|value| *value > 0)
}

fn leading_year(raw: &str) -> Option<u16> {
    let digits: String = raw.chars().take_while(char::is_ascii_digit).collect();
    digits.get(..4)?.parse().ok().filter(|year| *year > 1000)
}

fn extension_of(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
}

fn stem_of(path: &Path) -> String {
    path.file_stem().map_or_else(
        || path.to_string_lossy().into_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::{infer, pick_track_no};
    use crate::filename::FolderContext;
    use std::path::Path;

    #[test]
    fn 推断时把文件名前缀的音轨号留在字段里() {
        let track = infer(
            Path::new("/music/陈屿/城市漫游/3 - 夜航西飞.flac"),
            &FolderContext::default(),
        );
        assert_eq!(track.title, "夜航西飞");
        assert_eq!(track.track_no, Some(3));
        assert_eq!(track.artist.as_deref(), Some("陈屿"));
        assert_eq!(track.album.as_deref(), Some("城市漫游"));
        assert_eq!(track.album_artist, None);
        assert_eq!(track.disc_no, None);
    }

    #[test]
    fn 没有编号时音轨号为空() {
        let track = infer(
            Path::new("/music/陈屿/城市漫游/夜航西飞.flac"),
            &FolderContext::default(),
        );
        assert_eq!(track.track_no, None);
    }

    #[test]
    fn 标签音轨号优先且零视为未填() {
        assert_eq!(pick_track_no(Some(3), Some(9)), Some(3));
        assert_eq!(pick_track_no(Some(0), Some(9)), Some(9));
        assert_eq!(pick_track_no(None, Some(9)), Some(9));
        assert_eq!(pick_track_no(None, None), None);
    }

    #[test]
    fn tlmc目录名给出社团年份与干净专辑名() {
        let track = infer(
            Path::new(
                "/music/[Alstroemeria Records] EXSERENS (2007.08.17)(tta+cue)/Disc 2/01. Bad Apple.tta",
            ),
            &FolderContext::default(),
        );
        assert_eq!(track.album.as_deref(), Some("EXSERENS"));
        assert_eq!(track.album_artist.as_deref(), Some("Alstroemeria Records"));
        assert_eq!(track.year, Some(2007));
        assert_eq!(track.disc_no, Some(2));
    }

    #[test]
    fn 普通目录不被tlmc规则改动() {
        let track = infer(
            Path::new("/music/陈屿/城市漫游/夜航西飞.flac"),
            &FolderContext::default(),
        );
        assert_eq!(track.album.as_deref(), Some("城市漫游"));
        assert_eq!(track.album_artist, None);
        assert_eq!(track.year, None);
    }
}
