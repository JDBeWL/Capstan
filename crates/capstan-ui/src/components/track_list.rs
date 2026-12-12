//! 曲库列表，用虚拟列表渲染。
//! 曲库页工具条固定、只滚行；专辑或艺术家详情与搜索结果把页头并进同一个滚动区，
//! 这样整页一起滚，滚动条从内容区顶部贯穿到底部。

mod batch;
mod cells;
mod columns;
mod drag;
mod empty;
mod row;
mod selection;
mod toolbar;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use capstan_core::{CollectionId, Track, TrackId};

use crate::common::anim;
use crate::cover::{CoverCache, CoverWatch};
use crate::entities::{
    AnalysisEntity, LibraryEntity, LibraryEvent, Scope, ScopeKind, UserDataEvent,
};
use crate::platform::*;
use crate::settings::TrackColumns;
use crate::shell::{Breakpoint, NavSection, ShellEntity};
use crate::theme;

use super::SearchPage;
use super::SettingsEntity;
use super::detail::{self, HeroInfo, TITLE_MIN_W};

mod render;
#[allow(unused_imports)]
use render::{RowEnv, column_fit, row_motion, shared_album_width, stagger_enter};

/// 拖拽手柄列宽，只在歌单作用域出现。
const HANDLE_W: f32 = 26.0;
/// 勾选列宽，只在多选模式出现。
const CHECK_W: f32 = 32.0;
const CHECK_BOX: f32 = 18.0;
/// 复选框里那枚选中圆点。方框 18px，圆点取三分之一，既看得清又不糊成一个色块。
const CHECK_DOT: f32 = 6.0;
/// 标题行首的封面缩略图边长（舒适密度）。
const THUMB: f32 = 40.0;
/// 紧凑密度下的封面边长，40px 行高容纳不下 40px 封面与文字。
const THUMB_COMPACT: f32 = 32.0;
/// 双行阈值。行高 >= 它才画两行，缩略图也用大号。必须落在两档行高（40 与 52）之间。
const TWO_LINE_MIN: f32 = 48.0;
/// 收藏列宽。容得下表头「LIKE」与中文标签以及居中的心形，并与右侧时长留出间隔。
const LIKE_W: f32 = 88.0;
/// BPM 与调性列宽，容得下 `128 · 8B`，在启用自动混音、智能混排或按 BPM 排序时展示。
const BPM_W: f32 = 82.0;
/// 专辑列的硬下限。拖到最窄只剩几个截断字；主区连它都放不下就收起整列。
const ALBUM_MIN_W: f32 = 64.0;

/// 列表向上层汇报的事件。用事件而不是回调字段，列表不持有 `RootView`。
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum TrackListEvent {
    /// 移除了一首，附原曲目与原行号（撤销要用）
    Removed(Track, usize),
    /// 清空了曲库，附原来的全部曲目。
    Cleared(Vec<Track>),
    /// 即将进入专辑与艺术家详情。落点由 `RootView` 持有；不发这一句，页头不会出现返回按钮。
    RecordFromTrack,
}

/// 页头与列表合成一页时的页头标识。换了页头（换艺术家或进出搜索）整表重置。
#[derive(Clone, PartialEq, Eq)]
enum PageHead {
    /// 搜索结果页，摘要就是 [`SearchPage`] 这一块。
    Search,
    /// 专辑与艺术家详情页，头图从作用域现算。
    Scope(Scope),
}

pub struct TrackList {
    library: Entity<LibraryEntity>,
    /// 最近画过的曲目投影。虚拟列表每帧只取可视区，之前每次都从曲库 `Track` 深拷贝；
    /// 这里按 id 缓存 `Rc<Track>`，同一屏反复重绘不再分配。
    track_cache: Rc<RefCell<TrackProjectionCache>>,
    shell: Entity<ShellEntity>,
    /// 行首缩略图的封面缓存，列表只读、只发请求。
    covers: Entity<CoverCache>,
    cover_watch: CoverWatch,
    /// 搜索结果页的摘要，合成页时作为列表项 0 的一部分出现在页头里。
    search_page: Entity<SearchPage>,
    /// 列宽的落盘点。拖动只改内存，停手后经它写 settings.json。
    settings: Entity<SettingsEntity>,
    /// 曲目分析缓存，用于在「BPM 与调性」列展示 Camelot 调性短码。
    analysis: Entity<AnalysisEntity>,
    /// NO. 与专辑的存储宽度及列尾空白；标题列占用剩余宽度，时长是常量。
    columns: TrackColumns,
    /// 窗口伸缩时标题与专辑分摊宽度的占比。拖动分隔线后置空，下一次布局重新取样。
    album_ratio: Option<f32>,
    scroll: UniformListScrollHandle,
    /// 页头并入滚动区时用的列表。项 0 是页头，之后才是曲目行。
    page: ListState,
    /// 当前合成页的页头；`None` 表示纯列表模式（工具条固定）。
    page_head: Option<PageHead>,
    /// 合成页当前的行数（不含页头那一项）。
    page_rows: usize,
    /// 页头高度依赖查询、多选开关与断点，变化时让页头重新量。
    page_query: String,
    page_breakpoint: Breakpoint,
    /// 搜索页头还随可用宽度换列与换行，宽度变了也要重新量。
    page_center_width: f32,
    page_selecting: bool,
    /// 多选模式开关。开着才画勾选列，点标题也从「播放」变成「选中」。
    selecting: bool,
    /// 已选中的曲目。包一层 `Rc`。交给列表闭包的拷贝在整库勾选时是 O(n)，每帧一次。
    selected: Rc<HashSet<TrackId>>,
    /// 最近一次点中的行号，Shift 连选从这里起算。
    anchor: Option<usize>,
    /// 上次清理选择时对应的可见投影代次。只在换代时清理，渲染本身不再扫全表。
    selection_generation: u64,
    /// 正在播退出动画的那一行；播完才真正从曲库删。
    removing: Option<Removal>,
    /// 删除动画的世代号；行模型变了也不会复用上一轮的动画进度。
    remove_seq: u64,
    /// 可见投影代次变化后延时启动的错开入场。
    stagger_generation: u64,
    stagger_seq: u64,
    stagger_started: Option<Instant>,
    _stagger_task: Option<Task<()>>,
    /// 列宽防抖落盘。每次拖动重置，只有停手后那一次真正写。
    _columns_save: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

#[derive(Clone, Copy)]
struct Removal {
    visible_index: usize,
    generation: u64,
}

/// 可见行的 `Track` 投影缓存。键是投影代次 + 内容代次，滚动回去时直接命中。
#[derive(Default)]
struct TrackProjectionCache {
    visible_generation: u64,
    content_revision: u64,
    shared_cover: Option<(TrackId, bool)>,
    entries: HashMap<TrackId, Rc<Track>>,
}

impl TrackProjectionCache {
    fn sync(&mut self, visible_generation: u64, content_revision: u64) {
        if self.visible_generation != visible_generation
            || self.content_revision != content_revision
        {
            self.entries.clear();
            self.shared_cover = None;
            self.visible_generation = visible_generation;
            self.content_revision = content_revision;
        }
    }

    /// 只在投影或曲目信息变化时检查一次。不同文件的内嵌图无法靠标签判断，保留缩略图。
    fn shares_album_cover(&mut self, library: &LibraryEntity, id: TrackId) -> bool {
        if let Some((cached, shared)) = self.shared_cover
            && cached == id
        {
            return shared;
        }
        let playlist = library.playlist();
        let Some(cover) = playlist.by_id(id) else {
            return false;
        };
        let shared = library
            .visible_ids(0..library.visible_len())
            .into_iter()
            .all(|key| {
                key == id
                    || playlist
                        .by_id(key)
                        .is_some_and(|track| same_artwork(cover, track))
            });
        self.shared_cover = Some((id, shared));
        shared
    }
}

fn same_artwork(cover: &Track, track: &Track) -> bool {
    if cover.cover_url().is_some() || track.cover_url().is_some() {
        return cover.cover_url() == track.cover_url();
    }
    !cover.has_cover && !track.has_cover && cover.external_cover == track.external_cover
}

impl EventEmitter<TrackListEvent> for TrackList {}

impl TrackList {
    pub fn new(
        library: Entity<LibraryEntity>,
        shell: Entity<ShellEntity>,
        covers: Entity<CoverCache>,
        search_page: Entity<SearchPage>,
        settings: Entity<SettingsEntity>,
        analysis: Entity<AnalysisEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        // 红心按钮状态由 `UserDataEntity` 独立通知；曲库自身不再 `notify`，必须单独订阅。
        let user_sub = library
            .read(cx)
            .user_data()
            .map(|signal| cx.subscribe(&signal, |_, _, _: &UserDataEvent, cx| cx.notify()));
        let observe_shell = cx.observe(&shell, |_, _, cx| cx.notify());
        let cover_watch = CoverWatch::default();
        let observe_covers = cover_watch.subscribe(&covers, cx);
        let observe_settings = cx.observe(&settings, |_, _, cx| cx.notify());
        // 仅在 BPM 与调性列可见时响应分析落地，避免平时产生额外重绘。
        let observe_analysis = cx.observe(&analysis, |this, _, cx| {
            if this.settings.read(cx).settings().auto_mix.enabled
                || this.library.read(cx).sort_key() == capstan_core::SortKey::Bpm
                || this.library.read(cx).is_smart_mix()
            {
                cx.notify();
            }
        });

        // 键盘光标移动时滚动跟随。用 `Nearest`，`Center` 每次按方向键都大幅跳动。
        let scroll = UniformListScrollHandle::default();
        let follow = cx.subscribe(&library, move |this, _, event: &LibraryEvent, cx| {
            if let LibraryEvent::FocusMoved(index) = event {
                if this.page_head.is_some() {
                    // 合成页的项 0 是页头，行号要顺延一个。
                    this.page.scroll_to_reveal_item(index + 1);
                    cx.notify();
                } else {
                    this.scroll.scroll_to_item(*index, ScrollStrategy::Nearest);
                }
            }
        });
        let page_breakpoint = shell.read(cx).breakpoint();
        let columns = settings.read(cx).settings().track_columns.clamped();

        Self {
            track_cache: Rc::new(RefCell::new(TrackProjectionCache::default())),
            selection_generation: library.read(cx).visible_generation(),
            removing: None,
            remove_seq: 0,
            stagger_generation: library.read(cx).visible_generation(),
            stagger_seq: 0,
            stagger_started: None,
            _stagger_task: None,
            _columns_save: None,
            library,
            shell,
            covers,
            cover_watch,
            search_page,
            settings,
            analysis,
            columns,
            album_ratio: None,
            scroll,
            page: ListState::new(0, ListAlignment::Top, px(0.)),
            page_head: None,
            page_rows: 0,
            page_query: String::new(),
            page_breakpoint,
            page_center_width: 0.0,
            page_selecting: false,
            selecting: false,
            selected: Rc::new(HashSet::new()),
            anchor: None,
            _subs: {
                let mut subs = vec![
                    observe_shell,
                    observe_covers,
                    observe_settings,
                    observe_analysis,
                    follow,
                ];
                subs.extend(user_sub);
                subs.extend(change_subs);
                subs
            },
        }
    }

    /// 删除先播 200ms 退出动画。这期间行仍留在数据里，下面的行先向上补位；
    /// 动画结束才真正从曲库移除，视觉上正好接住。
    #[allow(clippy::used_underscore_binding)]
    pub(super) fn begin_remove(&mut self, id: TrackId, index: usize, cx: &mut Context<Self>) {
        if self.removing.is_some() {
            return;
        }
        self.remove_seq = self.remove_seq.wrapping_add(1);
        let generation = self.remove_seq;
        self.removing = Some(Removal {
            visible_index: index,
            generation,
        });
        cx.notify();

        let library = self.library.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor
                .timer(Duration::from_millis(crate::theme::MOTION_ROW_MS))
                .await;
            this.update(cx, |this, cx| {
                if this.removing.as_ref().map(|row| row.generation) != Some(generation) {
                    return;
                }
                this.removing = None;
                let removed = library.update(cx, |library, cx| library.remove(id, cx));
                // 本轮为删除操作自身触发的投影换代，不再额外排队一次错开入场。
                this.stagger_generation = library.read(cx).visible_generation();
                this.stagger_started = None;
                this._stagger_task = None;
                if let Some((track, at)) = removed {
                    cx.emit(TrackListEvent::Removed(track, at));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 等输入停手 180ms 再启动逐行入场；连续打字只有最后一次算数。
    #[allow(clippy::used_underscore_binding)]
    fn schedule_stagger(&mut self, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        self._stagger_task = Some(cx.spawn(async move |this, cx| {
            executor
                .timer(Duration::from_millis(anim::STAGGER_DEBOUNCE_MS))
                .await;
            this.update(cx, |this, cx| {
                this.stagger_seq = this.stagger_seq.wrapping_add(1);
                this.stagger_started = Some(Instant::now());
                cx.notify();
            })
            .ok();
        }));
    }

    /// 表头拖宽。宽度已按拖动方向算好，这里只负责写回、钳制和重绘。
    /// `old` 是这一列当前画出来的宽度，差值记到空白上，别的列不动。
    fn resize_column(
        &mut self,
        edge: columns::ColumnEdge,
        old: f32,
        new: f32,
        gap: f32,
        cx: &mut Context<Self>,
    ) {
        let mut next = self.columns;
        columns::apply(&mut next, edge, old, new, gap);
        let next = next.clamped();
        if next == self.columns {
            return;
        }
        self.columns = next;
        self.album_ratio = None;
        self.schedule_columns_save(cx);
        cx.notify();
    }

    /// 拖动中每帧写盘太重。停手 300ms 后只写最后一份，中间的过程不值得落盘。
    #[allow(clippy::used_underscore_binding)]
    fn schedule_columns_save(&mut self, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        let settings = self.settings.clone();
        let columns = self.columns;
        self._columns_save = Some(cx.spawn(async move |_, cx| {
            executor.timer(Duration::from_millis(300)).await;
            settings.update(cx, |settings, cx| {
                settings.set_track_columns(columns, cx);
            });
        }));
    }
}

/// 取可视区曲目，命中投影缓存就只克隆 `Rc`。未命中才从曲库复制一次，
/// 之后同一行在同一投影代次内反复重绘都不再分配。
fn visible_tracks_cached(
    library: &Entity<LibraryEntity>,
    cache: &Rc<RefCell<TrackProjectionCache>>,
    range: std::ops::Range<usize>,
    cx: &mut App,
) -> Vec<Rc<Track>> {
    let ids = library.read(cx).visible_ids(range);
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let cached = cache.borrow().entries.get(&id).cloned();
        if let Some(track) = cached {
            out.push(track);
            continue;
        }
        let track = library.read(cx).playlist().by_id(id).cloned();
        let Some(track) = track else {
            continue;
        };
        let track = Rc::new(track);
        let mut entries = cache.borrow_mut();
        // 用户从头滚到尾时缓存会覆盖所有看过的行；只留最近一段，避免长期占住整库副本。
        if entries.entries.len() >= 1024 {
            entries.entries.clear();
        }
        entries.entries.insert(id, Rc::clone(&track));
        out.push(track);
    }
    out
}

#[cfg(test)]
mod tests;
