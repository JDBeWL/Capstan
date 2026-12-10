//! 喜欢与关注。状态由 [`crate::entities::UserDataEntity`] 持有，
//! 曲库只负责把 `TrackId` 映射到目录并转发操作。

use capstan_core::TrackId;

use crate::platform::*;

use super::{LibraryEntity, LibraryEvent};

impl LibraryEntity {
    pub fn is_liked(&self, cx: &App, id: TrackId) -> bool {
        self.user_data
            .as_ref()
            .is_some_and(|user| user.read(cx).is_liked(id))
    }

    pub fn liked_count(&self, cx: &App) -> usize {
        self.user_data
            .as_ref()
            .map_or(0, |user| user.read(cx).liked_count())
    }

    /// 切换收藏状态并返回切换后的值。本地曲目落盘，插件曲目仅更新远程内存收藏态并触发同步事件。
    pub fn toggle_like(&mut self, id: TrackId, cx: &mut Context<Self>) -> bool {
        let Some(user) = self.user_data.clone() else {
            return false;
        };
        if let Some((plugin_id, item_id)) = self.playlist.by_id(id).and_then(|track| {
            track
                .plugin_origin()
                .map(|(plugin, item)| (plugin.to_owned(), item.to_owned()))
        }) {
            let now_liked = !user.read(cx).is_liked(id);
            user.update(cx, |user, cx| user.set_remote_like(id, now_liked, cx));
            cx.emit(LibraryEvent::PluginLikeRequested {
                id,
                plugin_id,
                item_id,
                liked: now_liked,
            });
            return now_liked;
        }
        let now_liked = user.update(cx, |user, cx| user.toggle_like(id, cx));
        self.user.liked_fingerprint = user.read(cx).liked_fingerprint();
        self.touch_data();
        now_liked
    }

    pub fn set_remote_like(&mut self, id: TrackId, liked: bool, cx: &mut Context<Self>) {
        let Some(user) = self.user_data.clone() else {
            return;
        };
        user.update(cx, |user, cx| user.set_remote_like(id, liked, cx));
    }

    pub fn sync_remote_likes(
        &mut self,
        updates: impl IntoIterator<Item = (TrackId, bool)>,
        cx: &mut Context<Self>,
    ) {
        let Some(user) = self.user_data.clone() else {
            return;
        };
        user.update(cx, |user, cx| user.sync_remote_likes(updates, cx));
    }

    pub fn is_following(&self, cx: &App, name: &str) -> bool {
        self.user_data
            .as_ref()
            .is_some_and(|user| user.read(cx).is_following(name))
    }

    pub fn followed_count(&self, cx: &App) -> usize {
        self.user_data
            .as_ref()
            .map_or(0, |user| user.read(cx).followed_count())
    }

    /// 切换关注状态并返回切换后的值，落盘与事件由用户数据实体负责。
    pub fn toggle_follow(&mut self, name: impl AsRef<str>, cx: &mut Context<Self>) -> bool {
        let Some(user) = self.user_data.clone() else {
            return false;
        };
        let now_following = user.update(cx, |user, cx| user.toggle_follow(name, cx));
        self.touch_data();
        cx.emit(LibraryEvent::FollowChanged);
        now_following
    }

    /// 批量收藏，只落盘一次。已是收藏的不重复计数。
    pub fn like_many(&mut self, tracks: &[TrackId], cx: &mut Context<Self>) -> usize {
        let Some(user) = self.user_data.clone() else {
            return 0;
        };
        let added = user.update(cx, |user, cx| user.like_many(tracks, cx));
        if added > 0 {
            self.user.liked_fingerprint = user.read(cx).liked_fingerprint();
            self.touch_data();
        }
        added
    }

    /// 收藏的曲目，按曲库当前顺序。
    pub fn liked_tracks(&self, cx: &App) -> Vec<TrackId> {
        let Some(user) = &self.user_data else {
            return Vec::new();
        };
        let user = user.read(cx);
        self.playlist
            .tracks()
            .iter()
            .filter(|track| user.is_liked(track.id))
            .map(|track| track.id)
            .collect()
    }
}
