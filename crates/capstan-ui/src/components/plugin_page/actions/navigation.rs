//! 插件页导航动作，用于打开艺术家、专辑与曲目详情。

use std::sync::Arc;

use capstan_core::Track;
use capstan_plugin_api::MediaKind;
use capstan_plugin_host::PluginHostManager;

use crate::common::toast::ToastEntity;
use crate::components::plugin_page::{item_album_id, item_artist_id_for};
use crate::entities::LibraryEntity;
use crate::platform::*;
use crate::shell::{PluginDetailRef, ShellEntity};

use super::playback::plugin_display_name;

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
    // 领取导航票据，期间用户切页、切插件或另点了别的艺术家、专辑，迟到的补查结果直接丢弃。
    let ticket = shell.update(cx, |shell, _| shell.begin_nav_request());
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
        cx.update(|cx| {
            if !shell.read(cx).is_current_nav_request(ticket) {
                return;
            }
            if let Some((node_id, resolved_title, subtitle, cover_url)) = resolved {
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
            } else if let Some(toast) = toast {
                toast.update(cx, |toast, cx| {
                    toast.show_plain(format!("未在 {pname} 中找到艺术家「{title}」"), cx);
                });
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
    // 同艺术家入口先领票据，过期结果不得抢占当前页面。
    let ticket = shell.update(cx, |shell, _| shell.begin_nav_request());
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
        cx.update(|cx| {
            if !shell.read(cx).is_current_nav_request(ticket) {
                return;
            }
            if let Some((node_id, resolved_title, subtitle, cover_url)) = resolved {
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
            } else if let Some(toast) = toast {
                toast.update(cx, |toast, cx| {
                    toast.show_plain(format!("未在 {pname} 中找到专辑《{title}》"), cx);
                });
            }
        });
    })
    .detach();
}

/// 统一的曲目艺术家导航入口，本地曲目进本地曲库艺术家页，插件曲目进对应插件的艺术家详情页。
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

/// 统一的曲目专辑导航入口，本地曲目进本地曲库专辑页，插件曲目进对应插件的专辑详情页。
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
