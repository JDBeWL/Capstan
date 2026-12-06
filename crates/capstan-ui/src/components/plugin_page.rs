//! 插件声明式页面。页面模型来自 WASM 控制面，所有控件仍由宿主按当前主题渲染。
//! 这一层负责把块画出来、管理扫码登录轮询与搜索输入，并把点击翻译成动作或流解析；
//! 远端字节流统一走宿主原生音频引擎，包括自定义请求头、403 短链续签与 `custom-byte-stream`。

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use capstan_audio::{ByteStreamSource, CustomSourceFactory, MediaInput, UrlGuard, UrlRefresher};
use capstan_core::Track;
use capstan_plugin_api::ui::{BannerTone, Block, Card};
use capstan_plugin_api::{MediaItem, MediaKind, StreamSpec};
use capstan_plugin_host::{CustomByteStreamReader, OpenedStream, PluginHostManager};

use crate::common::toast::ToastEntity;
use crate::cover::{CoverCache, CoverCacheEvent};
use crate::entities::{LibraryEntity, PlaybackEntity};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{NavSection, PluginDetailRef, PluginPageRef, ShellEntity};
use crate::theme;

const MIN_POLL_MS: u64 = 500;
const MAX_POLL_MS: u64 = 60_000;
const QR_DISPLAY_PX: f32 = 196.0;
const MAX_IMAGE_DIM: u32 = 1024;
/// 页面可能长时间轮询二维码/图片；缓存必须有上限，否则每张 `RenderImage` 都会长期占着图集。
const QR_CACHE_CAP: usize = 8;
const IMAGE_CACHE_CAP: usize = 24;

/// 把宿主侧 [`CustomByteStreamReader`] 适配为 `capstan-audio` 的 [`ByteStreamSource`]。
struct HostCustomByteSource(Box<dyn CustomByteStreamReader>);

impl Read for HostCustomByteSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for HostCustomByteSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.0.seek(pos)
    }
}

impl ByteStreamSource for HostCustomByteSource {
    fn is_seekable(&self) -> bool {
        self.0.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.0.byte_len()
    }
}

/// 从插件媒体条目的扩展字段中提取专辑节点 ID。
pub(crate) fn item_album_id(item: &MediaItem) -> Option<String> {
    if item.kind == MediaKind::Album {
        return Some(item.id.as_str().to_owned());
    }
    item.extra
        .get("album_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// 从插件媒体条目的扩展字段中提取 `(艺术家名, 远端艺术家 ID)` 列表。
pub(crate) fn item_artist_links(item: &MediaItem) -> Vec<(String, String)> {
    if let Some(raw) = item.extra.get("artist_links")
        && let Ok(parsed) = serde_json::from_str::<Vec<(String, String)>>(raw)
    {
        let links: Vec<(String, String)> = parsed
            .into_iter()
            .filter(|(name, id)| !name.trim().is_empty() && !id.trim().is_empty())
            .collect();
        if !links.is_empty() {
            return links;
        }
    }
    if item.kind == MediaKind::Artist {
        return vec![(item.title.clone(), item.id.as_str().to_owned())];
    }
    if let Some(aid) = item
        .extra
        .get("artist_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let name = crate::components::artist_links::clickable_artists(item.artist.as_deref())
            .into_iter()
            .next()
            .or(item.artist.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&item.title);
        return vec![(name.to_owned(), aid.to_owned())];
    }
    Vec::new()
}

/// 从插件媒体条目按艺术家名匹配对应的远端艺术家节点 ID。
pub(crate) fn item_artist_id_for(item: &MediaItem, name: &str) -> Option<String> {
    let needle = name.trim();
    if needle.is_empty() {
        return None;
    }
    let links = item_artist_links(item);
    if let Some((_, id)) = links
        .iter()
        .find(|(label, _)| label.trim().eq_ignore_ascii_case(needle))
    {
        return Some(id.clone());
    }
    if links.len() == 1 && capstan_core::artist_keys_str(item.artist.as_deref()).len() <= 1 {
        return Some(links[0].1.clone());
    }
    None
}

fn resolve_plugin_display_name(
    plugin_id: &str,
    shell: &Entity<ShellEntity>,
    host: Option<&Arc<PluginHostManager>>,
    cx: &App,
) -> String {
    if let Some(entry) = shell
        .read(cx)
        .music_sources()
        .iter()
        .find(|entry| entry.plugin_id == plugin_id)
    {
        return entry.name.clone();
    }
    if let Some(host) = host {
        return plugin_display_name(host, plugin_id);
    }
    plugin_id.to_owned()
}

/// 打开指定插件中的艺术家详情页；若已知 `node_id` 直接进入，否则后台向插件补查曲目或搜索精确艺术家。
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_plugin_artist(
    plugin_id: String,
    plugin_name: String,
    artist_name: &str,
    known_node_id: Option<String>,
    fallback_track_id: Option<String>,
    host: Option<Arc<PluginHostManager>>,
    shell: Entity<ShellEntity>,
    toast: Option<Entity<ToastEntity>>,
    cx: &mut App,
) {
    let title = artist_name.trim().to_owned();
    if title.is_empty() {
        return;
    }
    if let Some(node_id) = known_node_id.filter(|s| !s.trim().is_empty()) {
        shell.update(cx, |shell, cx| {
            shell.open_plugin_detail(
                PluginDetailRef {
                    plugin_id,
                    plugin_name,
                    node_id,
                    title,
                    subtitle: None,
                    cover_url: None,
                    kind_label: "艺术家".to_owned(),
                },
                cx,
            );
        });
        return;
    }
    let Some(host) = host else {
        if let Some(toast) = toast {
            toast.update(cx, |toast, cx| {
                toast.show_plain(format!("无法定位艺术家「{title}」的来源页面"), cx);
            });
        }
        return;
    };
    let executor = cx.background_executor().clone();
    let pid = plugin_id.clone();
    let pname = plugin_name.clone();
    let query = title.clone();
    cx.spawn(async move |cx| {
        let resolved: Option<(String, String, Option<String>, Option<String>)> = executor
            .spawn(async move {
                if let Some(track_id) = fallback_track_id
                    && let Ok(Some(item)) = host.get_item(&pid, &track_id)
                    && let Some(node_id) = item_artist_id_for(&item, &query)
                {
                    return Some((node_id, query.clone(), None, None));
                }
                let items = host.search_plugin(&pid, &query, 12).ok()?;
                if let Some(exact) = items.iter().find(|item| {
                    item.kind == MediaKind::Artist && item.title.trim().eq_ignore_ascii_case(&query)
                }) {
                    return Some((
                        exact.id.as_str().to_owned(),
                        exact.title.clone(),
                        exact.subtitle.clone(),
                        exact.cover_url.clone(),
                    ));
                }
                if let Some(first) = items.iter().find(|item| item.kind == MediaKind::Artist) {
                    return Some((
                        first.id.as_str().to_owned(),
                        first.title.clone(),
                        first.subtitle.clone(),
                        first.cover_url.clone(),
                    ));
                }
                for item in &items {
                    if let Some(node_id) = item_artist_id_for(item, &query) {
                        return Some((node_id, query.clone(), None, None));
                    }
                }
                None
            })
            .await;
        cx.update(|cx| match resolved {
            Some((node_id, resolved_title, subtitle, cover_url)) => {
                shell.update(cx, |shell, cx| {
                    shell.open_plugin_detail(
                        PluginDetailRef {
                            plugin_id,
                            plugin_name: pname,
                            node_id,
                            title: resolved_title,
                            subtitle,
                            cover_url,
                            kind_label: "艺术家".to_owned(),
                        },
                        cx,
                    );
                });
            }
            None => {
                if let Some(toast) = toast {
                    toast.update(cx, |toast, cx| {
                        toast.show_plain(format!("未在 {pname} 中找到艺术家「{title}」"), cx);
                    });
                }
            }
        });
    })
    .detach();
}

/// 打开指定插件中的专辑详情页；若已知 `node_id` 直接进入，否则后台向插件补查曲目或搜索精确专辑。
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_plugin_album(
    plugin_id: String,
    plugin_name: String,
    album_title: &str,
    artist_hint: Option<String>,
    cover_hint: Option<String>,
    known_node_id: Option<String>,
    fallback_track_id: Option<String>,
    host: Option<Arc<PluginHostManager>>,
    shell: Entity<ShellEntity>,
    toast: Option<Entity<ToastEntity>>,
    cx: &mut App,
) {
    let title = album_title.trim().to_owned();
    if title.is_empty() {
        return;
    }
    if let Some(node_id) = known_node_id.filter(|s| !s.trim().is_empty()) {
        shell.update(cx, |shell, cx| {
            shell.open_plugin_detail(
                PluginDetailRef {
                    plugin_id,
                    plugin_name,
                    node_id,
                    title,
                    subtitle: artist_hint,
                    cover_url: cover_hint,
                    kind_label: "专辑".to_owned(),
                },
                cx,
            );
        });
        return;
    }
    let Some(host) = host else {
        if let Some(toast) = toast {
            toast.update(cx, |toast, cx| {
                toast.show_plain(format!("无法定位专辑《{title}》的来源页面"), cx);
            });
        }
        return;
    };
    let executor = cx.background_executor().clone();
    let pid = plugin_id.clone();
    let pname = plugin_name.clone();
    let query = title.clone();
    let hint_artist = artist_hint.clone();
    let hint_cover = cover_hint.clone();
    cx.spawn(async move |cx| {
        let resolved: Option<(String, String, Option<String>, Option<String>)> = executor
            .spawn(async move {
                if let Some(track_id) = fallback_track_id
                    && let Ok(Some(item)) = host.get_item(&pid, &track_id)
                    && let Some(node_id) = item_album_id(&item)
                {
                    return Some((
                        node_id,
                        item.album.unwrap_or_else(|| query.clone()),
                        item.artist.or(hint_artist),
                        item.cover_url.or(hint_cover),
                    ));
                }
                let items = host.search_plugin(&pid, &query, 12).ok()?;
                if let Some(exact) = items.iter().find(|item| {
                    item.kind == MediaKind::Album && item.title.trim().eq_ignore_ascii_case(&query)
                }) {
                    return Some((
                        exact.id.as_str().to_owned(),
                        exact.title.clone(),
                        exact.artist.clone().or_else(|| exact.subtitle.clone()),
                        exact.cover_url.clone().or(hint_cover),
                    ));
                }
                if let Some(first) = items.iter().find(|item| item.kind == MediaKind::Album) {
                    return Some((
                        first.id.as_str().to_owned(),
                        first.title.clone(),
                        first.artist.clone().or_else(|| first.subtitle.clone()),
                        first.cover_url.clone().or(hint_cover),
                    ));
                }
                for item in &items {
                    if item
                        .album
                        .as_deref()
                        .is_some_and(|alb| alb.trim().eq_ignore_ascii_case(&query))
                        && let Some(node_id) = item_album_id(item)
                    {
                        return Some((
                            node_id,
                            query.clone(),
                            item.artist.clone().or(hint_artist),
                            item.cover_url.clone().or(hint_cover),
                        ));
                    }
                }
                None
            })
            .await;
        cx.update(|cx| match resolved {
            Some((node_id, resolved_title, subtitle, cover_url)) => {
                shell.update(cx, |shell, cx| {
                    shell.open_plugin_detail(
                        PluginDetailRef {
                            plugin_id,
                            plugin_name: pname,
                            node_id,
                            title: resolved_title,
                            subtitle,
                            cover_url,
                            kind_label: "专辑".to_owned(),
                        },
                        cx,
                    );
                });
            }
            None => {
                if let Some(toast) = toast {
                    toast.update(cx, |toast, cx| {
                        toast.show_plain(format!("未在 {pname} 中找到专辑《{title}》"), cx);
                    });
                }
            }
        });
    })
    .detach();
}

/// 统一的曲目艺术家导航入口：本地曲目进本地曲库艺术家页，插件曲目进对应插件的艺术家详情页。
pub(crate) fn open_track_artist(
    track: Option<&Track>,
    artist_name: &str,
    host: Option<Arc<PluginHostManager>>,
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
    toast: Option<&Entity<ToastEntity>>,
    cx: &mut App,
) {
    if let Some(track) = track
        && let Some((plugin_id, item_id)) = track.plugin_origin()
    {
        let plugin_name = resolve_plugin_display_name(plugin_id, shell, host.as_ref(), cx);
        let known_id = track.plugin_artist_id_for(artist_name).map(str::to_owned);
        open_plugin_artist(
            plugin_id.to_owned(),
            plugin_name,
            artist_name,
            known_id,
            Some(item_id.to_owned()),
            host,
            shell.clone(),
            toast.cloned(),
            cx,
        );
        return;
    }
    crate::shell::enter_scope_from_here(
        crate::entities::Scope::Artist(artist_name.to_owned()),
        shell,
        library,
        cx,
    );
}

/// 统一的曲目专辑导航入口：本地曲目进本地曲库专辑页，插件曲目进对应插件的专辑详情页。
pub(crate) fn open_track_album(
    track: Option<&Track>,
    album_title: &str,
    host: Option<Arc<PluginHostManager>>,
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
    toast: Option<&Entity<ToastEntity>>,
    cx: &mut App,
) {
    if let Some(track) = track
        && let Some((plugin_id, item_id)) = track.plugin_origin()
    {
        let plugin_name = resolve_plugin_display_name(plugin_id, shell, host.as_ref(), cx);
        let known_id = track.plugin_album_id().map(str::to_owned);
        open_plugin_album(
            plugin_id.to_owned(),
            plugin_name,
            album_title,
            track.artist.clone(),
            track.cover_url().map(str::to_owned),
            known_id,
            Some(item_id.to_owned()),
            host,
            shell.clone(),
            toast.cloned(),
            cx,
        );
        return;
    }
    crate::shell::enter_scope_from_here(
        crate::entities::Scope::Album(album_title.to_owned()),
        shell,
        library,
        cx,
    );
}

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
    let url_guard = {
        let guard_host = Arc::clone(host);
        let guard_plugin = plugin_id.to_owned();
        UrlGuard::new(move |url: &str| {
            guard_host
                .authorize_plugin_media_url(&guard_plugin, url)
                .map_err(|error| error.to_string())
        })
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
    cx.spawn(async move |cx| {
        let result = executor
            .spawn(async move { host_for_open.open_stream(&plugin_for_open, &item_for_open, true) })
            .await;
        cx.update(|cx| match result {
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

/// 宽格自适应列封面：宽度 `w_full()`、高度 `height`，内部请求固定档位缩略图避免缩放时重复解码。
fn remote_cover_fill(
    covers: &Entity<CoverCache>,
    cover_url: Option<&str>,
    height: f32,
    radius: f32,
    fallback: Glyph,
    cx: &mut App,
) -> AnyElement {
    let bucket = 200.0;
    let cell = div()
        .flex_none()
        .w_full()
        .h(px(height))
        .rounded(px(radius))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::elevated())
        .text_color(theme::text_faint());

    let Some(url) = cover_url.filter(|url| !url.trim().is_empty()) else {
        return cell
            .child(icon_inherit(fallback, (height * 0.36).clamp(18., 36.)))
            .into_any_element();
    };
    if let Some(image) = covers.read(cx).ready_remote(url, bucket) {
        return cell
            .child(
                img(ImageSource::Render(image))
                    .size_full()
                    .rounded(px(radius))
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element();
    }
    if !covers.read(cx).is_remote_missing(url, bucket) {
        let url_owned = url.to_owned();
        covers.update(cx, |covers, cx| {
            covers.request_remote(url_owned, bucket, cx);
        });
    }
    if let Some(image) = covers.read(cx).fallback_ready_remote(url, bucket) {
        return cell
            .child(
                img(ImageSource::Render(image))
                    .size_full()
                    .rounded(px(radius))
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element();
    }
    if covers.read(cx).is_remote_loading(url, bucket) {
        return cell
            .child(div().size_full().rounded(px(radius)).bg(theme::elevated()))
            .into_any_element();
    }
    cell.child(icon_inherit(fallback, (height * 0.36).clamp(18., 36.)))
        .into_any_element()
}

/// 把任意远程封面按需渲染为圆角缩略图；加载中或缺失时显示简洁占位。
pub(crate) fn remote_cover_thumb(
    covers: &Entity<CoverCache>,
    cover_url: Option<&str>,
    size: f32,
    radius: f32,
    fallback: Glyph,
    cx: &mut App,
) -> AnyElement {
    let cell = div()
        .flex_none()
        .size(px(size))
        .rounded(px(radius))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::elevated())
        .text_color(theme::text_faint());

    let Some(url) = cover_url.filter(|url| !url.trim().is_empty()) else {
        return cell
            .child(icon_inherit(fallback, (size * 0.42).clamp(13., 28.)))
            .into_any_element();
    };
    if let Some(image) = covers.read(cx).ready_remote(url, size) {
        return cell
            .child(
                img(ImageSource::Render(image))
                    .size_full()
                    .rounded(px(radius))
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element();
    }
    if !covers.read(cx).is_remote_missing(url, size) {
        let url_owned = url.to_owned();
        covers.update(cx, |covers, cx| {
            covers.request_remote(url_owned, size, cx);
        });
    }
    if let Some(image) = covers.read(cx).fallback_ready_remote(url, size) {
        return cell
            .child(
                img(ImageSource::Render(image))
                    .size_full()
                    .rounded(px(radius))
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element();
    }
    if covers.read(cx).is_remote_loading(url, size) {
        return cell
            .child(crate::common::cover::skeleton(size, radius))
            .into_any_element();
    }
    cell.child(icon_inherit(fallback, (size * 0.42).clamp(13., 28.)))
        .into_any_element()
}

pub struct PluginPageView {
    host: Option<Arc<PluginHostManager>>,
    playback: Entity<PlaybackEntity>,
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    covers: Entity<CoverCache>,
    toast: Entity<ToastEntity>,
    search_input: Entity<InputState>,
    search_query: Option<String>,
    search_action_id: String,
    blocks: Arc<[Block]>,
    page_cache: HashMap<(String, String), Vec<Block>>,
    last_catalog_revision: u64,
    loaded_key: Option<(String, String)>,
    loading: bool,
    error: Option<String>,
    task: Option<Task<()>>,
    poll_task: Option<Task<()>>,
    qr_cache: HashMap<u64, (Arc<RenderImage>, u32)>,
    image_cache: HashMap<u64, (Arc<RenderImage>, u32, u32)>,
    scroll: ScrollHandle,
    self_ref: WeakEntity<Self>,
    _subs: Vec<Subscription>,
}

impl PluginPageView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host: Option<Arc<PluginHostManager>>,
        playback: Entity<PlaybackEntity>,
        library: Entity<LibraryEntity>,
        shell: Entity<ShellEntity>,
        covers: Entity<CoverCache>,
        toast: Entity<ToastEntity>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索歌曲、歌手或专辑…"));
        let shell_sub = cx.observe(&shell, |this, shell, cx| {
            let still_here = shell.read(cx).nav_section() == NavSection::PluginPage;
            if !still_here {
                this.poll_task = None;
            }
            cx.notify();
        });
        let cover_sub = cx.subscribe(&covers, |_, _, _: &CoverCacheEvent, cx| cx.notify());
        let lib_sub = cx.observe(&library, |_, _, cx| cx.notify());
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        let input_sub = cx.subscribe(&search_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_search(cx);
            }
        });
        let last_catalog_revision = shell.read(cx).plugin_catalog_revision();
        Self {
            host,
            playback,
            library,
            shell,
            covers,
            toast,
            search_input,
            search_query: None,
            search_action_id: String::new(),
            blocks: Arc::from([]),
            page_cache: HashMap::new(),
            last_catalog_revision,
            loaded_key: None,
            loading: false,
            error: None,
            task: None,
            poll_task: None,
            qr_cache: HashMap::new(),
            image_cache: HashMap::new(),
            scroll: ScrollHandle::new(),
            self_ref: cx.entity().downgrade(),
            _subs: {
                let mut subs = vec![shell_sub, cover_sub, lib_sub, input_sub];
                subs.extend(change_subs);
                subs
            },
        }
    }

    fn current(&self, cx: &App) -> Option<PluginPageRef> {
        self.shell.read(cx).plugin_page().cloned()
    }

    /// 当前页变化或插件目录代次推进时同步渲染；已有内存缓存时秒开不闪烁。
    fn sync(&mut self, cx: &mut Context<Self>) {
        let revision = self.shell.read(cx).plugin_catalog_revision();
        if revision != self.last_catalog_revision {
            self.last_catalog_revision = revision;
            self.page_cache.clear();
            if let Some(page) = self.current(cx) {
                let key = (page.plugin_id.clone(), page.page_id.clone());
                let show_loading = self.loaded_key.as_ref() != Some(&key) || self.blocks.is_empty();
                self.loaded_key = Some(key);
                let query = self.search_query.clone();
                self.fetch_page(page.plugin_id, page.page_id, query, show_loading, false, cx);
                return;
            }
        }
        let Some(page) = self.current(cx) else {
            self.poll_task = None;
            return;
        };
        let key = (page.plugin_id.clone(), page.page_id.clone());
        if self.loaded_key.as_ref() == Some(&key) {
            return;
        }
        self.loaded_key = Some(key.clone());
        self.search_query = None;
        self.search_action_id.clear();
        self.qr_cache.clear();
        self.image_cache.clear();
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.poll_task = None;
        if let Some(cached) = self.page_cache.get(&key).cloned() {
            self.loading = false;
            self.error = None;
            self.update_search_action(&cached);
            self.blocks = Arc::from(cached);
            self.schedule_poll_if_needed(cx);
            return;
        }
        self.fetch_page(page.plugin_id, page.page_id, None, true, false, cx);
    }

    fn fetch_page(
        &mut self,
        plugin_id: String,
        page_id: String,
        query: Option<String>,
        show_loading: bool,
        force_refresh: bool,
        cx: &mut Context<Self>,
    ) {
        if show_loading {
            self.loading = true;
            self.error = None;
        }
        let Some(host) = self.host.clone() else {
            self.loading = false;
            self.poll_task = None;
            self.error = Some("插件运行时未启用".to_owned());
            cx.notify();
            return;
        };
        let expected_key = (plugin_id.clone(), page_id.clone());
        let cacheable = query.is_none();
        let executor = cx.background_executor().clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    if force_refresh {
                        let _ = host.invoke_ui_action(&plugin_id, "refresh_cache", "");
                    }
                    host.render_page(&plugin_id, &page_id, None, query.as_deref())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.loaded_key.as_ref() != Some(&expected_key) {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(blocks) => {
                        this.update_search_action(&blocks);
                        for block in &blocks {
                            if let Block::TrackTable { items } = block {
                                sync_likes_from_plugin_items(
                                    &expected_key.0,
                                    items,
                                    &this.library,
                                    cx,
                                );
                            }
                        }
                        if cacheable && active_poll_interval_ms(&blocks).is_none() {
                            this.page_cache.insert(expected_key.clone(), blocks.clone());
                        }
                        this.blocks = Arc::from(blocks);
                        this.error = None;
                        this.schedule_poll_if_needed(cx);
                        if force_refresh {
                            let rev = this.shell.update(cx, ShellEntity::bump_plugin_catalog);
                            this.last_catalog_revision = rev;
                        }
                    }
                    Err(error) => {
                        if show_loading {
                            this.blocks = Arc::from([]);
                        }
                        this.poll_task = None;
                        this.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        }));
        if show_loading {
            cx.notify();
        }
    }

    fn update_search_action(&mut self, blocks: &[Block]) {
        self.search_action_id = blocks
            .iter()
            .find_map(|block| match block {
                Block::SearchBar { action_id, .. } => Some(action_id.clone()),
                _ => None,
            })
            .unwrap_or_default();
    }

    /// 检测到任意 `QrCode` / `Image` 区块声明 `poll_interval_ms` 时，挂上静默定时刷新任务；
    /// 切走页面或区块不再要求轮询（例如扫码登录完成）时自动撤销。
    fn schedule_poll_if_needed(&mut self, cx: &mut Context<Self>) {
        let Some(interval_ms) = active_poll_interval_ms(&self.blocks) else {
            self.poll_task = None;
            return;
        };
        if self.shell.read(cx).nav_section() != NavSection::PluginPage {
            self.poll_task = None;
            return;
        }
        let Some(expected_key) = self.loaded_key.clone() else {
            self.poll_task = None;
            return;
        };
        let executor = cx.background_executor().clone();
        self.poll_task = Some(cx.spawn(async move |this, cx| {
            executor.timer(Duration::from_millis(interval_ms)).await;
            let _ = this.update(cx, |this, cx| {
                if this.shell.read(cx).nav_section() != NavSection::PluginPage
                    || this.loaded_key.as_ref() != Some(&expected_key)
                {
                    this.poll_task = None;
                    return;
                }
                let query = this.search_query.clone();
                this.fetch_page(expected_key.0, expected_key.1, query, false, false, cx);
            });
        }));
    }

    /// 插件启停、登录或退出账号后作废页面缓存，下次进入或仍在页内时自动重新拉取。
    pub fn invalidate_cache(&mut self, cx: &mut Context<Self>) {
        self.loaded_key = None;
        self.page_cache.clear();
        self.qr_cache.clear();
        self.image_cache.clear();
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.poll_task = None;
        if self.shell.read(cx).nav_section() == NavSection::PluginPage {
            self.sync(cx);
        }
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.current(cx) else {
            return;
        };
        let key = (page.plugin_id.clone(), page.page_id.clone());
        self.page_cache.clear();
        self.loaded_key = Some(key);
        let query = self.search_query.clone();
        self.fetch_page(page.plugin_id, page.page_id, query, true, true, cx);
    }

    fn refresh_after_action(&mut self, action_id: &str, cx: &mut Context<Self>) {
        let Some(page) = self.current(cx) else {
            return;
        };
        let key = (page.plugin_id.clone(), page.page_id.clone());
        self.page_cache.remove(&key);
        self.loaded_key = Some(key);
        let query = self.search_query.clone();
        let show_loading = self.blocks.is_empty();
        self.fetch_page(page.plugin_id, page.page_id, query, show_loading, false, cx);
        if matches!(action_id, "refresh_cache" | "logout") {
            self.page_cache.clear();
            let rev = self.shell.update(cx, ShellEntity::bump_plugin_catalog);
            self.last_catalog_revision = rev;
        }
    }

    fn submit_search(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.current(cx) else {
            return;
        };
        let text = self.search_input.read(cx).value().trim().to_owned();
        self.search_query = (!text.is_empty()).then_some(text.clone());
        if self.search_action_id.is_empty() {
            let query = self.search_query.clone();
            self.fetch_page(page.plugin_id, page.page_id, query, true, false, cx);
        } else {
            let action_id = self.search_action_id.clone();
            self.action(page.plugin_id, action_id, text, cx);
        }
    }

    fn play_in_queue(
        &mut self,
        plugin_id: String,
        item: &MediaItem,
        queue_items: &[MediaItem],
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        play_plugin_item_in_queue(
            host,
            plugin_id,
            item,
            queue_items,
            &self.library,
            self.playback.clone(),
            self.toast.clone(),
            cx,
        );
    }

    fn sync_like(
        &mut self,
        plugin_id: String,
        item_id: String,
        liked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let track_id =
            Track::remote_plugin(&plugin_id, &item_id, String::new(), String::new(), false).id;
        self.library
            .update(cx, |lib, cx| lib.set_remote_like(track_id, liked, cx));
        sync_plugin_like(
            host,
            plugin_id,
            item_id,
            liked,
            track_id,
            self.library.clone(),
            self.shell.clone(),
            self.toast.clone(),
            cx,
        );
    }

    fn play_collection(&mut self, plugin_id: String, node_id: &str, cx: &mut Context<Self>) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let executor = cx.background_executor().clone();
        let library = self.library.clone();
        let playback = self.playback.clone();
        let toast = self.toast.clone();
        let plugin_for_browse = plugin_id.clone();
        let node_for_browse = node_id.to_owned();
        let host_for_browse = Arc::clone(&host);
        cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    host_for_browse.browse_items(&plugin_for_browse, &node_for_browse, 0)
                })
                .await;
            let _ = this.update(cx, |_, cx| match result {
                Ok(items) if !items.is_empty() => {
                    let first = items[0].clone();
                    play_plugin_item_in_queue(
                        host, plugin_id, &first, &items, &library, playback, toast, cx,
                    );
                }
                Ok(_) => {
                    toast.update(cx, |toast, cx| {
                        toast.show_plain("该合集暂时没有可播放的曲目", cx);
                    });
                }
                Err(error) => {
                    toast.update(cx, |toast, cx| {
                        toast.show_plain(format!("加载播放队列失败：{error}"), cx);
                    });
                }
            });
        })
        .detach();
    }

    fn play_first_table(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        let first_table = self.blocks.iter().find_map(|block| match block {
            Block::TrackTable { items } if !items.is_empty() => Some(items.clone()),
            _ => None,
        });
        if let Some(items) = first_table {
            let first = items[0].clone();
            self.play_in_queue(plugin_id, &first, &items, cx);
        }
    }

    fn open_card_detail(
        &mut self,
        plugin_id: &str,
        card: &Card,
        kind_label: &str,
        cx: &mut Context<Self>,
    ) {
        let plugin_name = self
            .current(cx)
            .map_or_else(|| plugin_id.to_owned(), |page| page.plugin_name);
        let detail = crate::shell::PluginDetailRef {
            plugin_id: plugin_id.to_owned(),
            plugin_name,
            node_id: card.id.clone(),
            title: card.title.clone(),
            subtitle: card.subtitle.clone(),
            cover_url: card.cover_url.clone(),
            kind_label: kind_label.to_owned(),
        };
        self.shell
            .update(cx, |shell, cx| shell.open_plugin_detail(detail, cx));
    }

    fn action(
        &mut self,
        plugin_id: String,
        action_id: String,
        payload: String,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            action_id.as_str(),
            "open_settings" | "open_plugin_settings" | "open_account"
        ) {
            self.shell.update(cx, |shell, cx| {
                shell.open_plugin_center(Some(plugin_id.clone()), cx);
            });
            return;
        }
        if action_id == "play_first_table" {
            self.play_first_table(plugin_id, cx);
            return;
        }
        if action_id == "play_collection" {
            self.play_collection(plugin_id, &payload, cx);
            return;
        }
        if let Some(node_id) = action_id.strip_prefix("play_collection:") {
            self.play_collection(plugin_id, node_id, cx);
            return;
        }
        let Some(host) = self.host.clone() else {
            return;
        };
        let executor = cx.background_executor().clone();
        let toast = self.toast.clone();
        let refresh = cx.entity().downgrade();
        let action_for_refresh = action_id.clone();
        cx.spawn(async move |_, cx| {
            let result = executor
                .spawn(async move { host.invoke_ui_action(&plugin_id, &action_id, &payload) })
                .await;
            cx.update(|cx| {
                if let Err(error) = result {
                    toast.update(cx, |toast, cx| {
                        toast.show_plain(format!("插件动作失败：{error}"), cx);
                    });
                }
                if let Some(view) = refresh.upgrade() {
                    view.update(cx, |this, cx| {
                        this.refresh_after_action(&action_for_refresh, cx);
                    });
                }
            });
        })
        .detach();
    }

    fn cached_qr(&mut self, data: &str, cx: &mut Context<Self>) -> Option<(Arc<RenderImage>, u32)> {
        let key = fnv1a_bytes(data.as_bytes());
        if let Some(entry) = self.qr_cache.get(&key) {
            return Some((Arc::clone(&entry.0), entry.1));
        }
        let rendered = crate::common::qrcode::render_qr_image(data, QR_DISPLAY_PX as u32)?;
        let evicted: Vec<_> = if self.qr_cache.len() >= QR_CACHE_CAP {
            self.qr_cache
                .keys()
                .next()
                .copied()
                .and_then(|key| self.qr_cache.remove(&key))
                .map(|(image, _)| image)
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        self.qr_cache
            .insert(key, (Arc::clone(&rendered.0), rendered.1));
        for image in evicted {
            cx.drop_image(image, None);
        }
        Some(rendered)
    }

    fn cached_image(
        &mut self,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) -> Option<(Arc<RenderImage>, u32, u32)> {
        if bytes.is_empty() {
            return None;
        }
        let key = fnv1a_bytes(bytes);
        if let Some(entry) = self.image_cache.get(&key) {
            return Some((Arc::clone(&entry.0), entry.1, entry.2));
        }
        let decoded = decode_plugin_image(bytes)?;
        let evicted: Vec<_> = if self.image_cache.len() >= IMAGE_CACHE_CAP {
            self.image_cache
                .keys()
                .next()
                .copied()
                .and_then(|key| self.image_cache.remove(&key))
                .map(|(image, _, _)| image)
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        self.image_cache
            .insert(key, (Arc::clone(&decoded.0), decoded.1, decoded.2));
        for image in evicted {
            cx.drop_image(image, None);
        }
        Some(decoded)
    }
}

/// 抽取页面里需要自动轮询的最短间隔（限幅在 500ms..=60s，防止恶意插件把轮询打成死循环）。
fn active_poll_interval_ms(blocks: &[Block]) -> Option<u64> {
    blocks
        .iter()
        .filter_map(|block| match block {
            Block::QrCode {
                poll_interval_ms, ..
            }
            | Block::Image {
                poll_interval_ms, ..
            } => poll_interval_ms.map(u64::from),
            _ => None,
        })
        .min()
        .map(|ms| ms.clamp(MIN_POLL_MS, MAX_POLL_MS))
}

fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn decode_plugin_image(bytes: &[u8]) -> Option<(Arc<RenderImage>, u32, u32)> {
    let dynamic = image::load_from_memory(bytes).ok()?;
    let (w, h) = (dynamic.width(), dynamic.height());
    if w == 0 || h == 0 {
        return None;
    }
    let resized = if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        dynamic.thumbnail(MAX_IMAGE_DIM, MAX_IMAGE_DIM)
    } else {
        dynamic
    };
    let mut rgba = resized.to_rgba8();
    let (out_w, out_h) = (rgba.width(), rgba.height());
    // GPUI 的 Windows 纹理按 BGRA 上传，红蓝通道需对调。
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let frame = image::Frame::new(rgba);
    Some((Arc::new(RenderImage::new([frame])), out_w, out_h))
}

impl Render for PluginPageView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(cx);
        let page = self.current(cx);
        let sibling_pages: Vec<PluginPageRef> = page
            .as_ref()
            .map(|current| {
                self.shell
                    .read(cx)
                    .plugin_pages()
                    .iter()
                    .filter(|entry| entry.plugin_id == current.plugin_id)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let is_active_source = page.as_ref().is_some_and(|current| {
            self.shell.read(cx).active_source().plugin_id() == Some(current.plugin_id.as_str())
        });
        let title = page.as_ref().map_or_else(
            || "插件".to_owned(),
            |page| {
                if is_active_source {
                    page.title.clone()
                } else {
                    page.plugin_name.clone()
                }
            },
        );
        let subtitle = page.as_ref().and_then(|page| {
            if is_active_source {
                Some(page.plugin_name.clone())
            } else {
                (page.title != page.plugin_name && sibling_pages.len() <= 1)
                    .then(|| page.title.clone())
            }
        });
        let customize_plugin = page.as_ref().map(|entry| entry.plugin_id.clone());

        let mut body = div()
            .w_full()
            .max_w(px(theme::CONTENT_MAX_W))
            .mx_auto()
            .px(px(theme::PAGE_PAD))
            .pt(px(theme::GAP_XL))
            .pb(px(theme::GAP_XL * 1.5))
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD));

        body = body.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(theme::FONT_TITLE + 4.0))
                                .font_weight(FontWeight::EXTRA_BOLD)
                                .text_color(theme::text())
                                .child(title),
                        )
                        .when_some(subtitle, |col, subtitle| {
                            col.child(
                                div()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_muted())
                                    .child(subtitle),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .when_some(customize_plugin, |row, plugin_id| {
                            let shell = self.shell.clone();
                            row.child(
                                div()
                                    .id("plugin-page-customize")
                                    .flex_none()
                                    .h(px(30.))
                                    .px(px(theme::GAP_MD))
                                    .rounded(px(theme::radius_sm()))
                                    .border_1()
                                    .border_color(theme::border())
                                    .bg(theme::elevated())
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .cursor_pointer()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_muted())
                                    .hover(|style| {
                                        style.bg(theme::hover()).text_color(theme::text())
                                    })
                                    .on_click(move |_, _, cx| {
                                        shell.update(cx, |shell, cx| {
                                            shell.open_plugin_center(Some(plugin_id.clone()), cx);
                                        });
                                    })
                                    .child(icon_inherit(Glyph::Plugins, 13.))
                                    .child("客制化"),
                            )
                        })
                        .child(
                            div()
                                .id("plugin-page-refresh")
                                .flex_none()
                                .h(px(30.))
                                .px(px(theme::GAP_MD))
                                .rounded(px(theme::radius_sm()))
                                .border_1()
                                .border_color(theme::border())
                                .bg(theme::elevated())
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .cursor_pointer()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                                .on_click(cx.listener(|this, _, _, cx| this.reload(cx)))
                                .child(icon_inherit(Glyph::Refresh, 13.))
                                .child("刷新"),
                        ),
                ),
        );

        if sibling_pages.len() > 1 && !is_active_source {
            let current_page_id = page
                .as_ref()
                .map(|current| current.page_id.as_str())
                .unwrap_or_default();
            let mut tabs = div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(theme::GAP_SM));
            for (index, entry) in sibling_pages.into_iter().enumerate() {
                let active = entry.page_id == current_page_id;
                let shell = self.shell.clone();
                let target = entry.clone();
                tabs = tabs.child(
                    div()
                        .id(("plugin-subpage-tab", index))
                        .h(px(30.))
                        .px(px(theme::GAP_MD))
                        .rounded(px(theme::radius_sm()))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(theme::FONT_CAPTION))
                        .font_weight(if active {
                            theme::WEIGHT_BUTTON
                        } else {
                            FontWeight::NORMAL
                        })
                        .bg(if active {
                            theme::accent()
                        } else {
                            theme::elevated()
                        })
                        .text_color(if active {
                            theme::text_on_accent()
                        } else {
                            theme::text()
                        })
                        .when(!active, |tab| {
                            tab.border_1()
                                .border_color(theme::border())
                                .hover(|style| style.bg(theme::hover()))
                        })
                        .on_click(move |_, _, cx| {
                            shell
                                .update(cx, |shell, cx| shell.open_plugin_page(target.clone(), cx));
                        })
                        .child(entry.title),
                );
            }
            body = body.child(tabs);
        }

        if let Some(error) = &self.error {
            body = body.child(banner(error.clone(), BannerTone::Error));
        } else if self.loading {
            body = body.child(
                div()
                    .py(px(theme::GAP_XL))
                    .text_color(theme::text_muted())
                    .child("正在读取插件页面…"),
            );
        } else if self.blocks.is_empty() {
            body = body.child(
                div()
                    .py(px(theme::GAP_XL))
                    .text_color(theme::text_muted())
                    .child("插件没有返回任何内容。"),
            );
        } else {
            let blocks = Arc::clone(&self.blocks);
            let plugin_id = page
                .as_ref()
                .map_or_else(String::new, |entry| entry.plugin_id.clone());
            let mut index = 0;
            while index < blocks.len() {
                if matches!(blocks[index], Block::Button { .. }) {
                    // 连续的按钮块横向排列（窄窗口下自动换行），避免纵向堆叠占据多余高度。
                    let mut row = div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(theme::GAP_SM));
                    while let Some(Block::Button {
                        label,
                        action_id,
                        primary,
                    }) = blocks.get(index)
                    {
                        row = row.child(Self::render_button(
                            index, &plugin_id, label, action_id, *primary, cx,
                        ));
                        index += 1;
                    }
                    body = body.child(row);
                    continue;
                }
                body = body.child(self.render_block(index, &blocks[index], cx));
                index += 1;
            }
        }

        let scroll_view = div()
            .id("plugin-page-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(body);

        div()
            .relative()
            .size_full()
            .child(scroll_view)
            .child(crate::common::scroll::scrollbar(
                &self.scroll,
                "plugin-page-scrollbar",
            ))
            .into_any_element()
    }
}

impl PluginPageView {
    fn render_block(&mut self, index: usize, block: &Block, cx: &mut Context<Self>) -> AnyElement {
        let plugin_id = self
            .current(cx)
            .map_or_else(String::new, |page| page.plugin_id);
        match block {
            Block::Heading { text, level } => {
                let font_size = if *level <= 1 {
                    theme::FONT_TITLE + 2.0
                } else {
                    theme::FONT_TITLE
                };
                div()
                    .pt(px(theme::GAP_MD))
                    .text_size(px(font_size))
                    .font_weight(theme::WEIGHT_TITLE)
                    .text_color(theme::text())
                    .child(text.clone())
                    .into_any_element()
            }
            Block::Paragraph { text } => div()
                .text_size(px(theme::FONT_BODY))
                .text_color(theme::text_muted())
                .child(text.clone())
                .into_any_element(),
            Block::Banner { text, tone } => banner(text.clone(), *tone),
            Block::SearchBar { .. } => div()
                .id(("plugin-search", index))
                .w_full()
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(theme::SEARCH_H))
                        .px(px(theme::GAP_MD))
                        .rounded(px(theme::radius_md()))
                        .bg(theme::elevated())
                        .border_1()
                        .border_color(theme::border())
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(icon_inherit(Glyph::Search, 15.))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.search_input)
                                    .appearance(false)
                                    .cleanable(true),
                            ),
                        ),
                )
                .child(
                    div()
                        .id(("plugin-search-go", index))
                        .flex_none()
                        .h(px(theme::SEARCH_H))
                        .px(px(theme::GAP_LG))
                        .rounded(px(theme::radius_md()))
                        .bg(theme::accent())
                        .text_color(theme::text_on_accent())
                        .text_size(px(theme::FONT_CAPTION))
                        .font_weight(theme::WEIGHT_BUTTON)
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .hover(|style| style.opacity(0.88))
                        .on_click(cx.listener(|this, _, _, cx| this.submit_search(cx)))
                        .child("搜索"),
                )
                .into_any_element(),
            Block::Button {
                label,
                action_id,
                primary,
            } => div()
                .w_full()
                .flex()
                .items_center()
                .child(Self::render_button(
                    index, &plugin_id, label, action_id, *primary, cx,
                ))
                .into_any_element(),
            Block::TrackTable { items } => self.track_table(index, &plugin_id, items, cx),
            Block::HeroRow { cards } => self.hero_cards_row(index, &plugin_id, cards, cx),
            Block::QuickGrid { cards } => self.quick_cards_row(index, &plugin_id, cards, cx),
            Block::Shelf { title, cards } => {
                if title.starts_with("hero:") {
                    self.hero_cards_row(index, &plugin_id, cards, cx)
                } else if title.starts_with("quick:") {
                    self.quick_cards_row(index, &plugin_id, cards, cx)
                } else {
                    let mut row = div().w_full().flex().flex_col().gap(px(theme::GAP_MD));
                    if !title.trim().is_empty() {
                        row = row.child(
                            div()
                                .pt(px(theme::GAP_SM))
                                .text_size(px(theme::FONT_TITLE))
                                .font_weight(theme::WEIGHT_TITLE)
                                .text_color(theme::text())
                                .child(title.clone()),
                        );
                    }
                    row = row.child(self.card_row(index + 1, &plugin_id, cards, cx));
                    row.into_any_element()
                }
            }
            Block::CardGrid { cards } => self.card_row(index, &plugin_id, cards, cx),
            Block::Tabs { tabs } => {
                let mut row = div().flex().flex_wrap().gap(px(theme::GAP_XS));
                for (tab_idx, tab) in tabs.iter().enumerate() {
                    let tab_plugin = plugin_id.clone();
                    let tab_id = tab.id.clone();
                    let tab_label = tab.label.clone();
                    let selected = tab.selected;
                    row = row.child(
                        div()
                            .id(ElementId::NamedInteger(
                                SharedString::from(format!("plugin-tab-{index}")),
                                tab_idx as u64,
                            ))
                            .px(px(theme::GAP_MD))
                            .py(px(theme::GAP_XS))
                            .rounded(px(theme::radius_sm()))
                            .text_size(px(theme::FONT_CAPTION))
                            .cursor_pointer()
                            .border_1()
                            .border_color(if selected {
                                theme::accent()
                            } else {
                                theme::border()
                            })
                            .when(selected, |el| {
                                el.bg(theme::accent()).text_color(theme::text_on_accent())
                            })
                            .when(!selected, |el| {
                                el.bg(theme::elevated())
                                    .text_color(theme::text_muted())
                                    .hover(|style| {
                                        style.bg(theme::hover()).text_color(theme::text())
                                    })
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.action(
                                    tab_plugin.clone(),
                                    tab_id.clone(),
                                    tab_label.clone(),
                                    cx,
                                );
                            }))
                            .child(tab.label.clone()),
                    );
                }
                row.into_any_element()
            }
            Block::QrCode {
                data,
                caption,
                poll_interval_ms,
            } => self.render_qr_block(index, data, caption.as_deref(), *poll_interval_ms, cx),
            Block::Image {
                bytes,
                alt,
                poll_interval_ms,
                ..
            } => self.render_image_block(bytes, alt.as_deref(), *poll_interval_ms, cx),
        }
    }

    fn render_qr_block(
        &mut self,
        index: usize,
        data: &str,
        caption: Option<&str>,
        poll_interval_ms: Option<u32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let qr = self.cached_qr(data, cx);
        let copy_data = data.to_owned();
        let mut card = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::GAP_SM))
            .p(px(theme::GAP_LG))
            .rounded(px(theme::radius_md()))
            .bg(theme::elevated())
            .border_1()
            .border_color(theme::border())
            .child(
                div()
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(theme::WEIGHT_SUBTITLE)
                    .text_color(theme::text())
                    .child(caption.unwrap_or("请使用对应 App 扫码登录").to_owned()),
            );

        if let Some((image, _px)) = qr {
            card = card.child(
                div()
                    .p(px(8.))
                    .rounded(px(theme::radius_sm()))
                    .bg(rgb(0xFFFFFF))
                    .border_1()
                    .border_color(theme::border())
                    .child(
                        img(ImageSource::Render(image))
                            .size(px(QR_DISPLAY_PX))
                            .object_fit(ObjectFit::Contain),
                    ),
            );
        } else {
            card = card.child(
                div()
                    .p(px(theme::GAP_MD))
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(if data.is_empty() {
                        "二维码内容为空".to_owned()
                    } else {
                        format!("二维码内容超出编码容量：{data}")
                    }),
            );
        }

        if let Some(ms) = poll_interval_ms {
            let clamped = u64::from(ms).clamp(MIN_POLL_MS, MAX_POLL_MS);
            let secs = (clamped as f64 / 1000.0).max(0.5);
            card = card.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_faint())
                    .child(format!("等待扫码确认 · 每 {secs:.1} 秒自动刷新状态")),
            );
        }

        if !copy_data.is_empty() {
            card = card.child(
                div()
                    .id(("plugin-qr-copy", index))
                    .px(px(theme::GAP_MD))
                    .py(px(theme::GAP_XS))
                    .rounded(px(theme::radius_sm()))
                    .border_1()
                    .border_color(theme::border())
                    .cursor_pointer()
                    .text_size(px(theme::FONT_MICRO))
                    .text_color(theme::text_muted())
                    .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_data.clone()));
                        this.toast.update(cx, |toast, cx| {
                            toast.show_plain("已复制二维码链接", cx);
                        });
                    }))
                    .child("复制扫码链接"),
            );
        }

        card.into_any_element()
    }

    fn render_button(
        index: usize,
        plugin_id: &str,
        label: &str,
        action_id: &str,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let action_id = action_id.to_owned();
        let plugin_id = plugin_id.to_owned();
        div()
            .id(("plugin-button", index))
            .flex_none()
            .h(px(34.))
            .rounded(px(theme::radius_md()))
            .px(px(theme::GAP_LG))
            .flex()
            .items_center()
            .gap(px(theme::GAP_XS))
            .cursor_pointer()
            .text_size(px(theme::FONT_CAPTION))
            .font_weight(theme::WEIGHT_BUTTON)
            .bg(if primary {
                theme::accent()
            } else {
                theme::elevated()
            })
            .border_1()
            .border_color(if primary {
                theme::accent()
            } else {
                theme::border()
            })
            .text_color(if primary {
                theme::text_on_accent()
            } else {
                theme::text()
            })
            .hover(|style| style.opacity(0.88))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.action(plugin_id.clone(), action_id.clone(), String::new(), cx);
            }))
            .child(label.to_owned())
            .into_any_element()
    }

    fn render_image_block(
        &mut self,
        bytes: &[u8],
        alt: Option<&str>,
        poll_interval_ms: Option<u32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let decoded = self.cached_image(bytes, cx);
        let mut card = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::GAP_SM))
            .p(px(theme::GAP_MD))
            .rounded(px(theme::radius_md()))
            .bg(theme::elevated())
            .border_1()
            .border_color(theme::border());

        if let Some((image, w, h)) = decoded {
            let max_w = 320.0f32;
            let max_h = 240.0f32;
            let scale = (max_w / w as f32).min(max_h / h as f32).min(1.0);
            let draw_w = (w as f32 * scale).max(48.0);
            let draw_h = (h as f32 * scale).max(48.0);
            card = card.child(
                img(ImageSource::Render(image))
                    .w(px(draw_w))
                    .h(px(draw_h))
                    .rounded(px(theme::radius_sm()))
                    .object_fit(ObjectFit::Contain),
            );
        } else {
            card = card.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(alt.map_or_else(
                        || format!("无法解码插件图像（{} 字节）", bytes.len()),
                        str::to_owned,
                    )),
            );
        }

        if let Some(caption) = alt {
            card = card.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(caption.to_owned()),
            );
        }
        if let Some(ms) = poll_interval_ms {
            let clamped = u64::from(ms).clamp(MIN_POLL_MS, MAX_POLL_MS);
            let secs = (clamped as f64 / 1000.0).max(0.5);
            card = card.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_faint())
                    .child(format!("每 {secs:.1} 秒自动刷新")),
            );
        }
        card.into_any_element()
    }

    /// 首页双列 Hero 大卡（例如「每日推荐」「今天从《…》听起」），左侧大标题与药丸播放按钮，右侧展示封面。
    fn hero_cards_row(
        &self,
        index: usize,
        plugin_id: &str,
        cards: &[Card],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div().w_full().flex().flex_wrap().gap(px(theme::GAP_MD));
        for (card_index, card) in cards.iter().enumerate() {
            let open_plugin = plugin_id.to_owned();
            let open_card = card.clone();
            let open_action = card
                .action_id
                .clone()
                .unwrap_or_else(|| "open_card".to_owned());
            let play_plugin = plugin_id.to_owned();
            let play_id = card.id.clone();
            let cover = remote_cover_thumb(
                &self.covers,
                card.cover_url.as_deref(),
                104.0,
                theme::radius_md(),
                Glyph::Music,
                cx,
            );
            let card_el = div()
                .id(ElementId::NamedInteger(
                    SharedString::from(format!("plugin-hero-{index}")),
                    card_index as u64,
                ))
                .flex_1()
                .min_w(px(300.))
                .h(px(148.))
                .px(px(theme::GAP_XL))
                .py(px(theme::GAP_LG))
                .rounded(px(theme::radius_lg()))
                .bg(theme::elevated())
                .border_1()
                .border_color(theme::border())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_LG))
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(kind) = native_detail_kind(&open_action) {
                        this.open_card_detail(&open_plugin, &open_card, kind, cx);
                    } else {
                        this.action(
                            open_plugin.clone(),
                            open_action.clone(),
                            open_card.id.clone(),
                            cx,
                        );
                    }
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(theme::FONT_TITLE + 4.0))
                                        .font_weight(theme::WEIGHT_TITLE)
                                        .text_color(theme::text())
                                        .child(card.title.clone()),
                                )
                                .when_some(card.subtitle.clone(), |col, subtitle| {
                                    col.child(
                                        div()
                                            .truncate()
                                            .text_size(px(theme::FONT_CAPTION))
                                            .text_color(theme::text_muted())
                                            .child(subtitle),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .id(ElementId::NamedInteger(
                                    SharedString::from(format!("plugin-hero-play-{index}")),
                                    card_index as u64,
                                ))
                                .relative()
                                .w(px(86.))
                                .h(px(32.))
                                .rounded(px(theme::radius_pill()))
                                .bg(theme::accent())
                                .text_color(theme::text_on_accent())
                                .text_size(px(theme::FONT_CAPTION))
                                .font_weight(theme::WEIGHT_BUTTON)
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(5.))
                                .cursor_pointer()
                                .hover(|style| style.opacity(0.9))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.play_collection(play_plugin.clone(), &play_id, cx);
                                }))
                                .child(icon_inherit(Glyph::Play, 12.))
                                .child("播放")
                                .when(theme::is_industrial(), |el| {
                                    el.child(crate::common::ornament::cut_br(
                                        theme::CUT_SM,
                                        theme::elevated(),
                                    ))
                                }),
                        ),
                )
                .child(cover);
            row = row.child(card_el);
        }
        row.into_any_element()
    }

    /// 首页三列快捷横卡（如「我喜欢的音乐」「推荐电台」「最近常听」），右侧带圆形播放键。
    fn quick_cards_row(
        &self,
        index: usize,
        plugin_id: &str,
        cards: &[Card],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div().w_full().flex().flex_wrap().gap(px(theme::GAP_MD));
        for (card_index, card) in cards.iter().enumerate() {
            let open_plugin = plugin_id.to_owned();
            let open_card = card.clone();
            let open_action = card
                .action_id
                .clone()
                .unwrap_or_else(|| "open_card".to_owned());
            let play_plugin = plugin_id.to_owned();
            let play_id = card.id.clone();
            let cover = remote_cover_thumb(
                &self.covers,
                card.cover_url.as_deref(),
                48.0,
                theme::radius_sm(),
                Glyph::Music,
                cx,
            );
            let card_el = div()
                .id(ElementId::NamedInteger(
                    SharedString::from(format!("plugin-quick-{index}")),
                    card_index as u64,
                ))
                .flex_1()
                .min_w(px(210.))
                .h(px(68.))
                .px(px(theme::GAP_MD))
                .rounded(px(theme::radius_md()))
                .bg(theme::elevated())
                .border_1()
                .border_color(theme::border())
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(kind) = native_detail_kind(&open_action) {
                        this.open_card_detail(&open_plugin, &open_card, kind, cx);
                    } else {
                        this.action(
                            open_plugin.clone(),
                            open_action.clone(),
                            open_card.id.clone(),
                            cx,
                        );
                    }
                }))
                .child(cover)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(theme::FONT_BODY))
                                .font_weight(theme::WEIGHT_SUBTITLE)
                                .text_color(theme::text())
                                .child(card.title.clone()),
                        )
                        .when_some(card.subtitle.clone(), |col, subtitle| {
                            col.child(
                                div()
                                    .truncate()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_muted())
                                    .child(subtitle),
                            )
                        }),
                )
                .child(
                    div()
                        .id(ElementId::NamedInteger(
                            SharedString::from(format!("plugin-quick-play-{index}")),
                            card_index as u64,
                        ))
                        .flex_none()
                        .size(px(30.))
                        .rounded(px(theme::radius_pill()))
                        .bg(theme::bg())
                        .border_1()
                        .border_color(theme::border())
                        .text_color(theme::text())
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|style| {
                            style
                                .bg(theme::accent())
                                .border_color(theme::accent())
                                .text_color(theme::text_on_accent())
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.play_collection(play_plugin.clone(), &play_id, cx);
                        }))
                        .child(icon_inherit(Glyph::Play, 11.)),
                );
            row = row.child(card_el);
        }
        row.into_any_element()
    }

    fn card_row(
        &self,
        index: usize,
        plugin_id: &str,
        cards: &[Card],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let content_w = (self.shell.read(cx).center_width().min(theme::CONTENT_MAX_W)
            - theme::PAGE_PAD * 2.0)
            .max(180.0);
        let gap = theme::GAP_MD;
        let cols = ((content_w + gap) / (180.0 + gap)).floor().max(2.0) as usize;
        let card_w =
            ((content_w - gap * (cols.saturating_sub(1) as f32)) / (cols as f32)).max(120.0);
        let cover_h = (card_w - 8.0).max(112.0);

        let mut grid = div().w_full().flex().flex_col().gap(px(gap));
        for (row_idx, chunk) in cards.chunks(cols).enumerate() {
            let mut row = div().w_full().flex().gap(px(gap));
            for (col_idx, card) in chunk.iter().enumerate() {
                let card_index = row_idx * cols + col_idx;
                let plugin_id = plugin_id.to_owned();
                let open_card = card.clone();
                let action_id = card
                    .action_id
                    .clone()
                    .unwrap_or_else(|| "open_card".to_owned());
                let cover = remote_cover_fill(
                    &self.covers,
                    card.cover_url.as_deref(),
                    cover_h,
                    theme::radius_md(),
                    Glyph::Album,
                    cx,
                );
                let item = div()
                    .id(ElementId::NamedInteger(
                        SharedString::from(format!("plugin-card-{index}")),
                        card_index as u64,
                    ))
                    .flex_1()
                    .min_w_0()
                    .p(px(4.))
                    .rounded(px(theme::radius_md()))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(kind) = native_detail_kind(&action_id) {
                            this.open_card_detail(&plugin_id, &open_card, kind, cx);
                        } else {
                            this.action(
                                plugin_id.clone(),
                                action_id.clone(),
                                open_card.id.clone(),
                                cx,
                            );
                        }
                    }))
                    .child(cover)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::FONT_BODY))
                            .font_weight(theme::WEIGHT_SUBTITLE)
                            .text_color(theme::text())
                            .child(card.title.clone()),
                    )
                    .when_some(card.subtitle.clone(), |item, subtitle| {
                        item.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child(subtitle),
                        )
                    });
                row = row.child(item);
            }
            for _ in chunk.len()..cols {
                row = row.child(div().flex_1().min_w_0());
            }
            grid = grid.child(row);
        }
        grid.into_any_element()
    }

    fn track_table(
        &self,
        index: usize,
        plugin_id: &str,
        items: &[MediaItem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if items.is_empty() {
            return div()
                .py(px(theme::GAP_MD))
                .text_color(theme::text_muted())
                .child("没有曲目。")
                .into_any_element();
        }
        let plugin_name = self
            .current(cx)
            .map_or_else(|| plugin_id.to_owned(), |page| page.plugin_name);
        let current_playing = self.library.read(cx).now_playing();
        let all_items = Arc::new(items.to_vec());
        let mut table = div()
            .flex()
            .flex_col()
            .rounded(px(theme::radius_md()))
            .border_1()
            .border_color(theme::border());
        for (row_index, item) in items.iter().enumerate() {
            let plugin_id = plugin_id.to_owned();
            let item = item.clone();
            let track_id = track_from_plugin_item(&plugin_id, &item).id;
            let is_playing = current_playing == Some(track_id);
            let is_liked = self.library.read(cx).is_liked(cx, track_id);
            let title = item.title.clone();
            let artist_text = item.artist.clone().unwrap_or_default();
            let album_text = item.album.clone().unwrap_or_default();
            let album_id = item_album_id(&item);
            let artist_links_data = item_artist_links(&item);
            let meta = item.duration_ms.map_or_else(String::new, |ms| {
                let total = ms / 1000;
                format!("{}:{:02}", total / 60, total % 60)
            });
            let cover = remote_cover_thumb(
                &self.covers,
                item.cover_url.as_deref(),
                36.0,
                theme::radius_sm(),
                Glyph::Music,
                cx,
            );
            let click_plugin = plugin_id.clone();
            let click_item = item.clone();
            let click_queue = Arc::clone(&all_items);
            let is_live = item.is_live;

            let sub_line: Option<AnyElement> = if !artist_text.is_empty() || !album_text.is_empty()
            {
                let mut line = div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .overflow_x_hidden()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted());
                if !artist_text.is_empty() {
                    let art_shell = self.shell.clone();
                    let art_toast = self.toast.clone();
                    let art_host = self.host.clone();
                    let art_plugin_id = plugin_id.clone();
                    let art_plugin_name = plugin_name.clone();
                    let links = artist_links_data.clone();
                    line = line.child(crate::components::artist_links::artist_links(
                        format!("plugin-table-artists-{index}-{row_index}"),
                        Some(artist_text.as_str()),
                        " / ",
                        move |name, _, _, cx| {
                            cx.stop_propagation();
                            let known_id = links
                                .iter()
                                .find(|(label, _)| label.trim().eq_ignore_ascii_case(name.trim()))
                                .map(|(_, id)| id.clone())
                                .or_else(|| (links.len() == 1).then(|| links[0].1.clone()));
                            open_plugin_artist(
                                art_plugin_id.clone(),
                                art_plugin_name.clone(),
                                &name,
                                known_id,
                                None,
                                art_host.clone(),
                                art_shell.clone(),
                                Some(art_toast.clone()),
                                cx,
                            );
                        },
                    ));
                }
                if !artist_text.is_empty() && !album_text.is_empty() {
                    line = line.child(div().flex_none().text_color(theme::text_faint()).child("·"));
                }
                if !album_text.is_empty() {
                    let alb_shell = self.shell.clone();
                    let alb_toast = self.toast.clone();
                    let alb_host = self.host.clone();
                    let alb_plugin_id = plugin_id.clone();
                    let alb_plugin_name = plugin_name.clone();
                    let alb_name = album_text.clone();
                    let alb_artist = item.artist.clone();
                    let alb_id = album_id.clone();
                    let alb_cover = item.cover_url.clone();
                    let alb_track_id = item.id.as_str().to_owned();
                    line = line.child(
                        div()
                            .id(ElementId::NamedInteger(
                                SharedString::from(format!("plugin-table-album-{index}")),
                                row_index as u64,
                            ))
                            .min_w_0()
                            .truncate()
                            .cursor_pointer()
                            .hover(|style| style.text_color(theme::text()).underline())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                open_plugin_album(
                                    alb_plugin_id.clone(),
                                    alb_plugin_name.clone(),
                                    &alb_name,
                                    alb_artist.clone(),
                                    alb_cover.clone(),
                                    alb_id.clone(),
                                    Some(alb_track_id.clone()),
                                    alb_host.clone(),
                                    alb_shell.clone(),
                                    Some(alb_toast.clone()),
                                    cx,
                                );
                            })
                            .child(album_text.clone()),
                    );
                }
                Some(line.into_any_element())
            } else {
                None
            };

            let heart_plugin = plugin_id.clone();
            let heart_item_id = item.id.as_str().to_owned();
            let heart_btn = div()
                .id(ElementId::NamedInteger(
                    SharedString::from(format!("plugin-table-like-{index}")),
                    row_index as u64,
                ))
                .flex_none()
                .size(px(28.))
                .rounded(px(theme::radius_sm()))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(if is_liked {
                    theme::like_accent()
                } else {
                    theme::text_faint()
                })
                .hover(|style| style.bg(theme::hover()).text_color(theme::like_accent()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.sync_like(heart_plugin.clone(), heart_item_id.clone(), !is_liked, cx);
                }))
                .child(icon_inherit(
                    if is_liked {
                        Glyph::HeartFilled
                    } else {
                        Glyph::Heart
                    },
                    14.0,
                ));

            table = table.child(
                div()
                    .id(ElementId::NamedInteger(
                        SharedString::from(format!("plugin-track-{index}")),
                        row_index as u64,
                    ))
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_MD))
                    .px(px(theme::GAP_MD))
                    .py(px(theme::GAP_SM))
                    .when(is_playing && !theme::is_industrial(), |row| {
                        row.bg(theme::active_row_bg())
                    })
                    .when(is_playing && theme::is_industrial(), |row| {
                        row.border_l_2().border_color(theme::trace())
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.play_in_queue(
                            click_plugin.clone(),
                            &click_item,
                            click_queue.as_slice(),
                            cx,
                        );
                    }))
                    .child(cover)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(theme::GAP_XS))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(theme::FONT_BODY))
                                            .font_weight(if is_playing {
                                                theme::WEIGHT_SUBTITLE
                                            } else {
                                                theme::WEIGHT_TRACK
                                            })
                                            .text_color(if is_playing && !theme::is_industrial() {
                                                theme::active_row_fg()
                                            } else {
                                                theme::text()
                                            })
                                            .child(title),
                                    )
                                    .when(is_live, |row| {
                                        row.child(
                                            div()
                                                .flex_none()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded(px(theme::radius_sm()))
                                                .bg(theme::accent())
                                                .text_color(theme::text_on_accent())
                                                .text_size(px(theme::FONT_MICRO))
                                                .font_weight(theme::WEIGHT_BUTTON)
                                                .child("LIVE"),
                                        )
                                    }),
                            )
                            .when_some(sub_line, ParentElement::child),
                    )
                    .child(heart_btn)
                    .when(!meta.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .w(px(44.))
                                .flex()
                                .justify_end()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_faint())
                                .child(meta),
                        )
                    })
                    .context_menu({
                        let entity = self.self_ref.clone();
                        let menu_item = item.clone();
                        let menu_plugin = plugin_id.clone();
                        let menu_plugin_name = plugin_name.clone();
                        let menu_queue = Arc::clone(&all_items);
                        let menu_shell = self.shell.clone();
                        let menu_toast = self.toast.clone();
                        let menu_host = self.host.clone();
                        move |menu, _, _| {
                            let play_entity = entity.clone();
                            let play_item = menu_item.clone();
                            let play_plugin = menu_plugin.clone();
                            let play_queue = Arc::clone(&menu_queue);

                            let like_entity = entity.clone();
                            let like_id = menu_item.id.as_str().to_owned();
                            let like_plugin = menu_plugin.clone();
                            let like_label = if is_liked { "取消喜欢" } else { "喜欢" };

                            let copy_entity = entity.clone();
                            let copy_id = menu_item.id.as_str().to_owned();

                            let mut menu = menu
                                .item(PopupMenuItem::new("播放").on_click(move |_, _, cx| {
                                    play_entity
                                        .update(cx, |this, cx| {
                                            this.play_in_queue(
                                                play_plugin.clone(),
                                                &play_item,
                                                play_queue.as_slice(),
                                                cx,
                                            );
                                        })
                                        .ok();
                                }))
                                .item(PopupMenuItem::new(like_label).on_click(move |_, _, cx| {
                                    like_entity
                                        .update(cx, |this, cx| {
                                            this.sync_like(
                                                like_plugin.clone(),
                                                like_id.clone(),
                                                !is_liked,
                                                cx,
                                            );
                                        })
                                        .ok();
                                }));

                            let has_album = menu_item
                                .album
                                .as_deref()
                                .is_some_and(|s| !s.trim().is_empty());
                            let has_artist = menu_item
                                .artist
                                .as_deref()
                                .is_some_and(|s| !s.trim().is_empty());
                            if has_album || has_artist {
                                menu = menu.item(PopupMenuItem::separator());
                            }
                            if let Some(alb_name) =
                                menu_item.album.clone().filter(|s| !s.trim().is_empty())
                            {
                                let alb_shell = menu_shell.clone();
                                let alb_toast = menu_toast.clone();
                                let alb_host = menu_host.clone();
                                let alb_plugin = menu_plugin.clone();
                                let alb_plugin_name = menu_plugin_name.clone();
                                let alb_artist = menu_item.artist.clone();
                                let alb_id = item_album_id(&menu_item);
                                let alb_cover = menu_item.cover_url.clone();
                                let alb_track_id = menu_item.id.as_str().to_owned();
                                menu = menu.item(PopupMenuItem::new("查看专辑").on_click(
                                    move |_, _, cx| {
                                        open_plugin_album(
                                            alb_plugin.clone(),
                                            alb_plugin_name.clone(),
                                            &alb_name,
                                            alb_artist.clone(),
                                            alb_cover.clone(),
                                            alb_id.clone(),
                                            Some(alb_track_id.clone()),
                                            alb_host.clone(),
                                            alb_shell.clone(),
                                            Some(alb_toast.clone()),
                                            cx,
                                        );
                                    },
                                ));
                            }
                            if let Some(art_name) = menu_item.artist.as_deref().and_then(|s| {
                                crate::components::artist_links::clickable_artists(Some(s))
                                    .into_iter()
                                    .next()
                                    .map(str::to_owned)
                            }) {
                                let art_shell = menu_shell.clone();
                                let art_toast = menu_toast.clone();
                                let art_host = menu_host.clone();
                                let art_plugin = menu_plugin.clone();
                                let art_plugin_name = menu_plugin_name.clone();
                                let art_id = item_artist_id_for(&menu_item, &art_name);
                                menu = menu.item(PopupMenuItem::new("查看艺术家").on_click(
                                    move |_, _, cx| {
                                        open_plugin_artist(
                                            art_plugin.clone(),
                                            art_plugin_name.clone(),
                                            &art_name,
                                            art_id.clone(),
                                            None,
                                            art_host.clone(),
                                            art_shell.clone(),
                                            Some(art_toast.clone()),
                                            cx,
                                        );
                                    },
                                ));
                            }

                            menu.item(PopupMenuItem::separator()).item(
                                PopupMenuItem::new("复制曲目 ID").on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_id.clone(),
                                    ));
                                    copy_entity
                                        .update(cx, |this, cx| {
                                            this.toast.update(cx, |toast, cx| {
                                                toast.show_plain("已复制曲目 ID", cx);
                                            });
                                        })
                                        .ok();
                                }),
                            )
                        }
                    }),
            );
        }
        table.into_any_element()
    }
}

fn native_detail_kind(action_id: &str) -> Option<&'static str> {
    match action_id {
        "open_playlist" | "open_collection" => Some("歌单"),
        "open_album" => Some("专辑"),
        "open_artist" => Some("艺术家"),
        "open_radio" => Some("电台"),
        _ => None,
    }
}

fn banner(text: String, tone: BannerTone) -> AnyElement {
    let (badge, border, badge_fill, badge_ink) = match tone {
        BannerTone::Info => ("INFO", theme::border(), theme::tag_bg(), theme::tag_fg()),
        BannerTone::Success => (
            "OK",
            theme::trace(),
            theme::accent(),
            theme::text_on_accent(),
        ),
        BannerTone::Warning => (
            "WARN",
            theme::trace(),
            theme::accent(),
            theme::text_on_accent(),
        ),
        BannerTone::Error => (
            "ERR",
            theme::danger(),
            theme::danger(),
            theme::text_on_danger(),
        ),
    };
    div()
        .w_full()
        .px(px(theme::GAP_MD))
        .py(px(theme::GAP_SM))
        .rounded(px(theme::radius_md()))
        .bg(theme::elevated())
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM))
        .child(
            div()
                .flex_none()
                .px(px(5.))
                .py(px(1.))
                .rounded(px(theme::radius_sm()))
                .bg(badge_fill)
                .text_color(badge_ink)
                .text_size(px(theme::FONT_MICRO))
                .font_weight(theme::WEIGHT_BUTTON)
                .child(badge),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(theme::text())
                .text_size(px(theme::FONT_CAPTION))
                .child(text),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use capstan_plugin_api::Block;

    use super::{MAX_POLL_MS, MIN_POLL_MS, active_poll_interval_ms};

    #[test]
    fn active_poll_interval_picks_shortest_and_clamps_bounds() {
        assert_eq!(active_poll_interval_ms(&[]), None);
        assert_eq!(
            active_poll_interval_ms(&[Block::QrCode {
                data: "https://example.test/qr".to_owned(),
                caption: None,
                poll_interval_ms: Some(100),
            }]),
            Some(MIN_POLL_MS)
        );
        assert_eq!(
            active_poll_interval_ms(&[
                Block::QrCode {
                    data: "a".to_owned(),
                    caption: None,
                    poll_interval_ms: Some(5000),
                },
                Block::Image {
                    bytes: Vec::new(),
                    mime: "image/png".to_owned(),
                    alt: None,
                    poll_interval_ms: Some(1500),
                },
            ]),
            Some(1500)
        );
        assert_eq!(
            active_poll_interval_ms(&[Block::QrCode {
                data: "b".to_owned(),
                caption: None,
                poll_interval_ms: Some(300_000),
            }]),
            Some(MAX_POLL_MS)
        );
    }
}
