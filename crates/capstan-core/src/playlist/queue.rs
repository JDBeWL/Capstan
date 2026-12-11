use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::{Advance, TrackCatalog};
use crate::track::{Track, TrackId};

/// 播放顺序轴只决定「按什么顺序走」，与循环方式正交。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderMode {
    #[default]
    Sequential,
    Shuffle,
    /// 按 BPM、调性与能量主动编排队列顺序的独立模式。
    SmartMix,
}

impl OrderMode {
    pub const ALL: [OrderMode; 3] = [
        OrderMode::Sequential,
        OrderMode::Shuffle,
        OrderMode::SmartMix,
    ];

    pub fn label(self) -> &'static str {
        match self {
            OrderMode::Sequential => "顺序播放",
            OrderMode::Shuffle => "随机播放",
            OrderMode::SmartMix => "智能混排",
        }
    }

    pub fn is_shuffle(self) -> bool {
        matches!(self, OrderMode::Shuffle)
    }

    pub fn is_smart_mix(self) -> bool {
        matches!(self, OrderMode::SmartMix)
    }
}

/// 循环轴只决定「走到头怎么办」，不改变顺序。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    pub const ALL: [RepeatMode; 3] = [RepeatMode::Off, RepeatMode::All, RepeatMode::One];

    pub fn label(self) -> &'static str {
        match self {
            RepeatMode::Off => "不循环",
            RepeatMode::All => "列表循环",
            RepeatMode::One => "单曲循环",
        }
    }
}

/// 播放队列由显式队列、播放顺序、游标与两条正交模式轴组成。
/// 它只存 `TrackId`，曲目内容与可播放性通过 [`TrackCatalog`] 查询。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PlaybackQueue {
    /// 播放顺序。存 id 而非数组下标，删曲时按 id 过滤即可。
    #[serde(default)]
    order: Vec<TrackId>,
    /// 在 `order` 中的位置。
    #[serde(default)]
    pos: usize,
    #[serde(default)]
    order_mode: OrderMode,
    #[serde(default)]
    repeat_mode: RepeatMode,
    /// 队列走到末尾要不要绕回开头，独立于重复模式。
    #[serde(skip)]
    wrap_at_end: bool,
    /// 播放队列。`None` = 整个曲库；有值时是「从某个列表开始播放」那批 id。
    #[serde(skip)]
    queue: Option<Vec<TrackId>>,
    /// 队列结构或游标的代次。队列面板据此缓存行模型。
    #[serde(skip)]
    revision: u64,
    /// 播放顺序的代次。游标单独移动时仍可复用按曲目构建的派生数据。
    #[serde(skip)]
    order_revision: u64,
}

impl PlaybackQueue {
    pub fn order(&self) -> &[TrackId] {
        &self.order
    }

    pub fn cursor(&self) -> usize {
        self.pos
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn order_revision(&self) -> u64 {
        self.order_revision
    }

    pub fn order_mode(&self) -> OrderMode {
        self.order_mode
    }

    pub fn repeat_mode(&self) -> RepeatMode {
        self.repeat_mode
    }

    pub fn current_id(&self) -> Option<TrackId> {
        self.order.get(self.pos).copied()
    }

    pub fn current<'a>(&self, catalog: &'a TrackCatalog) -> Option<&'a Track> {
        self.current_id().and_then(|id| catalog.by_id(id))
    }

    pub fn track_at<'a>(&self, catalog: &'a TrackCatalog, n: usize) -> Option<&'a Track> {
        self.order.get(n).and_then(|id| catalog.by_id(*id))
    }

    pub(crate) fn touch(&mut self) {
        self.order_revision = self.order_revision.wrapping_add(1);
        self.touch_cursor();
    }

    fn touch_cursor(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// 清空曲目但保留用户选择的顺序与循环模式。
    pub(crate) fn clear_tracks(&mut self) {
        self.order.clear();
        self.queue = None;
        self.pos = 0;
        self.touch();
    }

    /// 当前播放顺序应当由哪些曲目组成。有显式队列用队列，否则整库。
    pub fn wanted_ids(&self, catalog: &TrackCatalog) -> Vec<TrackId> {
        match &self.queue {
            Some(ids) => ids
                .iter()
                .copied()
                .filter(|id| catalog.contains(*id))
                .collect(),
            None => catalog.tracks().iter().map(|track| track.id).collect(),
        }
    }

    pub(crate) fn extend_following(&mut self, ids: impl IntoIterator<Item = TrackId>) {
        if self.queue.is_none() {
            self.order.extend(ids);
        }
    }

    pub(crate) fn insert_following(&mut self, id: TrackId, at: usize) {
        if self.queue.is_none() {
            let at = at.min(self.order.len());
            self.order.insert(at, id);
            if at < self.pos {
                self.pos += 1;
            }
            self.clamp_cursor();
        }
    }

    pub(crate) fn restore_following(&mut self, ids: impl IntoIterator<Item = TrackId>) {
        if self.queue.is_none() {
            self.order.extend(ids);
        }
        self.clamp_cursor();
    }

    /// 曲目减少后收拢游标；空队列归零。
    pub(crate) fn clamp_cursor(&mut self) {
        if self.order.is_empty() {
            self.pos = 0;
        } else {
            self.pos = self.pos.min(self.order.len() - 1);
        }
    }

    pub(crate) fn remove_track(&mut self, id: TrackId) {
        if let Some(at) = self.order.iter().position(|x| *x == id) {
            self.order.remove(at);
            if at < self.pos {
                self.pos -= 1;
            }
        }
        if let Some(queue) = &mut self.queue {
            queue.retain(|x| *x != id);
        }
        self.clamp_cursor();
    }

    pub(crate) fn retain_tracks(&mut self, removed: &HashSet<TrackId>) {
        let current = self.current_id();
        self.order.retain(|id| !removed.contains(id));
        if let Some(queue) = &mut self.queue {
            queue.retain(|id| !removed.contains(id));
        }
        self.pos = current
            .and_then(|id| self.order.iter().position(|x| *x == id))
            .unwrap_or_else(|| self.pos.min(self.order.len().saturating_sub(1)));
    }

    pub(crate) fn reseat(&mut self, current: Option<TrackId>) {
        self.pos = current
            .and_then(|id| self.order.iter().position(|x| *x == id))
            .unwrap_or(0)
            .min(self.order.len().saturating_sub(1));
    }

    pub fn set_wrap_at_end(&mut self, wrap: bool) {
        self.wrap_at_end = wrap;
    }

    pub fn set_order_mode(&mut self, mode: OrderMode, catalog: &TrackCatalog, seed: u64) {
        if self.order_mode == mode {
            return;
        }
        self.order_mode = mode;
        self.rebuild(catalog, seed);
    }

    pub fn set_repeat_mode(&mut self, mode: RepeatMode) {
        self.repeat_mode = mode;
    }

    /// 把播放队列定为这批曲目，按给定顺序；`None` 恢复为整个曲库。
    /// 不存在的 id 丢弃，重复的仅保留第一次。
    pub fn set_queue(&mut self, ids: Option<Vec<TrackId>>, catalog: &TrackCatalog, seed: u64) {
        self.queue = ids.map(|ids| {
            let mut seen_ids = HashSet::with_capacity(ids.len());
            ids.into_iter()
                .filter(|id| catalog.contains(*id) && seen_ids.insert(*id))
                .collect()
        });
        self.rebuild(catalog, seed);
    }

    pub fn set_queue_raw(&mut self, ids: Option<Vec<TrackId>>) {
        self.queue = ids;
    }

    /// 当前播放队列；`None` 表示「跟着曲库走」。
    pub fn queue(&self) -> Option<&[TrackId]> {
        self.queue.as_deref()
    }

    pub fn queue_is_empty(&self) -> bool {
        self.queue.as_ref().is_some_and(Vec::is_empty)
    }

    pub(crate) fn freeze_to_order(&mut self) {
        self.queue = Some(self.order.clone());
    }

    /// 把一批曲目插到播放顺序的第 `at` 位（`order` 空间）。
    /// 曲库外的 id 丢弃；已在本批出现过的 id 以最后一次为准（等价于「先移出原位置再插回」）。
    pub fn queue_insert(&mut self, ids: &[TrackId], at: usize, catalog: &TrackCatalog) -> usize {
        let current = self.current_id();
        // 倒序扫描只保留每个 id 的最后一次出现，再翻回正序即得批次的最终排列。
        // 一遍过滤 + 一次重建，把逐条 `contains`/`position` 的 O(N × M) 压到 O(N + M)。
        let mut batch_set: HashSet<TrackId> = HashSet::with_capacity(ids.len());
        let mut batch_rev: Vec<TrackId> = Vec::with_capacity(ids.len());
        for id in ids.iter().rev() {
            if catalog.contains(*id) && batch_set.insert(*id) {
                batch_rev.push(*id);
            }
        }
        if batch_rev.is_empty() {
            return 0;
        }
        batch_rev.reverse();

        // 原顺序里已存在的批次成员是挪位，其余才是新增。
        let existing: HashSet<TrackId> = self.order.iter().copied().collect();
        let added = batch_rev
            .iter()
            .filter(|id| !existing.contains(*id))
            .count();

        // 插入点前被移走的批次成员会让位指针左移；其余成员保持相对顺序。
        let pivot = at.min(self.order.len());
        let removed_before = self.order[..pivot]
            .iter()
            .filter(|id| batch_set.contains(*id))
            .count();
        let insert_at = pivot - removed_before;

        let mut next: Vec<TrackId> = self
            .order
            .iter()
            .copied()
            .filter(|id| !batch_set.contains(id))
            .collect();
        next.splice(insert_at..insert_at, batch_rev);

        self.order = next;
        self.freeze_to_order();
        self.reseat(current);
        self.touch();
        added
    }

    /// 从播放队列移除一首，曲目仍留在曲库里。正在播放的那首不提供。
    pub fn queue_remove(&mut self, id: TrackId) -> bool {
        if self.current_id() == Some(id) {
            return false;
        }
        let Some(at) = self.order.iter().position(|x| *x == id) else {
            return false;
        };
        let current = self.current_id();
        self.order.remove(at);
        self.freeze_to_order();
        self.reseat(current);
        self.touch();
        true
    }

    /// 外部编排模式写回自定义播放顺序，不冻结 `queue`。
    pub fn apply_arranged_order(&mut self, arranged: Vec<TrackId>, catalog: &TrackCatalog) {
        let current = self.current_id();
        let wanted = self.wanted_ids(catalog);
        let allowed: HashSet<TrackId> = wanted.iter().copied().collect();
        let mut seen: HashSet<TrackId> = HashSet::with_capacity(wanted.len());
        let mut next_order: Vec<TrackId> = Vec::with_capacity(wanted.len());

        for id in arranged {
            if allowed.contains(&id) && seen.insert(id) {
                next_order.push(id);
            }
        }
        for id in wanted {
            if seen.insert(id) {
                next_order.push(id);
            }
        }

        self.order = next_order;
        self.reseat(current);
        self.touch();
    }

    /// 按当前顺序轴重建播放顺序。随机模式把当前曲目旋转到首位。
    pub fn rebuild(&mut self, catalog: &TrackCatalog, seed: u64) {
        let current = self.current_id();
        self.order = self.wanted_ids(catalog);

        if self.order_mode.is_shuffle() {
            shuffle(&mut self.order, seed);
            if let Some(id) = current
                && let Some(at) = self.order.iter().position(|x| *x == id)
            {
                self.order.rotate_left(at);
            }
            self.pos = 0;
        } else {
            self.pos = current
                .and_then(|id| self.order.iter().position(|x| *x == id))
                .unwrap_or(0);
        }
        self.touch();
    }

    /// 曲库排序后重建播放顺序；随机与智能混排保留现存 id 的相对序。
    pub(crate) fn rebuild_after_sort(&mut self, catalog: &TrackCatalog) {
        let current = self.current_id();
        let wanted = self.wanted_ids(catalog);

        self.order = if self.order_mode.is_shuffle() || self.order_mode.is_smart_mix() {
            let allowed: HashSet<TrackId> = wanted.iter().copied().collect();
            let mut seen: HashSet<TrackId> = HashSet::with_capacity(wanted.len());
            let mut kept: Vec<TrackId> = Vec::with_capacity(wanted.len());
            for id in &self.order {
                if allowed.contains(id) && seen.insert(*id) {
                    kept.push(*id);
                }
            }
            for id in wanted {
                if seen.insert(id) {
                    kept.push(id);
                }
            }
            kept
        } else {
            wanted
        };

        self.reseat(current);
        self.touch();
    }

    pub fn play_order_index(&mut self, n: usize) -> bool {
        if n < self.order.len() {
            if self.pos != n {
                self.pos = n;
                self.touch_cursor();
            }
            true
        } else {
            false
        }
    }

    pub fn jump_to(&mut self, id: TrackId) -> bool {
        match self.order.iter().position(|x| *x == id) {
            Some(n) => {
                if self.pos != n {
                    self.pos = n;
                    self.touch_cursor();
                }
                true
            }
            None => false,
        }
    }

    pub fn next(&mut self, catalog: &TrackCatalog) -> Advance {
        if self.order.is_empty() {
            return Advance::Stop;
        }
        let wrap = self.repeat_mode == RepeatMode::All || self.wrap_at_end;
        let mut n = self.pos;

        for _ in 0..self.order.len() {
            if n + 1 < self.order.len() {
                n += 1;
            } else if wrap {
                n = 0;
            } else {
                return Advance::Stop;
            }

            if playable_at(catalog, &self.order, n) {
                if self.pos != n {
                    self.pos = n;
                    self.touch_cursor();
                }
                return Advance::To(n);
            }
        }

        Advance::Stop
    }

    pub fn prev(&mut self, catalog: &TrackCatalog) -> Advance {
        if self.order.is_empty() {
            return Advance::Stop;
        }
        let wrap = self.repeat_mode == RepeatMode::All || self.wrap_at_end;
        let mut n = self.pos;

        for _ in 0..self.order.len() {
            if n > 0 {
                n -= 1;
            } else if wrap {
                n = self.order.len() - 1;
            } else {
                return Advance::Restart;
            }

            if playable_at(catalog, &self.order, n) {
                if self.pos != n {
                    self.pos = n;
                    self.touch_cursor();
                }
                return Advance::To(n);
            }
        }

        Advance::Restart
    }

    pub fn on_track_ended(&mut self, catalog: &TrackCatalog) -> Advance {
        if self.repeat_mode == RepeatMode::One && !self.order.is_empty() {
            Advance::Restart
        } else {
            self.next(catalog)
        }
    }

    pub fn peek_on_end(&self, catalog: &TrackCatalog) -> Advance {
        if self.repeat_mode == RepeatMode::One && !self.order.is_empty() {
            return Advance::Restart;
        }
        if self.order.is_empty() {
            return Advance::Stop;
        }
        let wrap = self.repeat_mode == RepeatMode::All || self.wrap_at_end;
        let mut n = self.pos;

        for _ in 0..self.order.len() {
            if n + 1 < self.order.len() {
                n += 1;
            } else if wrap {
                n = 0;
            } else {
                return Advance::Stop;
            }
            if playable_at(catalog, &self.order, n) {
                return Advance::To(n);
            }
        }

        Advance::Stop
    }
}

fn playable_at(catalog: &TrackCatalog, order: &[TrackId], n: usize) -> bool {
    order
        .get(n)
        .and_then(|id| catalog.by_id(*id))
        .is_none_or(Track::is_playable)
}

fn shuffle(ids: &mut [TrackId], seed: u64) {
    // xorshift64。不要密码学强度，但同 seed 必须同结果。
    let mut state = seed | 1;
    for i in (1..ids.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let j = (state % (i as u64 + 1)) as usize;
        ids.swap(i, j);
    }
}
