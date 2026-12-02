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

impl Render for LyricPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(track) = self.track.clone() else {
            return div().into_any_element();
        };
        let width = f32::from(window.viewport_size().width);
        let narrow = width < NARROW_W;
        let pane = visible_narrow_pane(width, self.narrow_pane).unwrap_or(NarrowPane::Candidates);
        let applying = self.is_applying(cx);
        let candidates = filter_candidates(&self.candidates, &self.providers);

        let mut sources = div().flex().flex_wrap().gap(px(theme::GAP_SM));
        for provider in LyricProvider::all() {
            let selected = self.providers.contains(&provider);
            let source = button_shell(
                SharedString::from(format!("lyric-source-{provider}")),
                if selected {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Ghost
                },
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_provider(provider, cx)))
            // 选中标记是贴着左内缘的一根细竖条，和歌词当前行、侧栏选中项同一套语言。
            // 勾号在这么小的字号上更像数学符号，和整体气质对不上。
            .when(selected, |el| el.child(crate::common::mark::edge(6., 8.)))
            .child(provider.label());
            sources = sources.child(source);
        }

        // 宽度按最长的文案定死。两个输入框是 `flex_1`，按钮一宽就吃它们的份额：
        // 文案在「搜索」与「搜索中…」之间切换时，整行输入框会跟着变宽变窄。
        let search_button = button_shell("lyric-picker-search", ButtonKind::Primary)
            .justify_center()
            .min_w(px(SEARCH_BTN_W))
            .child(if matches!(self.pending, Some(PendingRequest::Search(_))) {
                "搜索中…"
            } else {
                "搜索"
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.submit_search(window, cx);
            }));
        let search_row = div()
            .flex()
            // 底部对齐，不靠猜标签行的行高。按钮与输入框同高（`BTN_H`），
            // 之前用固定的 `pt` 去对标签下沿，字号一变就整体上浮几像素。
            .items_end()
            .gap(px(theme::GAP_MD))
            .when(narrow, Styled::flex_wrap)
            .child(input_field("歌名", &self.title_input))
            .child(input_field("歌手", &self.artist_input))
            .child(div().flex_none().child(search_button));

        let mut candidate_rows = div().flex().flex_col().gap(px(theme::GAP_SM));
        for candidate in &candidates {
            let key = CandidateKey::of(candidate);
            let selected = self.selected.as_ref() == Some(&key);
            let mut meta = candidate_metadata_lines(candidate);
            if let Some(duration) = candidate.duration {
                meta.push(format_duration(duration));
            }
            meta.push(format!("匹配 {}%", candidate.score));
            let clicked_candidate = candidate.clone();
            let row = div()
                .id(SharedString::from(format!(
                    "lyric-candidate-{}-{}",
                    candidate.provider, candidate.provider_song_id
                )))
                .tab_index(TAB_STOP)
                .focus_visible(theme::focus_ring)
                .role(Role::Button)
                .aria_selected(selected)
                .aria_label(format!(
                    "{} · {} · {}",
                    candidate.provider.label(),
                    candidate.title,
                    candidate.artists.join(" / ")
                ))
                .w_full()
                .p(px(theme::GAP_MD))
                .flex()
                .flex_col()
                .gap(px(3.))
                .rounded(px(theme::radius_sm()))
                .border_1()
                .border_color(if selected {
                    theme::accent()
                } else {
                    theme::border()
                })
                .bg(if selected {
                    theme::active_row_bg()
                } else {
                    theme::elevated()
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_candidate(clicked_candidate.clone(), cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(
                            div()
                                .text_size(px(theme::FONT_TAG))
                                .text_color(theme::text_muted())
                                .child(candidate.provider.label()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme::text())
                                .font_weight(theme::WEIGHT_BUTTON)
                                .child(candidate.title.clone()),
                        ),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child(candidate.artists.join(" / ")),
                )
                .children(meta.into_iter().map(|text| {
                    div()
                        .text_size(px(theme::FONT_TAG))
                        .text_color(theme::text_faint())
                        .child(text)
                }));
            candidate_rows = candidate_rows.child(row);
        }
        if candidates.is_empty() && self.search_error.is_none() {
            // 搜索期间也要留这一行。空着的话候选区高度会掉下去，整个弹窗先缩后涨，
            // 搜完才撑开一次才符合预期。文案随状态换，占位高度不变。
            let message = if matches!(self.pending, Some(PendingRequest::Search(_))) {
                "正在搜索…"
            } else if self.candidates.is_empty() {
                "输入歌名或歌手搜索"
            } else {
                "当前来源无结果"
            };
            candidate_rows = candidate_rows.child(
                div()
                    .p(px(theme::GAP_XL))
                    .text_align(TextAlign::Center)
                    .text_color(theme::text_muted())
                    .child(message),
            );
        }
        if let Some(error) = &self.search_error {
            candidate_rows = candidate_rows.child(
                div()
                    .p(px(theme::GAP_MD))
                    .text_color(theme::like_accent())
                    .child(error.clone()),
            );
        }
        for (provider, error) in &self.errors {
            let message = error_message(error);
            let provider = *provider;
            candidate_rows = candidate_rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .text_size(px(theme::FONT_CAPTION))
                    .child(
                        div()
                            .flex_1()
                            .text_color(theme::like_accent())
                            .child(format!("{}：{message}", provider.label())),
                    )
                    .child(text_button(
                        SharedString::from(format!("lyric-retry-{provider}")),
                        "重试",
                        ButtonKind::Ghost,
                        cx.listener(move |this, _, window, cx| this.submit_search(window, cx)),
                    )),
            );
        }
        let candidate_panel = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(format!("候选 · {}", candidates.len())),
            )
            .child(scroll_pane(
                &self.candidate_scroll,
                "lyric-candidate-scroll",
                candidate_rows.into_any_element(),
            ));

        let preview_body: AnyElement = if let Some(error) = &self.preview_error {
            div()
                .m(px(theme::GAP_LG))
                .text_color(theme::like_accent())
                .child(error.clone())
                .into_any_element()
        } else if let Some(document) = &self.preview {
            match self.preview_tab {
                PreviewTab::Effect => {
                    let mut lines = div().flex().flex_col().gap(px(theme::GAP_SM));
                    for line in &document.lyrics.lines {
                        let mut words = div().flex().flex_wrap().gap(px(2.));
                        for word in &line.words {
                            words = words.child(
                                div()
                                    .px(px(2.))
                                    .rounded(px(2.))
                                    .bg(theme::active_row_bg())
                                    .flex()
                                    .flex_col()
                                    .child(word.text.clone())
                                    .child(
                                        div()
                                            .text_size(px(theme::FONT_TAG))
                                            .text_color(theme::text_faint())
                                            .child(format!(
                                                "{}–{} ms",
                                                word.start.as_millis(),
                                                word.end.as_millis()
                                            )),
                                    ),
                            );
                        }
                        lines = lines.child(
                            div()
                                .p(px(theme::GAP_SM))
                                .rounded(px(theme::radius_sm()))
                                .bg(theme::elevated())
                                .child(
                                    div()
                                        .text_size(px(theme::FONT_TAG))
                                        .text_color(theme::text_faint())
                                        .child(format_duration(line.start)),
                                )
                                .child(if line.words.is_empty() {
                                    div().child(line.text.clone())
                                } else {
                                    div().child(words)
                                })
                                .when(line.romaji.is_some(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(theme::FONT_CAPTION))
                                            .text_color(theme::text_faint())
                                            .child(line.romaji.clone().unwrap_or_default()),
                                    )
                                })
                                .when(line.translation.is_some(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(theme::FONT_CAPTION))
                                            .text_color(theme::text_muted())
                                            .child(line.translation.clone().unwrap_or_default()),
                                    )
                                }),
                        );
                    }
                    lines.into_any_element()
                }
                PreviewTab::Lrc => raw_preview(&document.lrc_preview),
                PreviewTab::Ass => raw_preview(&document.ass_preview),
            }
        } else if matches!(self.pending, Some(PendingRequest::Preview(_))) {
            empty_preview("正在读取候选歌词…")
        } else {
            empty_preview("选择候选查看预览")
        };
        let mut preview_tabs = div().flex().gap(px(theme::GAP_SM));
        for (id, label, value) in [
            ("lyric-preview-effect", "效果", PreviewTab::Effect),
            ("lyric-preview-lrc", "LRC", PreviewTab::Lrc),
            ("lyric-preview-ass", "ASS", PreviewTab::Ass),
        ] {
            let active = self.preview_tab == value;
            preview_tabs = preview_tabs.child(tab(id, label, active).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.preview_tab = value;
                    cx.notify();
                },
            )));
        }
        let preview_panel = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_SM))
            .child(preview_tabs)
            .when_some(self.preview.as_ref(), |panel, document| {
                panel.child(
                    div()
                        .flex()
                        .gap(px(theme::GAP_MD))
                        .text_size(px(theme::FONT_TAG))
                        .text_color(theme::text_faint())
                        .child(match document.source_format {
                            SourceFormat::Lrc => "LRC",
                            SourceFormat::Qrc => "QRC",
                            SourceFormat::Yrc => "YRC",
                            SourceFormat::Krc => "KRC",
                            SourceFormat::Ass => "ASS",
                        })
                        .when(document.has_word_timing, |el| el.child("逐字"))
                        .when(document.has_translation, |el| el.child("翻译"))
                        .child(romaji_coverage(document)),
                )
            })
            .child(scroll_pane(
                &self.preview_scroll,
                "lyric-preview-scroll",
                preview_body,
            ));

        let content: AnyElement = if narrow {
            let mut tabs = div().flex().gap(px(theme::GAP_SM));
            for (id, label, value) in [
                ("lyric-pane-candidates", "候选", NarrowPane::Candidates),
                ("lyric-pane-preview", "预览", NarrowPane::Preview),
            ] {
                let active = pane == value;
                tabs = tabs.child(tab(id, label, active).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.narrow_pane = value;
                        cx.notify();
                    },
                )));
            }
            div()
                .flex()
                .flex_col()
                .min_h_0()
                .flex_1()
                .gap(px(theme::GAP_SM))
                .child(tabs)
                .child(match pane {
                    NarrowPane::Candidates => candidate_panel.into_any_element(),
                    NarrowPane::Preview => preview_panel.into_any_element(),
                })
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .gap(px(theme::GAP_LG))
                .child(candidate_panel)
                .child(preview_panel)
                .into_any_element()
        };

        let save_temporary = text_button(
            "lyric-save-temporary",
            "仅临时",
            if self.save_to_disk {
                ButtonKind::Ghost
            } else {
                ButtonKind::Secondary
            },
            cx.listener(|this, _, _, cx| {
                if !this.is_applying(cx) && this.replace_path.is_none() {
                    this.save_to_disk = false;
                    cx.notify();
                }
            }),
        );
        let save_disk = text_button(
            "lyric-save-disk",
            "写入硬盘",
            if self.save_to_disk {
                ButtonKind::Secondary
            } else {
                ButtonKind::Ghost
            },
            cx.listener(|this, _, _, cx| {
                if !this.is_applying(cx) && this.replace_path.is_none() {
                    this.save_to_disk = true;
                    cx.notify();
                }
            }),
        );
        let can_apply = self.preview.is_some() && self.selected.is_some() && !applying;
        let apply = text_button(
            "lyric-picker-apply",
            if applying {
                "正在保存…"
            } else {
                "应用歌词"
            },
            ButtonKind::Primary,
            cx.listener(|this, _, _, cx| this.apply_selected(None, cx)),
        );
        let mut footer = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_MD))
            .child(
                div()
                    .flex()
                    .gap(px(theme::GAP_SM))
                    .child(save_temporary)
                    .child(save_disk),
            )
            .child(
                div()
                    .flex()
                    .gap(px(theme::GAP_SM))
                    .when(can_apply, |el| el.child(apply))
                    .child(text_button(
                        "lyric-picker-cancel",
                        "取消",
                        ButtonKind::Ghost,
                        cx.listener(|this, _, _, cx| this.close(cx)),
                    )),
            );
        if let Some(path) = &self.replace_path {
            footer = footer.child(
                div()
                    .w_full()
                    .p(px(theme::GAP_MD))
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::active_row_bg())
                    .flex()
                    .flex_col()
                    .gap(px(theme::GAP_SM))
                    .child(
                        div()
                            .text_color(theme::text())
                            .child("已有侧文件，要替换它吗？"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .child(path.display().to_string()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(theme::GAP_SM))
                            .child(text_button(
                                "lyric-confirm-replace",
                                "备份并替换",
                                ButtonKind::Primary,
                                cx.listener(|this, _, _, cx| {
                                    this.apply_selected(Some(ReplaceMode::Backup), cx);
                                }),
                            ))
                            // 旧侧文件不要了就直接覆盖。不可回退，所以不设成主按钮。
                            .child(text_button(
                                "lyric-confirm-overwrite",
                                "直接替换（不备份）",
                                ButtonKind::Secondary,
                                cx.listener(|this, _, _, cx| {
                                    this.apply_selected(Some(ReplaceMode::Overwrite), cx);
                                }),
                            ))
                            .child(text_button(
                                "lyric-cancel-replace",
                                "保留原文件",
                                ButtonKind::Ghost,
                                cx.listener(|this, _, _, cx| {
                                    this.replace_path = None;
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }
        if let Some(error) = &self.apply_error {
            footer = footer.child(
                div()
                    .w_full()
                    .text_color(theme::like_accent())
                    .child(error.clone()),
            );
        }

        div()
            .id("lyric-picker-backdrop")
            .absolute()
            .inset_0()
            .bg(theme::scrim())
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.))
            .occlude()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close(cx);
                }
            }))
            .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
            .child(
                div()
                    .id("lyric-picker-dialog")
                    .w(px(1100.))
                    .max_w_full()
                    .max_h(px(
                        (f32::from(window.viewport_size().height) - 48.0).max(280.0)
                    ))
                    .bg(theme::panel())
                    .border_1()
                    .border_color(theme::border())
                    .p(px(theme::GAP_LG))
                    .flex()
                    .flex_col()
                    .gap(px(theme::GAP_MD))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(theme::GAP_MD))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(crate::common::section::eyebrow(
                                        "Lyric Picker / 手动选择",
                                    ))
                                    .child(
                                        div().truncate().font_weight(theme::WEIGHT_TITLE).child(
                                            format!(
                                                "{} · {}",
                                                track.title,
                                                track.artist.as_deref().unwrap_or("未知艺术家")
                                            ),
                                        ),
                                    ),
                            )
                            .child(
                                crate::common::button::IconButton::new(
                                    "lyric-picker-close",
                                    Glyph::Cross,
                                )
                                .label("关闭歌词选择")
                                .enabled(!applying)
                                .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                                .hover_progress(window, cx)
                                .render(),
                            ),
                    )
                    .child(search_row)
                    .child(sources)
                    .child(content)
                    .child(footer),
            )
            .into_any_element()
    }
}

fn raw_preview(text: &str) -> AnyElement {
    div()
        .m(px(theme::GAP_MD))
        .font(Font {
            family: "monospace".into(),
            ..theme::field_font()
        })
        .text_size(px(theme::FONT_CAPTION))
        .line_height(px(theme::FONT_BODY * 1.5))
        .text_color(theme::text_muted())
        .children(
            text.lines()
                .map(|line| div().h(px(theme::FONT_BODY * 1.5)).child(line.to_owned())),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::{
        CandidateKey, InputAction, NarrowPane, PendingRequest, apply_matches,
        candidate_metadata_lines, clear_filtered_preview, close_allowed, filter_candidates,
        input_action, manual_query, preview_completion_matches, preview_matches,
        visible_narrow_pane,
    };
    use crate::platform::InputEvent;
    use capstan_core::{Track, TrackId, artist_keys_str};
    use capstan_lyrics::{LyricCandidate, LyricDocument, LyricProvider, SearchQuery, SourceFormat};

    fn track() -> Track {
        Track {
            id: TrackId(42),
            path: "D:/music/original.flac".into(),
            title: "Original".into(),
            artist: Some("甲 / 乙".into()),
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(123)),
            ..Track::fallback(std::path::Path::new("D:/music/original.flac"))
        }
    }

    fn candidate(provider: LyricProvider, id: &str, album: Option<&str>) -> LyricCandidate {
        LyricCandidate {
            provider,
            provider_song_id: id.into(),
            title: "Song".into(),
            artists: vec!["Artist".into()],
            album: album.map(str::to_owned),
            duration: Some(Duration::from_secs(123)),
            score: 88,
        }
    }

    #[test]
    fn typing_never_submits_but_enter_explicitly_does() {
        assert_eq!(input_action(&InputEvent::Change), InputAction::Edit);
        assert_eq!(
            input_action(&InputEvent::PressEnter {
                secondary: false,
                shift: false
            }),
            InputAction::Submit
        );
        assert_eq!(
            input_action(&InputEvent::PressEnter {
                secondary: true,
                shift: false
            }),
            InputAction::Edit
        );
    }

    #[test]
    fn submitted_query_keeps_opening_track_album_duration_and_splits_artists() {
        let query = manual_query(&track(), "Edited", " 丙, 丁 / 戊 ");
        assert_eq!(
            query,
            SearchQuery {
                title: "Edited".into(),
                artists: vec!["丙".into(), "丁".into(), "戊".into()],
                album: Some("Album".into()),
                duration: Some(Duration::from_secs(123)),
            }
        );
        assert_eq!(artist_keys_str(Some(" 丙, 丁 / 戊 ")), ["丙", "丁", "戊"]);
    }

    #[test]
    fn provider_filter_is_immediate_and_remembers_unfiltered_results() {
        let qq = candidate(LyricProvider::QqMusic, "qq", None);
        let netease = candidate(LyricProvider::Netease, "net", Some("Album"));
        let all = vec![qq.clone(), netease.clone()];
        assert_eq!(
            filter_candidates(&all, &[LyricProvider::Netease]),
            vec![netease.clone()]
        );
        assert_eq!(filter_candidates(&all, &[]), Vec::<LyricCandidate>::new());
        assert_eq!(filter_candidates(&all, &[LyricProvider::QqMusic]), vec![qq]);
        assert_eq!(all.len(), 2, "filtering discarded the loaded result set");
    }

    #[test]
    fn deselecting_filtered_provider_clears_pending_preview_and_ignores_late_completion() {
        let candidate = candidate(LyricProvider::QqMusic, "qq", None);
        let key = CandidateKey::of(&candidate);
        let document = Arc::new(LyricDocument {
            lyrics: capstan_core::Lyrics::default(),
            source_format: SourceFormat::Lrc,
            has_word_timing: false,
            has_translation: false,
            has_romaji: false,
            lrc_preview: String::new(),
            ass_preview: String::new(),
        });
        let mut selected = Some(key.clone());
        let mut preview_candidate = Some(candidate);
        let mut preview = Some(document);
        let mut preview_request = Some((9, key.clone()));
        let mut pending = Some(PendingRequest::Preview(9));

        assert!(clear_filtered_preview(
            &mut selected,
            &mut preview_candidate,
            &mut preview,
            &mut preview_request,
            &mut pending,
            true,
        ));
        assert_eq!(selected, None);
        assert_eq!(preview_candidate, None);
        assert_eq!(preview, None);
        assert_eq!(preview_request, None);
        assert_eq!(pending, None, "Picker must return to idle");
        assert!(!preview_completion_matches(
            true,
            pending,
            preview_request,
            9,
            &key,
        ));
    }

    #[test]
    fn narrow_layout_switches_at_840_and_album_none_has_no_metadata_row() {
        assert_eq!(
            visible_narrow_pane(839.9, NarrowPane::Candidates),
            Some(NarrowPane::Candidates)
        );
        assert_eq!(
            visible_narrow_pane(839.9, NarrowPane::Preview),
            Some(NarrowPane::Preview)
        );
        assert_eq!(visible_narrow_pane(840.0, NarrowPane::Preview), None);
        assert_eq!(
            candidate_metadata_lines(&candidate(LyricProvider::QqMusic, "1", None)),
            Vec::<String>::new()
        );
        assert_eq!(
            candidate_metadata_lines(&candidate(LyricProvider::QqMusic, "1", Some("Album"))),
            vec!["专辑 · Album".to_owned()]
        );
    }

    #[test]
    fn stale_generations_other_tracks_and_same_id_other_provider_are_rejected() {
        let key = CandidateKey {
            provider: LyricProvider::QqMusic,
            provider_song_id: "1".into(),
        };
        assert!(preview_matches(Some((9, key.clone())), 9, &key));
        assert!(!preview_matches(Some((8, key.clone())), 9, &key));
        let other = CandidateKey {
            provider: LyricProvider::Netease,
            provider_song_id: "1".into(),
        };
        assert!(!preview_matches(Some((9, key)), 9, &other));
        assert!(apply_matches(Some(TrackId(42)), TrackId(42)));
        assert!(!apply_matches(Some(TrackId(42)), TrackId(43)));
        assert!(!apply_matches(None, TrackId(42)));
        assert!(close_allowed(true, false));
        assert!(!close_allowed(true, true));
        assert!(close_allowed(false, true));
    }
}
