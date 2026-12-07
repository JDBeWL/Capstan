//! 插件页播放与喜欢动作：构造播放条目、队列播放、后台流解析与喜欢同步。

use std::sync::{Arc, Mutex, PoisonError};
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

/// 由插件项与打开后的流构建 `Track + MediaInput`（含自定义头、403 续签、格式提示与自定义字节流）。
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

    // 播放线程上复核 HLS 变体/分片与续签地址，避免播放列表文本里的内网地址绕过权限门控。
    // 插件拿到局域网授权时同步放行抓取客户端的 DNS 解析，否则内网域名永远连不上。
    let url_guard = {
        let guard_host = Arc::clone(host);
        let guard_plugin = plugin_id.to_owned();
        let allows_private = host.plugin_allows_private_network(plugin_id);
        UrlGuard::new(move |url: &str| {
            guard_host
                .authorize_plugin_media_url(&guard_plugin, url)
                .map_err(|error| error.to_string())
        })
        .allowing_private_network(allows_private)
    };

    let (url, live, duration_ms, input) = match opened {
        OpenedStream::Http(http) => {
            let live = http.is_live || live_hint;
            let refresh_host = Arc::clone(host);
            let refresh_plugin = plugin_id.to_owned();
            let refresh_item = item_id;
            let refresher = UrlRefresher::new(move || {
                match refresh_host.resolve_stream(&refresh_plugin, &refresh_item, true) {
                    Ok(StreamSpec::Http(next)) => Some(next.url),
                    Ok(StreamSpec::Hls(next)) => Some(next.playlist_url),
                    _ => None,
                }
            });
            let format_hint = http.format_hint.or_else(|| item.format_hint.clone());
            let input = MediaInput::http(http.url.clone(), cache_dir)
                .with_headers(http.headers)
                .with_format_hint(format_hint)
                .with_live(live)
                .with_url_guard(url_guard.clone())
                .with_refresh(refresher);
            (http.url, live, http.duration_ms.or(item.duration_ms), input)
        }
        OpenedStream::Hls(hls) => {
            let live = hls.is_live || live_hint;
            let input = MediaInput::hls(hls.playlist_url.clone(), cache_dir)
                .with_headers(hls.headers)
                .with_format_hint(item.format_hint.clone())
                .with_live(live)
                .with_url_guard(url_guard.clone());
            (hls.playlist_url, live, item.duration_ms, input)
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

/// 从插件返回的 `MediaItem.extra["liked"]` 批量同步远端红心状态到运行时收藏集（不写入本地 likes.json）。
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

/// 统一的插件曲目播放入口（`&mut App` 版本）：用当前插件列表整体替换播放队列，再解析并播放选中曲目。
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

/// 统一的插件曲目播放入口：用当前插件列表整体替换播放队列，再解析并播放选中曲目。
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

/// 队列切歌命中插件曲目时按需解析最新流地址并播放（`&mut App` 版本）。
pub(crate) fn resolve_and_play_plugin_track_app(
    host: Arc<PluginHostManager>,
    plugin_id: String,
    item_id: String,
    base_track: &Track,
    playback: Entity<PlaybackEntity>,
    toast: Entity<ToastEntity>,
    cx: &mut App,
) {
    let executor = cx.background_executor().clone();
    let plugin_for_open = plugin_id.clone();
    let item_for_open = item_id.clone();
    let host_for_open = Arc::clone(&host);
    let base_id = base_track.id;
    let base_album_id = base_track.plugin_album_id().map(str::to_owned);
    let base_artist_links = base_track.plugin_artist_links().to_vec();
    let Ok(parsed_id) = capstan_plugin_api::MediaItemId::parse(item_id)
        .or_else(|_| capstan_plugin_api::MediaItemId::parse("track"))
    else {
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
    // 领取本次后台解析的代次。后续任何一次装载都会推进代次，使旧结果失效。
    let ticket = playback.update(cx, |playback, _| playback.begin_async_load());
    cx.spawn(async move |cx| {
        let result = executor
            .spawn(async move { host_for_open.open_stream(&plugin_for_open, &item_for_open, true) })
            .await;
        cx.update(|cx| {
            // 用户已经切到别的曲目（或又点了别的歌），这次慢返回的解析结果直接丢弃，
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
                    playback.update(cx, |playback, cx| {
                        playback.load_with_input(track, input, true, cx);
                    });
                }
                Err(error) => {
                    toast.update(cx, |toast, cx| {
                        toast.show_plain(format!("解析播放地址失败：{error}"), cx);
                    });
                }
            }
        });
    })
    .detach();
}

/// 队列切歌（上一首/下一首/播完连播/队列面板点选）命中插件曲目时，按需解析最新流地址并播放。
pub(crate) fn resolve_and_play_plugin_track<V: 'static>(
    host: Arc<PluginHostManager>,
    plugin_id: String,
    item_id: String,
    base_track: &Track,
    playback: Entity<PlaybackEntity>,
    toast: Entity<ToastEntity>,
    cx: &mut Context<V>,
) {
    resolve_and_play_plugin_track_app(host, plugin_id, item_id, base_track, playback, toast, cx);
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

/// 把收藏状态同步回来源账号的「我喜欢的音乐」并弹 Toast 提示；失败时自动回滚远端收藏态。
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
