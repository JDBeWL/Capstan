//! 设置面板的数据快照收集。面板本身只依赖设置实体；播放、外壳与曲库的读取集中在
//! 这里，由根视图在相关实体变化时调用。

use capstan_audio::OutputMode;

use crate::components::settings_panel::{
    LibrarySnapshot, RootSnapshot, SettingsSnapshot, WIDE_MIN,
};
use crate::entities::{LibraryEntity, PlaybackEntity};
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};

pub(super) fn collect(
    library: &Entity<LibraryEntity>,
    playback: &Entity<PlaybackEntity>,
    shell: &Entity<ShellEntity>,
    cx: &App,
) -> SettingsSnapshot {
    let playback = playback.read(cx);
    let exclusive_output = playback.output_mode() == OutputMode::Exclusive;
    let output_detail = if exclusive_output {
        playback.output_detail().to_owned()
    } else {
        String::new()
    };

    let (center_width, nav_is_settings, active_plugin_id) = {
        let shell = shell.read(cx);
        (
            shell.center_width(),
            shell.nav_section() == NavSection::Settings,
            shell.settings_plugin_target().map(str::to_owned),
        )
    };

    let library = library.read(cx);
    let roots = library.roots();
    let mut root_counts = vec![0usize; roots.len()];
    for track in library.tracks() {
        if let Some(index) = roots.iter().position(|root| track.path.starts_with(root)) {
            root_counts[index] += 1;
        }
    }
    let library_snapshot = LibrarySnapshot {
        tracks: library.len(),
        albums: library.album_count(),
        artists: library.artist_count(),
        liked: library.liked_count(cx),
        followed: library.followed_count(cx),
        recent: library.recent_count(),
        collections: library.collections().len(),
        roots: roots
            .into_iter()
            .zip(root_counts)
            .map(|(path, count)| RootSnapshot { path, count })
            .collect(),
        scanning: library.scanning().is_some(),
    };

    SettingsSnapshot {
        exclusive_output,
        output_detail,
        wide: center_width >= WIDE_MIN,
        nav_is_settings,
        active_plugin_id,
        library: library_snapshot,
    }
}
