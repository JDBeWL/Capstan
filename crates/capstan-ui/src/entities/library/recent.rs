//! 「最近播放」与队列的「即将播放」「已播放」是两套口径，[`LibraryEntity::recent_tracks`] 取自
//! `recents.json`、跨重启；[`LibraryEntity::just_played`] 是当前队列光标前的几段，随队列重建消失。

use capstan_core::{Track, TrackId};

use crate::platform::*;

use super::{LibraryEntity, UserDataEvent};

impl LibraryEntity {
    /// 播放队列。从当前往后 `limit` 首，按实际播放顺序（`order`，随机模式下与 `tracks` 不同）。
    pub fn upcoming(&self, limit: usize) -> Vec<Track> {
        let position = self.playlist.cursor();
        self.playlist
            .order()
            .iter()
            .skip(position)
            .take(limit)
            .filter_map(|id| self.playlist.by_id(*id).cloned())
            .collect()
    }

    /// 播放队列前 `limit` 个的 id，口径同 [`Self::upcoming`]，但不 clone `Track`。
    pub fn upcoming_ids(&self, limit: usize) -> Vec<TrackId> {
        let position = self.playlist.cursor();
        self.playlist
            .order()
            .iter()
            .skip(position)
            .filter(|id| self.playlist.by_id(**id).is_some())
            .take(limit)
            .copied()
            .collect()
    }

    /// 当前队列里光标前面那几段，顺序由远及近。不是播放史，首页的「最近播放」走 [`Self::recent_tracks`]。
    pub fn just_played(&self, limit: usize) -> Vec<Track> {
        self.just_played_ids(limit)
            .into_iter()
            .filter_map(|id| self.playlist.by_id(id).cloned())
            .collect()
    }

    /// 已播段的 id，口径同 [`Self::just_played`]，但不 clone `Track`。
    pub fn just_played_ids(&self, limit: usize) -> Vec<TrackId> {
        let position = self.playlist.cursor();
        let start = position.saturating_sub(limit);
        self.playlist
            .order()
            .iter()
            .skip(start)
            .take(position - start)
            .filter(|id| self.playlist.by_id(**id).is_some())
            .copied()
            .collect()
    }

    /// 仅在本地曲库内按 `TrackId` 查找曲目，排除插件临时队列与远程流。
    pub(super) fn local_track(&self, id: TrackId) -> Option<&Track> {
        self.playlist
            .index_of(id)
            .and_then(|index| self.playlist.tracks().get(index))
            .filter(|track| !track.is_remote())
    }

    /// 本地曲库范围内最近播放的前 `limit` 首曲目 ID，跳过失效或历史残留的远程 ID。
    pub(super) fn local_recent_ids(&self, limit: usize) -> Vec<TrackId> {
        self.user
            .recents
            .all()
            .iter()
            .copied()
            .filter(|id| self.local_track(*id).is_some())
            .take(limit)
            .collect()
    }

    /// 记一笔「这首开始播了」，跨重启保留。仅记录本地曲库曲目，插件临时队列不写入。
    pub fn record_played(&mut self, id: TrackId, cx: &mut Context<Self>) {
        if self.local_track(id).is_none() {
            return;
        }
        let order_changed = self.user.recents.all().first() != Some(&id);
        self.user.recents.record(id);
        // 重播也要更新 played_at，只有列表顺序变化时才刷新首页。
        self.user.recents.save(&self.persistence);
        if order_changed {
            self.touch_listening();
            self.emit_user_data(UserDataEvent::RecentsChanged, cx);
        }
    }

    /// 首页要的「最近播放」。仅从本地曲库解析，最近在前，跳过已移出曲库或历史残留的远程 ID。
    pub fn recent_tracks(&self, limit: usize) -> Vec<Track> {
        self.user
            .recents
            .all()
            .iter()
            .filter_map(|id| self.local_track(*id))
            .take(limit)
            .cloned()
            .collect()
    }

    /// 已记录的条数，含失效 id，对应 `recents.json` 的实际长度；
    /// `recent_tracks(..).len()` 会排除失效条目。
    pub fn recent_count(&self) -> usize {
        self.user.recents.len()
    }
}
