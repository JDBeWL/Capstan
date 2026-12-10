//! 曲库实体，管播放列表、队列顺序、作用域与导入流程。
//! 曲目集合变了要走三件套，`persist` + `invalidate` + `recompute_visible`。

use std::rc::Rc;

use capstan_core::{
    CollectionId, Collections, OrderMode, Playlist, RepeatMode, SortKey, Track, TrackId,
};

use crate::platform::*;

use super::browse::BrowseState;
pub use super::browse::{BrowseEntity, BrowseEvent};
use super::catalog::CatalogState;
pub use super::catalog::{CatalogEntity, CatalogEvent};
use super::queue::QueueState;
pub use super::queue::{QueueEntity, QueueEvent};
pub use super::user_data::UserDataEntity;
use super::user_data::UserDataEvent;

mod collections;
mod daily;
mod groups;
mod likes_follows;
mod mutation;
mod navigation;
mod playback_control;
mod query;
mod recent;
mod scan;
mod scope;

pub use collections::CollectionSummary;
pub use daily::{DAILY_LIMIT, DAILY_NAME, today_badge, today_label};
pub use playback_control::{RepeatState, Step};
pub use query::searching;
pub use scan::ScanProgress;
pub use scope::{FAVORITES_NAME, Scope, ScopeKind};

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum LibraryEvent {
    Play(Track),
    /// 键盘光标移到了第 `usize` 行。滚动是副作用，不能放在 render 里做，只能用事件推到明确时机。
    FocusMoved(usize),
    /// 关注状态变了。详情页头图由 `RootView` 内联渲染、不 observe 实体，只能靠这个事件推重绘。
    FollowChanged,
    /// 作用域真的换了才发。`set_scope` 是唯一发出者，值没变不发；歌词遮罩只监听它。
    ScopeChanged,
    /// 一次导入或补扫完成。`scanned` 为扫到的文件数，含已在库的；`added` 为新入库的数量，
    /// `refreshed` 是重读过标签的；`quiet` 表示这是启动补扫，没有新增就不必打扰用户。
    Imported {
        scanned: usize,
        added: usize,
        refreshed: usize,
        quiet: bool,
    },
    /// 启动时的曲库缓存已经读完并合并。续播要等它，才不会在空曲库里把 resume.json 清掉。
    Loaded,
    /// 一次「重读全部标签」跑完了。与 [`Self::Imported`] 分开：
    /// 那是扫描目录的结果，这是用户明确点的一次刷新，文案不该说「已在曲库里」。
    Refreshed {
        /// 真正重读了几首。
        count: usize,
        /// 顺手剔掉了几首已经不在磁盘上的曲目（改名、删除、换盘符）。
        dropped: usize,
    },
    /// 一次操作未能完成，附带的文案直接展示给用户，即底部提示。
    Failed(String),
    /// 曲库侧的偏好变了。随机、智能混排、循环、排序键、跟随播放。落盘由 `RootView` 统一负责，
    /// 曲库不持有设置实体，也不该知道 `settings.json` 长什么样。
    PrefsChanged,
    /// 需要由上层结合离线分析结果重新执行智能混排队列编排。
    SmartMixRequested,
    /// 需要由上层结合离线分析结果对指定自建歌单执行一次性智能重排。
    SmartReorderCollection(CollectionId),
    /// 这些曲目的离线分析结果作废了，文件内容被换过，或者这几行已经被剔出曲库。
    /// 分析结果按 id 缓存，上层不丢掉它们，同一首歌的旧 BPM 与调性会一直跟着新文件走。
    AnalysisDropped(Vec<TrackId>),
    /// 远端插件曲目的红心状态切换请求，交由根视图在后台调用插件 `sync_like` 同步。
    PluginLikeRequested {
        id: TrackId,
        plugin_id: String,
        item_id: String,
        liked: bool,
    },
}

/// 收藏、关注、自建歌单、最近播放、搜索与每日推荐缓存。写入频繁但与其他状态解耦。
struct UserDataState {
    liked_fingerprint: u64,
    collections: Collections,
    recents: crate::recents::Recents,
    history: crate::search_history::SearchHistory,
    daily_cache: std::cell::RefCell<Option<daily::DailyCache>>,
}

pub struct LibraryEntity {
    /// 持久化句柄。启动、增量写库与收藏落盘都走它，测试可指向临时目录。
    persistence: crate::persist::PersistenceHandle,
    /// 收藏与关注的状态与通知所有者。
    user_data: Option<Entity<UserDataEntity>>,
    /// 队列偏好、种子与切歌方向的状态所有者。
    queue: Option<Entity<QueueEntity>>,
    /// 供同步读写的共享队列状态。
    queue_state: Rc<QueueState>,
    /// 搜索、作用域、焦点变化的状态所有者。
    browse: Option<Entity<BrowseEntity>>,
    /// 供同步读写的共享浏览状态。
    browse_state: Rc<BrowseState>,
    /// 目录元数据、扫描进度与分组缓存的状态所有者。
    catalog: Option<Entity<CatalogEntity>>,
    /// 供同步读写的共享目录状态。
    catalog_state: Rc<CatalogState>,
    /// 曲目与队列结构。大量查询返回借用切片，保留直接字段。
    playlist: Playlist,
    user: UserDataState,
}
impl EventEmitter<LibraryEvent> for LibraryEntity {}

/// 曲目目录、标签、分组缓存或扫描进度变化。
/// 作用域、搜索词、可见投影或键盘焦点变化。
#[cfg(test)]
impl LibraryEntity {
    /// 测试用构造不读盘、不起后台任务，曲目直接装进队列。字段与 `new` 保持同步。
    pub(crate) fn for_test(tracks: Vec<capstan_core::Track>) -> Self {
        let mut playlist = Playlist::new();
        playlist.push(tracks);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |value| value.as_nanos());
        let persistence = crate::persist::PersistenceHandle::open(
            std::env::temp_dir().join(format!("capstan-test-library-{unique}")),
        )
        .expect("测试持久化句柄");
        Self {
            persistence,
            user_data: None,
            queue: None,
            queue_state: Rc::new(QueueState::default()),
            catalog: None,
            catalog_state: Rc::new(CatalogState::default()),
            playlist,
            browse: None,
            browse_state: Rc::new(BrowseState::default()),
            user: UserDataState {
                liked_fingerprint: 0,
                collections: Collections::default(),
                recents: crate::recents::Recents::default(),
                history: crate::search_history::SearchHistory::default(),
                daily_cache: std::cell::RefCell::new(None),
            },
        }
    }
}

impl LibraryEntity {
    pub fn new(
        persistence: &crate::persist::PersistenceHandle,
        user_data: Entity<UserDataEntity>,
        queue: Entity<QueueEntity>,
        catalog: Entity<CatalogEntity>,
        browse: Entity<BrowseEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        let queue_state = queue.read(cx).state();
        let catalog_state = catalog.read(cx).state();
        let browse_state = browse.read(cx).state();
        catalog_state.loading.set(true);
        *catalog_state.roots.borrow_mut() = crate::roots_store::load();
        // 建库与读取都交给后台一次性完成，UI 线程不碰 SQLite。
        let mut this = Self {
            persistence: persistence.clone(),
            user_data: Some(user_data),
            queue: Some(queue),
            queue_state,
            catalog: Some(catalog),
            catalog_state,
            playlist: Playlist::new(),
            browse: Some(browse),
            browse_state,
            user: UserDataState {
                liked_fingerprint: 0,
                collections: Collections::default(),
                recents: crate::recents::Recents::default(),
                history: crate::search_history::SearchHistory::load(),
                daily_cache: std::cell::RefCell::new(None),
            },
        };
        this.user.liked_fingerprint = 0;

        let executor = cx.background_executor().clone();
        let handle = persistence.clone();
        let load = cx.spawn(async move |this, cx| {
            let boot = executor
                .spawn(async move {
                    handle.init();
                    handle.load_bootstrap()
                })
                .await;
            this.update(cx, |this, cx| this.finish_initial_load(boot, cx))
                .ok();
        });
        *this.catalog_state.load_task.borrow_mut() = Some(load);
        this
    }

    /// 首屏曲库是否仍在后台读取。
    pub fn loading(&self) -> bool {
        self.catalog_state.loading.get()
    }

    /// 收藏与关注组件订阅这个实体，而不是观察整个曲库。
    pub fn user_data(&self) -> Option<Entity<UserDataEntity>> {
        self.user_data.clone()
    }

    fn emit_user_data(&self, event: UserDataEvent, cx: &mut Context<Self>) {
        if let Some(entity) = &self.user_data {
            entity.update(cx, |_, cx| cx.emit(event));
        }
    }

    pub fn queue_entity(&self) -> Option<Entity<QueueEntity>> {
        self.queue.clone()
    }

    fn emit_queue(&self, cx: &mut Context<Self>) {
        if let Some(queue) = &self.queue {
            queue.update(cx, |_, cx| cx.emit(QueueEvent::Changed));
        }
    }

    pub fn catalog_entity(&self) -> Option<Entity<CatalogEntity>> {
        self.catalog.clone()
    }

    fn emit_catalog(&self, cx: &mut Context<Self>) {
        if let Some(catalog) = &self.catalog {
            catalog.update(cx, |_, cx| cx.emit(CatalogEvent::Changed));
        }
    }

    pub fn browse_entity(&self) -> Option<Entity<BrowseEntity>> {
        self.browse.clone()
    }

    fn emit_browse(&self, cx: &mut Context<Self>) {
        if let Some(browse) = &self.browse {
            browse.update(cx, |_, cx| cx.emit(BrowseEvent::Changed));
        }
    }

    /// 订阅目录、队列、浏览三个变化信号。喜欢与关注不在这里，避免用户数据变更唤醒列表与扫描。
    pub fn change_subscriptions<T: 'static>(
        library: &Entity<Self>,
        cx: &mut Context<T>,
    ) -> Vec<Subscription> {
        let (catalog, queue, browse) = {
            let this = library.read(cx);
            (
                this.catalog_entity(),
                this.queue_entity(),
                this.browse_entity(),
            )
        };
        let mut subs = Vec::new();
        if let Some(signal) = catalog {
            subs.push(cx.subscribe(&signal, |_, _, _: &CatalogEvent, cx| cx.notify()));
        }
        if let Some(signal) = queue {
            subs.push(cx.subscribe(&signal, |_, _, _: &QueueEvent, cx| cx.notify()));
        }
        if let Some(signal) = browse {
            subs.push(cx.subscribe(&signal, |_, _, _: &BrowseEvent, cx| cx.notify()));
        }
        subs
    }

    /// 合并后台读回的曲库。加载期间用户已经导入的曲目排在后面，不丢任何一边。
    fn finish_initial_load(&mut self, boot: crate::store::Bootstrap, cx: &mut Context<Self>) {
        if !self.catalog_state.loading.get() {
            return;
        }
        let crate::store::Bootstrap {
            tracks: loaded,
            likes,
            follows,
            recents,
            collections,
        } = boot;
        // 加载期间用户可能已经点过收藏或关注，用合并而不是覆盖。
        if let Some(user) = self.user_data.clone() {
            user.update(cx, |user, cx| {
                user.merge(
                    &crate::likes::Likes::from_ids(likes),
                    &crate::follows::Follows::from_names(follows),
                    cx,
                );
            });
            self.user.liked_fingerprint = user.read(cx).liked_fingerprint();
        }
        self.user.recents = crate::recents::Recents::from_ids(recents);
        self.user.collections = collections;
        self.user.collections.normalize_next();
        let pending: Vec<capstan_core::Track> = self.playlist.tracks().to_vec();
        let had_pending = !pending.is_empty();
        let existing_bpms: Vec<(TrackId, f32)> = self
            .playlist
            .analyzed_bpm_map()
            .iter()
            .map(|(&id, &bpm)| (id, bpm))
            .collect();
        self.playlist = merge_tracks(loaded, pending);
        self.playlist.set_analyzed_bpms(existing_bpms);
        // 合并用的是新建的 `Playlist`，它自带的排序键是默认值；用户上次选的那一档要从实体上补回去，
        // 否则工具栏会显示「导入顺序」，而列表实际按标题排序。
        self.playlist.sort_by(self.queue_state.sort.get());
        self.catalog_state.loading.set(false);

        self.invalidate();
        self.recompute_visible(cx);
        if had_pending {
            // 加载期间用户导入的曲目要补写；没有新导入就不必每次启动都重写整库。
            self.persist();
        }
        // 队列先复位，`Loaded` 之后的续播才能在这条队列里找到上次那首；随后补回已持久化的播放模式。
        self.restore_queue();
        self.apply_mode(false, cx);
        // 智能混排开着时，启动不重排，直接把上次退出前的顺序铺回来。
        // 队列此时已按 `queue.json` 复位为混排前的原顺序，关掉混排可以随时恢复。
        if self.queue_state.smart_mix.get() {
            self.restore_arranged_order(cx);
        }
        cx.emit(LibraryEvent::Loaded);
        self.emit_catalog(cx);
        self.emit_queue(cx);
        // 有曲库根时，下面的静默补扫本来就要遍历整个目录；让它顺带核对幽灵行，
        // 不再为整库做第二趟逐条 stat。没有根（只导入过单文件）才单独核对。
        if self.catalog_state.roots.borrow().is_empty() {
            self.verify_files(cx);
        } else {
            // 根目录内的行由静默补扫的 WalkDir 顺带核对；这里只补上单独导入、
            // 不在任何根下的曲目，避免漏掉幽灵行。
            self.verify_files_outside_roots(cx);
        }
        // 上次退出之后新加进这些文件夹的歌，在这里补进来；
        // 排在 `Loaded` 之后，续播先按旧曲库装好位置，补扫只往后追加。
        if !self.catalog_state.roots.borrow().is_empty() {
            self.rescan_quietly(cx);
        }
    }

    /// 后台核对缓存里的文件是否还在。核完才剔。剔之前那几行就是幽灵。
    fn verify_files(&mut self, cx: &mut Context<Self>) {
        let entries: Vec<(TrackId, std::path::PathBuf)> = self
            .playlist
            .tracks()
            .iter()
            .map(|track| (track.id, track.path.clone()))
            .collect();
        self.verify_entries(entries, cx);
    }

    /// 只核对不在任何曲库根下的曲目。根内的存在性由补扫的目录遍历负责。
    fn verify_files_outside_roots(&mut self, cx: &mut Context<Self>) {
        let roots = self.catalog_state.roots.borrow().items().to_vec();
        let entries: Vec<(TrackId, std::path::PathBuf)> = self
            .playlist
            .tracks()
            .iter()
            .filter(|track| !roots.iter().any(|root| track.path.starts_with(root)))
            .map(|track| (track.id, track.path.clone()))
            .collect();
        self.verify_entries(entries, cx);
    }

    fn verify_entries(
        &mut self,
        entries: Vec<(TrackId, std::path::PathBuf)>,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() {
            return;
        }

        let executor = cx.background_executor().clone();
        let verify = cx.spawn(async move |this, cx| {
            let vanished = executor
                .spawn(async move { crate::library_store::gone(&entries) })
                .await;
            if vanished.is_empty() {
                return;
            }
            this.update(cx, |this, cx| this.drop_vanished(&vanished, cx))
                .ok();
        });
        *self.catalog_state.verify_task.borrow_mut() = Some(verify);
    }

    /// 批量剔掉已经不在磁盘上的曲目。整趟只落盘一次、只重算一次投影。
    /// 逐条走 [`Self::remove`] 会把库重写 N 遍。
    fn drop_vanished(&mut self, ids: &[TrackId], cx: &mut Context<Self>) {
        let removed = self.forget_tracks(ids, cx);
        if removed.is_empty() {
            return;
        }
        self.invalidate();
        self.persist();
        self.recompute_visible(cx);
        self.emit_catalog(cx);
        self.emit_queue(cx);
    }

    /// 把这几首从曲库里剔掉，连带作废它们的分析结果，返回真正删掉的 id。
    /// 不落盘也不重算投影，调用方通常在一次更大的事务里，自己知道该在什么时候收尾。
    pub(super) fn forget_tracks(
        &mut self,
        ids: &[TrackId],
        cx: &mut Context<Self>,
    ) -> Vec<TrackId> {
        let removed = self.playlist.remove_many(ids);
        if removed.is_empty() {
            return removed;
        }
        // 光标不能悬空。由调用方决定要不要挪到相邻行，这里只保证它不指向不存在的曲目。
        if self
            .browse_state
            .focus
            .get()
            .is_some_and(|id| self.playlist.by_id(id).is_none())
        {
            self.browse_state.focus.set(None);
        }
        // 曲目没了，它的 BPM 与调性也没有意义。分析缓存里的 JSON 由分析实体自己按这份名单清。
        self.playlist.forget_analyzed_bpms(&removed);
        cx.emit(LibraryEvent::AnalysisDropped(removed.clone()));
        removed
    }

    /// 把曲库按导入顺序写盘。曲目集合变化的每个出口都要调一次；排序、播放模式与临时浏览曲目不落盘。
    fn persist(&self) {
        if self.catalog_state.loading.get() {
            return;
        }
        let all = self.playlist.tracks_arc();
        if all.iter().any(Track::is_temporary) {
            let persistent: Vec<Track> = all
                .iter()
                .filter(|track| !track.is_temporary())
                .cloned()
                .collect();
            let seq: Vec<TrackId> = self
                .playlist
                .import_seq()
                .iter()
                .copied()
                .filter(|id| {
                    self.playlist
                        .by_id(*id)
                        .is_some_and(|track| !track.is_temporary())
                })
                .collect();
            self.persistence
                .save_library(std::sync::Arc::new(persistent), seq);
        } else {
            self.persistence
                .save_library(all, self.playlist.import_seq().to_vec());
        }
    }

    /// 把当前显式队列写盘；`queue()` 为 `None` 时写 `null`，表示跟随曲库。
    /// 队列变化的每个出口都要调一次，重启后接回这条队列。插件临时队列单独落盘
    /// 在 `plugin-queue.json`，不覆写本地 `queue.json`，切回本地队列时同步清除。
    fn persist_queue(&self) {
        if self.catalog_state.loading.get() {
            return;
        }
        // 插件临时队列里的远程曲目没有本地路径，单独落盘以保护本地队列，同时支持重启恢复。
        if self
            .playlist
            .queue()
            .is_some_and(|ids| ids.iter().any(|id| self.track_is_remote(*id)))
        {
            self.persist_plugin_queue();
            return;
        }
        crate::queue_store::save_plugin_queue(None);
        let keys = self.playlist.queue().map(|ids| {
            ids.iter()
                .filter_map(|id| {
                    self.playlist
                        .by_id(*id)
                        .map(|track| track.storage_key().into_owned())
                })
                .collect::<Vec<_>>()
        });
        crate::queue_store::save(keys);
    }

    /// 把当前插件队列的展示快照、顺序与光标写入 `plugin-queue.json`。
    pub(super) fn persist_plugin_queue(&self) {
        if self.catalog_state.loading.get() {
            return;
        }
        let Some(ids) = self.playlist.queue() else {
            return;
        };
        let tracks: Vec<Track> = ids
            .iter()
            .filter_map(|id| self.playlist.by_id(*id))
            .filter(|track| track.plugin_origin().is_some())
            .cloned()
            .collect();
        if tracks.is_empty() {
            crate::queue_store::save_plugin_queue(None);
            return;
        }
        let order: Vec<TrackId> = self.playlist.order().to_vec();
        let current_id = self
            .queue_state
            .now_playing
            .get()
            .or_else(|| self.playlist.current_id());
        crate::queue_store::save_plugin_queue(Some(crate::queue_store::StoredPluginQueue {
            tracks,
            order,
            current_id,
        }));
    }

    /// 退出前同步一次插件队列最新光标与顺序（仅当当前激活队列为插件队列时写入）。
    pub fn flush_plugin_queue_snapshot(&self) {
        if self.is_remote_queue_active() {
            self.persist_plugin_queue();
        }
    }

    /// 把智能混排产出的**播放顺序**写盘。`order` 是混排后实际走的那一份，`queue` 只是它的来源。
    /// 混排改动的正是 `order`，不落盘时下次启动只能按 `queue` 排列。
    /// 写入独立文件，`queue.json` 保留混排前的原队列，供关掉混排时恢复。
    fn persist_order(&self) {
        if self.catalog_state.loading.get() {
            return;
        }
        // 同 `persist_queue`，远程队列不应写进本地顺序文件。
        if self
            .playlist
            .order()
            .iter()
            .any(|id| self.track_is_remote(*id))
        {
            return;
        }
        let keys = self
            .playlist
            .order()
            .iter()
            .filter_map(|id| {
                self.playlist
                    .by_id(*id)
                    .map(|track| track.storage_key().into_owned())
            })
            .collect::<Vec<_>>();
        crate::queue_store::save_arranged(Some(keys));
    }

    /// 把落盘的 `storage_key` 解析成当前库里的曲目 id。
    ///
    /// 纯路径（旧文件与整轨本地曲目）直接算 id；`cue:` / `embedcue:` / `remote:` / `plugin:`
    /// 前缀必须回查曲库——子轨 id 由歌本路径与轨号决定，无法从音频路径反推。
    /// 查不到的条目会被 `set_queue` 当作失效项自然剔除。
    fn resolve_storage_keys(&self, keys: &[String]) -> Vec<TrackId> {
        let tracks = self.playlist.tracks();
        keys.iter()
            .filter_map(|key| {
                let prefixed = key.starts_with("cue:")
                    || key.starts_with("embedcue:")
                    || key.starts_with("remote:")
                    || key.starts_with("plugin:");
                if prefixed {
                    tracks
                        .iter()
                        .find(|track| track.storage_key().as_ref() == key.as_str())
                        .map(|track| track.id)
                } else {
                    Some(TrackId::from_path(std::path::Path::new(key)))
                }
            })
            .collect()
    }

    /// 队列里的这一项是否为没有本地路径的远程曲目。
    fn track_is_remote(&self, id: TrackId) -> bool {
        self.playlist.by_id(id).is_some_and(Track::is_remote)
    }

    /// 启动时把上次混排的顺序铺回 `order`。队列本身仍是 `queue.json` 里的原顺序，
    /// 因此关掉混排时 `rebuild_order` 会恢复到该顺序。
    fn restore_arranged_order(&mut self, cx: &mut Context<Self>) {
        let Some(keys) = crate::queue_store::load_arranged() else {
            return;
        };
        if keys.is_empty() {
            return;
        }
        let ids: Vec<capstan_core::TrackId> = self.resolve_storage_keys(&keys);
        self.playlist.apply_arranged_order(ids);
        self.emit_queue(cx);
    }

    /// 关掉混排后顺序快照作废，否则下次打开混排会先被上一版覆盖。
    /// 同时重写原队列，修正 `queue.json` 中可能残留的混排顺序。
    fn forget_smart_mix_order(&self) {
        crate::queue_store::save_arranged(None);
        self.persist_queue();
    }

    /// 接回上次的显式队列。一首都对不上（整库换过、路径改过）时退回「跟着曲库走」，
    /// 而不是留下一条空队列让界面看起来像坏了。
    fn restore_queue(&mut self) {
        let Some(keys) = crate::queue_store::load() else {
            return;
        };
        let ids: Vec<capstan_core::TrackId> = self.resolve_storage_keys(&keys);
        self.playlist
            .set_queue(Some(ids), self.queue_state.seed.get());
        if self
            .playlist
            .queue()
            .is_some_and(<[capstan_core::TrackId]>::is_empty)
        {
            self.playlist.set_queue(None, self.queue_state.seed.get());
        }
    }

    pub fn playlist(&self) -> &Playlist {
        &self.playlist
    }

    /// 全部曲目，未经搜索过滤。
    pub fn tracks(&self) -> &[Track] {
        self.playlist.tracks()
    }

    /// 曲库总数，未经过滤。
    pub fn len(&self) -> usize {
        self.playlist.len()
    }

    pub fn is_empty(&self) -> bool {
        self.playlist.is_empty()
    }

    pub fn order_mode(&self) -> OrderMode {
        self.playlist.order_mode()
    }

    pub fn repeat_mode(&self) -> RepeatMode {
        self.playlist.repeat_mode()
    }

    /// 当前排序键。读的是实体自身保存的那份，首屏合并前后都要给出用户选的那一档。
    pub fn sort_key(&self) -> SortKey {
        self.queue_state.sort.get()
    }

    /// 取曲目当前生效的 BPM，优先返回离线分析结果，缺失时退回音频标签。
    pub fn effective_bpm(&self, track: &Track) -> Option<f32> {
        self.playlist.effective_bpm(track)
    }

    pub fn seed(&self) -> u64 {
        self.queue_state.seed.get()
    }

    /// 不随播放史变化的代次。搜索页、侧栏、音乐库聚合页用它，避免听一首歌就整页重算。
    pub fn content_revision(&self) -> u64 {
        self.catalog_state.content_revision.get()
    }

    pub fn data_revision(&self) -> u64 {
        self.catalog_state.data_revision.get()
    }

    /// 内容变化包括曲目集合、歌单、收藏、关注。同时推进总代次。
    pub(super) fn touch_data(&mut self) {
        self.catalog_state
            .content_revision
            .set(self.catalog_state.content_revision.get().wrapping_add(1));
        self.catalog_state
            .data_revision
            .set(self.catalog_state.data_revision.get().wrapping_add(1));
    }

    /// 只推进播放史代次，不使搜索与侧栏缓存失效。
    pub(super) fn touch_listening(&mut self) {
        self.catalog_state
            .data_revision
            .set(self.catalog_state.data_revision.get().wrapping_add(1));
    }
}

/// 后台读回的曲库在前，加载期间新导入的曲目在后；同 id 用新导入的标签覆盖。
fn merge_tracks(loaded: Vec<Track>, pending: Vec<Track>) -> Playlist {
    let mut playlist = Playlist::new();
    playlist.push(loaded);
    playlist.push(pending);
    playlist
}

#[cfg(test)]
mod tests;
