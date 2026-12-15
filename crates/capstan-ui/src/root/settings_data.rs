//! 设置面板的数据快照收集。面板本身只依赖设置实体；播放、外壳与曲库的读取集中在
//! 这里，由根视图在相关实体变化时调用。

use capstan_audio::OutputMode;

use crate::components::settings_panel::{
    LibrarySnapshot, RootSnapshot, SettingsSnapshot, WIDE_MIN,
};
use crate::entities::{LibraryEntity, PlaybackEntity};
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};

/// 只有停留在设置页时才需要曲库统计。关闭设置页后每次窗口缩放或曲库变更都会走到这里，
/// 不该再为统计目录根曲目数完整遍历一遍曲库。
fn should_collect_library(nav: NavSection) -> bool {
    nav == NavSection::Settings
}

/// 不在设置页时推入的轻量快照，只保留「已离开设置页」这一信号，
/// 让面板停掉账号轮询并释放草稿，不读播放、外壳宽度与曲库。
fn inactive_snapshot() -> SettingsSnapshot {
    SettingsSnapshot {
        nav_is_settings: false,
        ..SettingsSnapshot::default()
    }
}

pub(super) fn collect(
    library: &Entity<LibraryEntity>,
    playback: &Entity<PlaybackEntity>,
    shell: &Entity<ShellEntity>,
    cx: &App,
) -> SettingsSnapshot {
    let (center_width, nav, active_plugin_id) = {
        let shell = shell.read(cx);
        (
            shell.center_width(),
            shell.nav_section(),
            shell.settings_plugin_target().map(str::to_owned),
        )
    };

    if !should_collect_library(nav) {
        return inactive_snapshot();
    }

    let playback = playback.read(cx);
    let exclusive_output = playback.output_mode() == OutputMode::Exclusive;
    let output_detail = if exclusive_output {
        playback.output_detail().to_owned()
    } else {
        String::new()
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
        endpoint: playback.current_device().map(str::to_owned).or_else(|| {
            playback
                .device_list()
                .iter()
                .find(|d| d.is_default)
                .map(|d| d.id.clone())
        }),
        wide: center_width >= WIDE_MIN,
        nav_is_settings: true,
        active_plugin_id,
        library: library_snapshot,
    }
}

#[cfg(test)]
mod tests {
    use super::{inactive_snapshot, should_collect_library};
    use crate::shell::NavSection;

    #[test]
    fn library_stats_only_needed_on_settings_page() {
        assert!(!should_collect_library(NavSection::Home));
        assert!(!should_collect_library(NavSection::Tracks));
        assert!(should_collect_library(NavSection::Settings));
    }

    #[test]
    fn inactive_snapshot_skips_library_stats() {
        let snapshot = inactive_snapshot();
        assert!(!snapshot.nav_is_settings);
        assert_eq!(snapshot.library.tracks, 0);
        assert!(snapshot.library.roots.is_empty());
        assert!(snapshot.active_plugin_id.is_none());
    }
}
