//! 音乐来源切换浮层与插件品牌图标缓存。
//!
//! 浮层挂在根视图覆盖层中，点击外部透明遮罩或按 Esc 收起，避免被顶栏高度裁剪或干扰窗口拖拽命中测试。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::common::thousands;
use crate::components::SettingsEntity;
use crate::cover::CoverCache;
use crate::entities::LibraryEntity;
use crate::icon::{Glyph, icon, icon_inherit};
use crate::platform::*;
use crate::shell::{MusicSource, MusicSourceInfo, ShellEntity};
use crate::theme;

const ICON_DECODE_MAX: u32 = 128;
/// 插件图标是包内小图，正常远小于此值；给读盘解码一个硬上限，避免异常文件在 UI 线程吃掉内存。
const MAX_ICON_BYTES: u64 = 4 * 1024 * 1024;
const POPOVER_W: f32 = 286.0;

#[derive(Clone)]
struct CachedIcon {
    modified: Option<SystemTime>,
    len: u64,
    image: Option<Arc<RenderImage>>,
    /// 上次校验磁盘指纹的时刻。图标在会话内几乎不变，没有必要每帧 stat。
    checked: Instant,
}

static PLUGIN_ICON_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedIcon>>> = OnceLock::new();

/// 缓存淘汰/覆盖时被换下的位图。渲染线程拿不到 `&mut App`，先攒在这里，
/// 由根视图在下一帧统一 `cx.drop_image` 归还 GPUI 图集。
static PENDING_ICON_DROPS: OnceLock<Mutex<Vec<Arc<RenderImage>>>> = OnceLock::new();

fn pending_icon_drops() -> &'static Mutex<Vec<Arc<RenderImage>>> {
    PENDING_ICON_DROPS.get_or_init(|| Mutex::new(Vec::new()))
}

fn push_pending_drops(images: impl IntoIterator<Item = Arc<RenderImage>>) {
    pending_icon_drops()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(images);
}

/// 取出待归还的图标位图，调用方需调用 `cx.drop_image`。
pub(crate) fn drain_plugin_icon_evictions() -> Vec<Arc<RenderImage>> {
    let Some(slot) = PENDING_ICON_DROPS.get() else {
        return Vec::new();
    };
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    std::mem::take(&mut *guard)
}

/// 图标文件最多每 2 秒复核一次，避免渲染线程每帧对每个插件做一次 `metadata`。
const ICON_RECHECK: Duration = Duration::from_secs(2);

/// 解码并缓存插件包内的品牌图标（PNG、WebP 或 JPEG），按文件长度与修改时间失效旧图。
pub(crate) fn cached_plugin_icon(path: &Path) -> Option<Arc<RenderImage>> {
    let cache = PLUGIN_ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.get(path)
            && entry.checked.elapsed() < ICON_RECHECK
        {
            return entry.image.clone();
        }
    }
    let Ok(meta) = std::fs::metadata(path) else {
        // 文件暂时读不到时保留上一次成功解码的图，不要因为一次 stat 失败让图标闪没。
        let guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        return guard.get(path).and_then(|entry| entry.image.clone());
    };
    let len = meta.len();
    let modified = meta.modified().ok();
    {
        let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.get_mut(path)
            && entry.len == len
            && entry.modified == modified
        {
            entry.checked = Instant::now();
            return entry.image.clone();
        }
    }
    let decoded = decode_icon_file(path);
    let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.len() >= 64 && !guard.contains_key(path) {
        // 清空前把位图攒进待归还队列，不能只靠 `Arc` 释放，否则图集里的纹理一直占着显存。
        let evicted: Vec<Arc<RenderImage>> =
            guard.drain().filter_map(|(_, entry)| entry.image).collect();
        push_pending_drops(evicted);
    }
    let previous = guard.insert(
        path.to_path_buf(),
        CachedIcon {
            modified,
            len,
            image: decoded.clone(),
            checked: Instant::now(),
        },
    );
    // 图标文件更新时旧图被新图覆盖，同样要归还。
    if let Some(image) = previous.and_then(|entry| entry.image) {
        push_pending_drops(std::iter::once(image));
    }
    decoded
}

/// 插件安装/卸载/升级后取走整张图标表，由持有 `cx` 的调用方归还显存。
pub(crate) fn take_plugin_icon_cache() -> Vec<Arc<RenderImage>> {
    let mut out = Vec::new();
    if let Some(cache) = PLUGIN_ICON_CACHE.get() {
        let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        out.extend(guard.drain().filter_map(|(_, entry)| entry.image));
    }
    out.extend(drain_plugin_icon_evictions());
    out
}

fn decode_icon_file(path: &Path) -> Option<Arc<RenderImage>> {
    // 给读盘一个硬上限：异常/超大文件不应在 UI 渲染线程一次性读进内存。
    if std::fs::metadata(path).ok()?.len() > MAX_ICON_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let dynamic = image::load_from_memory(&bytes).ok()?;
    let (w, h) = (dynamic.width(), dynamic.height());
    if w == 0 || h == 0 {
        return None;
    }
    let resized = if w > ICON_DECODE_MAX || h > ICON_DECODE_MAX {
        dynamic.thumbnail(ICON_DECODE_MAX, ICON_DECODE_MAX)
    } else {
        dynamic
    };
    let mut rgba = resized.to_rgba8();
    // GPUI 的 Windows 纹理按 BGRA 上传，红蓝通道需对调。
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
}

/// 解析 `#RRGGBB` 十六进制品牌色。
#[must_use]
pub(crate) fn parse_hex_color(raw: Option<&str>) -> Option<Rgba> {
    let hex = raw?.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    Some(rgb(value))
}

/// 渲染插件品牌图标；无包内图片时回退到品牌色底板加音符图标。
pub(crate) fn plugin_brand_icon(
    icon_path: Option<&Path>,
    accent_color: Option<&str>,
    size: f32,
    radius: f32,
) -> AnyElement {
    let radius = if theme::is_industrial() { 0.0 } else { radius };
    if let Some(image) = icon_path.and_then(cached_plugin_icon) {
        return div()
            .flex_none()
            .size(px(size))
            .rounded(px(radius))
            .overflow_hidden()
            .child(
                img(ImageSource::Render(image))
                    .size_full()
                    .rounded(px(radius))
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element();
    }
    let brand_bg = parse_hex_color(accent_color);
    let bg = brand_bg.unwrap_or_else(theme::elevated);
    let fg = if brand_bg.is_some() {
        rgb(0x00ff_ffff)
    } else {
        theme::text_muted()
    };
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(radius))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(Glyph::Music, (size * 0.52).clamp(11., 24.), fg))
        .into_any_element()
}

/// 渲染本地音乐图标。Endfield 下保持直角，其余主题沿用圆角。
pub(crate) fn local_source_icon(size: f32, radius: f32) -> AnyElement {
    let radius = if theme::is_industrial() { 0.0 } else { radius };
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(radius))
        .bg(theme::elevated())
        .border_1()
        .border_color(theme::border())
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme::text())
        .child(icon_inherit(Glyph::Music, (size * 0.52).clamp(11., 24.)))
        .into_any_element()
}

/// 渲染插件来源主视觉：已登录且头像就绪时展示用户头像并叠加右下角来源角标，否则回退品牌图标。
pub(crate) fn plugin_source_visual(
    source: &MusicSourceInfo,
    avatar: Option<Arc<RenderImage>>,
    size: f32,
    radius: f32,
    ring_bg: Rgba,
) -> AnyElement {
    let Some(avatar) = avatar.filter(|_| source.connected) else {
        return plugin_brand_icon(
            source.icon_path.as_deref(),
            source.accent_color.as_deref(),
            size,
            radius,
        );
    };
    let avatar_radius = theme::avatar_radius(size);
    let badge_size = (size * 0.44).clamp(11.0, 16.0);
    let badge_radius = theme::avatar_radius(badge_size);
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .child(
            div()
                .size_full()
                .rounded(px(avatar_radius))
                .overflow_hidden()
                .bg(theme::elevated())
                .child(
                    img(ImageSource::Render(avatar))
                        .size_full()
                        .rounded(px(avatar_radius))
                        .object_fit(ObjectFit::Cover),
                ),
        )
        .child(
            div()
                .absolute()
                .bottom(px(-2.0))
                .right(px(-2.0))
                .size(px(badge_size + 2.0))
                .p(px(1.0))
                .rounded(px(badge_radius))
                .bg(ring_bg)
                .flex()
                .items_center()
                .justify_center()
                .child(plugin_brand_icon(
                    source.icon_path.as_deref(),
                    source.accent_color.as_deref(),
                    badge_size,
                    badge_radius,
                )),
        )
        .into_any_element()
}

/// 根视图覆盖层绘制的「音乐来源」切换浮层。
pub(crate) fn render_overlay(
    shell: &Entity<ShellEntity>,
    library: &Entity<LibraryEntity>,
    settings: &Entity<SettingsEntity>,
    covers: &Entity<CoverCache>,
    cx: &App,
) -> AnyElement {
    let (active, sources, sidebar) = {
        let read = shell.read(cx);
        (
            read.active_source().clone(),
            read.music_sources().to_vec(),
            read.sidebar(),
        )
    };
    let album_count = library.read(cx).album_count();
    let track_count = library.read(cx).len();
    let local_subtitle = if album_count > 0 || track_count == 0 {
        format!("{} 张专辑", thousands(album_count))
    } else {
        format!("{} 首曲目", thousands(track_count))
    };

    let close_shell = shell.clone();
    let backdrop = div()
        .id("source-switcher-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            close_shell.update(cx, ShellEntity::close_source_switcher);
        });

    let mut list = div().flex().flex_col().gap(px(4.));
    list = list.child(source_row(
        "source-opt-local",
        local_source_icon(36.0, 9.0),
        "本地音乐".to_owned(),
        local_subtitle,
        active.is_local(),
        {
            let shell = shell.clone();
            let settings = settings.clone();
            move |_, _, cx| {
                settings.update(cx, |settings, cx| {
                    settings.set_active_source(MusicSource::Local, cx);
                });
                shell.update(cx, |shell, cx| {
                    shell.select_source(MusicSource::Local, cx);
                });
            }
        },
    ));

    let covers_read = covers.read(cx);
    for (index, source) in sources.iter().enumerate() {
        let selected = active.plugin_id() == Some(source.plugin_id.as_str());
        let avatar = source.avatar_url.as_deref().and_then(|url| {
            covers_read
                .ready_remote(url, 36.0)
                .or_else(|| covers_read.fallback_ready_remote(url, 36.0))
        });
        list = list.child(plugin_source_row(
            index, source, avatar, selected, shell, settings,
        ));
    }

    let manage_shell = shell.clone();
    let manage_row = div()
        .id("source-opt-manage-plugins")
        .w_full()
        .px(px(10.))
        .py(px(9.))
        .rounded(px(theme::radius_md()))
        .flex()
        .items_center()
        .gap(px(10.))
        .cursor_pointer()
        .text_color(theme::text_muted())
        .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
        .on_click(move |_, _, cx| {
            manage_shell.update(cx, |shell, cx| shell.open_plugin_settings(None, cx));
        })
        .child(icon_inherit(Glyph::Plugins, 16.))
        .child(
            div()
                .text_size(px(theme::FONT_BODY))
                .font_weight(theme::WEIGHT_BUTTON)
                .child("管理插件"),
        );

    let card_radius = if theme::is_industrial() {
        0.0
    } else {
        theme::radius_lg().max(12.0)
    };
    let (popover_left, popover_bottom) = crate::components::sidebar::source_popover_origin(sidebar);
    let card = div()
        .id("source-switcher-card")
        .absolute()
        .bottom(px(popover_bottom))
        .left(px(popover_left))
        .w(px(POPOVER_W))
        .p(px(12.))
        .rounded(px(card_radius))
        .bg(theme::panel())
        .border_1()
        .border_color(theme::border_strong())
        .shadow(theme::card_shadow())
        .occlude()
        .flex()
        .flex_col()
        .child(
            div()
                .px(px(8.))
                .pb(px(8.))
                .text_size(px(theme::FONT_CAPTION))
                .font_weight(theme::WEIGHT_SUBTITLE)
                .text_color(theme::text_muted())
                .child("音乐来源"),
        )
        .child(list)
        .child(div().my(px(8.)).h(px(1.)).w_full().bg(theme::border()))
        .child(manage_row);

    div()
        .absolute()
        .inset_0()
        .child(backdrop)
        .child(card)
        .into_any_element()
}

fn plugin_source_row(
    index: usize,
    source: &MusicSourceInfo,
    avatar: Option<Arc<RenderImage>>,
    selected: bool,
    shell: &Entity<ShellEntity>,
    settings: &Entity<SettingsEntity>,
) -> AnyElement {
    let plugin_id = source.plugin_id.clone();
    let shell = shell.clone();
    let settings = settings.clone();
    let ring_bg = if selected {
        theme::elevated()
    } else {
        theme::panel()
    };
    source_row(
        ElementId::NamedInteger(SharedString::from("source-opt-plugin"), index as u64),
        plugin_source_visual(source, avatar, 36.0, 9.0, ring_bg),
        source.name.clone(),
        source.status_summary.clone(),
        selected,
        move |_, _, cx| {
            let next = MusicSource::Plugin {
                plugin_id: plugin_id.clone(),
            };
            settings.update(cx, |settings, cx| {
                settings.set_active_source(next.clone(), cx);
            });
            shell.update(cx, |shell, cx| shell.select_source(next, cx));
        },
    )
}

fn source_row(
    id: impl Into<ElementId>,
    leading: AnyElement,
    title: String,
    subtitle: String,
    selected: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let check_color = if theme::is_plain() {
        theme::active_row_fg()
    } else {
        theme::trace()
    };
    let row_radius = if theme::is_industrial() {
        0.0
    } else {
        theme::radius_md().max(10.0)
    };
    div()
        .id(id)
        .w_full()
        .px(px(10.))
        .py(px(9.))
        .rounded(px(row_radius))
        .flex()
        .items_center()
        .gap(px(12.))
        .cursor_pointer()
        .when(selected, |row| row.bg(theme::elevated()))
        .hover(|style| style.bg(theme::hover()))
        .on_click(on_click)
        .child(leading)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::FONT_BODY + 0.5))
                        .font_weight(if selected {
                            FontWeight::BOLD
                        } else {
                            theme::WEIGHT_SUBTITLE
                        })
                        .text_color(theme::text())
                        .child(title),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child(subtitle),
                ),
        )
        .when(selected, |row| {
            row.child(
                div()
                    .flex_none()
                    .pr(px(2.))
                    .child(icon(Glyph::Check, 16., check_color)),
            )
        })
        .into_any_element()
}
