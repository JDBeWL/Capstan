//! 用户自建歌单，一组有序的曲目引用。与播放队列 [`crate::Playlist`] 是两件事，后者回答
//! 「接下来按什么顺序播」，会随换曲、洗牌、排序重排；`Collection` 只回答「在不在、排第几」。

use std::collections::HashSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::track::TrackId;

/// 歌单标识，由 [`Collections::create`] 从单调计数器发号，删除不回收（复用 id 会让导航历史指错）。
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct CollectionId(pub u64);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    pub id: CollectionId,
    pub name: String,
    /// 成员顺序即显示顺序（新加入的在最前），所以是 `Vec`。存 id 不存曲目，标签更新与重导时歌单自动跟着变。
    pub tracks: Vec<TrackId>,
    /// 用户指定的封面，指向数据目录里的一份拷贝而不是原图。`None` 时界面画派生色块。
    #[serde(default)]
    pub cover: Option<PathBuf>,
}

impl Collection {
    pub fn new(id: CollectionId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            tracks: Vec::new(),
            cover: None,
        }
    }

    pub fn contains(&self, id: TrackId) -> bool {
        self.tracks.contains(&id)
    }

    /// 加入一首。新加入的排在最前，歌单按加入时间倒序，最近加入的排在最前。
    /// 已在册时返回 `false` 且不动位置。
    pub fn add(&mut self, id: TrackId) -> bool {
        if self.contains(id) {
            return false;
        }
        self.tracks.insert(0, id);
        true
    }

    pub fn remove(&mut self, id: TrackId) -> bool {
        let before = self.tracks.len();
        self.tracks.retain(|known| *known != id);
        self.tracks.len() != before
    }

    /// 批量加入，返回真正新增的条数。整批插到最前，批内保持传入顺序；已在册的保持原位。
    pub fn add_all(&mut self, ids: impl IntoIterator<Item = TrackId>) -> usize {
        // 用集合判重把逐条 `contains` 的 O(N²) 降为 O(N)；插入集合即去重。
        let mut known: HashSet<TrackId> = self.tracks.iter().copied().collect();
        let mut fresh = Vec::new();
        for id in ids {
            if known.insert(id) {
                fresh.push(id);
            }
        }
        let added = fresh.len();
        if added > 0 {
            self.tracks.splice(0..0, fresh);
        }
        added
    }

    /// 把第 `from` 首挪走，挪完之后它就站在第 `to` 位（`to` 越界时按末位算）。
    /// 越界、`from == to` 都不动顺序并返回 `false`。
    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        if from == to || from >= self.tracks.len() {
            return false;
        }
        let moved = self.tracks.remove(from);
        let to = to.min(self.tracks.len());
        self.tracks.insert(to, moved);
        true
    }

    /// 按 `ordered` 重排歌单中命中的成员；不在 `ordered` 中的其余成员保留原相对顺序附在末尾。
    /// 顺序未变化时返回 `false`。
    pub fn reorder_matching(&mut self, ordered: &[TrackId]) -> bool {
        // 成员集合与已用集合各判一次，单遍重建即可，避免 `contains` 在两层循环里退化为 O(N²)。
        let members: HashSet<TrackId> = self.tracks.iter().copied().collect();
        let mut seen: HashSet<TrackId> = HashSet::with_capacity(self.tracks.len());
        let mut next = Vec::with_capacity(self.tracks.len());
        for &id in ordered {
            if members.contains(&id) && seen.insert(id) {
                next.push(id);
            }
        }
        for &id in &self.tracks {
            if seen.insert(id) {
                next.push(id);
            }
        }
        if next == self.tracks {
            return false;
        }
        self.tracks = next;
        true
    }

    /// 曲目已不在曲库时成员 id 留着无害。视图按 id 解析，解析不出就不画那一行，也不主动清理。
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }
}

/// 全部歌单，落盘见 `capstan_ui::collections_store`。数组顺序即界面顺序（创建顺序）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Collections {
    /// 下一个可发的 id。只增不减。
    #[serde(default)]
    next: u64,
    #[serde(default)]
    items: Vec<Collection>,
}

impl Collections {
    pub fn persistence_parts(&self) -> (u64, &[Collection]) {
        (self.next, &self.items)
    }

    /// 把发号器推到已有 id 之上。文件里的 `next` 比最大 id 还小（手改过、或旧版本写的）时，
    /// `create` 会发出重复 id，那两个歌单会互相覆盖封面并导致误删。
    pub fn normalize_next(&mut self) {
        if let Some(max) = self.items.iter().map(|item| item.id.0).max() {
            self.next = self.next.max(max + 1);
        }
    }

    /// 名字只 trim 不查重。重名是允许的（按 id 定位，重名不会造成歧义），
    /// 但空名会让侧栏出现一个无法点击的条目，所以拒掉。
    pub fn create(&mut self, name: &str) -> Option<Collection> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let collection = Collection::new(CollectionId(self.next), name);
        self.next += 1;
        self.items.push(collection.clone());
        Some(collection)
    }

    pub fn remove(&mut self, id: CollectionId) -> bool {
        let before = self.items.len();
        self.items.retain(|item| item.id != id);
        self.items.len() != before
    }

    /// 换封面。`None` 是「恢复默认」，同样要落盘，所以不区分「没改到」。
    pub fn set_cover(&mut self, id: CollectionId, cover: Option<PathBuf>) -> bool {
        match self.items.iter_mut().find(|item| item.id == id) {
            Some(item) => {
                item.cover = cover;
                true
            }
            None => false,
        }
    }

    /// 改名。空名同样拒掉，返回是否改成了。
    pub fn rename(&mut self, id: CollectionId, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        match self.items.iter_mut().find(|item| item.id == id) {
            Some(item) => {
                name.clone_into(&mut item.name);
                true
            }
            None => false,
        }
    }

    pub fn get(&self, id: CollectionId) -> Option<&Collection> {
        self.items.iter().find(|item| item.id == id)
    }

    pub fn get_mut(&mut self, id: CollectionId) -> Option<&mut Collection> {
        self.items.iter_mut().find(|item| item.id == id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Collection> {
        self.items.iter()
    }

    /// 迁移等需要就地重写曲目 id 的场景。
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Collection> {
        self.items.iter_mut()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::{Collection, CollectionId, Collections};
    use crate::track::TrackId;

    /// 空名不该产生一个「点不动的条目」，正名要 trim 掉首尾空白。
    #[test]
    fn create_trims_and_rejects_blank_names() {
        let mut lists = Collections::default();
        assert!(lists.create("   ").is_none(), "纯空白应当被拒");
        let made = lists.create("  深夜写歌  ").expect("正名不该被拒");
        assert_eq!(made.name, "深夜写歌");
        assert_eq!(lists.len(), 1);
    }

    /// id 必须单调。删掉一个之后新建的不能顶用同一个 id，
    /// 否则导航历史里还没退出的旧条目会指向新歌单。
    #[test]
    fn ids_are_never_reused() {
        let mut lists = Collections::default();
        let first = lists.create("一").expect("建一").id;
        assert!(lists.remove(first));
        let second = lists.create("二").expect("建二").id;
        assert_ne!(first, second, "id 被回收了");
        assert!(lists.get(first).is_none());
    }

    /// 重名允许。定位靠 id，不靠名字。
    #[test]
    fn duplicate_names_are_allowed() {
        let mut lists = Collections::default();
        let a = lists.create("通勤").expect("建 a").id;
        let b = lists.create("通勤").expect("建 b").id;
        assert_ne!(a, b);
        assert_eq!(lists.len(), 2);
    }

    #[test]
    fn add_is_idempotent_and_keeps_position() {
        let (x, y, z) = (TrackId(1), TrackId(2), TrackId(3));
        let mut list = Collection::new(CollectionId(0), "通勤");

        assert!(list.add(x));
        assert!(list.add(y));
        assert!(!list.add(x), "重复加入应被拒");
        assert_eq!(
            list.tracks,
            vec![y, x],
            "最近加入的排在最前；重复加入不该把歌挪位"
        );

        assert!(list.add(z));
        assert!(list.remove(y));
        assert_eq!(list.tracks, vec![z, x]);
        assert!(!list.remove(y), "再删一次应当无事发生");
        assert!(!list.contains(y));
    }

    #[test]
    fn rename_targets_one_list_only() {
        let mut lists = Collections::default();
        let a = lists.create("一").expect("建 a").id;
        let b = lists.create("二").expect("建 b").id;

        assert!(lists.rename(a, "改名"));
        assert_eq!(lists.get(a).expect("a 还在").name, "改名");
        assert_eq!(lists.get(b).expect("b 还在").name, "二");
        assert!(!lists.rename(a, "  "), "空名不该把条目清空");
        assert!(!lists.rename(CollectionId(999), "不存在"));
    }

    /// 拖拽排序落到数据层就是这一条，`to` 是「挪完之后站在第几位」。
    /// 界面上的「插到某行前面」要换算成这个下标，换算规则由 UI 层测试覆盖。
    #[test]
    fn move_item_puts_the_track_at_the_target_index() {
        let ids = |list: &Collection| list.tracks.iter().map(|t| t.0).collect::<Vec<_>>();
        let mut list = Collection::new(CollectionId(0), "通勤");
        // 直接摆好初始顺序，免得和「新加入排在最前」的默认叠在一起看。
        list.tracks = vec![TrackId(1), TrackId(2), TrackId(3), TrackId(4)];

        assert!(list.move_item(0, 2));
        assert_eq!(ids(&list), vec![2, 3, 1, 4], "1 应当站在第 3 位");

        assert!(list.move_item(3, 0));
        assert_eq!(ids(&list), vec![4, 2, 3, 1]);

        // 往后挪到底。越界的 `to` 按末位算，而不是 panic。
        assert!(list.move_item(0, 9));
        assert_eq!(ids(&list), vec![2, 3, 1, 4]);

        assert!(!list.move_item(1, 1), "原地不动不该算改成了");
        assert!(!list.move_item(9, 0), "越界不该改顺序");
        assert_eq!(ids(&list), vec![2, 3, 1, 4]);
    }

    #[test]
    fn add_all_counts_only_the_new_ones() {
        let mut list = Collection::new(CollectionId(0), "通勤");
        list.add(TrackId(1));

        assert_eq!(
            list.add_all([TrackId(1), TrackId(2), TrackId(3)]),
            2,
            "已在册的不该被重复计数"
        );
        assert_eq!(
            list.tracks,
            vec![TrackId(2), TrackId(3), TrackId(1)],
            "整批插到最前，批内保持传入顺序"
        );
    }

    #[test]
    fn normalize_next_keeps_new_ids_unique() {
        let mut lists = Collections::default();
        assert_eq!(
            lists.create("甲").expect("非空名字该建出来").id,
            CollectionId(0)
        );
        assert_eq!(
            lists.create("乙").expect("非空名字该建出来").id,
            CollectionId(1)
        );

        lists.next = 0;
        lists.normalize_next();
        assert_eq!(
            lists.create("丙").expect("非空名字该建出来").id,
            CollectionId(2),
            "不能发出重复 id"
        );
    }

    #[test]
    fn reorder_matching_reorders_known_members_and_preserves_ghosts() {
        let mut list = Collection::new(CollectionId(0), "夜跑");
        list.tracks = vec![TrackId(1), TrackId(99), TrackId(2), TrackId(3)];

        assert!(list.reorder_matching(&[TrackId(3), TrackId(1), TrackId(2)]));
        assert_eq!(
            list.tracks,
            vec![TrackId(3), TrackId(1), TrackId(2), TrackId(99)],
            "命中的成员按目标顺序排列，幽灵成员保留在末尾"
        );
        assert!(
            !list.reorder_matching(&[TrackId(3), TrackId(1), TrackId(2)]),
            "顺序未变时应返回 false"
        );
    }

    /// 万级批量合并时，新成员整批插到最前并保持传入顺序，已在册的原位不动，重复项只计一次。
    #[test]
    fn add_all_handles_a_large_batch_in_order() {
        let mut list = Collection::new(CollectionId(0), "大");
        list.tracks = (0..5_000u64).map(TrackId).collect();

        // 前半批已在册（0..2_500），后半批是新成员（5_000..7_500）；末尾再叠一遍重复项验证去重。
        let mut incoming: Vec<TrackId> =
            (0..2_500u64).chain(5_000..7_500u64).map(TrackId).collect();
        incoming.extend((5_000..7_500u64).map(TrackId));

        assert_eq!(list.add_all(incoming), 2_500, "重复项不该被重复计数");
        assert_eq!(list.tracks.len(), 7_500);

        let expected_new: Vec<TrackId> = (5_000..7_500u64).map(TrackId).collect();
        assert_eq!(
            &list.tracks[..2_500],
            expected_new.as_slice(),
            "新成员整批插到最前且保持传入顺序"
        );
        let expected_old: Vec<TrackId> = (0..5_000u64).map(TrackId).collect();
        assert_eq!(
            &list.tracks[2_500..],
            expected_old.as_slice(),
            "已在册的成员保持原位"
        );
    }

    /// 万级重排时，命中成员按目标顺序靠前，幽灵行保持原相对顺序附在末尾。
    #[test]
    fn reorder_matching_large_list_keeps_ghosts_in_original_order() {
        let mut list = Collection::new(CollectionId(0), "大");
        // 偶数位是幽灵（不在曲库），奇数位是命中成员。
        let mut tracks = Vec::with_capacity(10_000);
        for n in 0..5_000u64 {
            tracks.push(TrackId(10_000 + n));
            tracks.push(TrackId(n));
        }
        list.tracks = tracks;

        let ordered: Vec<TrackId> = (0..5_000u64).rev().map(TrackId).collect();
        assert!(list.reorder_matching(&ordered));

        assert_eq!(
            &list.tracks[..5_000],
            ordered.as_slice(),
            "命中成员按目标顺序排列"
        );
        let expected_ghosts: Vec<TrackId> = (0..5_000u64).map(|n| TrackId(10_000 + n)).collect();
        assert_eq!(
            &list.tracks[5_000..],
            expected_ghosts.as_slice(),
            "幽灵行保留原相对顺序"
        );
        assert!(
            !list.reorder_matching(&ordered),
            "顺序已定后再次重排应返回 false"
        );
    }
}
