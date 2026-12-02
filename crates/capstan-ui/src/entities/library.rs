//! 曲库实体，管播放列表、队列顺序、作用域与导入流程。
//! 曲目集合变了要走三件套，`persist` + `invalidate` + `recompute_visible`。

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use capstan_core::{
    AlbumGroup, ArtistGroup, CollectionId, Collections, PlayMode, Playlist, Roots, SortKey, Track,
    TrackId,
};

use crate::platform::*;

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
    /// 这些曲目的离线分析结果作废了：文件内容被换过，或者这几行已经被剔出曲库。
    /// 分析结果按 id 缓存，上层不丢掉它们，同一首歌的旧 BPM 与调性会一直跟着新文件走。
    AnalysisDropped(Vec<TrackId>),
}

pub struct LibraryEntity {
    /// 持久化句柄。启动、增量写库与收藏落盘都走它，测试可指向临时目录。
    persistence: crate::persist::PersistenceHandle,
    playlist: Playlist,
    /// 键盘光标。`↑↓` 移动、`Enter` 才播放。默认跟随播放移动，见 `follow_playback`。
    /// 不变量。要么 `None`，要么在可见行里，由 `recompute_visible` 维持。
    focus: Option<TrackId>,
    /// 底色是否绘制。光标值始终存在，`Enter` / `Delete` 依赖它；底色仅在键盘确实移动过之后绘制。
    cursor_visible: bool,
    /// 自动切歌时列表要不要把当前曲滚进视野。默认关，见 [`LibraryEntity::follow_playback`]。
    list_follows_playback: bool,
    /// 实际装入播放器的曲目，不等于 `playlist.current_id()`；后者在导入完成后即指向第一首。
    now_playing: Option<TrackId>,
    query: String,
    /// 可见曲目在 `playlist.tracks()` 里的下标；`None` = 无过滤，不建恒等索引表。
    visible: Option<Vec<usize>>,
    /// 可见行号的 `TrackId` 反查，仅过滤生效时建立；键盘导航与选择清理靠它做到 O(1)。
    row_by_id: Option<HashMap<TrackId, usize>>,
    /// 预先小写化的检索字段，与 `playlist.tracks()` 同序；曲目集合变化时失效。
    search_fields: Option<Rc<Vec<crate::entities::filter::SearchFields>>>,
    /// 可见投影的代次。查询、作用域、删歌导致投影重算时加一，派生缓存按它失效。
    visible_generation: u64,
    /// 曲目、歌单、收藏等“内容”的代次，不含最近播放。搜索页、侧栏与音乐库聚合页按它缓存。
    content_revision: u64,
    /// 曲目、歌单、收藏、最近播放等数据内容的总代次；首页的重型派生按它缓存。
    data_revision: u64,
    scope: Scope,
    scanning: Option<ScanProgress>,
    /// 扫描期间上次失效分组与检索缓存的时刻。每批都失效会让侧栏与首页按批整库重分组，
    /// 导入成本随曲数二次增长；节流到 [`scan::IMPORT_INVALIDATE_INTERVAL`]，结束强制失效。
    import_invalidate_at: std::time::Instant,
    /// 分组缓存，`None` 表示需要重算。
    album_groups: Option<std::rc::Rc<Vec<AlbumGroup>>>,
    artist_groups: Option<std::rc::Rc<Vec<ArtistGroup>>>,
    /// 分组缓存的代次，[`Self::invalidate`] 每失效一次加一。
    groups_generation: u64,
    /// 洗牌种子。进随机时按固定乘加序列推进，决定洗牌顺序。
    seed: u64,
    /// 导入时是否递归子目录，来自设置。
    recursive: bool,
    /// 导入过的文件夹。曲库只存曲目，没有「是从哪扫来的」这层信息，
    /// 补扫新歌与「我加过哪几个文件夹」都要靠这份根。
    roots: Roots,
    /// 当前这轮扫描的停止标志。换目标时先设置，后台线程才不会继续读取无效标签。
    scan_cancel: Option<Arc<AtomicBool>>,
    /// 随机轴，与 `smart_mix` 互斥；另一轴是 [`Self::repeat`]，
    /// 由 [`Self::effective_mode`] 折算成 `PlayMode`。
    shuffle: bool,
    /// 智能混排轴，开启后按 BPM、调性与能量主动编排队列，与 `shuffle` 互斥。
    smart_mix: bool,
    repeat: RepeatState,
    /// 用户选的排序键。`playlist` 自身也记录该值，但首屏合并时会被整体替换并退回默认，
    /// 因此这里另存一份，用于在合并后重排。
    sort: SortKey,
    liked: crate::likes::Likes,
    /// 收藏集合的廉价指纹，收藏增删时更新；每日推荐缓存用它判断是否重算。
    liked_fingerprint: u64,
    /// 已关注的艺术家，按名字键控，而非 id。
    followed: crate::follows::Follows,
    collections: Collections,
    /// 最近播放，跨重启。
    recents: crate::recents::Recents,
    /// 最近搜索，跨重启。搜索页未输入时列它。
    history: crate::search_history::SearchHistory,
    /// 当日推荐缓存，键为 (日期, 数据代次)。曲库当天没变时零开销复用。
    daily_cache: std::cell::RefCell<Option<daily::DailyCache>>,
    /// 当前队列是否由「私人漫游」发起。切去普通专辑、歌单或列表播放时失效。
    fm_active: bool,
    /// 最近一次换曲的方向：`+1` 下一曲或点播，`-1` 上一曲。界面切歌过渡据此决定滑入方向。
    switch_dir: i8,
    /// 首屏还在等后台读 `library.json`。加载期间不落盘，避免把只有新导入项的曲库覆盖回去。
    loading: bool,
    /// 首屏加载任务，只写不读，留着它才能在实体销毁时取消。
    #[allow(dead_code)]
    load_task: Option<Task<()>>,
    /// 后台扫描任务，只写不读，留着它是为了 Drop 时取消扫描。`Task` 一 drop 就中止。
    _scan: Option<Task<()>>,
    /// 启动后回后台核对文件是否还在的任务，只写不读，同样靠 drop 中止。
    #[allow(dead_code)]
    verify_task: Option<Task<()>>,
}

impl EventEmitter<LibraryEvent> for LibraryEntity {}

#[cfg(test)]
impl LibraryEntity {
    /// 测试用构造：不读盘、不起后台任务，曲目直接装进队列。字段与 `new` 保持同步。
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
            playlist,
            content_revision: 0,
            focus: None,
            cursor_visible: false,
            list_follows_playback: false,
            now_playing: None,
            query: String::new(),
            visible: None,
            row_by_id: None,
            search_fields: None,
            visible_generation: 0,
            data_revision: 0,
            scope: Scope::All,
            scanning: None,
            import_invalidate_at: std::time::Instant::now(),
            album_groups: None,
            artist_groups: None,
            groups_generation: 0,
            seed: 0x2545_f491_4f6c_dd1d,
            recursive: true,
            roots: Roots::default(),
            scan_cancel: None,
            shuffle: false,
            smart_mix: false,
            repeat: RepeatState::Off,
            sort: SortKey::ImportOrder,
            liked: crate::likes::Likes::default(),
            liked_fingerprint: 0,
            followed: crate::follows::Follows::default(),
            collections: Collections::default(),
            recents: crate::recents::Recents::default(),
            history: crate::search_history::SearchHistory::default(),
            daily_cache: std::cell::RefCell::new(None),
            fm_active: false,
            switch_dir: 1,
            loading: false,
            load_task: None,
            _scan: None,
            verify_task: None,
        }
    }
}

impl LibraryEntity {
    pub fn new(persistence: &crate::persist::PersistenceHandle, cx: &mut Context<Self>) -> Self {
        // 建库与读取都交给后台一次性完成，UI 线程不碰 SQLite。
        let mut this = Self {
            persistence: persistence.clone(),
            playlist: Playlist::new(),
            content_revision: 0,
            focus: None,
            cursor_visible: false,
            list_follows_playback: false,
            now_playing: None,
            query: String::new(),
            visible: None,
            row_by_id: None,
            search_fields: None,
            visible_generation: 0,
            data_revision: 0,
            scope: Scope::All,
            scanning: None,
            import_invalidate_at: std::time::Instant::now(),
            album_groups: None,
            artist_groups: None,
            groups_generation: 0,
            seed: 0x2545_f491_4f6c_dd1d,
            recursive: true,
            roots: crate::roots_store::load(),
            scan_cancel: None,
            shuffle: false,
            smart_mix: false,
            repeat: RepeatState::Off,
            sort: SortKey::ImportOrder,
            liked: crate::likes::Likes::default(),
            liked_fingerprint: 0,
            followed: crate::follows::Follows::default(),
            collections: Collections::default(),
            recents: crate::recents::Recents::default(),
            history: crate::search_history::SearchHistory::load(),
            daily_cache: std::cell::RefCell::new(None),
            fm_active: false,
            switch_dir: 1,
            loading: true,
            load_task: None,
            _scan: None,
            verify_task: None,
        };
        this.liked_fingerprint = this.liked.fingerprint();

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
        this.load_task = Some(load);
        this
    }

    /// 首屏曲库是否仍在后台读取。
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// 合并后台读回的曲库。加载期间用户已经导入的曲目排在后面，不丢任何一边。
    fn finish_initial_load(&mut self, boot: crate::store::Bootstrap, cx: &mut Context<Self>) {
        if !self.loading {
            return;
        }
        let crate::store::Bootstrap {
            tracks: loaded,
            likes,
            follows,
            recents,
            collections,
        } = boot;
        // 加载期间用户可能已经点过收藏/关注，用合并而不是覆盖。
        self.liked.merge(&crate::likes::Likes::from_ids(likes));
        self.followed
            .merge(&crate::follows::Follows::from_names(follows));
        self.recents = crate::recents::Recents::from_ids(recents);
        self.collections = collections;
        self.collections.normalize_next();
        self.liked_fingerprint = self.liked.fingerprint();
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
        self.playlist.sort_by(self.sort);
        self.loading = false;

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
        if self.smart_mix {
            self.restore_arranged_order(cx);
        }
        cx.emit(LibraryEvent::Loaded);
        cx.notify();
        // 有曲库根时，下面的静默补扫本来就要遍历整个目录；让它顺带核对幽灵行，
        // 不再为整库做第二趟逐条 stat。没有根（只导入过单文件）才单独核对。
        if self.roots.is_empty() {
            self.verify_files(cx);
        } else {
            // 根目录内的行由静默补扫的 WalkDir 顺带核对；这里只补上单独导入、
            // 不在任何根下的曲目，避免漏掉幽灵行。
            self.verify_files_outside_roots(cx);
        }
        // 上次退出之后新加进这些文件夹的歌，在这里补进来；
        // 排在 `Loaded` 之后，续播先按旧曲库装好位置，补扫只往后追加。
        if !self.roots.is_empty() {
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
        let roots = self.roots.items().to_vec();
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
        self.verify_task = Some(verify);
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
        cx.notify();
    }

    /// 把这几首从曲库里剔掉，连带作废它们的分析结果，返回真正删掉的 id。
    /// 不落盘也不重算投影：调用方通常在一次更大的事务里，自己知道该在什么时候收尾。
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
            .focus
            .is_some_and(|id| self.playlist.by_id(id).is_none())
        {
            self.focus = None;
        }
        // 曲目没了，它的 BPM 与调性也没有意义。分析缓存里的 JSON 由分析实体自己按这份名单清。
        self.playlist.forget_analyzed_bpms(&removed);
        cx.emit(LibraryEvent::AnalysisDropped(removed.clone()));
        removed
    }

    /// 把曲库按导入顺序写盘。曲目集合变化的每个出口都要调一次；排序与播放模式不落盘。
    fn persist(&self) {
        if self.loading {
            return;
        }
        self.persistence.save_library(
            self.playlist.tracks_arc(),
            self.playlist.import_seq().to_vec(),
        );
    }

    /// 把当前显式队列写盘。`queue()` 为 `None`（跟着曲库走）时写 `null`。
    /// 队列变化的每个出口都要调一次，重启后接回这条队列。
    fn persist_queue(&self) {
        if self.loading {
            return;
        }
        let paths = self.playlist.queue().map(|ids| {
            ids.iter()
                .filter_map(|id| self.playlist.by_id(*id).map(|track| track.path.clone()))
                .collect::<Vec<_>>()
        });
        crate::queue_store::save(paths);
    }

    /// 把智能混排产出的**播放顺序**写盘。`order` 是混排后实际走的那一份，`queue` 只是它的来源。
    /// 混排改动的正是 `order`，不落盘时下次启动只能按 `queue` 排列。
    /// 写入独立文件，`queue.json` 保留混排前的原队列，供关掉混排时恢复。
    fn persist_order(&self) {
        if self.loading {
            return;
        }
        let paths = self
            .playlist
            .order()
            .iter()
            .filter_map(|id| self.playlist.by_id(*id).map(|track| track.path.clone()))
            .collect::<Vec<_>>();
        crate::queue_store::save_arranged(Some(paths));
    }

    /// 启动时把上次混排的顺序铺回 `order`。队列本身仍是 `queue.json` 里的原顺序，
    /// 因此关掉混排时 `rebuild_order` 会恢复到该顺序。
    fn restore_arranged_order(&mut self, cx: &mut Context<Self>) {
        let Some(paths) = crate::queue_store::load_arranged() else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        let ids: Vec<capstan_core::TrackId> = paths
            .iter()
            .map(|path| capstan_core::TrackId::from_path(path))
            .collect();
        self.playlist.apply_arranged_order(ids);
        cx.notify();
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
        let Some(paths) = crate::queue_store::load() else {
            return;
        };
        let ids: Vec<capstan_core::TrackId> = paths
            .iter()
            .map(|path| capstan_core::TrackId::from_path(path))
            .collect();
        self.playlist.set_queue(Some(ids), self.seed);
        if self
            .playlist
            .queue()
            .is_some_and(<[capstan_core::TrackId]>::is_empty)
        {
            self.playlist.set_queue(None, self.seed);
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

    pub fn mode(&self) -> PlayMode {
        self.playlist.mode()
    }

    /// 当前排序键。读的是实体自身保存的那份，首屏合并前后都要给出用户选的那一档。
    pub fn sort_key(&self) -> SortKey {
        self.sort
    }

    /// 取曲目当前生效的 BPM，优先返回离线分析结果，缺失时退回音频标签。
    pub fn effective_bpm(&self, track: &Track) -> Option<f32> {
        self.playlist.effective_bpm(track)
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// 不随播放史变化的代次。搜索页、侧栏、音乐库聚合页用它，避免听一首歌就整页重算。
    pub fn content_revision(&self) -> u64 {
        self.content_revision
    }

    pub fn data_revision(&self) -> u64 {
        self.data_revision
    }

    /// 内容变化：曲目集合、歌单、收藏、关注。同时推进总代次。
    pub(super) fn touch_data(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
        self.data_revision = self.data_revision.wrapping_add(1);
    }

    /// 只推进播放史代次，不使搜索与侧栏缓存失效。
    pub(super) fn touch_listening(&mut self) {
        self.data_revision = self.data_revision.wrapping_add(1);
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
mod tests {
    // 不写 `use super::*`，`crate::platform::*` 带的 gpui `test` 宏会遮蔽内置 `#[test]`，
    // 这里把该宏改名为 `ui_test`，两种测试才能并存。
    use std::path::{Path, PathBuf};

    use capstan_core::{Track, TrackId};

    use super::merge_tracks;
    use crate::platform::{AppContext as _, TestAppContext, test as ui_test};

    fn track(name: &str, title: &str) -> Track {
        let path = PathBuf::from(format!("/music/{name}.flac"));
        let mut track = Track::fallback(&path);
        track.title = title.to_owned();
        track
    }

    #[test]
    fn loaded_tracks_stay_before_anything_imported_while_loading() {
        let merged = merge_tracks(
            vec![track("a", "旧 A"), track("b", "旧 B")],
            vec![track("c", "新 C")],
        );
        let titles: Vec<&str> = merged.tracks().iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["旧 A", "旧 B", "新 C"]);
    }

    #[test]
    fn a_track_imported_while_loading_refreshes_the_loaded_label() {
        let merged = merge_tracks(vec![track("a", "旧标题")], vec![track("a", "重导后的标题")]);
        assert_eq!(merged.len(), 1, "同路径不该变成两首");
        assert_eq!(merged.tracks()[0].title, "重导后的标题");
        assert_eq!(
            merged.tracks()[0].id,
            TrackId::from_path(Path::new("/music/a.flac"))
        );
    }

    /// 行被剔掉时它的分析 BPM 也必须走：BPM 排序不能按一首不存在的曲目排，
    /// 重新导入同名文件更不该继承上一份音频的节奏。
    #[ui_test]
    fn 剔掉消失的曲目会连带作废分析结果(cx: &mut TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;

        use super::{LibraryEntity, LibraryEvent};

        let tracks = fm_library(3);
        let gone = tracks[0].id;
        let kept = tracks[1].id;
        let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));

        cx.update(|app| {
            library.update(app, |library, cx| {
                library.set_analyzed_bpm(gone, 128.0, cx);
                library.set_analyzed_bpm(kept, 92.0, cx);
            });
        });

        let events: Rc<RefCell<Vec<LibraryEvent>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&events);
        let subscription = cx.update(|app| {
            app.subscribe(&library, move |_, event: &LibraryEvent, _| {
                sink.borrow_mut().push(event.clone());
            })
        });

        let removed =
            cx.update(|app| library.update(app, |library, cx| library.forget_tracks(&[gone], cx)));
        assert_eq!(removed, vec![gone]);

        cx.update(|app| {
            let library = library.read(app);
            assert!(library.playlist().by_id(gone).is_none(), "幽灵行要剔掉");
            assert!(
                !library.playlist().analyzed_bpm_map().contains_key(&gone),
                "它的 BPM 不能留在排序里"
            );
            assert_eq!(
                library.playlist().analyzed_bpm_map().get(&kept).copied(),
                Some(92.0),
                "别的曲目不受影响"
            );
        });

        let seen = events.borrow();
        assert!(
            seen.iter().any(
                |event| matches!(event, LibraryEvent::AnalysisDropped(ids) if ids == &vec![gone])
            ),
            "要让分析实体丢掉这首的内存结果"
        );
        drop(subscription);
    }

    fn fm_library(count: usize) -> Vec<Track> {
        (0..count)
            .map(|index| {
                let mut track = track(&format!("fm-{index}"), &format!("曲目 {index}"));
                track.artist = Some(format!("艺术家 {index}"));
                track.album = Some(format!("专辑 {}", index / 2));
                track
            })
            .collect()
    }

    /// 漫游必须将队列恢复为整库，同时开启智能混排并发出 `Play` 与 `SmartMixRequested`。
    #[ui_test]
    fn personal_fm_uses_the_whole_library_and_turns_on_smart_mix(cx: &mut TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;

        use super::{LibraryEntity, LibraryEvent};

        let tracks = fm_library(5);
        let first = tracks[0].id;
        let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));

        // 先锁进只有一首的显式队列，模拟「从单张专辑开始播」。
        cx.update(|app| {
            library.update(app, |library, cx| {
                let seed = library.seed;
                library.playlist.set_queue(Some(vec![first]), seed);
                library.activate(first, cx);
            });
        });
        let events: Rc<RefCell<Vec<LibraryEvent>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = std::rc::Rc::clone(&events);
        let subscription = cx.update(|app| {
            app.subscribe(&library, move |_, event: &LibraryEvent, _| {
                sink.borrow_mut().push(event.clone());
            })
        });

        let played =
            cx.update(|app| library.update(app, |library, cx| library.start_personal_fm(None, cx)));
        assert!(played.is_some(), "有可播曲目时漫游应当起手成功");

        cx.update(|app| {
            let library = library.read(app);
            assert!(
                library.playlist().queue().is_none(),
                "漫游队列必须是整库，不能还锁在原来那张专辑上"
            );
            assert!(library.is_smart_mix(), "漫游应自动开启智能混排");
            assert!(library.is_personal_fm_active());
            assert!(library.now_playing().is_some());
        });

        let seen = events.borrow();
        assert!(
            seen.iter()
                .any(|event| matches!(event, LibraryEvent::Play(_))),
            "起手曲要发 Play 事件"
        );
        assert!(
            seen.iter()
                .any(|event| matches!(event, LibraryEvent::SmartMixRequested)),
            "队列要请求上层按智能混排重新编排"
        );
        drop(subscription);
    }

    #[ui_test]
    fn personal_fm_honours_the_seed_hint(cx: &mut TestAppContext) {
        use super::LibraryEntity;

        let tracks = fm_library(6);
        let hint = tracks[3].id;
        let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));
        cx.update(|app| {
            library.update(app, |library, cx| {
                library.start_personal_fm(Some(hint), cx);
            });
        });
        cx.update(|app| {
            assert_eq!(library.read(app).now_playing(), Some(hint));
        });
    }

    #[ui_test]
    fn next_personal_fm_advances_the_queue(cx: &mut TestAppContext) {
        use super::LibraryEntity;

        let tracks = fm_library(6);
        let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));
        let first =
            cx.update(|app| library.update(app, |library, cx| library.start_personal_fm(None, cx)));
        let first = first.expect("应当起手成功").id;
        let next = cx.update(|app| library.update(app, LibraryEntity::next_personal_fm));
        let next = next.expect("队列里还有下一首");
        assert_ne!(next.id, first, "下一首要换一首");
        cx.update(|app| {
            assert_eq!(library.read(app).now_playing(), Some(next.id));
            assert!(library.read(app).is_personal_fm_active());
        });
    }

    #[ui_test]
    fn playing_from_a_list_leaves_personal_fm(cx: &mut TestAppContext) {
        use super::LibraryEntity;

        let tracks = fm_library(4);
        let ids: Vec<TrackId> = tracks.iter().map(|track| track.id).collect();
        let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));
        cx.update(|app| {
            library.update(app, |library, cx| {
                library.start_personal_fm(None, cx);
                library.activate_in_view(ids[1], cx);
            });
        });
        cx.update(|app| {
            let library = library.read(app);
            assert!(
                !library.is_personal_fm_active(),
                "从列表点播就不再是漫游语境，首页应回到预览曲"
            );
        });
    }

    #[ui_test]
    fn play_daily_mix_queues_exactly_todays_list(cx: &mut TestAppContext) {
        use super::LibraryEntity;

        let tracks = fm_library(30);
        let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));
        let (daily_len, queued) = cx.update(|app| {
            library.update(app, |library, cx| {
                let daily = library.daily_mix_ids();
                let played = library.play_daily_mix(cx);
                assert!(played.is_some());
                (
                    daily.len(),
                    library.playlist().queue().map(<[TrackId]>::len),
                )
            })
        });
        assert_eq!(queued, Some(daily_len));
        assert_eq!(daily_len, crate::entities::DAILY_LIMIT);
    }

    /// 听歌会推进数据代次，但不该让当天的推荐重排。这里只改内存里的播放史，绕开落盘。
    #[ui_test]
    fn daily_mix_survives_new_listening_history_within_the_day(cx: &mut TestAppContext) {
        use super::LibraryEntity;

        let tracks = fm_library(40);
        let listened = tracks[0].id;
        let library = cx.update(|cx| cx.new(|_| LibraryEntity::for_test(tracks)));
        let before = cx.update(|app| library.read(app).daily_mix_ids());
        cx.update(|app| {
            library.update(app, |library, _| {
                library.recents.record(listened);
                library.touch_data();
            });
        });
        let after = cx.update(|app| library.read(app).daily_mix_ids());
        assert_eq!(before, after, "同一天内听了一首，不该把整份推荐打乱");
    }
}
