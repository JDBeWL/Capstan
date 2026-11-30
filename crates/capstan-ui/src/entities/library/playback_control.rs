//! 随机与循环是两条轴，四态 `PlayMode` 装不下它们的组合，所以这里存 [`RepeatState`] 与 `shuffle`。
//! 由 [`LibraryEntity::effective_mode`] 折算成 `PlayMode`，
//! 再由 [`LibraryEntity::set_mode`] 拆回来；两个方向必须成对修改。

use std::collections::HashSet;

use capstan_core::{Advance, PlayMode, Track, TrackId, album_key, artist_keys};

use crate::platform::*;

use super::LibraryEntity;
use super::LibraryEvent;
use super::scope::Scope;

/// 队列推进的结论，由 `RootView` 翻译成对 `PlaybackEntity` 的实际操作。
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// 该开始播这一首了。队列推进已经跳过引擎播不了的曲目，所以这里一定是能播的。
    Play(Track),
    /// 回到当前曲目开头。
    Restart,
    /// 队列到头（或只剩播不了的曲目），停下。
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum RepeatState {
    /// 不循环时，走到队尾停下。
    #[default]
    Off,
    /// 列表循环时，走到队尾绕回开头。
    All,
    /// 单曲循环时，一首放完原地重播。
    One,
}

impl RepeatState {
    /// 循环按钮的下一档，关 → 列表 → 单曲 → 关。
    pub fn next_in_cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "不循环",
            Self::All => "列表循环",
            Self::One => "单曲循环",
        }
    }
}

impl LibraryEntity {
    /// 启动时应用落盘偏好，只在这一次生效。运行中改这些值都走下面的 setter，
    /// 由它们发出 [`LibraryEvent::PrefsChanged`] 回写设置。
    pub fn apply_settings(&mut self, settings: &crate::settings::Settings, cx: &mut Context<Self>) {
        self.set_recursive(settings.recursive_import, cx);
        self.list_follows_playback = settings.follow_playback;
        // 排序键要在首屏合并之后才用得上曲目。此刻 `playlist` 还是空的，
        // `finish_initial_load` 会拿 `self.sort` 重排合并后的列表。
        self.sort = settings.sort_key;
        self.shuffle = settings.shuffle && !settings.smart_mix;
        self.smart_mix = settings.smart_mix;
        self.repeat = settings.repeat;
        self.apply_mode(false, cx);
    }

    /// 列表用来标注「播放中」的那一首。
    pub fn now_playing(&self) -> Option<TrackId> {
        self.now_playing
    }

    /// 正在播放的那首是否落在这个分组里。侧栏的喇叭只认这个，不把「正在浏览」当成「正在播放」。
    pub fn is_playing_scope(&self, scope: &Scope) -> bool {
        let Some(track) = self.now_playing.and_then(|id| self.playlist.by_id(id)) else {
            return false;
        };
        match scope {
            Scope::All => true,
            Scope::Album(title) => album_key(track) == title,
            Scope::Artist(name) => artist_keys(track).iter().any(|key| *key == name),
            Scope::Collection(id) => self
                .collections
                .get(*id)
                .is_some_and(|list| list.contains(track.id)),
            Scope::Favorites => self.liked.contains(track.id),
            Scope::DailyMix => self.daily_mix_ids().contains(&track.id),
        }
    }

    /// 上层「把某首送进播放器」时调用，只在真的变了时 `notify`，顺带把光标也挪过来。
    pub fn set_now_playing(&mut self, id: Option<TrackId>, cx: &mut Context<Self>) {
        if self.now_playing != id {
            self.now_playing = id;
            cx.notify();
        }
        if let Some(id) = id {
            self.follow_playback(id, cx);
        }
    }

    pub fn current_id(&self) -> Option<TrackId> {
        self.playlist.current_id()
    }

    /// 当前播放队列的长度，队列面板的「共 N 首」用它而不是 [`Self::len`]。
    pub fn queue_len(&self) -> usize {
        self.playlist.order().len()
    }

    /// 从一张专辑卡开始播放。队列定为这张专辑的曲目，再跳到这一首；查不到这张专辑时不起队列。
    pub fn activate_album(
        &mut self,
        title: &str,
        id: TrackId,
        cx: &mut Context<Self>,
    ) -> Option<Track> {
        if self.refuse_unplayable(id, cx) {
            return None;
        }
        self.fm_active = false;
        let queue = self
            .albums()
            .iter()
            .find(|group| group.title == title)
            .map(|group| group.tracks.clone());
        self.playlist.set_queue(queue, self.seed);
        self.persist_queue();
        let played = self.activate(id, cx);
        if played.is_some() && self.smart_mix {
            cx.emit(LibraryEvent::SmartMixRequested);
        }
        played
    }

    /// 从一位艺术家卡开始播放。队列定为这位艺术家的曲目，查不到时不起队列。
    pub fn activate_artist(
        &mut self,
        name: &str,
        id: TrackId,
        cx: &mut Context<Self>,
    ) -> Option<Track> {
        if self.refuse_unplayable(id, cx) {
            return None;
        }
        self.fm_active = false;
        let queue = self
            .artists()
            .iter()
            .find(|group| group.name == name)
            .map(|group| group.tracks.clone());
        self.playlist.set_queue(queue, self.seed);
        self.persist_queue();
        let played = self.activate(id, cx);
        if played.is_some() && self.smart_mix {
            cx.emit(LibraryEvent::SmartMixRequested);
        }
        played
    }

    /// 从当前可见列表开始播放。先把队列定为可见行（按显示顺序），再跳到这一首。
    /// 可见列表恰好就是整库时不起队列，队列继续跟着曲库走。
    pub fn activate_in_view(&mut self, id: TrackId, cx: &mut Context<Self>) -> Option<Track> {
        // 必须先拦截。`set_queue` 会把队列重设成可见行；目标曲目无法播放时，队列已被替换却没有出声。
        if self.refuse_unplayable(id, cx) {
            return None;
        }
        self.fm_active = false;

        let whole_library = !self.scope.is_scoped() && !self.has_query();
        let queue = if whole_library {
            None
        } else {
            let rows = self.visible_ids(0..self.visible_len());
            // 空列表不能当成「清空队列」，`None` 才表示跟着曲库走。
            if rows.is_empty() { None } else { Some(rows) }
        };
        self.playlist.set_queue(queue, self.seed);
        self.persist_queue();
        let played = self.activate(id, cx);
        if played.is_some() && self.smart_mix {
            cx.emit(LibraryEvent::SmartMixRequested);
        }
        played
    }

    /// 把一批曲目插到「下一首」。队列会因此冻结成显式列表，见 [`capstan_core::Playlist::queue_insert`]。
    pub fn play_next(&mut self, ids: &[TrackId], cx: &mut Context<Self>) {
        let at = self.playlist.cursor() + 1;
        self.insert_in_queue(ids, at, cx);
    }

    /// 追加到播放队列末尾。
    pub fn add_to_queue(&mut self, ids: &[TrackId], cx: &mut Context<Self>) {
        let at = self.playlist.order().len();
        self.insert_in_queue(ids, at, cx);
    }

    /// 插到播放顺序的第 `at` 位。队列行的拖拽落点用它。
    pub fn insert_in_queue(&mut self, ids: &[TrackId], at: usize, cx: &mut Context<Self>) {
        self.playlist.queue_insert(ids, at);
        self.persist_queue();
        cx.notify();
    }

    /// 从播放队列移除，曲目仍留在曲库。正在播的那首不提供，返回 `false`。
    pub fn remove_from_queue(&mut self, id: TrackId, cx: &mut Context<Self>) -> bool {
        if !self.playlist.queue_remove(id) {
            return false;
        }
        self.persist_queue();
        cx.notify();
        true
    }

    /// 把一批曲目定成队列并从第一首开始播。批量条的「播放」用它。
    pub fn activate_selection(&mut self, ids: &[TrackId], cx: &mut Context<Self>) -> Option<Track> {
        let first = *ids.first()?;
        // 先拦截无法播放的曲目，否则 `set_queue` 换掉队列后仍播不出声。
        if self.refuse_unplayable(first, cx) {
            return None;
        }
        self.fm_active = false;
        self.playlist.set_queue(Some(ids.to_vec()), self.seed);
        self.persist_queue();
        let played = self.activate(first, cx);
        if played.is_some() && self.smart_mix {
            cx.emit(LibraryEvent::SmartMixRequested);
        }
        played
    }

    /// 把今日推荐整份设为队列并从第一首开播。首页卡片的播放键用它。
    pub fn play_daily_mix(&mut self, cx: &mut Context<Self>) -> Option<Track> {
        let ids = self.daily_mix_ids();
        if ids.is_empty() {
            cx.emit(LibraryEvent::Failed(
                "没有可播放的曲目".to_owned(),
            ));
            return None;
        }
        self.activate_selection(&ids, cx)
    }

    /// 是否正处于「私人漫游」发起的队列里。
    pub fn is_personal_fm_active(&self) -> bool {
        self.fm_active
    }

    /// 启动私人漫游：队列换成整库、打开智能混排，并以 `seed_hint`（或其后的随机好歌）起手。
    /// 曲目播完由列表循环兜住，不会停在队尾。
    pub fn start_personal_fm(
        &mut self,
        seed_hint: Option<TrackId>,
        cx: &mut Context<Self>,
    ) -> Option<Track> {
        let playable: Vec<TrackId> = self
            .playlist
            .tracks()
            .iter()
            .filter(|track| track.is_playable())
            .map(|track| track.id)
            .collect();
        if playable.is_empty() {
            cx.emit(LibraryEvent::Failed(
                "没有可播放的曲目".to_owned(),
            ));
            return None;
        }

        let seed_id = if let Some(id) = seed_hint.filter(|id| playable.contains(id)) {
            id
        } else {
            // 优先最近没播过的歌，每次起手都不重复上一轮。
            let recent: HashSet<TrackId> = self
                .recents
                .newest(super::daily::RECENT_WINDOW)
                .iter()
                .copied()
                .collect();
            let fresh: Vec<TrackId> = playable
                .iter()
                .copied()
                .filter(|id| !recent.contains(id))
                .collect();
            let pool: &[TrackId] = if fresh.is_empty() { &playable } else { &fresh };
            let index = (self.next_rand() % pool.len() as u64) as usize;
            pool[index]
        };

        // 整库队列：彻底解除单张专辑或歌单的锁定。
        self.playlist.set_queue(None, self.seed);
        self.persist_queue();
        self.fm_active = true;

        // 电台到队尾继续转，不因「不循环」停播。
        if self.repeat != RepeatState::All {
            self.repeat = RepeatState::All;
            self.apply_mode(false, cx);
            cx.emit(LibraryEvent::PrefsChanged);
        }
        if !self.smart_mix || self.shuffle {
            self.set_smart_mix(true, cx);
        }

        let played = self.activate(seed_id, cx);
        if played.is_some() {
            // 已开着智能混排时 `set_smart_mix` 不会重发，这里补一次让上层立即编排。
            cx.emit(LibraryEvent::SmartMixRequested);
        }
        played
    }

    /// 漫游下一首：已在漫游里就顺队列推进，还没开始就用新种子起一轮。
    pub fn next_personal_fm(&mut self, cx: &mut Context<Self>) -> Option<Track> {
        if !self.fm_active {
            return self.start_personal_fm(None, cx);
        }
        match self.step_next() {
            Step::Stop => self.start_personal_fm(None, cx),
            Step::Play(_) | Step::Restart => {
                let id = self.current_id()?;
                self.activate(id, cx)
            }
        }
    }

    /// 换一首随机起手：丢弃当前种子，从全库重新抽一首未听过的歌。
    pub fn reroll_personal_fm(&mut self, cx: &mut Context<Self>) -> Option<Track> {
        self.start_personal_fm(None, cx)
    }

    /// 推进随机种子后取一个混合值，供漫游起手曲使用。
    fn next_rand(&mut self) -> u64 {
        self.seed = self
            .seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let mut z = self.seed;
        z = (z ^ (z >> 33)).wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        z ^ (z >> 33)
    }

    /// 让播放队列的光标落在这一首上。续播时用。`set_now_playing` 只挪列表光标，
    /// 队列光标不动的话，重启后「下一曲」会从队首而不是上次那首之后接着走。
    pub fn sync_playlist_cursor(&mut self, id: TrackId, cx: &mut Context<Self>) {
        if self.playlist.jump_to(id) {
            cx.notify();
        }
    }

    /// 选中某首并广播「该播它了」，返回被选中的曲目。只跳转，不改队列内容。
    pub fn activate(&mut self, id: TrackId, cx: &mut Context<Self>) -> Option<Track> {
        // 所有播放入口（列表、队列面板、专辑卡、键盘 `Enter`）最终都汇到这里，是最终拦截点。
        if self.refuse_unplayable(id, cx) {
            return None;
        }

        if !self.playlist.jump_to(id) {
            return None;
        }
        self.set_focus(id, cx);
        self.switch_dir = 1;
        // 鼠标点不是键盘导航。光标跟过来了，底色不该因此亮起来（`↑↓` 走 `move_focus` 才会亮）。
        self.cursor_visible = false;
        let track = self.playlist.current()?.clone();
        self.now_playing = Some(id);
        cx.emit(LibraryEvent::Play(track.clone()));
        cx.notify();
        Some(track)
    }

    /// 引擎播不了时弹一条说明，队列、光标、`now_playing`、播放器都不动。返回 `true` 表示已拦下。
    fn refuse_unplayable(&self, id: TrackId, cx: &mut Context<Self>) -> bool {
        // 查不到的 id 交给各自的原有逻辑处理（通常是静默失败），这里只管「引擎播不了」。
        let Some(reason) = self.playlist.by_id(id).and_then(Track::unplayable_reason) else {
            return false;
        };
        cx.emit(LibraryEvent::Failed(reason));
        true
    }

    pub fn step_next(&mut self) -> Step {
        self.switch_dir = 1;
        match self.playlist.next() {
            Advance::To(_) => self.resolve_current(),
            Advance::Restart => Step::Restart,
            Advance::Stop => Step::Stop,
        }
    }

    pub fn step_prev(&mut self) -> Step {
        self.switch_dir = -1;
        match self.playlist.prev() {
            Advance::To(_) => self.resolve_current(),
            Advance::Restart => Step::Restart,
            Advance::Stop => Step::Stop,
        }
    }

    /// 一首歌自然播完该去哪。单曲循环在这里生效。
    pub fn step_on_end(&mut self) -> Step {
        self.switch_dir = 1;
        match self.playlist.on_track_ended() {
            Advance::To(_) => self.resolve_current(),
            Advance::Restart => Step::Restart,
            Advance::Stop => Step::Stop,
        }
    }

    /// 自然播完会接哪一首，但不推进光标。供无缝预载使用，口径必须与 [`Self::step_on_end`] 一致。
    pub fn peek_on_end(&self) -> Option<Track> {
        match self.playlist.peek_on_end() {
            Advance::To(n) => self.playlist.track_at_order(n).cloned(),
            Advance::Restart => self.playlist.current().cloned(),
            Advance::Stop => None,
        }
    }

    /// 音频已无缝接入下一首。只提交光标与高亮，不再发播放事件，否则会重新装载并打断音频。
    /// 滚动与否由「跟随播放」开关决定。
    pub fn adopt_playing(&mut self, id: TrackId, cx: &mut Context<Self>) -> Option<Track> {
        let track = self.playlist.by_id(id)?.clone();
        self.playlist.jump_to(id);
        self.switch_dir = 1;
        self.follow_playback(id, cx);
        self.now_playing = Some(id);
        cx.notify();
        Some(track)
    }

    pub fn is_shuffle(&self) -> bool {
        self.shuffle
    }

    /// 最近一次换曲的方向：`+1` 下一曲或点播，`-1` 上一曲。
    pub const fn switch_dir(&self) -> i8 {
        self.switch_dir
    }

    pub fn is_smart_mix(&self) -> bool {
        self.smart_mix
    }

    pub fn repeat_state(&self) -> RepeatState {
        self.repeat
    }

    /// 两条轴折算成五态。随机与智能混排互斥；加上列表循环时靠 [`Playlist::set_wrap_at_end`] 另传，
    /// 单曲循环优先级最高。
    fn effective_mode(&self) -> PlayMode {
        match (self.shuffle, self.smart_mix, self.repeat) {
            (_, _, RepeatState::One) => PlayMode::RepeatOne,
            (true, _, RepeatState::Off | RepeatState::All) => PlayMode::Shuffle,
            (false, true, RepeatState::Off | RepeatState::All) => PlayMode::SmartMix,
            (false, false, RepeatState::Off) => PlayMode::Sequential,
            (false, false, RepeatState::All) => PlayMode::RepeatAll,
        }
    }

    /// 写入折算后的模式；`reshuffle` 为真时推进洗牌种子，生成新的随机或混排微调序。
    pub(super) fn apply_mode(&mut self, reshuffle: bool, cx: &mut Context<Self>) {
        if reshuffle {
            self.seed = self
                .seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
        }
        self.playlist.set_mode(self.effective_mode(), self.seed);
        self.playlist
            .set_wrap_at_end(matches!(self.repeat, RepeatState::All));
        cx.notify();
    }

    pub fn set_shuffle(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.shuffle == on && (!on || !self.smart_mix) {
            return;
        }
        self.shuffle = on;
        if on {
            self.smart_mix = false;
        }
        self.apply_mode(on, cx);
        cx.emit(LibraryEvent::PrefsChanged);
    }

    /// `R` 键。非随机直接进随机、已是随机则回到顺序，不经过列表循环与单曲循环。
    pub fn toggle_shuffle(&mut self, cx: &mut Context<Self>) {
        let on = !self.shuffle;
        self.set_shuffle(on, cx);
    }

    /// 开关独立的「智能混排」模式，与随机模式互斥；开启时请求上层结合分析结果编排队列。
    pub fn set_smart_mix(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.smart_mix == on && (!on || !self.shuffle) {
            return;
        }
        self.smart_mix = on;
        if on {
            self.shuffle = false;
        } else {
            // 关掉智能混排就是离开漫游语境，首页不再把当前曲当成漫游曲展示。
            self.fm_active = false;
        }
        self.apply_mode(on, cx);
        // `apply_mode` 已把 `order` 恢复为混排前的原队列，快照随之作废。
        // 开启时不清，此刻 `queue` 即原队列，编排完成后由 `apply_smart_mix_order` 写入新顺序。
        if !on {
            self.forget_smart_mix_order();
        }
        cx.emit(LibraryEvent::PrefsChanged);
        if on {
            cx.emit(LibraryEvent::SmartMixRequested);
        }
    }

    pub fn toggle_smart_mix(&mut self, cx: &mut Context<Self>) {
        let on = !self.smart_mix;
        self.set_smart_mix(on, cx);
    }

    /// 在智能混排模式下推进种子并重新编排待播队列。
    pub fn reroll_smart_mix(&mut self, cx: &mut Context<Self>) {
        if !self.smart_mix {
            self.set_smart_mix(true, cx);
            return;
        }
        self.seed = self
            .seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        cx.emit(LibraryEvent::SmartMixRequested);
    }

    /// 写入智能混排算出的新队列顺序。若队列已变化或模式已切走则静默忽略。
    pub fn apply_smart_mix_order(&mut self, order: Vec<TrackId>, cx: &mut Context<Self>) {
        if !self.smart_mix {
            return;
        }
        self.playlist.apply_arranged_order(order);
        // 混排产生的顺序需要在重启后保留。不落盘时下次启动按 `queue` 恢复，
        // 用户退出前看到的顺序会丢失。
        self.persist_order();
        cx.notify();
    }

    /// 循环按钮。关 → 列表 → 单曲 → 关，不影响随机与智能混排轴。
    pub fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        self.repeat = self.repeat.next_in_cycle();
        self.apply_mode(false, cx);
        cx.emit(LibraryEvent::PrefsChanged);
    }

    /// `S` 键的五态整体循环，同时把结果写回各轴。
    pub fn cycle_mode(&mut self, cx: &mut Context<Self>) {
        let next = self.playlist.mode().next_in_cycle();
        self.set_axes_from_mode(next);
        self.apply_mode(true, cx);
        cx.emit(LibraryEvent::PrefsChanged);
        if self.smart_mix {
            cx.emit(LibraryEvent::SmartMixRequested);
        } else {
            // 已离开混排。`apply_mode` 把 `order` 恢复为原队列，快照不再对应任何顺序。
            self.forget_smart_mix_order();
        }
    }

    /// 直接设五态模式，拆成各轴。
    pub fn set_mode(&mut self, mode: PlayMode, cx: &mut Context<Self>) {
        self.set_axes_from_mode(mode);
        self.apply_mode(true, cx);
        cx.emit(LibraryEvent::PrefsChanged);
        if self.smart_mix {
            cx.emit(LibraryEvent::SmartMixRequested);
        } else {
            self.forget_smart_mix_order();
        }
    }

    /// 由五态模式反推各轴，不是 [`Self::effective_mode`] 的逆，单曲循环那档排不出随机或混排序。
    fn set_axes_from_mode(&mut self, mode: PlayMode) {
        (self.shuffle, self.smart_mix, self.repeat) = match mode {
            PlayMode::Sequential => (false, false, RepeatState::Off),
            PlayMode::Shuffle => (true, false, RepeatState::Off),
            PlayMode::SmartMix => (false, true, RepeatState::Off),
            PlayMode::RepeatAll => (false, false, RepeatState::All),
            PlayMode::RepeatOne => (false, false, RepeatState::One),
        };
    }

    fn resolve_current(&self) -> Step {
        match self.playlist.current() {
            Some(track) => Step::Play(track.clone()),
            None => Step::Stop,
        }
    }
}
