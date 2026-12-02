//! 手动歌词选择。所有网络与磁盘工作都由 `LyricsEntity` 持有，本组件只维护交互状态。

use std::path::PathBuf;
use std::sync::Arc;

use capstan_core::{Track, TrackId, artist_keys_str, format_duration};
use capstan_lyrics::{
    LyricCandidate, LyricDocument, LyricProvider, LyricsError, ReplaceMode, SearchQuery,
    SearchResults, SourceFormat,
};

use crate::common::button::{ButtonKind, TAB_STOP, button_shell, text_button};
use crate::common::scroll::scrollbar;
use crate::components::SettingsEntity;
use crate::entities::{LyricsEntity, LyricsEvent, error_message};
use crate::icon::Glyph;
use crate::platform::*;
use crate::settings::Settings;
use crate::theme;

mod render;

const NARROW_W: f32 = 840.0;

/// 搜索按钮的固定宽度。要放得下「搜索中…」，否则文案一变宽，旁边两个
/// `flex_1` 输入框就被挤窄，搜索过程中整行都在动。
const SEARCH_BTN_W: f32 = 96.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LyricPickerEvent {
    Opened,
    Closed,
}

impl EventEmitter<LyricPickerEvent> for LyricPicker {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CandidateKey {
    provider: LyricProvider,
    provider_song_id: String,
}

impl CandidateKey {
    fn of(candidate: &LyricCandidate) -> Self {
        Self {
            provider: candidate.provider,
            provider_song_id: candidate.provider_song_id.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingRequest {
    Search(u64),
    Preview(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NarrowPane {
    Candidates,
    Preview,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewTab {
    Effect,
    Lrc,
    Ass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputAction {
    Edit,
    Submit,
}

fn input_action(event: &InputEvent) -> InputAction {
    match event {
        InputEvent::PressEnter {
            secondary: false, ..
        } => InputAction::Submit,
        InputEvent::Change
        | InputEvent::PressEnter { .. }
        | InputEvent::Focus
        | InputEvent::Blur => InputAction::Edit,
    }
}

fn manual_query(track: &Track, title: &str, artists: &str) -> SearchQuery {
    SearchQuery {
        title: title.to_owned(),
        artists: artist_keys_str(Some(artists))
            .into_iter()
            .filter(|artist| *artist != capstan_core::UNKNOWN_ARTIST)
            .map(str::to_owned)
            .collect(),
        album: track.album.clone(),
        duration: track.duration,
    }
}

fn filter_candidates(
    candidates: &[LyricCandidate],
    providers: &[LyricProvider],
) -> Vec<LyricCandidate> {
    candidates
        .iter()
        .filter(|candidate| providers.contains(&candidate.provider))
        .cloned()
        .collect()
}

fn clear_filtered_preview(
    selected: &mut Option<CandidateKey>,
    preview_candidate: &mut Option<LyricCandidate>,
    preview: &mut Option<Arc<LyricDocument>>,
    preview_request: &mut Option<(u64, CandidateKey)>,
    pending: &mut Option<PendingRequest>,
    removed: bool,
) -> bool {
    if !removed {
        return false;
    }
    *selected = None;
    *preview_candidate = None;
    *preview = None;
    *preview_request = None;
    *pending = None;
    true
}

fn candidate_metadata_lines(candidate: &LyricCandidate) -> Vec<String> {
    candidate
        .album
        .as_deref()
        .filter(|album| !album.trim().is_empty())
        .map(|album| format!("专辑 · {album}"))
        .into_iter()
        .collect()
}

fn visible_narrow_pane(width: f32, selected: NarrowPane) -> Option<NarrowPane> {
    (width < NARROW_W).then_some(selected)
}

fn preview_matches(
    request: Option<(u64, CandidateKey)>,
    generation: u64,
    candidate: &CandidateKey,
) -> bool {
    request.is_some_and(|(expected, key)| expected == generation && key == *candidate)
}

fn preview_completion_matches(
    open: bool,
    pending: Option<PendingRequest>,
    request: Option<(u64, CandidateKey)>,
    generation: u64,
    candidate: &CandidateKey,
) -> bool {
    open && pending == Some(PendingRequest::Preview(generation))
        && preview_matches(request, generation, candidate)
}

fn close_allowed(open: bool, applying: bool) -> bool {
    !open || !applying
}

fn apply_matches(pending_track: Option<TrackId>, event_track: TrackId) -> bool {
    pending_track == Some(event_track)
}

pub struct LyricPicker {
    lyrics_entity: Entity<LyricsEntity>,
    title_input: Entity<InputState>,
    artist_input: Entity<InputState>,
    track: Option<Track>,
    providers: Vec<LyricProvider>,
    candidates: Vec<LyricCandidate>,
    errors: Vec<(LyricProvider, LyricsError)>,
    selected: Option<CandidateKey>,
    preview_candidate: Option<LyricCandidate>,
    preview: Option<Arc<LyricDocument>>,
    preview_request: Option<(u64, CandidateKey)>,
    pending: Option<PendingRequest>,
    search_error: Option<String>,
    preview_error: Option<String>,
    apply_error: Option<String>,
    replace_path: Option<PathBuf>,
    applying_track: Option<TrackId>,
    save_to_disk: bool,
    narrow_pane: NarrowPane,
    preview_tab: PreviewTab,
    candidate_scroll: ScrollHandle,
    preview_scroll: ScrollHandle,
    _input_subs: Vec<Subscription>,
    _lyrics_sub: Subscription,
}

impl LyricPicker {
    pub fn new(
        lyrics_entity: Entity<LyricsEntity>,
        _settings: Entity<SettingsEntity>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title_input = cx.new(|cx| InputState::new(window, cx).placeholder("歌名"));
        let artist_input = cx.new(|cx| InputState::new(window, cx).placeholder("歌手"));
        let title_sub = cx.subscribe_in(&title_input, window, on_input_event);
        let artist_sub = cx.subscribe_in(&artist_input, window, on_input_event);
        let lyrics_sub = cx.subscribe(&lyrics_entity, on_lyrics_event);
        Self {
            lyrics_entity,
            title_input,
            artist_input,
            track: None,
            providers: Vec::new(),
            candidates: Vec::new(),
            errors: Vec::new(),
            selected: None,
            preview_candidate: None,
            preview: None,
            preview_request: None,
            pending: None,
            search_error: None,
            preview_error: None,
            apply_error: None,
            replace_path: None,
            applying_track: None,
            save_to_disk: false,
            narrow_pane: NarrowPane::Candidates,
            preview_tab: PreviewTab::Effect,
            candidate_scroll: ScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
            _input_subs: vec![title_sub, artist_sub],
            _lyrics_sub: lyrics_sub,
        }
    }

    pub fn is_open(&self) -> bool {
        self.track.is_some()
    }

    pub fn is_applying(&self, cx: &App) -> bool {
        self.applying_track.is_some() || self.lyrics_entity.read(cx).is_applying()
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn open(
        &mut self,
        track: Track,
        settings: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_applying(cx) {
            return;
        }
        let was_open = self.is_open();
        self.lyrics_entity
            .update(cx, |entity, _| entity.cancel_manual());
        self.track = Some(track.clone());
        self.providers = if settings.lyrics_providers.is_empty() {
            LyricProvider::all().to_vec()
        } else {
            settings.lyrics_providers
        };
        self.save_to_disk = settings.lyrics_save_to_disk;
        self.title_input.update(cx, |input, cx| {
            input.set_value(track.title.as_str(), window, cx);
        });
        self.artist_input.update(cx, |input, cx| {
            input.set_value(track.artist.as_deref().unwrap_or_default(), window, cx);
        });
        self.reset_results();
        self.narrow_pane = NarrowPane::Candidates;
        self.preview_tab = PreviewTab::Effect;
        self.candidate_scroll = ScrollHandle::new();
        self.preview_scroll = ScrollHandle::new();
        self.title_input.read(cx).focus_handle(cx).focus(window, cx);
        if !was_open {
            cx.emit(LyricPickerEvent::Opened);
        }
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        if !close_allowed(self.is_open(), self.is_applying(cx)) {
            return;
        }
        if self.track.take().is_some() {
            self.lyrics_entity
                .update(cx, |entity, _| entity.cancel_manual());
            self.reset_results();
            cx.emit(LyricPickerEvent::Closed);
            cx.notify();
        }
    }

    fn reset_results(&mut self) {
        self.candidates.clear();
        self.errors.clear();
        self.selected = None;
        self.preview_candidate = None;
        self.preview = None;
        self.preview_request = None;
        self.pending = None;
        self.search_error = None;
        self.preview_error = None;
        self.apply_error = None;
        self.replace_path = None;
        self.applying_track = None;
    }

    fn submit_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_applying(cx) || self.replace_path.is_some() {
            return;
        }
        let Some(track) = self.track.clone() else {
            return;
        };
        if self.providers.is_empty() {
            self.search_error = Some("请至少选择一个歌词来源".to_owned());
            cx.notify();
            return;
        }
        let title = self.title_input.read(cx).value().to_string();
        let artists = self.artist_input.read(cx).value().to_string();
        let query = manual_query(&track, &title, &artists);
        // 这里刻意不清空 `candidates` 与 `errors`：弹窗高度是按候选列表撑开的，
        // 搜索一开始就清空会让窗口先缩回去、结果回来再涨起来，整个过程高度抖两次。
        // 旧列表继续占位，等 `on_search_finished` 用新结果整体替换，只变一次。
        self.selected = None;
        self.preview = None;
        self.preview_candidate = None;
        self.preview_request = None;
        self.replace_path = None;
        self.apply_error = None;
        self.search_error = None;
        self.preview_error = None;
        self.candidate_scroll = ScrollHandle::new();
        self.preview_scroll = ScrollHandle::new();
        let generation = self.lyrics_entity.update(cx, |entity, cx| {
            entity.search(query, self.providers.clone(), cx)
        });
        self.pending = Some(PendingRequest::Search(generation));
        // 点击按钮后不再让输入框吞掉后续快捷键。
        window.blur(cx);
        cx.notify();
    }

    fn toggle_provider(&mut self, provider: LyricProvider, cx: &mut Context<Self>) {
        if self.is_applying(cx) || self.replace_path.is_some() {
            return;
        }
        if self.providers.contains(&provider) {
            self.providers.retain(|item| *item != provider);
        } else {
            self.providers.push(provider);
        }
        let removed = self
            .selected
            .as_ref()
            .is_some_and(|key| !self.providers.contains(&key.provider));
        if clear_filtered_preview(
            &mut self.selected,
            &mut self.preview_candidate,
            &mut self.preview,
            &mut self.preview_request,
            &mut self.pending,
            removed,
        ) {
            self.lyrics_entity
                .update(cx, |entity, _| entity.cancel_manual());
        }
        cx.notify();
    }

    fn select_candidate(&mut self, candidate: LyricCandidate, cx: &mut Context<Self>) {
        if self.is_applying(cx) || self.replace_path.is_some() {
            return;
        }
        let key = CandidateKey::of(&candidate);
        self.selected = Some(key.clone());
        self.preview = None;
        self.preview_candidate = Some(candidate.clone());
        self.preview_error = None;
        self.apply_error = None;
        self.replace_path = None;
        self.narrow_pane = NarrowPane::Preview;
        self.preview_scroll = ScrollHandle::new();
        let providers = self.providers.clone();
        let generation = self
            .lyrics_entity
            .update(cx, |entity, cx| entity.preview(candidate, providers, cx));
        self.preview_request = Some((generation, key));
        self.pending = Some(PendingRequest::Preview(generation));
        cx.notify();
    }

    fn apply_selected(&mut self, replace: Option<ReplaceMode>, cx: &mut Context<Self>) {
        if self.is_applying(cx) {
            return;
        }
        let (Some(track), Some(document), Some(candidate)) = (
            self.track.clone(),
            self.preview.clone(),
            self.preview_candidate.clone(),
        ) else {
            return;
        };
        // 还没问过用户旧侧文件怎么办，就不能偷偷写盘。
        if replace.is_none() && self.replace_path.is_some() {
            return;
        }
        self.apply_error = None;
        self.applying_track = Some(track.id);
        self.lyrics_entity.update(cx, |entity, cx| {
            entity.apply(
                document,
                track,
                candidate.provider,
                self.save_to_disk,
                replace,
                cx,
            );
        });
        cx.notify();
    }

    fn on_search_finished(
        &mut self,
        generation: u64,
        result: Result<SearchResults, LyricsError>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_open() || self.pending != Some(PendingRequest::Search(generation)) {
            return;
        }
        self.pending = None;
        match result {
            Ok(results) => {
                self.candidates = results.candidates;
                self.errors = results.errors;
                self.search_error = None;
            }
            Err(error) => {
                self.candidates.clear();
                self.errors.clear();
                self.search_error = Some(error_message(&error).to_owned());
                log::debug!("手动歌词搜索失败：{error}");
            }
        }
        cx.notify();
    }

    fn on_preview_finished(
        &mut self,
        generation: u64,
        result: Result<Arc<LyricDocument>, LyricsError>,
        cx: &mut Context<Self>,
    ) {
        let Some(candidate) = self.preview_candidate.as_ref() else {
            return;
        };
        if !preview_completion_matches(
            self.is_open(),
            self.pending,
            self.preview_request.clone(),
            generation,
            &CandidateKey::of(candidate),
        ) {
            return;
        }
        self.pending = None;
        self.preview_request = None;
        match result {
            Ok(document) => {
                self.preview = Some(document);
                self.preview_error = None;
                self.preview_tab = PreviewTab::Effect;
            }
            Err(error) => {
                self.preview = None;
                self.preview_error = Some(error_message(&error).to_owned());
                log::debug!("手动歌词预览失败：{error}");
            }
        }
        cx.notify();
    }
}

fn on_input_event(
    this: &mut LyricPicker,
    _source: &Entity<InputState>,
    event: &InputEvent,
    window: &mut Window,
    cx: &mut Context<LyricPicker>,
) {
    match input_action(event) {
        InputAction::Submit => this.submit_search(window, cx),
        InputAction::Edit => cx.notify(),
    }
}

fn on_lyrics_event(
    this: &mut LyricPicker,
    _source: Entity<LyricsEntity>,
    event: &LyricsEvent,
    cx: &mut Context<LyricPicker>,
) {
    let Some(track) = this.track.as_ref() else {
        return;
    };
    match event {
        LyricsEvent::SearchFinished { generation, result } => {
            this.on_search_finished(*generation, result.clone(), cx);
        }
        LyricsEvent::PreviewFinished { generation, result } => {
            this.on_preview_finished(*generation, result.clone(), cx);
        }
        LyricsEvent::ConfirmReplace { track_id, path }
            if *track_id == track.id && apply_matches(this.applying_track, *track_id) =>
        {
            // 预检仅确认需要替换，尚未写盘；用户取消后应允许关闭窗口。
            this.applying_track = None;
            this.replace_path = Some(path.clone());
            cx.notify();
        }
        LyricsEvent::ApplyFinished { track_id, result }
            if apply_matches(this.applying_track, *track_id) =>
        {
            this.applying_track = None;
            match result {
                Ok(_) => this.close(cx),
                Err(error) => {
                    this.apply_error = Some(error_message(error).to_owned());
                    log::error!("手动歌词应用失败：{error}");
                    cx.notify();
                }
            }
        }
        LyricsEvent::Changed
        | LyricsEvent::ConfirmReplace { .. }
        | LyricsEvent::ApplyFinished { .. } => {}
    }
}

fn input_field(label: &str, input: &Entity<InputState>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(label.to_owned()),
        )
        .child(
            div()
                // 和右侧「搜索」按钮同高。按钮的规格由 `BTN_H` 定死，输入框矮一档的话
                // 两者顶端对齐后底下会差 2px，看着像没对齐。
                .h(px(crate::common::button::BTN_H))
                .px(px(theme::GAP_SM))
                .flex()
                .items_center()
                .border_1()
                .border_color(theme::border())
                .rounded(px(theme::radius_sm()))
                .child(Input::new(input).appearance(false).cleanable(false)),
        )
}

fn tab(id: &'static str, label: &str, active: bool) -> Stateful<Div> {
    // 直接用来源标签那套按钮壳：同一种选中态（Secondary + 左侧竖条），
    // 底色、描边、圆角、高度都从一处来。之前自己画背景，三套风格里总有一两处对不上。
    button_shell(
        id,
        if active {
            ButtonKind::Secondary
        } else {
            ButtonKind::Ghost
        },
    )
    .aria_selected(active)
    .aria_label(label)
    .when(active, |el| el.child(crate::common::mark::edge(6., 8.)))
    .child(label.to_owned())
}

/// 预览区的空态。撑满滚动视口并居中，否则提示贴在左上角，右侧一大片空白
/// 看起来更像布局没做完，而不是「还没选东西」。
fn empty_preview(message: &'static str) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme::text_muted())
        .child(message)
        .into_any_element()
}

fn scroll_pane(handle: &ScrollHandle, id: &'static str, child: AnyElement) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(handle)
        .child(child)
        .child(scrollbar(handle, id))
}

fn romaji_coverage(document: &LyricDocument) -> String {
    let total = document.lyrics.lines.len();
    let count = document
        .lyrics
        .lines
        .iter()
        .filter(|line| {
            line.romaji
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
        })
        .count();
    format!("罗马音 {count}/{total} 行")
}

#[cfg(test)]
mod tests;
