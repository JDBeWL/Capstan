//! 随机与混排共用一条模式轴，循环是另一条，分别写入 [`OrderMode`] 与 [`RepeatMode`]。

use std::collections::HashSet;

use capstan_core::{
    Advance, OrderMode, RepeatMode, Track, TrackId, album_scope_matches, artist_keys,
};

use crate::platform::*;

use super::LibraryEntity;
use super::LibraryEvent;
use super::scope::Scope;

/// 队列推进的结论，由 `RootView` 翻译成对 `PlaybackEntity` 的实际操作。
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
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
        self.queue_state
            .list_follows_playback
            .set(settings.follow_playback);
        // 排序键要在首屏合并之后才用得上曲目。此刻 `playlist` 还是空的，
        // `finish_initial_load` 会拿 `self.queue_state.sort` 重排合并后的列表。
        self.queue_state.sort.set(settings.sort_key);
        self.queue_state
            .shuffle
            .set(settings.shuffle && !settings.smart_mix);
        self.queue_state.smart_mix.set(settings.smart_mix);
        self.queue_state.repeat.set(settings.repeat);
        self.apply_mode(false, cx);
    }

    /// 列表用来标注「播放中」的那一首。
    pub fn now_playing(&self) -> Option<TrackId> {
        self.queue_state.now_playing.get()
    }

    /// 正在播放的那首是否落在这个分组里。侧栏的喇叭只认这个，不把「正在浏览」当成「正在播放」。
    pub fn is_playing_scope(&self, scope: &Scope, cx: &App) -> bool {
        let Some(track) = self
            .queue_state
            .now_playing
            .get()
            .and_then(|id| self.playlist.by_id(id))
        else {
            return false;
        };
        match scope {
            Scope::All => true,
            Scope::Album(scope) => album_scope_matches(track, scope),
            Scope::Artist(name) => artist_keys(track).iter().any(|key| *key == name),
            Scope::Collection(id) => self
                .user
                .collections
                .get(*id)
                .is_some_and(|list| list.contains(track.id)),
            Scope::Favorites => self.is_liked(cx, track.id),
            Scope::DailyMix => self.daily_mix_ids(cx).contains(&track.id),
        }
    }

    /// 上层「把某首曲目交给播放器」时调用，只在真的变了时 `notify`，一并把光标移过来。
    pub fn set_now_playing(&mut self, id: Option<TrackId>, cx: &mut Context<Self>) {
        if self.queue_state.now_playing.get() != id {
            self.queue_state.now_playing.set(id);
            self.emit_queue(cx);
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
        self.queue_state.fm_active.set(false);
        let albums = self.albums();
        let queue = albums
            .iter()
            .find(|group| group.scope_key() == title)
            .or_else(|| albums.iter().find(|group| group.tracks.contains(&id)))
            .or_else(|| {
                let (plain, _) = capstan_core::split_album_scope(title);
                albums.iter().find(|group| group.title == plain)
            })
            .map(|group| group.tracks.clone());
        self.playlist.set_queue(queue, self.queue_state.seed.get());
        self.persist_queue();
        let played = self.activate(id, cx);
        if played.is_some() && self.queue_state.smart_mix.get() {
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
        self.queue_state.fm_active.set(false);
        let queue = self
            .artists()
            .iter()
            .find(|group| group.name == name)
            .map(|group| group.tracks.clone());
        self.playlist.set_queue(queue, self.queue_state.seed.get());
        self.persist_queue();
        let played = self.activate(id, cx);
        if played.is_some() && self.queue_state.smart_mix.get() {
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
        self.queue_state.fm_active.set(false);

        let whole_library = !self.browse_state.scope.borrow().is_scoped() && !self.has_query();
        let queue = if whole_library {
            None
        } else {
            let rows = self.visible_ids(0..self.visible_len());
            // 空列表不能当成「清空队列」，`None` 才表示跟着曲库走。
            if rows.is_empty() { None } else { Some(rows) }
        };
        self.playlist.set_queue(queue, self.queue_state.seed.get());
        self.persist_queue();
        let played = self.activate(id, cx);
        if played.is_some() && self.queue_state.smart_mix.get() {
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
        self.emit_queue(cx);
    }

    /// 从播放队列移除，曲目仍留在曲库。正在播的那首不提供，返回 `false`。
    pub fn remove_from_queue(&mut self, id: TrackId, cx: &mut Context<Self>) -> bool {
        if !self.playlist.queue_remove(id) {
            return false;
        }
        self.persist_queue();
        self.emit_queue(cx);
        true
    }

    /// 用插件来源的曲目列表整体替换当前播放队列，并将播放光标定位到 `active_id`。
    /// 临时插件曲目不混入本地曲库统计，队列快照单独落盘在 `plugin-queue.json`，
    /// 让队列面板、上一首、下一首、播完自动连播与重启恢复原生生效。
    pub fn replace_with_plugin_queue(
        &mut self,
        tracks: Vec<Track>,
        active_id: TrackId,
        cx: &mut Context<Self>,
    ) {
        if tracks.is_empty() {
            return;
        }
        self.queue_state.fm_active.set(false);
        self.playlist
            .set_ephemeral_queue(tracks, active_id, self.queue_state.seed.get());
        self.queue_state.now_playing.set(Some(active_id));
        self.persist_queue();
        self.emit_queue(cx);
    }

    /// 启动时从 `plugin-queue.json` 恢复插件播放队列（不触发写盘，不混入本地曲库）。
    pub fn restore_plugin_queue(
        &mut self,
        tracks: Vec<Track>,
        order: Vec<TrackId>,
        current_id: Option<TrackId>,
        cx: &mut Context<Self>,
    ) {
        let Some(first_id) = tracks.first().map(|t| t.id) else {
            return;
        };
        let start_id = current_id
            .filter(|id| tracks.iter().any(|track| track.id == *id))
            .unwrap_or(first_id);
        self.queue_state.fm_active.set(false);
        self.playlist
            .set_ephemeral_queue(tracks, start_id, self.queue_state.seed.get());
        if !order.is_empty() {
            self.playlist.apply_arranged_order(order);
            self.playlist.jump_to(start_id);
        }
        self.emit_queue(cx);
    }

    /// 把一批曲目定成队列并从第一首开始播。批量条的「播放」用它。
    pub fn activate_selection(&mut self, ids: &[TrackId], cx: &mut Context<Self>) -> Option<Track> {
        let first = *ids.first()?;
        // 先拦截无法播放的曲目，否则 `set_queue` 换掉队列后仍播不出声。
        if self.refuse_unplayable(first, cx) {
            return None;
        }
        self.queue_state.fm_active.set(false);
        self.playlist
            .set_queue(Some(ids.to_vec()), self.queue_state.seed.get());
        self.persist_queue();
        let played = self.activate(first, cx);
        if played.is_some() && self.queue_state.smart_mix.get() {
            cx.emit(LibraryEvent::SmartMixRequested);
        }
        played
    }

    /// 把今日推荐整份设为队列并从第一首开播。首页卡片的播放键用它。
    pub fn play_daily_mix(&mut self, cx: &mut Context<Self>) -> Option<Track> {
        let ids = self.daily_mix_ids(cx);
        if ids.is_empty() {
            cx.emit(LibraryEvent::Failed("没有可播放的曲目".to_owned()));
            return None;
        }
        self.activate_selection(&ids, cx)
    }

    /// 是否正处于「私人漫游」发起的队列里。
    pub fn is_personal_fm_active(&self) -> bool {
        self.queue_state.fm_active.get()
    }

    /// 启动私人漫游，队列换成整库、打开智能混排，并以 `seed_hint`（或其后的随机曲目）起手。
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
            cx.emit(LibraryEvent::Failed("没有可播放的曲目".to_owned()));
            return None;
        }

        let seed_id = if let Some(id) = seed_hint.filter(|id| playable.contains(id)) {
            id
        } else {
            // 优先最近没播放过的曲目，每次起手都不重复上一轮。
            let recent: HashSet<TrackId> = self
                .local_recent_ids(super::daily::RECENT_WINDOW)
                .into_iter()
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

        // 整库队列会彻底解除单张专辑或歌单的锁定。
        self.playlist.set_queue(None, self.queue_state.seed.get());
        self.persist_queue();
        self.queue_state.fm_active.set(true);

        // 电台到队尾继续转，不因「不循环」停播。
        if self.queue_state.repeat.get() != RepeatState::All {
            self.queue_state.repeat.set(RepeatState::All);
            self.apply_mode(false, cx);
            cx.emit(LibraryEvent::PrefsChanged);
        }
        if !self.queue_state.smart_mix.get() || self.queue_state.shuffle.get() {
            self.set_smart_mix(true, cx);
        }

        let played = self.activate(seed_id, cx);
        if played.is_some() {
            // 已开着智能混排时 `set_smart_mix` 不会重发，这里补一次让上层立即编排。
            cx.emit(LibraryEvent::SmartMixRequested);
        }
        played
    }

    /// 漫游下一首时，已在漫游里就顺队列推进，还没开始就用新种子起一轮。
    pub fn next_personal_fm(&mut self, cx: &mut Context<Self>) -> Option<Track> {
        if !self.queue_state.fm_active.get() {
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

    /// 换一首随机起手，丢弃当前种子，从全库重新抽一首未播放过的曲目。
    pub fn reroll_personal_fm(&mut self, cx: &mut Context<Self>) -> Option<Track> {
        self.start_personal_fm(None, cx)
    }

    /// 推进随机种子后取一个混合值，供漫游起手曲使用。
    fn next_rand(&mut self) -> u64 {
        let seed = self
            .queue_state
            .seed
            .get()
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.queue_state.seed.set(seed);
        let mut z = seed;
        z = (z ^ (z >> 33)).wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        z ^ (z >> 33)
    }

    /// 让播放队列的光标落在这一首上。续播时用。`set_now_playing` 只挪列表光标，
    /// 队列光标不动的话，重启后「下一曲」会从队首而不是上次那首之后接着走。
    pub fn sync_playlist_cursor(&mut self, id: TrackId, cx: &mut Context<Self>) {
        if self.playlist.jump_to(id) {
            self.emit_queue(cx);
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
        self.queue_state.switch_dir.set(1);
        // 鼠标点不是键盘导航。光标跟过来了，底色不该因此亮起来（`↑↓` 走 `move_focus` 才会亮）。
        self.browse_state.cursor_visible.set(false);
        let track = self.playlist.current()?.clone();
        self.queue_state.now_playing.set(Some(id));
        if track.is_remote() {
            self.persist_plugin_queue();
        }
        cx.emit(LibraryEvent::Play(track.clone()));
        self.emit_queue(cx);
        Some(track)
    }

    /// 引擎无法播放时弹一条说明，队列、光标、`now_playing`、播放器都不动。返回 `true` 表示已拦截。
    fn refuse_unplayable(&self, id: TrackId, cx: &mut Context<Self>) -> bool {
        // 查不到的 id 交给各自的原有逻辑处理（通常是静默失败），这里只管「引擎播不了」。
        let Some(reason) = self.playlist.by_id(id).and_then(Track::unplayable_reason) else {
            return false;
        };
        cx.emit(LibraryEvent::Failed(reason));
        true
    }

    pub fn step_next(&mut self) -> Step {
        self.queue_state.switch_dir.set(1);
        match self.playlist.next() {
            Advance::To(_) => self.resolve_current(),
            Advance::Restart => Step::Restart,
            Advance::Stop => Step::Stop,
        }
    }

    pub fn step_prev(&mut self) -> Step {
        self.queue_state.switch_dir.set(-1);
        match self.playlist.prev() {
            Advance::To(_) => self.resolve_current(),
            Advance::Restart => Step::Restart,
            Advance::Stop => Step::Stop,
        }
    }

    /// 一首曲目自然播完该去哪。单曲循环在这里生效。
    pub fn step_on_end(&mut self) -> Step {
        self.queue_state.switch_dir.set(1);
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
        self.queue_state.switch_dir.set(1);
        self.follow_playback(id, cx);
        self.queue_state.now_playing.set(Some(id));
        if track.is_remote() {
            self.persist_plugin_queue();
        }
        self.emit_queue(cx);
        Some(track)
    }

    pub fn is_shuffle(&self) -> bool {
        self.queue_state.shuffle.get()
    }

    /// 最近一次换曲的方向，`+1` 表示下一曲或点播，`-1` 表示上一曲。
    pub fn switch_dir(&self) -> i8 {
        self.queue_state.switch_dir.get()
    }

    pub fn is_smart_mix(&self) -> bool {
        self.queue_state.smart_mix.get()
    }

    pub fn is_remote_queue_active(&self) -> bool {
        self.queue_state
            .now_playing
            .get()
            .and_then(|id| self.playlist.by_id(id))
            .is_some_and(Track::is_remote)
            || self
                .playlist
                .order()
                .first()
                .and_then(|id| self.playlist.by_id(*id))
                .is_some_and(Track::is_remote)
    }

    pub fn repeat_state(&self) -> RepeatState {
        self.queue_state.repeat.get()
    }

    /// 当前随机或混排轴。随机与智能混排互斥，优先按状态位判定；插件远程队列不启用智能混排。
    fn queue_order_mode(&self) -> OrderMode {
        if self.queue_state.smart_mix.get() && !self.is_remote_queue_active() {
            OrderMode::SmartMix
        } else if self.queue_state.shuffle.get() {
            OrderMode::Shuffle
        } else {
            OrderMode::Sequential
        }
    }

    /// 当前循环轴。
    fn queue_repeat_mode(&self) -> RepeatMode {
        match self.queue_state.repeat.get() {
            RepeatState::Off => RepeatMode::Off,
            RepeatState::All => RepeatMode::All,
            RepeatState::One => RepeatMode::One,
        }
    }

    /// 写入折算后的模式；`reshuffle` 为真时推进洗牌种子，生成新的随机或混排微调序。
    pub(super) fn apply_mode(&mut self, reshuffle: bool, cx: &mut Context<Self>) {
        if reshuffle {
            let seed = self
                .queue_state
                .seed
                .get()
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.queue_state.seed.set(seed);
        }
        self.playlist
            .set_order_mode(self.queue_order_mode(), self.queue_state.seed.get());
        self.playlist.set_repeat_mode(self.queue_repeat_mode());
        self.playlist
            .set_wrap_at_end(matches!(self.queue_state.repeat.get(), RepeatState::All));
        if self.is_remote_queue_active() {
            self.persist_plugin_queue();
        }
        self.emit_queue(cx);
    }

    pub fn set_shuffle(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.queue_state.shuffle.get() == on && (!on || !self.queue_state.smart_mix.get()) {
            return;
        }
        self.queue_state.shuffle.set(on);
        if on {
            self.queue_state.smart_mix.set(false);
        }
        self.apply_mode(on, cx);
        cx.emit(LibraryEvent::PrefsChanged);
    }

    /// `R` 键。非随机直接进随机、已是随机则回到顺序，不经过列表循环与单曲循环。
    pub fn toggle_shuffle(&mut self, cx: &mut Context<Self>) {
        let on = !self.queue_state.shuffle.get();
        self.set_shuffle(on, cx);
    }

    /// 开关独立的「智能混排」模式，与随机模式互斥；开启时请求上层结合分析结果编排队列。
    pub fn set_smart_mix(&mut self, on: bool, cx: &mut Context<Self>) {
        if on && self.is_remote_queue_active() {
            return;
        }
        if self.queue_state.smart_mix.get() == on && (!on || !self.queue_state.shuffle.get()) {
            return;
        }
        self.queue_state.smart_mix.set(on);
        if on {
            self.queue_state.shuffle.set(false);
        } else {
            // 关掉智能混排就是离开漫游语境，首页不再把当前曲当成漫游曲展示。
            self.queue_state.fm_active.set(false);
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
        if self.is_remote_queue_active() {
            return;
        }
        let on = !self.queue_state.smart_mix.get();
        self.set_smart_mix(on, cx);
    }

    /// 在智能混排模式下推进种子并重新编排待播队列。
    pub fn reroll_smart_mix(&mut self, cx: &mut Context<Self>) {
        if self.is_remote_queue_active() {
            return;
        }
        if !self.queue_state.smart_mix.get() {
            self.set_smart_mix(true, cx);
            return;
        }
        let seed = self
            .queue_state
            .seed
            .get()
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.queue_state.seed.set(seed);
        cx.emit(LibraryEvent::SmartMixRequested);
    }

    /// 写入智能混排算出的新队列顺序。若队列已变化或模式已切走则静默忽略。
    pub fn apply_smart_mix_order(&mut self, order: Vec<TrackId>, cx: &mut Context<Self>) {
        if !self.queue_state.smart_mix.get() {
            return;
        }
        self.playlist.apply_arranged_order(order);
        // 混排产生的顺序需要在重启后保留。不落盘时下次启动按 `queue` 恢复，
        // 用户退出前看到的顺序会丢失。
        self.persist_order();
        self.emit_queue(cx);
    }

    /// 循环按钮。关 → 列表 → 单曲 → 关，不影响随机与智能混排轴。
    pub fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        self.queue_state
            .repeat
            .set(self.queue_state.repeat.get().next_in_cycle());
        self.apply_mode(false, cx);
        cx.emit(LibraryEvent::PrefsChanged);
    }

    /// `S` 键的五态整体循环，依次是顺序 → 随机 → 智能混排 → 列表循环 → 单曲循环。
    /// 插件临时远程队列不参与智能混排，跳过该档，顺序 → 随机 → 列表循环 → 单曲循环。
    pub fn cycle_mode(&mut self, cx: &mut Context<Self>) {
        let remote_queue = self.is_remote_queue_active();
        let mut shuffle = self.queue_state.shuffle.get();
        // 远程队列若残留了混排状态，这里一并清掉，循环过程中也不再进入。
        let mut smart_mix = self.queue_state.smart_mix.get() && !remote_queue;
        let mut repeat = self.queue_state.repeat.get();
        if repeat == RepeatState::One {
            (shuffle, smart_mix, repeat) = (false, false, RepeatState::Off);
        } else if shuffle {
            shuffle = false;
            if remote_queue {
                // 远程队列跳过智能混排，随机之后直接进入列表循环。
                repeat = RepeatState::All;
            } else {
                smart_mix = true;
            }
        } else if smart_mix {
            smart_mix = false;
            repeat = RepeatState::All;
        } else if repeat == RepeatState::All {
            repeat = RepeatState::One;
        } else {
            shuffle = true;
        }
        self.queue_state.shuffle.set(shuffle);
        self.queue_state.smart_mix.set(smart_mix);
        self.queue_state.repeat.set(repeat);
        self.apply_mode(true, cx);
        cx.emit(LibraryEvent::PrefsChanged);
        if self.queue_state.smart_mix.get() {
            cx.emit(LibraryEvent::SmartMixRequested);
        } else {
            // 已离开混排。`apply_mode` 把 `order` 恢复为原队列，快照不再对应任何顺序。
            self.forget_smart_mix_order();
        }
    }

    fn resolve_current(&self) -> Step {
        match self.playlist.current() {
            Some(track) => Step::Play(track.clone()),
            None => Step::Stop,
        }
    }
}
