use super::*;
use std::collections::HashSet;
use std::path::PathBuf;

fn track_ext(n: usize, ext: &str) -> Track {
    let path = PathBuf::from(format!("/music/{n}.{ext}"));
    let mut t = Track::fallback(&path);
    t.title = format!("Track {n}");
    t
}

fn track(n: usize) -> Track {
    track_ext(n, "flac")
}

/// 引擎放不出来的一首，`.wma` 没有解码实现。
fn unplayable(n: usize) -> Track {
    track_ext(n, "wma")
}

fn playlist(n: usize) -> Playlist {
    let mut p = Playlist::new();
    p.push((0..n).map(track));
    p
}

fn titled(n: usize, title: &str) -> Track {
    let mut t = track(n);
    t.title = title.to_owned();
    t
}

fn titles(p: &Playlist) -> Vec<String> {
    p.tracks().iter().map(|t| t.title.clone()).collect()
}

mod playback;
mod queue;
