//! 远程媒体输入。点播 HTTP 与 HLS 落成可 seek 的本地磁盘缓存（带 LRU 容量清理与原子写），
//! 直播与未知长度流直接边下边播，不阻断也不占满内存。

mod cache;
mod fetch;
mod guard;
mod hls;
mod sources;

pub use cache::{
    MAX_STREAM_DOWNLOAD_BYTES, STREAM_CACHE_BUDGET, prune_stream_cache, set_stream_cache_budget,
    stream_cache_budget,
};
pub use fetch::{fetch_remote_bytes, fetch_remote_bytes_guarded};
pub use guard::{UrlGuard, UrlRefresher};
pub use sources::{
    BufferedHttpMediaSource, ByteStreamSource, CustomSourceFactory, HlsMediaSource,
    LiveHttpMediaSource, MediaInput,
};

pub(crate) use cache::{STREAM_DOWNLOAD_DEADLINE, prune_stream_cache_keeping, temp_cache_path};
pub(crate) use sources::{
    CancelCheck, CancelReader, ProgressCallback, download_ratio, map_stream_error,
};

#[cfg(test)]
use crate::error::AudioError;
#[cfg(test)]
use cache::{cache_file, stream_to_cache};
#[cfg(test)]
use fetch::fetch_remote_bytes_via;
#[cfg(test)]
use guard::{ensure_media_url, media_client, public_url_guard};
#[cfg(test)]
use hls::{MAX_HLS_SEGMENTS, Playlist, parse_playlist};

#[cfg(test)]
mod tests;
