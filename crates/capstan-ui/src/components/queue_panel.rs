//! 右侧面板的「队列」页签，显示真实播放顺序 `Playlist::order`，随机模式下与曲库顺序完全不同。
//! 这里不参与搜索也不增删曲目，顺序只由播放模式决定。

use std::rc::Rc;
use std::sync::Arc;

use capstan_core::{OrderMode, RepeatMode, Track, TrackId, format_duration};
use capstan_plugin_host::PluginHostManager;

use crate::common::thousands;
use crate::common::toast::ToastEntity;
use crate::cover::CoverCache;
use crate::entities::{AnalysisEntity, LibraryEntity};
use crate::icon::{Glyph, icon, icon_inherit};
use crate::platform::*;
use crate::shell::ShellEntity;
use crate::theme;

use super::panel_close_button;
use super::track_drag::{DragGhost, DragTrack};

mod view;
#[allow(unused_imports)]
use view::RowKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuePanelEvent {
    EditTransition(TrackId, TrackId),
}

/// 行高要容得下 14px 标题行 + 12px 副标题行，合计约 51。
const ROW_H: f32 = theme::ROW_H_COMFORTABLE;

const INDEX_W: f32 = theme::ROW_INDEX_W;
const DURATION_W: f32 = 48.0;
/// 行首封面边长。行高 52 里上下各留 8px。
const COVER: f32 = 36.0;

const DIVIDER_H: f32 = 28.0;

pub struct QueuePanel {
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    /// 行首封面。解码完成时会 notify，这一栏跟着重绘。
    covers: Entity<CoverCache>,
    analysis: Entity<AnalysisEntity>,
    toast: Entity<ToastEntity>,
    plugin_host: Option<Arc<PluginHostManager>>,
    _sub: Subscription,
    _shell_sub: Subscription,
    _covers_sub: Subscription,
    _analysis_sub: Subscription,
    _queue_sub: Option<Subscription>,
    _change_subs: Vec<Subscription>,
    scroll: ListState,
    // `observe(library)` 在任何曲库变化时都会触发，所以记住上次定位的曲目，
    // 只在正在播放的那首确实换了时才滚动，否则用户翻看队列时会被强制滚回当前曲。
    last_anchored: Option<TrackId>,
    /// 缓存的轻量行模型。只存 `TrackId`，曲目数据在可视区里现查。
    rows: QueueRows,
    /// 行模型对应的队列代次、游标、当前曲；任一变化才重建。
    rows_key: Option<QueueKey>,
}

impl EventEmitter<QueuePanelEvent> for QueuePanel {}

impl QueuePanel {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        library: Entity<LibraryEntity>,
        shell: Entity<ShellEntity>,
        covers: Entity<CoverCache>,
        analysis: Entity<AnalysisEntity>,
        toast: Entity<ToastEntity>,
        plugin_host: Option<Arc<PluginHostManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.observe(&library, |this, library, cx| {
            this.anchor(&library, cx);
            cx.notify();
        });
        let queue_sub = library.read(cx).queue_entity().map(|signal| {
            cx.subscribe(&signal, |this, _, _, cx| {
                let library = this.library.clone();
                this.anchor(&library, cx);
                cx.notify();
            })
        });
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        // 浮层开关仅改变面板外观（关闭键显隐），但面板实体并非每次根视图重绘都会重渲染，
        // 需自行订阅外壳。
        let shell_sub = cx.observe(&shell, |_, _, cx| cx.notify());
        // 封面是异步解码的，落地时这一栏要重绘一次，否则行首一直挂着占位图。
        let covers_sub = cx.observe(&covers, |_, _, cx| cx.notify());
        let analysis_sub = cx.observe(&analysis, |_, _, cx| cx.notify());
        Self {
            library,
            shell,
            covers,
            analysis,
            toast,
            plugin_host,
            _sub: sub,
            _shell_sub: shell_sub,
            _covers_sub: covers_sub,
            _analysis_sub: analysis_sub,
            _queue_sub: queue_sub,
            _change_subs: change_subs,
            scroll: ListState::new(0, ListAlignment::Top, px(ROW_H * 4.0)),
            last_anchored: None,
            rows: QueueRows::default(),
            rows_key: None,
        }
    }

    /// 队列代次、游标或当前曲变了才重建行模型；每帧几十次的重绘不再全量取曲目。
    fn sync_rows(&mut self, cx: &mut App) {
        let key = {
            let library = self.library.read(cx);
            QueueKey {
                revision: library.playlist().revision(),
                cursor: library.playlist().cursor(),
                playing: library.now_playing(),
            }
        };
        if self.rows_key == Some(key) {
            return;
        }

        let (played, upcoming, current) = {
            let library = self.library.read(cx);
            let playlist = library.playlist();
            let (before, after) = queue_sources(playlist.order(), playlist.cursor());
            (before, after, library.now_playing())
        };
        let rows = build_entries(played, upcoming, current);
        // 只把真正变化的区间交给列表重测，滚到别处时不会因为队尾增删被拉回顶部。
        let splice = {
            let old = &self.rows.entries;
            let new = &rows.entries;
            (old != new).then(|| {
                let shared = old.len().min(new.len());
                let prefix = old
                    .iter()
                    .zip(new.iter())
                    .take_while(|(a, b)| a == b)
                    .count();
                let suffix = old
                    .iter()
                    .rev()
                    .zip(new.iter().rev())
                    .take(shared - prefix)
                    .take_while(|(a, b)| a == b)
                    .count();
                (prefix..old.len() - suffix, new.len() - prefix - suffix)
            })
        };
        if let Some((range, count)) = splice {
            self.scroll.splice(range, count);
            self.scroll = self.scroll.clone().with_uniform_item_height(px(ROW_H));
        }
        self.rows = rows;
        self.rows_key = Some(key);
    }

    /// 换曲后把正在播的那一行滚进可视区。
    /// `Nearest` 而非 `Center` 与 `Top`。已在可视区内时不做任何移动，不打断用户自行翻看。
    fn anchor(&mut self, library: &Entity<LibraryEntity>, cx: &mut Context<Self>) {
        let current = library.read(cx).now_playing();
        if current == self.last_anchored {
            return;
        }
        self.last_anchored = current;
        if current.is_none() {
            return;
        }

        // 锚点是正在播的那一行本身，不是已播段。已播那段可能比它短，
        // 分段标签还要再占一行。行号只能由 `build_entries` 给出。
        self.sync_rows(cx);
        if let Some(row) = self.rows.current_row {
            self.scroll.scroll_to_reveal_item(row);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueEntry {
    /// 一行曲目。`number` 是显示序号，按曲目数而不是行数递增。分段标签占一行但不占号。
    Track {
        id: TrackId,
        kind: RowKind,
        number: usize,
    },
    /// 带文字的刻度行。只在没有当前曲时标出「待播放」。
    Divider(&'static str),
}

/// 队列行模型，包含条目与当前行下标；滚动锚点取自当前行下标。
/// 已播段行数即光标位置；无当前曲时，「播放历史」标签也占一行。
#[derive(Default)]
struct QueueRows {
    /// 行模型仅存储 id，避免每次重绘克隆整条队列的 `Track` 数据。
    entries: Rc<Vec<QueueEntry>>,
    /// 正在播的那一行的下标。没有正在播的曲目、或它不在待播区里时为 `None`。
    current_row: Option<usize>,
    /// 当前曲之后还有几首（不含当前曲），摘要文案用。
    ahead: usize,
}

impl QueueRows {
    fn entries(&self) -> &[QueueEntry] {
        &self.entries
    }
}

/// 行模型的缓存键，队列结构、游标、当前曲任一变化都要重建。
#[derive(Clone, Copy, PartialEq, Eq)]
struct QueueKey {
    revision: u64,
    cursor: usize,
    playing: Option<TrackId>,
}

/// 队列面板要显示整条队列。光标之前的项也是队列成员，不能只留几首当上下文。
fn queue_sources(order: &[TrackId], cursor: usize) -> (Vec<TrackId>, Vec<TrackId>) {
    let cursor = cursor.min(order.len());
    (order[..cursor].to_vec(), order[cursor..].to_vec())
}

/// 把「已播与待播」两段拼成一条连续队列。有当前曲时不再插「接下来」标签，
/// 它直接接在已播记录后面；没有当前曲、两段都非空时才插「待播放」。序号按曲目连续、标签不占号。
/// `upcoming` 第一首只有与 `now_playing` 相同才算 [`RowKind::Current`]。
fn build_entries(
    played: Vec<TrackId>,
    upcoming: Vec<TrackId>,
    current: Option<TrackId>,
) -> QueueRows {
    let played_count = played.len();
    let ahead = upcoming.len().saturating_sub(1);
    let mut rows: Vec<QueueEntry> = Vec::with_capacity(played_count + upcoming.len() + 1);
    let mut number = 1;

    for id in played {
        rows.push(QueueEntry::Track {
            id,
            kind: RowKind::Played,
            number,
        });
        number += 1;
    }

    let mut rest = upcoming.into_iter();
    let mut current_row = None;
    if let Some(id) = rest.next() {
        let kind = if current == Some(id) {
            RowKind::Current
        } else {
            RowKind::Upcoming
        };
        // 这里数出来的才是真行号。上面已播那段在开头可能是空的。
        if kind == RowKind::Current {
            current_row = Some(rows.len());
        }
        rows.push(QueueEntry::Track { id, kind, number });
        number += 1;
    }
    for id in rest {
        rows.push(QueueEntry::Track {
            id,
            kind: RowKind::Upcoming,
            number,
        });
        number += 1;
    }

    // 当前曲本身就是分界，不再额外插「接下来」。
    if current.is_none() && played_count > 0 && rows.len() > played_count {
        rows.insert(played_count, QueueEntry::Divider("待播放"));
    }

    QueueRows {
        entries: Rc::new(rows),
        current_row,
        ahead,
    }
}

fn drop_index(order_pos: Option<usize>, below: bool) -> usize {
    order_pos.map_or(0, |pos| if below { pos + 1 } else { pos })
}

pub(super) fn queue_meta(track: &Track) -> String {
    if let Some(artist) = track
        .artist
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
    {
        return artist.to_owned();
    }

    let Some(album) = track
        .album
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
    else {
        return String::new();
    };

    let folder = track
        .path
        .parent()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned());
    if folder.as_deref() == Some(album) {
        return String::new();
    }
    album.to_owned()
}
#[cfg(test)]
mod tests;
