//! 插件页播放与喜欢动作，包括构造播放条目、队列播放、后台流解析与喜欢同步。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use capstan_audio::{ByteStreamSource, CustomSourceFactory, MediaInput, UrlGuard, UrlRefresher};
use capstan_core::Track;
use capstan_plugin_api::{MediaItem, StreamSpec};
use capstan_plugin_host::{OpenedStream, PluginHostManager};

use crate::common::toast::ToastEntity;
use crate::components::plugin_page::{item_album_id, item_artist_links};
use crate::entities::{LibraryEntity, PlaybackEntity};
use crate::platform::*;
use crate::shell::ShellEntity;

use super::super::media::HostCustomByteSource;

const MAX_SESSION_STREAM_ENTRIES: usize = 512;

#[derive(Clone, Debug)]
struct CachedPluginStream {
    epoch: u64,
    cache_dir: PathBuf,
    cache_key: String,
    url: String,
    headers: Vec<(String, String)>,
    format_hint: Option<String>,
    duration_ms: Option<u64>,
    is_hls: bool,
    last_used: u64,
}

static SESSION_STREAM_CACHE: OnceLock<Mutex<HashMap<(String, String), CachedPluginStream>>> =
    OnceLock::new();
static SESSION_STREAM_TICK: AtomicU64 = AtomicU64::new(0);

fn session_stream_cache() -> &'static Mutex<HashMap<(String, String), CachedPluginStream>> {
    SESSION_STREAM_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 清空会话内插件流缓存。切换缓存目录或清理流媒体缓存后，旧条目已不代表磁盘现状。
pub(crate) fn clear_session_stream_cache() {
    session_stream_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

fn next_session_tick() -> u64 {
    SESSION_STREAM_TICK.fetch_add(1, Ordering::Relaxed) + 1
}

/// 生成 HTTP 插件点播流的稳定磁盘缓存键，隔离易变的签名 URL，同时按音质、格式与时长区分版本。
pub(crate) fn plugin_http_cache_key(
    plugin_id: &str,
    item_id: &str,
    format_hint: Option<&str>,
    bitrate_kbps: Option<u32>,
    duration_ms: Option<u64>,
) -> String {
    let fmt = format_hint
        .map(|hint| hint.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|hint| !hint.is_empty())
        .unwrap_or_else(|| "auto".to_owned());
    let br = bitrate_kbps.unwrap_or(0);
    let dur = duration_ms.unwrap_or(0);
    format!("plugin-http:v1:{plugin_id}:{item_id}:{fmt}:{br}:{dur}")
}

/// 生成 HLS 插件点播流的稳定磁盘缓存键。
pub(crate) fn plugin_hls_cache_key(
    plugin_id: &str,
    item_id: &str,
    format_hint: Option<&str>,
    duration_ms: Option<u64>,
) -> String {
    let fmt = format_hint
        .map(|hint| hint.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|hint| !hint.is_empty())
        .unwrap_or_else(|| "auto".to_owned());
    let dur = duration_ms.unwrap_or(0);
    format!("plugin-hls:v1:{plugin_id}:{item_id}:{fmt}:{dur}")
}

fn build_plugin_url_guard(host: &Arc<PluginHostManager>, plugin_id: &str) -> UrlGuard {
    let guard_host = Arc::clone(host);
    let guard_plugin = plugin_id.to_owned();
    let allows_private = host.plugin_allows_private_network(plugin_id);
    UrlGuard::new(move |url: &str| {
        guard_host
            .authorize_plugin_media_url(&guard_plugin, url)
            .map_err(|error| error.to_string())
    })
    .allowing_private_network(allows_private)
}

fn build_plugin_refresher(
    host: &Arc<PluginHostManager>,
    plugin_id: &str,
    item_id: &str,
) -> UrlRefresher {
    let refresh_host = Arc::clone(host);
    let refresh_plugin = plugin_id.to_owned();
    let refresh_item = item_id.to_owned();
    UrlRefresher::new(move || {
        match refresh_host.resolve_stream(&refresh_plugin, &refresh_item, true) {
            Ok(StreamSpec::Http(next)) => Some(next.url),
            Ok(StreamSpec::Hls(next)) => Some(next.playlist_url),
            _ => None,
        }
    })
}

fn record_session_stream(
    plugin_id: &str,
    item_id: &str,
    epoch: u64,
    duration_ms: Option<u64>,
    input: &MediaInput,
) {
    let entry = match input {
        MediaInput::Http {
            url,
            cache_dir,
            cache_key: Some(cache_key),
            headers,
            format_hint,
            live: false,
            ..
        } => CachedPluginStream {
            epoch,
            cache_dir: cache_dir.clone(),
            cache_key: cache_key.clone(),
            url: url.clone(),
            headers: headers.clone(),
            format_hint: format_hint.clone(),
            duration_ms,
            is_hls: false,
            last_used: next_session_tick(),
        },
        MediaInput::Hls {
            url,
            cache_dir,
            cache_key: Some(cache_key),
            headers,
            format_hint,
            live: false,
            ..
        } => CachedPluginStream {
            epoch,
            cache_dir: cache_dir.clone(),
            cache_key: cache_key.clone(),
            url: url.clone(),
            headers: headers.clone(),
            format_hint: format_hint.clone(),
            duration_ms,
            is_hls: true,
            last_used: next_session_tick(),
        },
        _ => return,
    };

    let key = (plugin_id.to_owned(), item_id.to_owned());
    let mut cache = session_stream_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !cache.contains_key(&key)
        && cache.len() >= MAX_SESSION_STREAM_ENTRIES
        && let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, item)| item.last_used)
            .map(|(k, _)| k.clone())
    {
        cache.remove(&oldest);
    }
    cache.insert(key, entry);
}

/// 同会话快速复用，若该曲目已完整落盘且插件配置、登录态未变化，直接走本地缓存，
/// 免去切回上一首时的重复 `/song/url` 解析与网络等待。
fn try_cached_plugin_playback(
    host: &Arc<PluginHostManager>,
    plugin_id: &str,
    item_id: &str,
    base_track: &Track,
) -> Option<(Track, MediaInput)> {
    if base_track.is_live() || !host.is_plugin_enabled(plugin_id) {
        return None;
    }
    let epoch = host.stream_cache_epoch(plugin_id);
    let key = (plugin_id.to_owned(), item_id.to_owned());
    let entry = {
        let mut cache = session_stream_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let found = cache.get_mut(&key)?;
        if found.epoch != epoch {
            cache.remove(&key);
            return None;
        }
        found.last_used = next_session_tick();
        found.clone()
    };

    let url_guard = build_plugin_url_guard(host, plugin_id);
    let input = if entry.is_hls {
        MediaInput::hls(entry.url.clone(), entry.cache_dir)
            .with_cache_key(entry.cache_key)
            .with_headers(entry.headers)
            .with_format_hint(entry.format_hint)
            .with_live(false)
            .with_url_guard(url_guard)
    } else {
        let refresher = build_plugin_refresher(host, plugin_id, item_id);
        MediaInput::http(entry.url.clone(), entry.cache_dir)
            .with_cache_key(entry.cache_key)
            .with_headers(entry.headers)
            .with_format_hint(entry.format_hint)
            .with_live(false)
            .with_url_guard(url_guard)
            .with_refresh(refresher)
    };

    if !input.is_cached() {
        let mut cache = session_stream_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.remove(&key);
        return None;
    }

    let mut track = Track::remote_plugin(
        plugin_id,
        item_id,
        entry.url,
        base_track.title.clone(),
        false,
    )
    .with_plugin_nav(
        base_track.plugin_album_id().map(str::to_owned),
        base_track.plugin_artist_links().to_vec(),
    );
    track.id = base_track.id;
    track.artist.clone_from(&base_track.artist);
    track.album.clone_from(&base_track.album);
    track.track_no = base_track.track_no;
    track.duration = entry
        .duration_ms
        .map(Duration::from_millis)
        .or(base_track.duration);
    if let Some(cover) = base_track.cover_url() {
        track = track.with_cover_url(cover.to_owned());
    }
    Some((track, input))
}

/// 由插件项与打开后的流构建 `Track + MediaInput`（含稳定缓存键、自定义头、403 续签、格式提示与自定义字节流）。
pub(crate) fn build_plugin_playback(
    host: &Arc<PluginHostManager>,
    plugin_id: &str,
    item: &MediaItem,
    opened: OpenedStream,
) -> (Track, MediaInput) {
    let cache_dir = crate::persist::stream_dir()
        .unwrap_or_else(|| std::env::temp_dir().join("capstan-stream-cache"));
    let item_id = item.id.as_str().to_owned();
    let title = item.title.clone();
    let live_hint = item.is_live;

    // 播放线程上复核 HLS 变体、分片与续签地址，避免播放列表文本里的内网地址绕过权限门控。
    // 插件拿到局域网授权时同步放行抓取客户端的 DNS 解析，否则内网域名永远连不上。
    let url_guard = build_plugin_url_guard(host, plugin_id);

    let (url, live, duration_ms, input) = match opened {
        OpenedStream::Http(http) => {
            let live = http.is_live || live_hint;
            let refresher = build_plugin_refresher(host, plugin_id, &item_id);
            let format_hint = http.format_hint.or_else(|| item.format_hint.clone());
            let duration_ms = http.duration_ms.or(item.duration_ms);
            let mut input = MediaInput::http(http.url.clone(), cache_dir)
                .with_headers(http.headers)
                .with_format_hint(format_hint.clone())
                .with_live(live)
                .with_url_guard(url_guard)
                .with_refresh(refresher);
            if !live {
                let cache_key = plugin_http_cache_key(
                    plugin_id,
                    &item_id,
                    format_hint.as_deref(),
                    http.bitrate_kbps,
                    duration_ms,
                );
                input = input.with_cache_key(cache_key);
            }
            (http.url, live, duration_ms, input)
        }
        OpenedStream::Hls(hls) => {
            let live = hls.is_live || live_hint;
            let duration_ms = item.duration_ms;
            let mut input = MediaInput::hls(hls.playlist_url.clone(), cache_dir)
                .with_headers(hls.headers)
                .with_format_hint(item.format_hint.clone())
                .with_live(live)
                .with_url_guard(url_guard);
            if !live {
                let cache_key = plugin_hls_cache_key(
                    plugin_id,
                    &item_id,
                    item.format_hint.as_deref(),
                    duration_ms,
                );
                input = input.with_cache_key(cache_key);
            }
            (hls.playlist_url, live, duration_ms, input)
        }
        OpenedStream::Custom(custom) => {
            let live = custom.live || live_hint;
            let label = format!("plugin://{plugin_id}/{item_id}");
            let format_hint = custom.format_hint.or_else(|| item.format_hint.clone());
            let initial = Mutex::new(Some(custom.reader));
            let reopen_host = Arc::clone(host);
            let reopen_plugin = plugin_id.to_owned();
            let reopen_item = item_id;
            let factory = CustomSourceFactory::new(move || {
                if let Some(reader) = initial
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
                {
                    return Ok(Box::new(HostCustomByteSource(reader)) as Box<dyn ByteStreamSource>);
                }
                match reopen_host.open_stream(&reopen_plugin, &reopen_item, true) {
                    Ok(OpenedStream::Custom(next)) => {
                        Ok(Box::new(HostCustomByteSource(next.reader))
                            as Box<dyn ByteStreamSource>)
                    }
                    Ok(_) => Err(capstan_audio::AudioError::Decode(
                        "插件重开流时不再返回自定义字节流".to_owned(),
                    )),
                    Err(error) => Err(capstan_audio::AudioError::Decode(error.to_string())),
                }
            });
            let input = MediaInput::custom(label.clone(), format_hint, live, factory);
            (label, live, item.duration_ms, input)
        }
    };

    let mut track = Track::remote_plugin(plugin_id, item.id.as_str(), url, title, live)
        .with_plugin_nav(item_album_id(item), item_artist_links(item));
    track.artist.clone_from(&item.artist);
    track.album.clone_from(&item.album);
    track.duration = duration_ms.map(Duration::from_millis);
    if let Some(cover) = &item.cover_url {
        track = track.with_cover_url(cover.clone());
    }
    (track, input)
}

/// 把插件曲目转换成可放进播放队列的临时 `Track`（带稳定 `plugin://<plugin>/<id>` 标识）。
pub(crate) fn track_from_plugin_item(plugin_id: &str, item: &MediaItem) -> Track {
    let mut track = Track::remote_plugin(
        plugin_id,
        item.id.as_str(),
        String::new(),
        item.title.clone(),
        item.is_live,
    )
    .with_plugin_nav(item_album_id(item), item_artist_links(item));
    track.artist.clone_from(&item.artist);
    track.album.clone_from(&item.album);
    track.duration = item.duration_ms.map(Duration::from_millis);
    if let Some(cover) = &item.cover_url {
        track = track.with_cover_url(cover.clone());
    }
    track
}

/// 从插件返回的 `MediaItem.extra["liked"]` 批量同步远程红心状态到运行时收藏集（不写入本地 likes.json）。
pub(crate) fn sync_likes_from_plugin_items_app(
    plugin_id: &str,
    items: &[MediaItem],
    library: &Entity<LibraryEntity>,
    cx: &mut App,
) {
    let updates: Vec<(capstan_core::TrackId, bool)> = items
        .iter()
        .filter_map(|item| {
            let liked = match item.extra.get("liked").map(String::as_str) {
                Some("true") => true,
                Some("false") => false,
                _ => return None,
            };
            let id = track_from_plugin_item(plugin_id, item).id;
            Some((id, liked))
        })
        .collect();
    if updates.is_empty() {
        return;
    }
    library.update(cx, |lib, cx| lib.sync_remote_likes(updates, cx));
}

pub(crate) fn sync_likes_from_plugin_items<V: 'static>(
    plugin_id: &str,
    items: &[MediaItem],
    library: &Entity<LibraryEntity>,
    cx: &mut Context<V>,
) {
    sync_likes_from_plugin_items_app(plugin_id, items, library, cx);
}

/// 统一的插件曲目播放入口（`&mut App` 版本），用当前插件列表整体替换播放队列，再解析并播放选中曲目。
#[allow(clippy::too_many_arguments)]
pub(crate) fn play_plugin_item_in_queue_app(
    host: Arc<PluginHostManager>,
    plugin_id: String,
    item: &MediaItem,
    queue_items: &[MediaItem],
    library: &Entity<LibraryEntity>,
    playback: Entity<PlaybackEntity>,
    toast: Entity<ToastEntity>,
    cx: &mut App,
) {
    sync_likes_from_plugin_items_app(&plugin_id, queue_items, library, cx);
    sync_likes_from_plugin_items_app(&plugin_id, std::slice::from_ref(item), library, cx);
    let tracks: Vec<Track> = if queue_items.is_empty() {
        vec![track_from_plugin_item(&plugin_id, item)]
    } else {
        queue_items
            .iter()
            .map(|entry| track_from_plugin_item(&plugin_id, entry))
            .collect()
    };
    let active_track = track_from_plugin_item(&plugin_id, item);
    let active_id = active_track.id;
    library.update(cx, |lib, cx| {
        lib.replace_with_plugin_queue(tracks, active_id, cx);
    });
    resolve_and_play_plugin_track_app(
        host,
        plugin_id,
        item.id.as_str().to_owned(),
        &active_track,
        playback,
        toast,
        cx,
    );
}

/// 统一的插件曲目播放入口，用当前插件列表整体替换播放队列，再解析并播放选中曲目。
#[allow(clippy::too_many_arguments)]
pub(crate) fn play_plugin_item_in_queue<V: 'static>(
    host: Arc<PluginHostManager>,
    plugin_id: String,
    item: &MediaItem,
    queue_items: &[MediaItem],
    library: &Entity<LibraryEntity>,
    playback: Entity<PlaybackEntity>,
    toast: Entity<ToastEntity>,
    cx: &mut Context<V>,
) {
    play_plugin_item_in_queue_app(
        host,
        plugin_id,
        item,
        queue_items,
        library,
        playback,
        toast,
        cx,
    );
}

/// 队列换曲命中插件曲目时按需解析最新流地址并播放（`&mut App` 版本）。
pub(crate) fn resolve_and_play_plugin_track_app(
    host: Arc<PluginHostManager>,
    plugin_id: String,
    item_id: String,
    base_track: &Track,
    playback: Entity<PlaybackEntity>,
    toast: Entity<ToastEntity>,
    cx: &mut App,
) {
    resolve_and_play_plugin_track_at_app(
        host,
        plugin_id,
        item_id,
        base_track,
        Duration::ZERO,
        playback,
        toast,
        cx,
    );
}

/// 按需解析最新流地址后从指定进度开始播放（用于延迟续播恢复后的首次点击播放）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_and_play_plugin_track_at_app(
    host: Arc<PluginHostManager>,
    plugin_id: String,
    item_id: String,
    base_track: &Track,
    start_position: Duration,
    playback: Entity<PlaybackEntity>,
    toast: Entity<ToastEntity>,
    cx: &mut App,
) {
    // 先领票据再解析，同曲目连点直接复用在途请求，任何其它装载都会推进代次使其失效。
    // 返回的起播进度取最新目标，解析期间拖动进度条会覆盖这里的初始值。
    let Some((ticket, mut target)) = playback.update(cx, |playback, cx| {
        playback.begin_plugin_resolve(&plugin_id, &item_id, start_position, cx)
    }) else {
        return;
    };
    if let Some((track, input)) =
        try_cached_plugin_playback(&host, &plugin_id, &item_id, base_track)
    {
        playback.update(cx, |playback, cx| {
            playback.load_with_input_at(track, input, target, true, cx);
        });
        return;
    }

    let executor = cx.background_executor().clone();
    let plugin_for_open = plugin_id.clone();
    let item_for_open = item_id.clone();
    let item_for_record = item_id.clone();
    let host_for_open = Arc::clone(&host);
    let resolve_epoch = host.stream_cache_epoch(&plugin_id);
    let base_id = base_track.id;
    let base_album_id = base_track.plugin_album_id().map(str::to_owned);
    let base_artist_links = base_track.plugin_artist_links().to_vec();
    let Ok(parsed_id) = capstan_plugin_api::MediaItemId::parse(item_id)
        .or_else(|_| capstan_plugin_api::MediaItemId::parse("track"))
    else {
        // 连兜底 ID 都解析不了时清掉在途标记，避免该曲目之后一直点不动。
        playback.update(cx, |playback, cx| playback.fail_plugin_resolve(ticket, cx));
        return;
    };
    let synthetic = MediaItem {
        id: parsed_id,
        kind: capstan_plugin_api::MediaKind::Track,
        title: base_track.title.clone(),
        subtitle: None,
        artist: base_track.artist.clone(),
        album: base_track.album.clone(),
        duration_ms: base_track.duration.map(|d| d.as_millis() as u64),
        cover_url: base_track.cover_url().map(str::to_owned),
        track_no: base_track.track_no,
        disc_no: None,
        year: None,
        format_hint: None,
        bitrate_kbps: None,
        is_live: base_track.is_live(),
        extra: std::collections::BTreeMap::new(),
    };
    cx.spawn(async move |cx| {
        let result = executor
            .spawn(async move { host_for_open.open_stream(&plugin_for_open, &item_for_open, true) })
            .await;
        cx.update(|cx| {
            // 用户已经切到别的曲目（或又点了别的曲目），这次慢返回的解析结果直接丢弃，
            // 不得覆盖正在播放的 B，也不弹过期错误提示。
            if !playback.read(cx).is_current_async_load(ticket) {
                return;
            }
            match result {
                Ok(opened) => {
                    let (mut track, input) =
                        build_plugin_playback(&host, &plugin_id, &synthetic, opened);
                    track.id = base_id;
                    track = track.with_plugin_nav(base_album_id, base_artist_links);
                    let duration_ms = track
                        .duration
                        .and_then(|d| u64::try_from(d.as_millis()).ok());
                    record_session_stream(
                        &plugin_id,
                        &item_for_record,
                        resolve_epoch,
                        duration_ms,
                        &input,
                    );
                    // 解析期间用户可能拖动过进度条，完成时一律以最新目标起播。
                    if let Some(latest) = playback.read(cx).resolved_plugin_target(ticket) {
                        target = latest;
                    }
                    playback.update(cx, |playback, cx| {
                        playback.load_with_input_at(track, input, target, true, cx);
                    });
                }
                Err(error) => {
                    playback.update(cx, |playback, cx| {
                        playback.fail_plugin_resolve(ticket, cx);
                    });
                    toast.update(cx, |toast, cx| {
                        toast.show_plain(format!("解析播放地址失败：{error}"), cx);
                    });
                }
            }
        });
    })
    .detach();
}

/// 延迟续播或队列换曲命中插件曲目时，按需解析最新流地址并跳转到指定进度后播放。
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_and_play_plugin_track_at<V: 'static>(
    host: Arc<PluginHostManager>,
    plugin_id: String,
    item_id: String,
    base_track: &Track,
    start_position: Duration,
    playback: Entity<PlaybackEntity>,
    toast: Entity<ToastEntity>,
    cx: &mut Context<V>,
) {
    resolve_and_play_plugin_track_at_app(
        host,
        plugin_id,
        item_id,
        base_track,
        start_position,
        playback,
        toast,
        cx,
    );
}

/// 把宿主插件错误提炼为适合 Toast 展示的简明原因，去掉内部操作名前缀。
#[must_use]
pub(crate) fn format_plugin_host_error(error: &capstan_plugin_host::HostError) -> String {
    match error {
        capstan_plugin_host::HostError::Runtime(detail) => {
            if let Some((head, tail)) = detail.split_once(": ")
                && !head.is_empty()
                && head
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                tail.to_owned()
            } else {
                detail.clone()
            }
        }
        other => other.to_string(),
    }
}

/// 根据插件 ID 解析音乐来源显示名，用于红心同步等提示文案。
#[must_use]
pub(crate) fn plugin_display_name(host: &PluginHostManager, plugin_id: &str) -> String {
    host.music_sources()
        .into_iter()
        .find(|source| source.plugin_id == plugin_id)
        .map(|source| source.name)
        .or_else(|| {
            host.list_summaries()
                .into_iter()
                .find(|summary| summary.id == plugin_id)
                .map(|summary| summary.name)
        })
        .unwrap_or_else(|| plugin_id.to_owned())
}

/// 把收藏状态同步回来源账号的「我喜欢的音乐」并弹 Toast 提示；失败时自动回滚远程收藏态。
#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_plugin_like<V: 'static>(
    host: Arc<PluginHostManager>,
    plugin_id: String,
    item_id: String,
    liked: bool,
    track_id: capstan_core::TrackId,
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    toast: Entity<ToastEntity>,
    cx: &mut Context<V>,
) {
    let source_name = plugin_display_name(&host, &plugin_id);
    let executor = cx.background_executor().clone();
    cx.spawn(async move |_, cx| {
        let result = executor
            .spawn(async move { host.sync_like(&plugin_id, &item_id, liked) })
            .await;
        cx.update(|cx| {
            let msg = match result {
                Ok(()) => {
                    let _ = shell.update(cx, ShellEntity::bump_plugin_catalog);
                    if liked {
                        format!("已同步到{source_name}「我喜欢的音乐」")
                    } else {
                        format!("已从{source_name}「我喜欢的音乐」移除")
                    }
                }
                Err(error) => {
                    library.update(cx, |lib, cx| {
                        lib.set_remote_like(track_id, !liked, cx);
                    });
                    format!(
                        "同步到{source_name}喜欢失败：{}",
                        format_plugin_host_error(&error)
                    )
                }
            };
            toast.update(cx, |toast, cx| toast.show_plain(msg, cx));
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{plugin_hls_cache_key, plugin_http_cache_key};

    #[test]
    fn plugin_http_cache_key_is_stable_and_separates_quality_and_trial_duration() {
        let lossless_a = plugin_http_cache_key(
            "community.netease",
            "song:12345",
            Some(".FLAC"),
            Some(999),
            Some(240_000),
        );
        let lossless_b = plugin_http_cache_key(
            "community.netease",
            "song:12345",
            Some("flac"),
            Some(999),
            Some(240_000),
        );
        assert_eq!(lossless_a, lossless_b);

        let standard = plugin_http_cache_key(
            "community.netease",
            "song:12345",
            Some("mp3"),
            Some(128),
            Some(240_000),
        );
        assert_ne!(lossless_a, standard, "切换音质必须对应不同缓存键");

        let vip_trial = plugin_http_cache_key(
            "community.netease",
            "song:12345",
            Some("flac"),
            Some(999),
            Some(30_000),
        );
        assert_ne!(lossless_a, vip_trial, "试听版与完整版必须对应不同缓存键");

        let hls = plugin_hls_cache_key(
            "community.netease",
            "song:12345",
            Some("m4a"),
            Some(240_000),
        );
        assert_ne!(lossless_a, hls);
    }
}
