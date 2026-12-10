//! 曲库缓存，落盘到 SQLite 的 `tracks` 表。读不到退回空，写不进只记日志。
//! 表里只有曲目与导入序号，不含排序键与播放模式。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use capstan_core::{Track, TrackId};

use crate::persist;

/// 读缓存，只解析，不核对文件是否还在；核对走 [`gone`]，由调用方在首屏画出之后执行。
/// 几千次 stat 是启动路径上最贵的一段（慢盘、网络盘、休眠中的移动硬盘都是秒级），而缓存本身可信，先显示后核对比反过来快得多。
pub fn load() -> Vec<Track> {
    crate::store::load_tracks()
}

/// 接收曲目快照与导入顺序，UI 线程只做 Arc 递增和 id 列表复制，按导入顺序重排在写线程完成。
pub fn save(tracks: Arc<Vec<Track>>, import_seq: Vec<TrackId>) {
    persist::save_library(tracks, import_seq);
}

/// 核对一批文件还在不在，返回已经消失的 id。
///
/// 整批都不在时返回空。那是盘没醒与可移动盘没挂载，照常剔除会把整库覆盖成空。
pub fn gone(entries: &[(TrackId, PathBuf)]) -> Vec<TrackId> {
    gone_with(entries, Path::is_file)
}

fn gone_with(
    entries: &[(TrackId, PathBuf)],
    mut exists: impl FnMut(&Path) -> bool,
) -> Vec<TrackId> {
    let mut vanished = Vec::new();
    for (id, path) in entries {
        if !exists(path) {
            vanished.push(*id);
        }
    }
    if vanished.len() == entries.len() {
        return Vec::new();
    }
    vanished
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use capstan_core::TrackId;

    /// 临时目录。名字带 pid，避免并行测试互相覆盖。
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mp-next-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(path: PathBuf) -> (TrackId, PathBuf) {
        (TrackId::from_path(&path), path)
    }

    #[test]
    fn 整盘不在时一条都不剔() {
        let dir = temp_dir("all-missing");
        let entries = vec![
            entry(dir.join("gone-a.flac")),
            entry(dir.join("gone-b.flac")),
        ];

        assert!(
            super::gone(&entries).is_empty(),
            "全都不在说明是盘没挂载，照常剔会把整库覆盖成空"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 逐条核对只查一遍，部分失效与整盘未挂载共用同一趟扫描。
    #[test]
    fn 每条路径只核对一次() {
        let dir = temp_dir("single-pass");
        let entries = vec![
            entry(dir.join("a.flac")),
            entry(dir.join("b.flac")),
            entry(dir.join("c.flac")),
        ];
        let mut checks = 0usize;

        let vanished = super::gone_with(&entries, |path| {
            checks += 1;
            path.ends_with("b.flac")
        });

        assert_eq!(checks, 3, "每条路径只能查一次");
        assert_eq!(
            vanished,
            vec![entries[0].0, entries[2].0],
            "只报不在的那两条"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 只要还有一条在，就回到逐条核对，其余该被剔掉。
    #[test]
    fn 还有一首在就照常剔掉消失的() {
        let dir = temp_dir("partial");
        let real = dir.join("here.flac");
        std::fs::write(&real, b"x").unwrap();

        let entries = vec![entry(real), entry(dir.join("gone.flac"))];
        assert_eq!(super::gone(&entries), vec![entries[1].0]);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
