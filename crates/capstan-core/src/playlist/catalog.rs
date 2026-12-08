use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::SortKey;
use crate::track::{Track, TrackId};

/// 大小写不敏感比较，且不分配内存；`to_lowercase()` 会让每次比较都新建 String。
fn cmp_ci(a: &str, b: &str) -> Ordering {
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

/// 排序键的折叠形式。每次比较都跑 `char::to_lowercase` 的代价会乘上 O(n log n)，
/// 先为每首算一次，排序阶段只比字符串。
fn fold_ci(value: &str) -> String {
    value.chars().flat_map(char::to_lowercase).collect()
}

/// 读出一首曲目当前生效的 BPM，优先取离线分析缓存，其次取音频标签。
fn effective_bpm_in(analyzed: &HashMap<TrackId, f32>, track: &Track) -> Option<f32> {
    analyzed
        .get(&track.id)
        .copied()
        .or(track.bpm_tag)
        .filter(|bpm| bpm.is_finite() && *bpm > 0.0)
}

/// 缺失字段排在前面；BPM 例外，已知 BPM 升序排在前，尚未分析的排在末尾。
fn compare_by(
    key: SortKey,
    a: &Track,
    b: &Track,
    analyzed_bpm: &HashMap<TrackId, f32>,
) -> Ordering {
    match key {
        SortKey::ImportOrder => Ordering::Equal,
        SortKey::Title => cmp_ci(&a.title, &b.title),
        SortKey::Artist => cmp_ci(
            a.artist.as_deref().unwrap_or(""),
            b.artist.as_deref().unwrap_or(""),
        ),
        SortKey::Album => cmp_ci(
            a.album.as_deref().unwrap_or(""),
            b.album.as_deref().unwrap_or(""),
        ),
        SortKey::Duration => a
            .duration
            .unwrap_or_default()
            .cmp(&b.duration.unwrap_or_default()),
        SortKey::Bpm => {
            let bpm_a = effective_bpm_in(analyzed_bpm, a);
            let bpm_b = effective_bpm_in(analyzed_bpm, b);
            match (bpm_a, bpm_b) {
                (Some(x), Some(y)) => x.total_cmp(&y).then_with(|| cmp_ci(&a.title, &b.title)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => cmp_ci(&a.title, &b.title),
            }
        }
    }
}

/// 曲目目录：只负责曲目存储、`TrackId` 索引、导入顺序、排序键与离线分析 BPM。
/// 播放顺序与游标由 [`super::PlaybackQueue`] 持有，两边通过 `TrackId` 关联，不互相打乱。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(from = "TrackCatalogWire")]
pub struct TrackCatalog {
    /// 以 `Arc` 持有，落盘时可以直接把快照交给写线程，不必在 UI 线程逐首克隆。
    /// 有写线程持有旧快照时 `Arc::make_mut` 会写时复制，旧版本仍可安全序列化。
    #[serde(default)]
    tracks: Arc<Vec<Track>>,
    #[serde(skip)]
    index: HashMap<TrackId, usize>,
    /// 原始导入顺序，用于切回 `SortKey::ImportOrder`。
    #[serde(default)]
    import_seq: Vec<TrackId>,
    #[serde(default)]
    sort: SortKey,
    /// 外部注入的离线分析 BPM 缓存（未落盘），按 BPM 排序时优先于 `Track::bpm_tag`。
    #[serde(skip)]
    analyzed_bpm: HashMap<TrackId, f32>,
    /// 插件临时播放队列的曲目表（不落盘、不计入本地曲库统计，只供队列与正在播放检索）。
    #[serde(skip)]
    ephemeral: HashMap<TrackId, Track>,
}

/// `index` / `analyzed_bpm` / `ephemeral` 均为 `serde(skip)`，读盘时只恢复持久字段。
#[derive(Deserialize)]
struct TrackCatalogWire {
    #[serde(default)]
    tracks: Arc<Vec<Track>>,
    #[serde(default)]
    import_seq: Vec<TrackId>,
    #[serde(default)]
    sort: SortKey,
}

impl From<TrackCatalogWire> for TrackCatalog {
    fn from(wire: TrackCatalogWire) -> Self {
        let mut catalog = Self {
            tracks: wire.tracks,
            index: HashMap::new(),
            import_seq: wire.import_seq,
            sort: wire.sort,
            analyzed_bpm: HashMap::new(),
            ephemeral: HashMap::new(),
        };
        catalog.rebuild_index();
        catalog
    }
}

impl TrackCatalog {
    /// 反序列化后按曲目表重建 `TrackId -> 下标` 索引。`index` 是 `serde(skip)` 的，
    /// 不重建的话，读盘后的目录所有按 ID 的查询都会失败。
    fn rebuild_index(&mut self) {
        self.index = self
            .tracks
            .iter()
            .enumerate()
            .map(|(position, track)| (track.id, position))
            .collect();
    }

    pub fn tracks(&self) -> &[Track] {
        self.tracks.as_slice()
    }

    /// 曲目快照。落盘与只读派生可以直接持有它，避免复制整库。
    pub fn tracks_arc(&self) -> Arc<Vec<Track>> {
        Arc::clone(&self.tracks)
    }

    pub fn import_seq(&self) -> &[TrackId] {
        &self.import_seq
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn contains(&self, id: TrackId) -> bool {
        self.index.contains_key(&id) || self.ephemeral.contains_key(&id)
    }

    pub fn by_id(&self, id: TrackId) -> Option<&Track> {
        self.index
            .get(&id)
            .map(|i| &self.tracks[*i])
            .or_else(|| self.ephemeral.get(&id))
    }

    /// 用新的插件临时曲目集合替换现有临时表（不污染本地曲库与磁盘存储）。
    pub(crate) fn set_ephemeral(&mut self, tracks: impl IntoIterator<Item = Track>) {
        self.ephemeral.clear();
        for track in tracks {
            self.ephemeral.insert(track.id, track);
        }
    }

    pub(crate) fn clear_ephemeral(&mut self) {
        self.ephemeral.clear();
    }

    /// 按导入顺序给出曲目，落盘用它而不是 `tracks()`。排序是视图状态，混着用会回不去导入顺序。
    pub fn in_import_order(&self) -> impl Iterator<Item = &Track> {
        self.import_seq.iter().filter_map(|id| self.by_id(*id))
    }

    pub fn index_of(&self, id: TrackId) -> Option<usize> {
        self.index.get(&id).copied()
    }

    pub fn sort_key(&self) -> SortKey {
        self.sort
    }

    /// 并入曲目，返回新增数量。同一 id 不重复入库，但会用刚读到的标签原地替换旧条目，位置不变。
    /// 手改过的字段不参与替换，见 [`Track::keep_manual`]。
    pub(crate) fn push(
        &mut self,
        incoming: impl IntoIterator<Item = Track>,
    ) -> (usize, bool, Vec<TrackId>) {
        let mut added = 0;
        let mut replaced = false;
        let mut new_ids = Vec::new();
        let tracks = Arc::make_mut(&mut self.tracks);
        for track in incoming {
            let existing = self.index.get(&track.id).copied();
            if let Some(index) = existing {
                let mut track = track;
                track.keep_manual(&tracks[index]);
                tracks[index] = track;
                replaced = true;
            } else {
                self.index.insert(track.id, tracks.len());
                self.import_seq.push(track.id);
                new_ids.push(track.id);
                tracks.push(track);
                added += 1;
            }
        }
        (added, replaced, new_ids)
    }

    pub(crate) fn clear(&mut self) {
        Arc::make_mut(&mut self.tracks).clear();
        self.index.clear();
        self.import_seq.clear();
        self.analyzed_bpm.clear();
        self.ephemeral.clear();
    }

    /// 重建 `index`。任何改动 `tracks` 次序的地方都要调它。
    fn reindex(&mut self) {
        self.index = self
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id, i))
            .collect();
    }

    /// 取曲目当前生效的 BPM，优先返回已注入的离线分析结果，缺失时退回标签 BPM。
    pub fn effective_bpm(&self, track: &Track) -> Option<f32> {
        effective_bpm_in(&self.analyzed_bpm, track)
    }

    /// 注入单首曲目的离线分析 BPM，返回该值是否发生实质变化。不自动重排。
    pub fn set_analyzed_bpm(&mut self, id: TrackId, bpm: f32) -> bool {
        if !bpm.is_finite() || bpm <= 0.0 {
            return false;
        }
        let changed = self
            .analyzed_bpm
            .get(&id)
            .is_none_or(|prev| (prev - bpm).abs() > 0.05);
        if changed {
            self.analyzed_bpm.insert(id, bpm);
        }
        changed
    }

    /// 批量注入离线分析 BPM，返回是否有条目发生变化。不自动重排。
    pub fn set_analyzed_bpms(&mut self, entries: impl IntoIterator<Item = (TrackId, f32)>) -> bool {
        let mut changed = false;
        for (id, bpm) in entries {
            changed |= self.set_analyzed_bpm(id, bpm);
        }
        changed
    }

    pub fn analyzed_bpm_map(&self) -> &HashMap<TrackId, f32> {
        &self.analyzed_bpm
    }

    /// 丢掉这些曲目的离线分析 BPM，返回是否真的删掉了东西。
    pub fn forget_analyzed_bpms(&mut self, ids: &[TrackId]) -> bool {
        let mut changed = false;
        for id in ids {
            changed |= self.analyzed_bpm.remove(id).is_some();
        }
        changed
    }

    /// 换键并立即重排曲目本体。队列顺序由调用方根据新目录重建。
    pub(crate) fn sort_by(&mut self, key: SortKey) {
        self.sort = key;
        self.apply_sort();
    }

    pub(crate) fn apply_sort(&mut self) {
        if self.sort == SortKey::ImportOrder {
            // 临时表把 `position` 查找从 O(n²) 压到 O(n)。
            let position: HashMap<TrackId, usize> = self
                .import_seq
                .iter()
                .enumerate()
                .map(|(i, id)| (*id, i))
                .collect();
            Arc::make_mut(&mut self.tracks)
                .sort_by_key(|t| position.get(&t.id).copied().unwrap_or(usize::MAX));
        } else {
            let key = self.sort;
            match key {
                SortKey::Title => Arc::make_mut(&mut self.tracks)
                    .sort_by_cached_key(|track| fold_ci(&track.title)),
                SortKey::Artist => Arc::make_mut(&mut self.tracks)
                    .sort_by_cached_key(|track| fold_ci(track.artist.as_deref().unwrap_or(""))),
                SortKey::Album => Arc::make_mut(&mut self.tracks)
                    .sort_by_cached_key(|track| fold_ci(track.album.as_deref().unwrap_or(""))),
                SortKey::Duration => Arc::make_mut(&mut self.tracks)
                    .sort_by_key(|track| track.duration.unwrap_or_default()),
                SortKey::Bpm => {
                    let analyzed_bpm = &self.analyzed_bpm;
                    Arc::make_mut(&mut self.tracks)
                        .sort_by(|a, b| compare_by(key, a, b, analyzed_bpm));
                }
                SortKey::ImportOrder => {}
            }
        }
        self.reindex();
    }

    /// 删除一首，返回它原来的曲库下标。
    pub(crate) fn remove(&mut self, id: TrackId) -> Option<usize> {
        let idx = self.index.remove(&id)?;
        Arc::make_mut(&mut self.tracks).remove(idx);
        self.import_seq.retain(|x| *x != id);
        self.reindex();
        Some(idx)
    }

    /// 一次剔除多首，只重建一次索引；返回真正移除的 id。
    pub(crate) fn remove_many(&mut self, ids: &[TrackId]) -> Vec<TrackId> {
        let removed: HashSet<TrackId> = ids.iter().copied().collect();
        let present: Vec<TrackId> = ids
            .iter()
            .copied()
            .filter(|id| self.index.contains_key(id))
            .collect();
        if present.is_empty() {
            return present;
        }
        Arc::make_mut(&mut self.tracks).retain(|track| !removed.contains(&track.id));
        self.import_seq.retain(|id| !removed.contains(id));
        self.reindex();
        present
    }

    /// 在曲库第 `index` 位插入一首，返回新曲目位置与 id。重复 id 返回 `None`。
    pub(crate) fn insert_at(&mut self, track: Track, index: usize) -> Option<(usize, TrackId)> {
        if self.index.contains_key(&track.id) {
            return None;
        }
        let track_index = index.min(self.tracks.len());
        Arc::make_mut(&mut self.tracks).insert(track_index, track);
        self.reindex();
        let id = self.tracks[track_index].id;
        self.import_seq
            .insert(track_index.min(self.import_seq.len()), id);
        Some((track_index, id))
    }

    /// 整批回插，撤销「清空」用。重复 id 跳过，保持原位。
    pub(crate) fn restore_all(&mut self, incoming: Vec<Track>) -> Vec<TrackId> {
        let mut restored = Vec::new();
        for track in incoming {
            let id = track.id;
            if self.index.contains_key(&id) {
                continue;
            }
            let tracks = Arc::make_mut(&mut self.tracks);
            tracks.push(track);
            self.index.insert(id, tracks.len() - 1);
            self.import_seq.push(id);
            restored.push(id);
        }
        restored
    }
}
