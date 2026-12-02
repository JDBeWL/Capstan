//! 首页由最近播放快捷网格、横向滚动区块与浏览入口组成。横向区块含你的歌单、为你推荐与热门专辑。
//! 「最近播放」取自 [`crate::recents::Recents`]（跨重启），与队列面板的「已播放」不是同一份数据。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use capstan_core::{AlbumGroup, TrackId};
use chrono::Timelike as _;

use crate::common::anim::{self, CoverSwap};
use crate::common::thousands;
use crate::components::detail::{HeroInfo, hero_for};
use crate::cover::{CoverCache, CoverCacheEvent};
// `Scope` 必须显式导入。`platform::*` 里带着 `gpui::Scope<'_>`，靠 glob 引进来会撞名。
use crate::entities::{LibraryEntity, PlaybackEntity, PlaybackEvent, Scope};
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::{NavSection, ShellEntity};
use crate::theme;

mod cards;
mod entries;
mod sections;

pub use cards::{RecentCard, popular_cards, recent_cards, recommend_cards};

use entries::entry_card;
use sections::{horizontal_section, list_section, recent_card, section_title, showcase_frame};

mod render;

const RECENT_MAX: usize = 8;
const SECTION_MAX: usize = 12;

/// 23 点后归入「夜深了」而不是「晚上好」；边界写错不会报错，只会在特定时段显示错误的问候语。
fn greeting(hour: u32) -> &'static str {
    match hour {
        5..=11 => "早上好",
        12..=17 => "下午好",
        18..=22 => "晚上好",
        _ => "夜深了",
    }
}

/// 读一次系统时钟；换算「距上次渲染多久」会在休眠唤醒后错得离谱。
fn local_hour() -> u32 {
    chrono::Local::now().hour()
}

fn greeting_hint(empty: bool, has_recents: bool) -> &'static str {
    if empty {
        "把音频文件拖进窗口，或者点击上方「导入文件夹」"
    } else if has_recents {
        "接着上次的继续，或者从下面挑一个"
    } else {
        "曲库已经就绪，从下面挑一个开始听"
    }
}

/// 私人漫游尚未开始时展示的预览曲。
/// 优先选择已收藏、可播放且非当日首曲的曲目。
fn fm_preview(library: &LibraryEntity, daily: &[TrackId], cx: &App) -> Option<TrackId> {
    let daily_first = daily.first().copied();
    let tracks = library.tracks();
    tracks
        .iter()
        .find(|track| {
            track.is_playable() && Some(track.id) != daily_first && library.is_liked(cx, track.id)
        })
        .or_else(|| {
            tracks
                .iter()
                .find(|track| track.is_playable() && Some(track.id) != daily_first)
        })
        .or_else(|| tracks.iter().find(|track| track.is_playable()))
        .map(|track| track.id)
}

pub struct HomeView {
    shell: Entity<ShellEntity>,
    library: Entity<LibraryEntity>,
    playback: Entity<PlaybackEntity>,
    covers: Entity<CoverCache>,
    /// 每个横向区块一条滚动状态。句柄必须活过这一帧，每帧新建的话偏移永远归零。
    /// `RefCell` 而不是 `&mut self`，区块构造函数还要同时借 `self.library` 等字段。
    rows: RefCell<HashMap<&'static str, ScrollHandle>>,
    /// 首页重型派生的缓存；只在曲库数据代次变化时重建。
    data: Option<Rc<HomeData>>,
    /// 播放实体当前是否在出声、播的是哪一首。只跟着 Track/State 事件更新，不听 10Hz 进度。
    playing: bool,
    current: Option<TrackId>,
    /// 漫游卡的切歌过渡状态。
    swap: CoverSwap,
    /// 上一次渲染时漫游卡上的封面，切歌时留作交叉淡化的底层。
    shown_cover: Option<std::sync::Arc<RenderImage>>,
    _subs: Vec<Subscription>,
}

/// 首页一帧需要的全部派生数据。封面完成只让视图重绘，不该重新分组和排序。
struct HomeData {
    revision: u64,
    recents: Vec<RecentCard>,
    counts: (usize, usize, usize),
    recommended: Vec<RecentCard>,
    popular: Vec<RecentCard>,
    lists: Vec<(Scope, HeroInfo)>,
    /// 今日推荐的 25 首，按推荐序。
    daily: Vec<TrackId>,
    /// 私人漫游尚未开始时展示的预览曲。
    fm_preview: Option<TrackId>,
    /// 当前页面显示会用到封面的曲目与图片文件 id；封面事件据此过滤。
    cover_ids: HashSet<TrackId>,
}

impl HomeView {
    pub fn new(
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        playback: Entity<PlaybackEntity>,
        covers: Entity<CoverCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe_library = cx.observe(&library, |_, _, cx| cx.notify());
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        let user_sub = library
            .read(cx)
            .user_data()
            .map(|signal| cx.subscribe(&signal, |_, _, _, cx| cx.notify()));
        let observe_shell = cx.observe(&shell, |_, _, cx| cx.notify());
        // 不整体 observe 播放实体，每 100ms 的进度通知会带着首页整页重绘。
        // 只订阅曲目与播放状态，漫游卡片的封面/歌名才能实时跟上。
        let on_playback = cx.subscribe(&playback, |this, _, event: &PlaybackEvent, cx| {
            if !matches!(
                event,
                PlaybackEvent::TrackChanged | PlaybackEvent::StateChanged | PlaybackEvent::Restored
            ) {
                return;
            }
            match event {
                PlaybackEvent::TrackChanged => {
                    let dir = this.library.read(cx).switch_dir();
                    this.swap.on_track(dir, this.shown_cover.clone());
                }
                PlaybackEvent::Restored => this.swap.clear(),
                _ => {}
            }
            let (playing, current) = {
                let playback = this.playback.read(cx);
                (
                    playback.is_playing(),
                    playback.current().map(|track| track.id),
                )
            };
            if this.playing != playing || this.current != current {
                this.playing = playing;
                this.current = current;
                cx.notify();
            }
        });
        // 不整体 observe 封面缓存，每张图解码完成都重绘整页会导致分组与排序无效重算。
        let on_cover = cx.subscribe(&covers, |this, _, event: &CoverCacheEvent, cx| {
            let relevant = match event {
                CoverCacheEvent::Ready(key) => {
                    let id = key.track_id();
                    this.current == Some(id)
                        || this
                            .data
                            .as_ref()
                            .is_some_and(|data| data.cover_ids.contains(&id))
                }
                // 淘汰很少发生；错过它会让被清掉的封面一直停在占位图。
                CoverCacheEvent::Evicted => true,
            };
            if relevant {
                cx.notify();
            }
        });

        let (playing, current) = {
            let playback = playback.read(cx);
            (
                playback.is_playing(),
                playback.current().map(|track| track.id),
            )
        };

        Self {
            shell,
            library,
            playback,
            covers,
            rows: RefCell::default(),
            data: None,
            playing,
            current,
            swap: CoverSwap::new(),
            shown_cover: None,
            _subs: {
                let mut subs = vec![observe_library, observe_shell, on_playback, on_cover];
                subs.extend(user_sub);
                subs.extend(change_subs);
                subs
            },
        }
    }

    fn sync_data(&mut self, cx: &mut App) {
        let revision = self.library.read(cx).data_revision();
        if self
            .data
            .as_ref()
            .is_some_and(|data| data.revision == revision)
        {
            return;
        }

        let recents = self.recents(cx);
        let counts = self.counts(cx);
        let groups = self.album_groups(cx);
        let recommended = recommend_cards(&groups, SECTION_MAX);
        let popular = popular_cards(&groups, SECTION_MAX);
        let lists = self.list_cards(cx);
        let (daily, fm_preview) = App::update_entity(cx, &self.library, |library, app| {
            let daily = library.daily_mix_ids(app);
            let preview = fm_preview(library, &daily, app);
            (daily, preview)
        });

        let mut cover_ids = HashSet::new();
        for card in recents.iter().chain(&recommended).chain(&popular) {
            cover_ids.insert(card.id);
        }
        for (_, info) in &lists {
            if let Some(id) = info.cover_id {
                cover_ids.insert(id);
            }
            if let Some(file) = &info.cover_file {
                cover_ids.insert(TrackId::from_path(file));
            }
        }
        if let Some(id) = daily.first() {
            cover_ids.insert(*id);
        }
        if let Some(id) = fm_preview {
            cover_ids.insert(id);
        }

        self.data = Some(Rc::new(HomeData {
            revision,
            recents,
            counts,
            recommended,
            popular,
            lists,
            daily,
            fm_preview,
            cover_ids,
        }));
    }

    fn recents(&self, cx: &mut App) -> Vec<RecentCard> {
        let tracks = App::update_entity(cx, &self.library, |library, _| {
            library.recent_tracks(RECENT_MAX * 4)
        });
        recent_cards(&tracks, RECENT_MAX)
    }

    fn counts(&self, cx: &mut App) -> (usize, usize, usize) {
        App::update_entity(cx, &self.library, |library, _| {
            // 先触发分组，`album_count` / `artist_count` 读的是缓存。
            library.albums();
            library.artists();
            (library.len(), library.album_count(), library.artist_count())
        })
    }

    fn album_groups(&self, cx: &mut App) -> std::rc::Rc<Vec<AlbumGroup>> {
        App::update_entity(cx, &self.library, |library, _| library.albums())
    }

    /// 「你的歌单」那一排，卡片数据复用详情页的 [`hero_for`]，两处口径必须是同一个函数。
    /// 查不到的（歌单刚被删）整张卡不画。
    fn list_cards(&self, cx: &mut App) -> Vec<(Scope, HeroInfo)> {
        let scopes = App::update_entity(cx, &self.library, |library, _| library.list_scopes());
        scopes
            .into_iter()
            .filter_map(|scope| {
                let info = App::update_entity(cx, &self.library, |library, cx| {
                    hero_for(library, &scope, cx)
                })?;
                Some((scope, info))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
