//! 用户数据实体，持有喜欢与关注的状态。它独立于曲库目录与播放队列持有
//! `Likes` 与 `Follows`，变更时只发出自身事件，不调用 `LibraryEntity::notify`；
//! 曲库通过 `Entity<UserDataEntity>` 读写。

use std::collections::HashSet;

use capstan_core::TrackId;

use crate::follows::Follows;
use crate::likes::Likes;
use crate::persist::PersistenceHandle;
use crate::platform::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserDataEvent {
    LikesChanged,
    FollowsChanged,
    CollectionsChanged,
    RecentsChanged,
}

pub struct UserDataEntity {
    liked: Likes,
    /// 插件远程曲目的内存收藏态（与本地 likes.json 隔离，由插件返回与红心同步操作驱动）。
    remote_likes: HashSet<TrackId>,
    followed: Follows,
    liked_fingerprint: u64,
    persistence: PersistenceHandle,
}

impl EventEmitter<UserDataEvent> for UserDataEntity {}

impl UserDataEntity {
    pub fn new(persistence: PersistenceHandle, liked: Likes, followed: Follows) -> Self {
        let liked_fingerprint = liked.fingerprint();
        Self {
            liked,
            remote_likes: HashSet::new(),
            followed,
            liked_fingerprint,
            persistence,
        }
    }

    /// 首屏后台读取完成后合并，覆盖启动期间尚未落盘的空集合。
    pub fn merge(&mut self, likes: &Likes, follows: &Follows, cx: &mut Context<Self>) {
        self.liked.merge(likes);
        self.followed.merge(follows);
        self.liked_fingerprint = self.liked.fingerprint();
        // 全项目消费方都监听 `UserDataEvent`，这里不能只 `notify` 自身（无人 observe），
        // 否则首屏读回收藏与关注后各缓存视图不会刷新。
        cx.emit(UserDataEvent::LikesChanged);
        cx.emit(UserDataEvent::FollowsChanged);
    }

    pub fn is_liked(&self, id: TrackId) -> bool {
        self.liked.contains(id) || self.remote_likes.contains(&id)
    }

    pub fn set_remote_like(&mut self, id: TrackId, liked: bool, cx: &mut Context<Self>) {
        let changed = if liked {
            self.remote_likes.insert(id)
        } else {
            self.remote_likes.remove(&id)
        };
        if changed {
            cx.emit(UserDataEvent::LikesChanged);
        }
    }

    pub fn sync_remote_likes(
        &mut self,
        updates: impl IntoIterator<Item = (TrackId, bool)>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        for (id, liked) in updates {
            let entry_changed = if liked {
                self.remote_likes.insert(id)
            } else {
                self.remote_likes.remove(&id)
            };
            changed |= entry_changed;
        }
        if changed {
            cx.emit(UserDataEvent::LikesChanged);
        }
    }

    pub fn liked_count(&self) -> usize {
        self.liked.len()
    }

    pub fn liked_fingerprint(&self) -> u64 {
        self.liked_fingerprint
    }

    pub fn toggle_like(&mut self, id: TrackId, cx: &mut Context<Self>) -> bool {
        let now_liked = self.liked.toggle(id);
        self.liked_fingerprint = self.liked.fingerprint();
        self.liked.save(&self.persistence);
        cx.emit(UserDataEvent::LikesChanged);
        now_liked
    }

    pub fn like_many(&mut self, tracks: &[TrackId], cx: &mut Context<Self>) -> usize {
        let added = self.liked.insert_all(tracks.iter().copied());
        if added == 0 {
            return 0;
        }
        self.liked_fingerprint = self.liked.fingerprint();
        self.liked.save(&self.persistence);
        cx.emit(UserDataEvent::LikesChanged);
        added
    }

    pub fn is_following(&self, name: &str) -> bool {
        self.followed.contains(name)
    }

    pub fn followed_count(&self) -> usize {
        self.followed.len()
    }

    pub fn toggle_follow(&mut self, name: impl AsRef<str>, cx: &mut Context<Self>) -> bool {
        let now_following = self.followed.toggle(name.as_ref());
        self.followed.save(&self.persistence);
        cx.emit(UserDataEvent::FollowsChanged);
        now_following
    }
}
