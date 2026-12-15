//! Capstan 的领域内核，含曲目模型、播放队列语义与目录扫描。
//! 不依赖 GPUI 也不依赖声卡，可脱离窗口与音频设备单测。

mod asf;
pub mod collections;
pub mod cover_scan;
pub mod cue;
pub mod error;
pub mod filename;
pub mod group;
pub mod lyrics;
pub mod metadata;
pub mod playlist;
pub mod roots;
pub mod scanner;
pub mod tag_lite;
pub mod tak_meta;
pub mod track;
pub mod tta_meta;

pub use collections::{Collection, CollectionId, Collections};
pub use cover_scan::detect as detect_external_cover;
pub use cue::{
    CueEntry, CueFile, CueSheet, CueTrack, decode_text as decode_cue_text, expand as expand_cue,
    parse as parse_cue, read as read_cue,
};
pub use error::{CoreError, Result};
pub use filename::{
    DirHints, FolderContext, Guess, Siblings, TlmcHints, artist_key, guess, guess_folder,
    hints_for, tlmc_hints,
};
pub use group::{
    ALBUM_SCOPE_SEPARATOR, ARTIST_SEPARATORS, AlbumGroup, AlbumKey, ArtistGroup, UNKNOWN_ALBUM,
    UNKNOWN_ARTIST, VARIOUS_ARTISTS, album_key, album_key_str, album_matches, album_scope_key,
    album_scope_matches, artist_key_str, artist_keys, artist_keys_str, artist_matches,
    group_by_album, group_by_artist, split_album_scope,
};
pub use lyrics::{
    LoadedSidecar, LyricLine, LyricWord, Lyrics, load_for_audio as load_lyrics_for_audio,
    load_for_audio_with_path as load_lyrics_for_audio_with_path,
    load_for_track as load_lyrics_for_track, sidecar_candidates, sidecar_candidates_for_track,
    sidecar_path, sidecar_path_for_track,
};
pub use metadata::{
    Cover, infer, probe_audio_info, probe_duration, read_cover, read_cue_tracks,
    read_embedded_cue_tracks, read_embedded_cuesheet, read_track, read_track_in,
};
pub use playlist::{
    Advance, OrderMode, PlaybackQueue, Playlist, RepeatMode, SortKey, TrackCatalog,
};
pub use roots::Roots;
pub use scanner::{
    AUDIO_EXTENSIONS, CUE_EXTENSION, CachedStamp, SIGNATURE_PROBE_LEN, ScanContext, ScanPlan,
    Signature, UNSUPPORTED_EXTENSIONS, collect_audio_paths, collect_audio_paths_with,
    decoder_plugin_label, is_audio_extension, is_audio_file, is_cue_file, is_decodable_extension,
    needs_decoder_plugin, plan_scan, probe_file_signature, scan_into_tracks, scan_into_tracks_with,
    scan_plan_into_tracks_with, sibling_index, signature_of,
};
pub use tak_meta::TakInfo;
pub use track::{
    AudioInfo, FieldSource, FieldSources, FileStamp, Quality, Track, TrackId, TrackSource,
    cd_frame_duration, format_duration, same_album_consecutive,
};
pub use tta_meta::TtaInfo;
