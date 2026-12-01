//! 分析结果的磁盘缓存。每首曲目独立落盘为 `<TrackId>.json`，先写 `.tmp` 再原子替换。

use std::fs;
use std::path::{Path, PathBuf};

use capstan_core::{FileStamp, TrackId};

use crate::error::Result;
use crate::model::{ANALYSIS_VERSION, TrackAnalysis};

/// 磁盘缓存句柄，读写指定目录下的曲目分析 JSON。
#[derive(Clone, Debug)]
pub struct AnalysisCache {
    dir: PathBuf,
}

impl AnalysisCache {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_of(&self, id: TrackId) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// 读取缓存并校验版本号与文件指纹。缺失、损坏或已过期均返回 `None`。
    pub fn load(&self, id: TrackId, stamp: FileStamp) -> Option<TrackAnalysis> {
        let path = self.path_of(id);
        let text = fs::read_to_string(&path).ok()?;
        let analysis: TrackAnalysis = match serde_json::from_str(&text) {
            Ok(parsed) => parsed,
            Err(err) => {
                log::debug!("忽略损坏的分析缓存 {}：{err}", path.display());
                return None;
            }
        };
        if analysis.version != ANALYSIS_VERSION || !analysis.stamp.matches(&stamp) {
            return None;
        }
        Some(analysis)
    }

    /// 原子写入单首曲目的分析结果。
    pub fn save(&self, id: TrackId, analysis: &TrackAnalysis) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let path = self.path_of(id);
        let tmp = self.dir.join(format!("{id}.json.tmp"));
        let text = serde_json::to_string(analysis)?;
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// 删除单首曲目的缓存文件。曲目已经不在曲库里时调用，否则这份 JSON 没人认领，
    /// 只会跟着目录一起长大。文件本来就不在不算失败。
    pub fn remove(&self, id: TrackId) {
        let path = self.path_of(id);
        if let Err(err) = fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            log::debug!("删除分析缓存 {} 失败：{err}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("capstan-cache-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 曲目被移出曲库后，它的缓存文件没有人认领。删除只该动这一份，且重复删除不算错。
    #[test]
    fn remove_deletes_one_entry_and_tolerates_a_second_call() {
        let dir = temp_dir("remove");
        let cache = AnalysisCache::new(dir.clone());
        let kept = TrackId(0x1234);
        let gone = TrackId(0x5678);
        for id in [kept, gone] {
            fs::write(cache.dir().join(format!("{id}.json")), "{}").unwrap();
        }

        cache.remove(gone);
        assert!(
            !cache.dir().join(format!("{gone}.json")).exists(),
            "该删的删掉"
        );
        assert!(
            cache.dir().join(format!("{kept}.json")).exists(),
            "别的曲目不受影响"
        );
        cache.remove(gone);

        fs::remove_dir_all(&dir).unwrap();
    }
}
