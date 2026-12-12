//! 业务组件。认识 `Track` / `PlaybackEntity`，与 `common/` 相对。
//! 是否 `observe` 播放实体仅决定组件自身是否重算，祖先被标脏时组件仍会随之重渲染。

pub mod album_grid;
pub mod artist_links;
pub mod bottom_bar;
pub mod detail;
pub mod home;
pub mod library_hub;
pub mod library_tabs;
pub mod lyric_picker;
pub mod lyrics;
pub mod mini_now_playing;
pub mod mix_editor;
pub mod now_playing;
pub mod plugin_detail;
pub mod plugin_page;
pub mod queue_panel;
mod remote_track;
pub mod search_box;
pub mod search_page;
pub mod seek_bar;
pub mod settings_panel;
pub mod sidebar;
pub mod source_switcher;
pub mod top_bar;
pub mod track_drag;
pub mod track_list;
mod track_style;
pub mod transport;
pub mod volume;
pub mod window_controls;

pub use album_grid::{AlbumGrid, GridEvent};
pub use bottom_bar::BottomBar;
pub use home::HomeView;
pub use library_hub::LibraryHub;
pub use lyric_picker::{LyricPicker, LyricPickerEvent};
pub use lyrics::LyricsView;
pub use mini_now_playing::{MiniNowPlaying, MiniPlayerEvent};
pub use mix_editor::{MixEditor, MixEditorEvent};
pub use now_playing::{NowPlaying, NowPlayingEvent};
pub use plugin_detail::PluginDetailView;
pub use plugin_page::PluginPageView;
pub use queue_panel::{QueuePanel, QueuePanelEvent};
pub use search_box::{SearchBox, SearchBoxEvent};
pub use search_page::SearchPage;
pub use seek_bar::SeekBar;
pub use settings_panel::{SettingsEntity, SettingsPanel};
pub use sidebar::Sidebar;
pub use top_bar::TopBar;
pub use track_list::{TrackList, TrackListEvent};
pub use transport::{Transport, TransportEvent};
pub use volume::VolumeControl;

use capstan_core::TrackId;

use crate::common::tooltip;
use crate::entities::LibraryEntity;
use crate::icon::{Glyph, icon, icon_inherit};
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};
use crate::theme;

/// 封面上的圆形播放徽标，使用强调色圆底与反色播放三角。
/// 位置与交互由调用方补充。
pub(crate) fn play_badge_visual(size: f32) -> Div {
    div()
        .relative()
        .size(px(size))
        .rounded(px(theme::radius_pill()))
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::accent())
        .text_color(theme::text_on_accent())
        .child(icon_inherit(Glyph::Play, (size * 0.52).round()))
        .when(theme::is_industrial(), |el| {
            el.child(crate::common::ornament::cut_br(theme::CUT_SM, theme::bg()))
        })
}

/// 卡片封面上的悬浮播放键，只在 hover 时出现；`el_id` 由调用方保证唯一。
/// 必须阻断冒泡，否则一次点击同时播放并触发卡片自身的点击。
pub(crate) fn card_play_button(
    el_id: impl Into<ElementId>,
    group: SharedString,
    track_id: TrackId,
    library: &Entity<LibraryEntity>,
    title: &str,
    kind: NavSection,
) -> AnyElement {
    let play_name = title.to_owned();
    let display_title = if kind == NavSection::Albums {
        capstan_core::split_album_scope(title).0
    } else {
        title
    };
    let library = library.clone();
    let interactive = play_badge_visual(38.)
        .id(el_id)
        .opacity(0.0)
        .cursor_pointer()
        .group_hover(group, |style| style.opacity(1.0))
        .tab_index(crate::common::button::TAB_STOP)
        .focus(|style| style.opacity(1.0))
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .hover(|style| style.bg(theme::accent_hover()))
        .active(|style| style.opacity(0.9))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            library.update(cx, |library, cx| match kind {
                NavSection::Albums => library.activate_album(&play_name, track_id, cx),
                _ => library.activate_artist(&play_name, track_id, cx),
            });
        })
        .tooltip(tooltip::builder(format!("播放《{display_title}》")))
        .aria_label(format!("播放《{display_title}》"));

    // 默认风格的卡片播放键一直是盖在封面正中，其余主题放在右下角。
    if theme::is_plain() {
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(interactive)
            .into_any_element()
    } else {
        interactive
            .absolute()
            .right(px(theme::GAP_SM))
            .bottom(px(theme::GAP_SM))
            .into_any_element()
    }
}

/// 浮层右面板的关闭键。窄档下点击遮罩也能关，但需要一个看得见的明确出口。
pub(crate) fn panel_close_button(el_id: &'static str, shell: &Entity<ShellEntity>) -> AnyElement {
    let shell = shell.clone();
    div()
        .id(el_id)
        .flex_none()
        .size(px(28.))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::elevated())
        .text_color(theme::text_muted())
        .cursor_pointer()
        .hover(|style| style.bg(theme::border()).text_color(theme::text()))
        .on_click(move |_, _, cx| {
            shell.update(cx, ShellEntity::close_panel);
        })
        .tooltip(tooltip::builder("关闭面板"))
        .aria_label("关闭面板")
        .role(Role::Button)
        .child(icon(Glyph::Cross, 15., theme::text()))
        .into_any_element()
}
