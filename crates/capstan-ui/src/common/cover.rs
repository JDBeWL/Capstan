//! 封面槽的共用取图流程，查缓存 → 未命中且并非「确定无封面」才发请求 → 否则由调用方画占位。

use std::sync::Arc;
use std::time::Duration;

use capstan_core::TrackId;

use crate::cover::CoverCache;
use crate::entities::LibraryEntity;
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::theme;

/// 专辑、歌词和正在播放共用的单张封面。贴图边框内收，工业衬板向右下延伸。
pub(crate) fn playback_frame(cover: AnyElement, size: f32) -> AnyElement {
    if theme::is_industrial() {
        return industrial_cover(cover, size);
    }
    if theme::is_textured() {
        return textured_cover(cover, size);
    }
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .rounded(px(theme::radius_lg()))
        .overflow_hidden()
        .bg(theme::elevated())
        .shadow(theme::card_shadow())
        .child(cover)
        .into_any_element()
}

/// 贴图主题的相框使用外径布局，歌词切换封面时绝对定位的图层留在内框中。
fn textured_cover(cover: AnyElement, outer_px: f32) -> AnyElement {
    let radius = theme::radius_lg();
    div()
        .flex_none()
        .relative()
        .size(px(outer_px))
        .p(px(3.))
        .rounded(px(radius))
        .bg(theme::panel())
        .border_1()
        .border_color(theme::border_strong())
        .shadow(theme::card_shadow())
        .child(
            div()
                .relative()
                .size_full()
                .rounded(px((radius - 3.0).max(2.0)))
                .overflow_hidden()
                .child(cover),
        )
        .into_any_element()
}

/// 专辑页与歌词舞台共用切角和斜纹衬板，衬板不缩小实际图像。
fn industrial_cover(cover: AnyElement, cover_px: f32) -> AnyElement {
    let radius = theme::radius_lg();
    div()
        .flex_none()
        .relative()
        .size(px(cover_px + 10.0))
        .child(
            div()
                .absolute()
                .top(px(10.))
                .left(px(10.))
                .size(px(cover_px))
                .rounded(px(radius))
                .overflow_hidden()
                .bg(theme::elevated())
                .child(crate::common::ornament::hatch_fill(
                    theme::text().opacity(0.22),
                ))
                .child(crate::common::ornament::cut_br(14., theme::bg())),
        )
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size(px(cover_px))
                .rounded(px(radius))
                .overflow_hidden()
                // 透明封面也要挡住背后的斜纹，右下切角露出衬板底色。
                .bg(theme::elevated())
                .child(cover)
                .child(crate::common::ornament::cut_tl(14., theme::bg()))
                .child(crate::common::ornament::cut_br(14., theme::elevated())),
        )
        .into_any_element()
}

/// 无封面占位的底色。Endfield 为墨色块配反白字，Shittim 为学院主色块配反色字。
pub fn monogram_color(_initial: char) -> Rgba {
    if theme::is_textured() {
        theme::accent()
    } else {
        theme::text()
    }
}

/// 占位方块上画哪个字。跳过开头的空白与标点。《曼波の小曲》取「曼」而不是「《」，
/// 否则一屏黑方块上排的全是书名号和括号，比不放字还乱。
pub fn initial_of(title: &str) -> Option<char> {
    title
        .chars()
        .find(|c: &char| c.is_alphanumeric())
        .or_else(|| title.trim_start().chars().next())
}

/// 没有封面时的占位，标题首字压在墨色方块上。全应用只此一份，同一张专辑在网格、正在播放、队列与底栏里必须一致。
/// 元素铺满调用方给定的格子，父容器必须已有确定尺寸；`size` 只决定字与图标的大小，
/// 播放器中的格子可能宽高不等。
pub fn monogram(initial: Option<char>, size: f32, radius: f32) -> AnyElement {
    let cell = div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius));

    let Some(ch) = initial else {
        return cell
            .bg(theme::elevated())
            .text_color(theme::text_faint())
            .child(icon_inherit(Glyph::Album, (size * 0.44).max(14.)))
            .into_any_element();
    };

    // 字母按格子等比放大，太小的格子里再用下限兜住可读性。
    let letter = ch.to_uppercase().next().unwrap_or(ch);
    cell.bg(monogram_color(ch))
        .text_size(px((size * 0.28).clamp(13., 80.)))
        .font_weight(theme::WEIGHT_TITLE)
        .text_color(theme::text_on_control())
        .child(letter.to_string())
        .into_any_element()
}

/// 封面槽的三态。必须区分「排队中」与「没有封面」：
/// 前者显示骨架屏，后者显示首字色块、人形图标或音符占位。
pub enum Cover {
    Ready(Arc<RenderImage>),
    Missing,
    Pending,
}

/// 封面来源。既无内嵌封面也无外置封面的本地曲目直接落在 `None`，由调用方画占位图。
enum CoverSource {
    Local {
        path: std::path::PathBuf,
        has_embedded: bool,
        external: Option<std::path::PathBuf>,
    },
    Remote {
        url: String,
        plugin_id: Option<String>,
    },
}

/// 判断一首曲目该从哪里取封面。既无内嵌封面也无外置封面的本地曲目不再进解析路径，
/// 避免滚动浏览无封面曲库时反复打开音频文件做 `lofty` 解析。
fn cover_source(track: &capstan_core::Track) -> Option<CoverSource> {
    if let Some(url) = track.cover_url() {
        Some(CoverSource::Remote {
            url: url.to_owned(),
            plugin_id: track
                .plugin_origin()
                .map(|(plugin_id, _)| plugin_id.to_owned()),
        })
    } else if track.has_any_cover()
        && (!track.path.as_os_str().is_empty() || track.external_cover.is_some())
    {
        Some(CoverSource::Local {
            path: track.path.clone(),
            has_embedded: track.has_cover,
            external: track.external_cover.clone(),
        })
    } else {
        None
    }
}

/// 取封面。未命中且并非「确定无封面」时发起一次解码请求，返回 [`Cover::Pending`]。
/// 分组场景必须传该组的 `representative`，即首个带封面的曲目，而非分组首曲。
/// `size` 是这一格的逻辑像素边长，缓存按它分档取图。
pub fn cover_state(
    covers: &Entity<CoverCache>,
    library: &Entity<LibraryEntity>,
    id: TrackId,
    size: f32,
    cx: &mut App,
) -> Cover {
    let cached = covers.read(cx).ready(id, size);
    if let Some(image) = cached {
        return Cover::Ready(image);
    }
    // 漏掉这一档，无封面的曲目会每帧重发一次解码请求。
    if covers.read(cx).is_missing(id, size) {
        return match covers.read(cx).fallback_ready(id, size) {
            Some(image) => Cover::Ready(image),
            None => Cover::Missing,
        };
    }

    // 每个可见行都要走一次，所以必须是哈希查表而不是线性扫。
    let source = App::update_entity(cx, library, |library, _| {
        let track = library.playlist().by_id(id)?;
        cover_source(track)
    });
    match source {
        Some(CoverSource::Local {
            path,
            has_embedded,
            external,
        }) => {
            covers.update(cx, |covers, cx| {
                covers.request_local(id, path, has_embedded, external, size, cx);
            });
            match covers.read(cx).fallback_ready(id, size) {
                Some(image) => Cover::Ready(image),
                None => Cover::Pending,
            }
        }
        Some(CoverSource::Remote { url, plugin_id }) => {
            covers.update(cx, |covers, cx| {
                covers.request_track_remote(plugin_id.as_deref(), id, url, size, cx);
            });
            match covers.read(cx).fallback_ready(id, size) {
                Some(image) => Cover::Ready(image),
                None => Cover::Pending,
            }
        }
        // 曲库里查不到这首或远程曲目未提供封面 URL，直接判缺失。
        None => Cover::Missing,
    }
}

/// 直接基于已知 [`capstan_core::Track`] 取封面（适用于远程插件曲目等可能不在本地曲库里的曲目）。
pub fn cover_state_for_track(
    covers: &Entity<CoverCache>,
    track: &capstan_core::Track,
    size: f32,
    cx: &mut App,
) -> Cover {
    if let Some(image) = covers.read(cx).ready(track.id, size) {
        return Cover::Ready(image);
    }
    if covers.read(cx).is_missing(track.id, size) {
        return match covers.read(cx).fallback_ready(track.id, size) {
            Some(image) => Cover::Ready(image),
            None => Cover::Missing,
        };
    }
    match cover_source(track) {
        Some(CoverSource::Remote { url, plugin_id }) => {
            let id = track.id;
            covers.update(cx, |covers, cx| {
                covers.request_track_remote(plugin_id.as_deref(), id, url, size, cx);
            });
            match covers.read(cx).fallback_ready(id, size) {
                Some(image) => Cover::Ready(image),
                None => Cover::Pending,
            }
        }
        Some(CoverSource::Local {
            path,
            has_embedded,
            external,
        }) => {
            let id = track.id;
            covers.update(cx, |covers, cx| {
                covers.request_local(id, path, has_embedded, external, size, cx);
            });
            match covers.read(cx).fallback_ready(id, size) {
                Some(image) => Cover::Ready(image),
                None => Cover::Pending,
            }
        }
        None => Cover::Missing,
    }
}

pub fn cover_image(
    covers: &Entity<CoverCache>,
    library: &Entity<LibraryEntity>,
    id: TrackId,
    size: f32,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    match cover_state(covers, library, id, size, cx) {
        Cover::Ready(image) => Some(image),
        Cover::Missing | Cover::Pending => None,
    }
}

/// 解码期间的骨架块。浅灰 chip 色，不闪光、不渐变。
pub fn skeleton(height: f32, radius: f32) -> Div {
    div()
        .w_full()
        .h(px(height))
        .rounded(px(radius))
        .bg(theme::elevated())
}

/// 歌单封面的一格，用户指定的图 → 成员的内嵌封面 → 按名字派生的渐变块。
#[allow(clippy::too_many_arguments)]
pub fn list_cover(
    covers: &Entity<CoverCache>,
    library: &Entity<LibraryEntity>,
    size: f32,
    radius: f32,
    cover_file: Option<&std::path::Path>,
    cover_id: Option<TrackId>,
    seed: &str,
    cx: &mut App,
) -> AnyElement {
    if let Some(path) = cover_file {
        let owned = path.to_path_buf();
        covers.update(cx, |cache, cx| cache.request_file(owned, size, cx));
        let image = {
            let cache = covers.read(cx);
            cache
                .ready_file(path, size)
                .or_else(|| cache.fallback_ready_file(path, size))
        };
        return match image {
            Some(image) => image_cell(image, size, radius),
            // 还在解码、或那张图根本读不出来，退到派生块。
            None => derived_cover(size, radius, seed),
        };
    }

    let Some(id) = cover_id else {
        // 空歌单没有任何曲目能代表封面。
        return derived_cover(size, radius, seed);
    };
    match cover_state(covers, library, id, size, cx) {
        Cover::Ready(image) => image_cell(image, size, radius),
        Cover::Missing => derived_cover(size, radius, seed),
        Cover::Pending => div()
            .flex_none()
            .size(px(size))
            .rounded(px(radius))
            .child(skeleton(size, radius))
            .into_any_element(),
    }
}

/// 列表与侧栏的行首缩略图，尺寸、圆角由参数给。没有封面时画首字母块；
/// 传 `initial` 为 `None` 的场合（艺术家、歌单）退回 `placeholder` 图标。
#[allow(clippy::too_many_arguments)]
pub fn thumb(
    covers: &Entity<CoverCache>,
    library: &Entity<LibraryEntity>,
    id: TrackId,
    size: f32,
    radius: f32,
    placeholder: Glyph,
    initial: Option<char>,
    cx: &mut App,
) -> AnyElement {
    let state = cover_state(covers, library, id, size, cx);

    let cell = div()
        .flex_none()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius))
        .bg(theme::elevated());

    match state {
        Cover::Ready(image) => cell
            .child(
                img(ImageSource::Render(image))
                    .size_full()
                    .rounded(px(radius))
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element(),
        Cover::Missing => match initial {
            Some(_) => cell
                .child(monogram(initial, size, radius))
                .into_any_element(),
            None => cell
                .border_1()
                .border_color(theme::border())
                .text_color(theme::text_faint())
                .child(icon_inherit(placeholder, 16.))
                .into_any_element(),
        },
        Cover::Pending => cell.child(skeleton(size, radius)).into_any_element(),
    }
}

/// 一张已解码的封面铺满那一格。
pub fn image_cell(image: Arc<RenderImage>, size: f32, radius: f32) -> AnyElement {
    let key = Arc::as_ptr(&image);
    let cell = div()
        .flex_none()
        .size(px(size))
        .rounded(px(radius))
        .overflow_hidden()
        .child(
            img(ImageSource::Render(image))
                .size_full()
                .rounded(px(radius))
                .object_fit(ObjectFit::Cover),
        );
    fade_in_key(key, cell).into_any_element()
}

/// 解码完成的一格淡入。key 带图片指针。换图重播，同一张图重绘不重播。
pub fn fade_in<E>(image: &Arc<RenderImage>, el: E) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    fade_in_key(Arc::as_ptr(image), el)
}

fn fade_in_key<E>(key: *const RenderImage, el: E) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    el.with_animation(
        SharedString::from(format!("cover-{key:p}")),
        Animation::new(Duration::from_millis(crate::common::anim::MOTION_COVER_MS))
            .with_easing(theme::ease_std()),
        Styled::opacity,
    )
}

fn derived_cover(size: f32, radius: f32, _seed: &str) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .rounded(px(radius))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::elevated())
        .border_1()
        .border_color(theme::border())
        .child(crate::common::ornament::hatch_fill(
            theme::text().opacity(0.06),
        ))
        .child(crate::icon::icon(
            crate::icon::Glyph::Music,
            (size * 0.25).round(),
            theme::text(),
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // 不写 `use super::*`，`platform::*` 里的 gpui `test` 过程宏会遮蔽内置 `#[test]`。
    use super::{CoverSource, cover_source, initial_of};

    fn local_track(has_cover: bool) -> capstan_core::Track {
        capstan_core::Track {
            id: capstan_core::TrackId::from_path(std::path::Path::new("song.flac")),
            path: std::path::PathBuf::from("song.flac"),
            source: capstan_core::TrackSource::Local,
            temporary: false,
            title: "song".to_owned(),
            artist: None,
            album: None,
            track_no: None,
            duration: None,
            has_cover,
            audio: capstan_core::AudioInfo::default(),
            sources: capstan_core::FieldSources::default(),
            stamp: capstan_core::FileStamp::default(),
            bpm_tag: None,
            album_artist: None,
            disc_no: None,
            year: None,
            external_cover: None,
        }
    }

    /// 没有内嵌封面也没有外置封面的本地曲目必须直接判缺失，不能进入 `lofty` 解析路径；
    /// 仅有外置封面（如 CUE/TLMC 的 `cover.jpg`）时应产生 `has_embedded = false` 的本地来源。
    #[test]
    fn a_local_track_without_an_embedded_cover_skips_the_parse_path() {
        assert!(
            cover_source(&local_track(false)).is_none(),
            "无内嵌且无外置封面时不应产生本地封面来源"
        );
        assert!(matches!(
            cover_source(&local_track(true)),
            Some(CoverSource::Local {
                has_embedded: true,
                external: None,
                ..
            })
        ));
        let mut cue_external = local_track(false);
        cue_external.external_cover = Some(std::path::PathBuf::from("/album/cover.jpg"));
        assert!(matches!(
            cover_source(&cue_external),
            Some(CoverSource::Local {
                has_embedded: false,
                external: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn the_placeholder_letter_skips_leading_brackets() {
        assert_eq!(initial_of("《曼波の小曲》"), Some('曼'));
        assert_eq!(initial_of("『春』"), Some('春'));
        assert_eq!(initial_of("(intro)"), Some('i'));
    }

    #[test]
    fn latin_and_digits_keep_their_own_letter() {
        assert_eq!(initial_of("inst - bpm96"), Some('i'));
        assert_eq!(initial_of("25時、ナイトコード"), Some('2'));
    }

    #[test]
    fn a_title_of_nothing_but_punctuation_still_shows_something() {
        assert_eq!(
            initial_of("《》"),
            Some('《'),
            "没有字母可用时退到第一个非空白字符"
        );
        assert_eq!(initial_of("   "), None);
        assert_eq!(initial_of(""), None);
    }
}
