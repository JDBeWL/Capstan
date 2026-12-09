//! 插件声明式页面。页面模型来自 WASM 控制面，所有控件仍由宿主按当前主题渲染。
//! 这一层负责把块画出来、管理扫码登录轮询与搜索输入，并把点击翻译成动作或流解析；
//! 远端字节流统一走宿主原生音频引擎，包括自定义请求头、403 短链续签与 `custom-byte-stream`。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use capstan_core::Track;
use capstan_plugin_api::MediaItem;
use capstan_plugin_api::ui::{BannerTone, Block, Card};
use capstan_plugin_host::PluginHostManager;

use crate::common::toast::ToastEntity;
use crate::cover::{CoverCache, CoverCacheEvent};
use crate::entities::{LibraryEntity, PlaybackEntity, UserDataEvent};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{NavSection, PluginPageRef, ShellEntity};
use crate::theme;

mod actions;
mod blocks;
mod media;
mod state;
mod table;
mod view;

pub(crate) use actions::*;
pub(crate) use media::{item_album_id, item_artist_id_for, item_artist_links};

const MIN_POLL_MS: u64 = 500;
const MAX_POLL_MS: u64 = 60_000;
const QR_DISPLAY_PX: f32 = 196.0;
const MAX_IMAGE_DIM: u32 = 1024;
/// 页面可能长时间轮询二维码或图片；缓存必须有上限，否则每张 `RenderImage` 都会长期占着图集。
const QR_CACHE_CAP: usize = 8;
const IMAGE_CACHE_CAP: usize = 24;
/// 宽格自适应列封面，宽度 `w_full()`、高度 `height`，内部请求固定档位缩略图避免缩放时重复解码。
fn remote_cover_fill(
    covers: &Entity<CoverCache>,
    plugin_id: Option<&str>,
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
            covers.request_remote(plugin_id, url_owned, bucket, cx);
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
    plugin_id: Option<&str>,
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
            covers.request_remote(plugin_id, url_owned, size, cx);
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
