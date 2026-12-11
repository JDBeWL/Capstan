//! 曲库与播放队列的正交领域模型。[`TrackCatalog`] 只管曲目、导入顺序、排序与分析
//! BPM；[`PlaybackQueue`] 只管播放顺序、显式队列、游标与 [`OrderMode`]、[`RepeatMode`]
//! 两条独立模式轴。`Playlist` 是两者的兼容门面，旧调用点可按原有 API 继续使用。

mod catalog;
mod queue;
#[cfg(test)]
mod tests;

pub use catalog::TrackCatalog;
pub use queue::{OrderMode, PlaybackQueue, RepeatMode};

use crate::track::{Track, TrackId};

/// 曲库排序键。排序重排曲库本体而不是只改投影，用户期待「下一曲」按新键走。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SortKey {
    #[default]
    ImportOrder,
    Title,
    Artist,
    Album,
    Duration,
    Bpm,
}

impl SortKey {
    pub const ALL: [SortKey; 6] = [
        SortKey::ImportOrder,
        SortKey::Title,
        SortKey::Artist,
        SortKey::Album,
        SortKey::Duration,
        SortKey::Bpm,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SortKey::ImportOrder => "导入顺序",
            SortKey::Title => "标题",
            SortKey::Artist => "艺术家",
            SortKey::Album => "专辑",
            SortKey::Duration => "时长",
            SortKey::Bpm => "BPM",
        }
    }
}

/// 队列推进的结论。只回答「该去哪」，不真的去播。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advance {
    /// 前进到播放顺序中的第 n 个位置。
    To(usize),
    /// 回到当前曲目的开头。
    Restart,
    /// 队列已到末尾，停止。
    Stop,
}

/// 曲库 + 播放队列的组合门面。
#[derive(Clone, Debug, Default)]
pub struct Playlist {
    catalog: TrackCatalog,
    queue: PlaybackQueue,
}

impl Playlist {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn catalog(&self) -> &TrackCatalog {
        &self.catalog
    }

    pub fn queue_state(&self) -> &PlaybackQueue {
        &self.queue
    }

    pub fn tracks(&self) -> &[Track] {
        self.catalog.tracks()
    }

    pub fn tracks_arc(&self) -> std::sync::Arc<Vec<Track>> {
        self.catalog.tracks_arc()
    }

    pub fn import_seq(&self) -> &[TrackId] {
        self.catalog.import_seq()
    }

    pub fn len(&self) -> usize {
        self.catalog.len()
    }

    pub fn is_empty(&self) -> bool {
        self.catalog.is_empty()
    }

    pub fn order_mode(&self) -> OrderMode {
        self.queue.order_mode()
    }

    pub fn repeat_mode(&self) -> RepeatMode {
        self.queue.repeat_mode()
    }

    pub fn order(&self) -> &[TrackId] {
        self.queue.order()
    }

    pub fn cursor(&self) -> usize {
        self.queue.cursor()
    }

    pub fn revision(&self) -> u64 {
        self.queue.revision()
    }

    pub fn by_id(&self, id: TrackId) -> Option<&Track> {
        self.catalog.by_id(id)
    }

    pub fn in_import_order(&self) -> impl Iterator<Item = &Track> {
        self.catalog.in_import_order()
    }

    pub fn index_of(&self, id: TrackId) -> Option<usize> {
        self.catalog.index_of(id)
    }

    /// 当前曲目在曲库中的下标，而非 `order` 里的位置。
    pub fn current_index(&self) -> Option<usize> {
        self.current_id().and_then(|id| self.catalog.index_of(id))
    }

    pub fn current(&self) -> Option<&Track> {
        self.queue.current(&self.catalog)
    }

    pub fn current_id(&self) -> Option<TrackId> {
        self.queue.current_id()
    }

    /// 播放顺序中第 `n` 位对应的曲目。
    pub fn track_at_order(&self, n: usize) -> Option<&Track> {
        self.queue.track_at(&self.catalog, n)
    }

    /// 并入曲目，返回新增数量。同 id 刷新标签但位置不变。
    pub fn push(&mut self, incoming: impl IntoIterator<Item = Track>) -> usize {
        let (added, replaced, new_ids) = self.catalog.push(incoming);
        self.queue.extend_following(new_ids);
        self.queue.clamp_cursor();
        if (added > 0 || replaced) && self.catalog.sort_key() != SortKey::ImportOrder {
            self.apply_sort();
        } else if added > 0 {
            self.queue.touch();
        }
        added
    }

    /// 批量导入时只追加、不排序，扫描节流点再显式 `apply_current_sort`。
    pub fn push_bulk(&mut self, incoming: impl IntoIterator<Item = Track>) -> usize {
        let (added, _replaced, new_ids) = self.catalog.push(incoming);
        self.queue.extend_following(new_ids);
        self.queue.clamp_cursor();
        if added > 0 {
            self.queue.touch();
        }
        added
    }

    pub fn clear(&mut self) {
        self.catalog.clear();
        self.queue.clear_tracks();
    }

    pub fn sort_key(&self) -> SortKey {
        self.catalog.sort_key()
    }

    pub fn effective_bpm(&self, track: &Track) -> Option<f32> {
        self.catalog.effective_bpm(track)
    }

    pub fn set_analyzed_bpm(&mut self, id: TrackId, bpm: f32) -> bool {
        self.catalog.set_analyzed_bpm(id, bpm)
    }

    pub fn set_analyzed_bpms(&mut self, entries: impl IntoIterator<Item = (TrackId, f32)>) -> bool {
        self.catalog.set_analyzed_bpms(entries)
    }

    pub fn analyzed_bpm_map(&self) -> &std::collections::HashMap<TrackId, f32> {
        self.catalog.analyzed_bpm_map()
    }

    pub fn forget_analyzed_bpms(&mut self, ids: &[TrackId]) -> bool {
        self.catalog.forget_analyzed_bpms(ids)
    }

    pub fn apply_current_sort(&mut self) {
        self.apply_sort();
    }

    pub fn sort_by(&mut self, key: SortKey) {
        self.catalog.sort_by(key);
        self.queue.rebuild_after_sort(&self.catalog);
    }

    fn apply_sort(&mut self) {
        self.catalog.apply_sort();
        self.queue.rebuild_after_sort(&self.catalog);
    }

    pub fn play_order_index(&mut self, n: usize) -> bool {
        self.queue.play_order_index(n)
    }

    pub fn jump_to(&mut self, id: TrackId) -> bool {
        self.queue.jump_to(id)
    }

    pub fn remove(&mut self, id: TrackId) -> bool {
        if self.catalog.remove(id).is_none() {
            return false;
        }
        self.queue.remove_track(id);
        self.queue.touch();
        true
    }

    /// 一次剔除多首，只重建一次索引。
    pub fn remove_many(&mut self, ids: &[TrackId]) -> Vec<TrackId> {
        let present = self.catalog.remove_many(ids);
        if present.is_empty() {
            return present;
        }
        let removed: std::collections::HashSet<TrackId> = present.iter().copied().collect();
        self.queue.retain_tracks(&removed);
        self.queue.touch();
        present
    }

    pub fn insert_at(&mut self, track: Track, index: usize) -> bool {
        let order_index = index.min(self.queue.order().len());
        let Some((_track_index, id)) = self.catalog.insert_at(track, index) else {
            return false;
        };
        self.queue.insert_following(id, order_index);
        self.queue.clamp_cursor();
        self.queue.touch();
        true
    }

    /// 整批回插，撤销「清空」用。追加语义，重复 id 跳过。
    pub fn restore_all(&mut self, incoming: Vec<Track>) -> usize {
        let restored = self.catalog.restore_all(incoming);
        let count = restored.len();
        self.queue.restore_following(restored);
        if count > 0 {
            self.queue.touch();
        }
        count
    }

    pub fn set_wrap_at_end(&mut self, wrap: bool) {
        self.queue.set_wrap_at_end(wrap);
    }

    pub fn set_order_mode(&mut self, mode: OrderMode, seed: u64) {
        self.queue.set_order_mode(mode, &self.catalog, seed);
    }

    pub fn set_repeat_mode(&mut self, mode: RepeatMode) {
        self.queue.set_repeat_mode(mode);
    }

    /// 把播放队列定为这批曲目；`None` 恢复为整个曲库。
    pub fn set_queue(&mut self, ids: Option<Vec<TrackId>>, seed: u64) {
        self.catalog.clear_ephemeral();
        self.queue.set_queue(ids, &self.catalog, seed);
    }

    /// 用插件临时曲目列表整体替换当前播放队列（不入本地曲库、不落盘），并定位到 `start_id`。
    pub fn set_ephemeral_queue(&mut self, tracks: Vec<Track>, start_id: TrackId, seed: u64) {
        let ids: Vec<TrackId> = tracks.iter().map(|t| t.id).collect();
        self.catalog.set_ephemeral(tracks);
        self.queue.set_queue(Some(ids), &self.catalog, seed);
        self.queue.jump_to(start_id);
    }

    /// 当前播放队列；`None` 表示「跟着曲库走」。
    pub fn queue(&self) -> Option<&[TrackId]> {
        self.queue.queue()
    }

    pub fn queue_insert(&mut self, ids: &[TrackId], at: usize) -> usize {
        self.queue.queue_insert(ids, at, &self.catalog)
    }

    pub fn queue_remove(&mut self, id: TrackId) -> bool {
        self.queue.queue_remove(id)
    }

    pub fn apply_arranged_order(&mut self, arranged: Vec<TrackId>) {
        self.queue.apply_arranged_order(arranged, &self.catalog);
    }

    pub fn rebuild_order(&mut self, seed: u64) {
        self.queue.rebuild(&self.catalog, seed);
    }

    #[allow(clippy::should_implement_trait)]
    /// Resolve a manual queue step without moving the cursor.
    pub fn peek_next(&self) -> Advance {
        self.queue.peek_next(&self.catalog)
    }

    /// Resolve a manual previous step without moving the cursor.
    pub fn peek_prev(&self) -> Advance {
        self.queue.peek_prev(&self.catalog)
    }

    #[allow(clippy::should_implement_trait)] // A playback command also reports restart and stop.
    pub fn next(&mut self) -> Advance {
        self.queue.next(&self.catalog)
    }

    pub fn prev(&mut self) -> Advance {
        self.queue.prev(&self.catalog)
    }

    pub fn on_track_ended(&mut self) -> Advance {
        self.queue.on_track_ended(&self.catalog)
    }

    pub fn peek_on_end(&self) -> Advance {
        self.queue.peek_on_end(&self.catalog)
    }
}
