//! 「喜欢」集合，独立于 `Settings` 落盘到 SQLite 的 `likes` 表。
//! 读不到退回空集合，写不进只记日志（见 [`crate::persist`]）。

use std::collections::{HashMap, HashSet};

use capstan_core::TrackId;

/// 用 `HashSet`。「这首喜不喜欢」在每个可见行上每帧都查一次，`Vec` 的线性查找可测量。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Likes {
    ids: HashSet<TrackId>,
    added_at: HashMap<TrackId, i64>,
}

impl Likes {
    /// 从启动快照构造，避免二次开库。
    pub fn from_ids(ids: impl IntoIterator<Item = TrackId>) -> Self {
        Self {
            ids: ids.into_iter().collect(),
            added_at: HashMap::new(),
        }
    }

    /// 与启动加载合并，加载期间用户新点的收藏不能丢。
    pub fn merge(&mut self, other: &Self) {
        self.ids.extend(other.ids.iter().copied());
        for (&id, &at) in &other.added_at {
            let known = self.added_at.entry(id).or_insert(at);
            *known = (*known).max(at);
        }
    }

    pub fn save(&self, persistence: &crate::persist::PersistenceHandle) {
        // 集合无序，排序后写入让数据库在两次保存之间稳定。
        let mut ids: Vec<TrackId> = self.ids.iter().copied().collect();
        ids.sort_unstable();
        persistence.save_timed_likes(
            ids.into_iter()
                .map(|id| (id, self.added_at.get(&id).copied()))
                .collect(),
        );
    }

    pub fn contains(&self, id: TrackId) -> bool {
        self.ids.contains(&id)
    }

    /// 与顺序无关的廉价指纹。收藏增删后由曲库缓存，避免每日推荐每次调用都遍历整个收藏集。
    pub fn fingerprint(&self) -> u64 {
        self.ids
            .iter()
            .fold(0u64, |acc, id| acc ^ id.0.rotate_left(17))
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// 取反收藏状态，返回切换后是否已收藏。
    pub fn toggle(&mut self, id: TrackId) -> bool {
        if self.ids.remove(&id) {
            self.added_at.remove(&id);
            false
        } else {
            self.ids.insert(id);
            self.added_at.insert(id, crate::persist::event_time_ms());
            true
        }
    }

    /// 批量收藏，返回真正新增的条数。已收藏的不能算进去，否则调用方会以为存盘成功了。
    pub fn insert_all(&mut self, ids: impl IntoIterator<Item = TrackId>) -> usize {
        let before = self.ids.len();
        let now = crate::persist::event_time_ms();
        for id in ids {
            if self.ids.insert(id) {
                self.added_at.insert(id, now);
            }
        }
        self.ids.len() - before
    }
}

#[cfg(test)]
mod tests {
    use super::Likes;
    use capstan_core::TrackId;

    #[test]
    fn toggle_flips_and_reports_the_new_state() {
        let mut likes = Likes::default();
        let id = TrackId(7);

        assert!(!likes.contains(id));
        assert!(likes.toggle(id), "第一次切换应当变成「已收藏」");
        assert!(likes.contains(id));
        assert_eq!(likes.len(), 1);

        assert!(!likes.toggle(id), "第二次切换应当取消收藏");
        assert!(!likes.contains(id));
        assert!(likes.is_empty());
    }

    #[test]
    fn insert_all_counts_only_the_new_ones() {
        let mut likes = Likes::default();
        likes.toggle(TrackId(1));

        assert_eq!(
            likes.insert_all([TrackId(1), TrackId(2)]),
            1,
            "重复的不应计数"
        );
        assert!(likes.contains(TrackId(2)));
        assert_eq!(likes.insert_all([]), 0, "空批量不该改动集合");
    }
}
