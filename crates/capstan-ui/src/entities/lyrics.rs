use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::components::SettingsEntity;
use crate::entities::{PlaybackEntity, PlaybackEvent};
use crate::platform::*;
use crate::settings::Settings;
use capstan_core::lyrics::load_for_audio_with_path;
use capstan_core::{Track, TrackId, artist_keys_str, sidecar_path};
use capstan_lyrics::{
    DocumentMetadata, LyricCandidate, LyricDocument, LyricProvider, LyricsError, LyricsService,
    ReplaceMode, RequestControl, SearchQuery, SearchResults, SourceFormat, auto_candidates,
    auto_eligible, write_sidecar, write_sidecar_with,
};

const AUTO_BUDGET: Duration = Duration::from_secs(20);
const MANUAL_BUDGET: Duration = Duration::from_secs(30);
const TEMP_CACHE_CAP: usize = 64;

/// 当前曲目的歌词状态。失败保留在此内联展示，不弹全局 toast。
#[derive(Clone, Debug)]
pub enum LyricsState {
    Idle,
    Loading,
    Ready(Arc<ResolvedLyrics>),
    Missing,
    Failed(LyricsError),
}

#[derive(Clone, Debug)]
pub struct ResolvedLyrics {
    pub track_id: TrackId,
    pub document: Arc<LyricDocument>,
    pub origin: LyricOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LyricOrigin {
    Sidecar {
        path: PathBuf,
    },
    Temporary {
        provider: LyricProvider,
    },
    Downloaded {
        provider: LyricProvider,
        path: PathBuf,
    },
}

impl std::fmt::Display for LyricOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sidecar { .. } => f.write_str("本地"),
            Self::Temporary { provider } => write!(f, "临时 · {provider}"),
            Self::Downloaded { provider, .. } => write!(f, "{provider}"),
        }
    }
}

#[derive(Clone, Debug)]
pub enum LyricsEvent {
    Changed,
    SearchFinished {
        generation: u64,
        result: Result<SearchResults, LyricsError>,
    },
    PreviewFinished {
        generation: u64,
        result: Result<Arc<LyricDocument>, LyricsError>,
    },
    ConfirmReplace {
        track_id: TrackId,
        path: PathBuf,
    },
    ApplyFinished {
        track_id: TrackId,
        result: Result<LyricOrigin, LyricsError>,
    },
}

impl EventEmitter<LyricsEvent> for LyricsEntity {}

#[derive(Clone, Debug)]
struct CacheEntry {
    document: Arc<LyricDocument>,
    provider: LyricProvider,
}

/// 进程内临时歌词。最近使用移到尾部，超过 64 首时淘汰最久未用的一首。
#[derive(Default)]
struct TemporaryCache {
    order: VecDeque<TrackId>,
    entries: HashMap<TrackId, CacheEntry>,
}

impl TemporaryCache {
    fn get(&mut self, id: TrackId) -> Option<&CacheEntry> {
        let position = self.order.iter().position(|item| *item == id)?;
        self.order.remove(position);
        self.order.push_back(id);
        self.entries.get(&id)
    }

    fn insert(&mut self, id: TrackId, provider: LyricProvider, document: Arc<LyricDocument>) {
        if self.entries.contains_key(&id) {
            self.order.retain(|item| *item != id);
        }
        self.order.push_back(id);
        self.entries.insert(id, CacheEntry { document, provider });
        while self.order.len() > TEMP_CACHE_CAP {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    #[cfg(test)]
    fn contains(&self, id: TrackId) -> bool {
        self.entries.contains_key(&id)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AutoConfig {
    enabled: bool,
    providers: Vec<LyricProvider>,
    save_to_disk: bool,
}

impl AutoConfig {
    fn from_settings(settings: &Settings) -> Self {
        Self {
            enabled: settings.lyrics_auto_fetch && !settings.lyrics_providers.is_empty(),
            providers: settings.lyrics_providers.clone(),
            save_to_disk: settings.lyrics_save_to_disk,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AutoConfigTransition {
    Unchanged,
    Changed,
    LoadingCancelled,
}

fn auto_config_transition(
    current: &AutoConfig,
    next: &AutoConfig,
    network_was_active: bool,
    state: &LyricsState,
) -> AutoConfigTransition {
    if current == next {
        AutoConfigTransition::Unchanged
    } else if network_was_active && matches!(state, LyricsState::Loading) {
        AutoConfigTransition::LoadingCancelled
    } else {
        AutoConfigTransition::Changed
    }
}

fn starts_auto_work(event: &PlaybackEvent) -> bool {
    matches!(event, PlaybackEvent::TrackChanged | PlaybackEvent::Restored)
}

fn accepts_current(
    track_id: TrackId,
    generation: u64,
    current_track_id: Option<TrackId>,
    current_generation: u64,
    cancelled: bool,
) -> bool {
    !cancelled && current_track_id == Some(track_id) && current_generation == generation
}

fn budget_result<T>(
    started: Instant,
    budget: Duration,
    result: Result<T, LyricsError>,
) -> Result<T, LyricsError> {
    if started.elapsed() > budget {
        Err(LyricsError::Timeout)
    } else {
        result
    }
}

fn auto_search_error(results: &SearchResults, providers: &[LyricProvider]) -> LyricsError {
    providers
        .iter()
        .find_map(|provider| {
            results
                .errors
                .iter()
                .find(|(item, _)| item == provider)
                .map(|(_, error)| error.clone())
        })
        .unwrap_or(LyricsError::NotFound)
}

#[derive(Debug, PartialEq, Eq)]
enum LocalOutcome {
    Missing,
    Corrupt,
    Ready,
}

fn classify_local(exists: bool, valid: bool) -> LocalOutcome {
    match (exists, valid) {
        (false, _) => LocalOutcome::Missing,
        (true, true) => LocalOutcome::Ready,
        (true, false) => LocalOutcome::Corrupt,
    }
}

fn track_query(track: &Track) -> SearchQuery {
    SearchQuery {
        title: track.title.clone(),
        artists: artist_keys_str(track.artist.as_deref())
            .into_iter()
            .filter(|artist| *artist != capstan_core::UNKNOWN_ARTIST)
            .map(str::to_owned)
            .collect(),
        album: track.album.clone(),
        duration: track.duration,
    }
}

fn validated_search_query(mut query: SearchQuery) -> Result<SearchQuery, LyricsError> {
    let title = query.title.trim().to_owned();
    if title.is_empty() {
        Err(LyricsError::NotFound)
    } else {
        query.title = title;
        Ok(query)
    }
}

/// 还没确认怎么处理旧侧文件时，返回会被顶掉的那一个，交给界面去问。
fn replacement_path(track: &Track, replace: Option<ReplaceMode>) -> Option<PathBuf> {
    replace
        .is_none()
        .then(|| sidecar_path(&track.path))
        .flatten()
}

fn should_invalidate_auto_for_apply(
    current_track_id: Option<TrackId>,
    applied_track_id: TrackId,
) -> bool {
    current_track_id == Some(applied_track_id)
}

#[derive(Debug, PartialEq, Eq)]
enum ManualWriteOutcome {
    ConfirmReplace(PathBuf),
    Written(PathBuf),
}

fn manual_write_under_lock(
    track: &Track,
    document: &LyricDocument,
    replace: Option<ReplaceMode>,
    write_lock: &Mutex<()>,
) -> Result<ManualWriteOutcome, LyricsError> {
    let _write = write_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(path) = replacement_path(track, replace) {
        return Ok(ManualWriteOutcome::ConfirmReplace(path));
    }
    write_sidecar_with(&track.path, document, replace.unwrap_or_default())
        .map(ManualWriteOutcome::Written)
}

fn invalid_local() -> LyricsError {
    LyricsError::InvalidPayload("本地歌词侧文件无法解析或为空".to_owned())
}

/// 本地侧文件构建文档。不做罗马音回退，侧文件带 `roma` 行才显示罗马音。
/// 回退只覆盖纯假名的少数行，界面会因此亮起「罗马音」开关，而正文大部分为空。
fn local_document(
    track: &Track,
    lyrics: &capstan_core::lyrics::Lyrics,
    path: &Path,
) -> Arc<LyricDocument> {
    Arc::new(capstan_lyrics::document::build(
        lyrics,
        match path.extension().and_then(|ext| ext.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("ass") || ext.eq_ignore_ascii_case("ssa") => {
                SourceFormat::Ass
            }
            _ => SourceFormat::Lrc,
        },
        "本地",
        &DocumentMetadata {
            title: Some(track.title.clone()),
            artist: track.artist.clone(),
            album: track.album.clone(),
        },
    ))
}

/// 返回 `Ok(None)` 表示本地缺失；存在但坏文件返回错误并禁止自动覆盖。
fn load_local(track: &Track) -> Result<Option<(Arc<LyricDocument>, PathBuf)>, LyricsError> {
    load_local_with(track, |track| load_for_audio_with_path(&track.path))
}

fn load_local_with(
    track: &Track,
    load: impl FnOnce(&Track) -> Option<capstan_core::lyrics::LoadedSidecar>,
) -> Result<Option<(Arc<LyricDocument>, PathBuf)>, LyricsError> {
    let sidecar = load(track);
    match classify_local(sidecar_path(&track.path).is_some(), sidecar.is_some()) {
        LocalOutcome::Missing => Ok(None),
        LocalOutcome::Corrupt => Err(invalid_local()),
        LocalOutcome::Ready => {
            let sidecar = sidecar.ok_or_else(invalid_local)?;
            Ok(Some((
                local_document(track, &sidecar.lyrics, &sidecar.path),
                sidecar.path,
            )))
        }
    }
}

fn check_auto_stage(cancel: &AtomicBool, started: Instant) -> Result<(), LyricsError> {
    if cancel.load(Ordering::Acquire) {
        return Err(LyricsError::Timeout);
    }
    budget_result(started, AUTO_BUDGET, Ok(()))
}

fn run_auto_network(
    track: &Track,
    config: &AutoConfig,
    service: Option<&Arc<LyricsService>>,
    service_error: Option<&str>,
    cancel: &Arc<AtomicBool>,
    write_started: &AtomicBool,
    started: Instant,
    write_lock: &Mutex<()>,
) -> Result<Option<ResolvedLyrics>, LyricsError> {
    check_auto_stage(cancel, started)?;
    let control = RequestControl::from_flag(Arc::clone(cancel), Some(started + AUTO_BUDGET));
    let service = service.ok_or_else(|| {
        LyricsError::InvalidPayload(service_error.unwrap_or("歌词服务不可用").to_owned())
    })?;
    let query = track_query(track);
    check_auto_stage(cancel, started)?;
    let results = service.search_with_control(&query, &config.providers, &control);
    check_auto_stage(cancel, started)?;
    let candidates = auto_candidates(&query, &results.candidates);
    if candidates.is_empty() {
        return Err(auto_search_error(&results, &config.providers));
    }
    for candidate in candidates.into_iter().take(3) {
        check_auto_stage(cancel, started)?;
        let Ok(document) =
            service.fetch_with_romaji_fallback(candidate, &query, &config.providers, &control)
        else {
            continue;
        };
        if document.lyrics.is_empty() || !auto_eligible(&query, candidate) {
            continue;
        }
        check_auto_stage(cancel, started)?;
        let document = Arc::new(document);
        if !config.save_to_disk {
            return Ok(Some(ResolvedLyrics {
                track_id: track.id,
                document,
                origin: LyricOrigin::Temporary {
                    provider: candidate.provider,
                },
            }));
        }
        // 搜索期间用户或另一实体可能已经写入侧文件：优先采用它，不覆盖。
        if let Some((document, path)) = load_local(track)? {
            return Ok(Some(ResolvedLyrics {
                track_id: track.id,
                document,
                origin: LyricOrigin::Sidecar { path },
            }));
        }
        let _write = write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        check_auto_stage(cancel, started)?;
        // 锁内再检查一次，避免两个写任务在排队期间互相覆盖。
        if let Some((document, path)) = load_local(track)? {
            return Ok(Some(ResolvedLyrics {
                track_id: track.id,
                document,
                origin: LyricOrigin::Sidecar { path },
            }));
        }
        write_started.store(true, Ordering::Release);
        let path = write_sidecar(&track.path, &document)?;
        return Ok(Some(ResolvedLyrics {
            track_id: track.id,
            document,
            origin: LyricOrigin::Downloaded {
                provider: candidate.provider,
                path,
            },
        }));
    }
    check_auto_stage(cancel, started)?;
    Err(LyricsError::NotFound)
}

/// 歌词任务唯一所有者。网络、本地解析和磁盘写入都不在 UI/音频线程执行。
pub struct LyricsEntity {
    service: Option<Arc<LyricsService>>,
    service_error: Option<String>,
    write_lock: Arc<Mutex<()>>,
    cache: TemporaryCache,
    state: LyricsState,
    current_track_id: Option<TrackId>,
    current_track: Option<Track>,
    generation: u64,
    manual_generation: u64,
    auto_cancel: Option<Arc<AtomicBool>>,
    local_task: Option<Task<()>>,
    manual_cancel: Option<Arc<AtomicBool>>,
    auto_task: Option<Task<()>>,
    auto_budget: Option<Task<()>>,
    auto_network_active: bool,
    auto_timed_out: bool,
    manual_task: Option<Task<()>>,
    manual_budget: Option<Task<()>>,
    apply_task: Option<Task<()>>,
    applying: bool,
    auto_config: AutoConfig,
    auto_config_revision: u64,
    _playback_sub: Subscription,
    _settings_sub: Subscription,
}

impl LyricsEntity {
    #[allow(clippy::needless_pass_by_value)]
    pub fn new(
        playback: Entity<PlaybackEntity>,
        settings: Entity<SettingsEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (service, service_error) = match LyricsService::new() {
            Ok(service) => (Some(Arc::new(service)), None),
            Err(error) => {
                log::error!("歌词服务初始化失败：{error}");
                (None, Some(error.to_string()))
            }
        };
        let auto_config = AutoConfig::from_settings(&settings.read(cx).settings());
        let playback_for_sub = playback.clone();
        let playback_sub = cx.subscribe(&playback, move |this, _, event: &PlaybackEvent, cx| {
            if starts_auto_work(event) {
                let track = playback_current_track(&playback_for_sub, cx);
                if let Some(track) = track {
                    this.begin_track(track, cx);
                }
            }
        });
        let settings_sub = cx.observe(&settings, |this, settings, cx| {
            let next = AutoConfig::from_settings(&settings.read(cx).settings());
            let transition = auto_config_transition(
                &this.auto_config,
                &next,
                this.auto_network_active,
                &this.state,
            );
            if transition != AutoConfigTransition::Unchanged {
                this.auto_config = next;
                this.auto_config_revision = this.auto_config_revision.wrapping_add(1);
                // 偏好变化取消旧网络任务；本地读取继续，但 revision 阻止它启动陈旧网络任务。
                // 开启自动获取也不偷跑当前曲；正在加载的网络任务必须落到终态。
                this.cancel_auto_network();
                if transition == AutoConfigTransition::LoadingCancelled {
                    this.state = LyricsState::Missing;
                    cx.emit(LyricsEvent::Changed);
                }
                cx.notify();
            }
        });
        Self {
            service,
            service_error,
            write_lock: Arc::new(Mutex::new(())),
            cache: TemporaryCache::default(),
            state: LyricsState::Idle,
            current_track_id: None,
            current_track: None,
            generation: 0,
            manual_generation: 0,
            auto_cancel: None,
            local_task: None,
            manual_cancel: None,
            auto_task: None,
            auto_budget: None,
            auto_network_active: false,
            auto_timed_out: false,
            manual_task: None,
            manual_budget: None,
            apply_task: None,
            applying: false,
            auto_config,
            auto_config_revision: 0,
            _playback_sub: playback_sub,
            _settings_sub: settings_sub,
        }
    }

    pub fn state(&self) -> &LyricsState {
        &self.state
    }

    pub const fn current_track_id(&self) -> Option<TrackId> {
        self.current_track_id
    }

    /// Picker 用它在持久写入期间阻止关闭/返回。
    pub const fn is_applying(&self) -> bool {
        self.applying
    }

    pub fn origin_label(origin: &LyricOrigin) -> String {
        origin.to_string()
    }

    pub fn retry(&mut self, cx: &mut Context<Self>) {
        if let Some(track) = self.current_track.clone() {
            self.begin_track(track, cx);
        }
    }

    fn invalidate_auto(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(cancel) = &self.auto_cancel {
            cancel.store(true, Ordering::Release);
        }
        self.auto_cancel = None;
        self.local_task = None;
        self.auto_task = None;
        self.auto_budget = None;
    }

    fn cancel_auto_network(&mut self) {
        if let Some(cancel) = &self.auto_cancel {
            cancel.store(true, Ordering::Release);
        }
        self.auto_cancel = None;
        self.auto_task = None;
        self.auto_budget = None;
        self.auto_network_active = false;
    }

    fn begin_track(&mut self, track: Track, cx: &mut Context<Self>) {
        self.invalidate_auto();
        self.cancel_manual_internal();
        self.current_track_id = Some(track.id);
        self.current_track = Some(track.clone());
        let generation = self.generation;
        let config_revision = self.auto_config_revision;
        let track_id = track.id;
        if let Some(entry) = self.cache.get(track.id) {
            self.state = LyricsState::Ready(Arc::new(ResolvedLyrics {
                track_id: track.id,
                document: Arc::clone(&entry.document),
                origin: LyricOrigin::Temporary {
                    provider: entry.provider,
                },
            }));
            cx.emit(LyricsEvent::Changed);
            cx.notify();
            return;
        }
        self.state = LyricsState::Loading;
        cx.emit(LyricsEvent::Changed);
        cx.notify();
        let started = Instant::now();
        let cancel = Arc::new(AtomicBool::new(false));
        self.auto_cancel = Some(Arc::clone(&cancel));
        self.auto_timed_out = false;
        self.auto_network_active = false;
        let write_started = Arc::new(AtomicBool::new(false));
        let budget_cancel = Arc::clone(&cancel);
        let budget_write_started = Arc::clone(&write_started);
        let timer_executor = cx.background_executor().clone();
        self.auto_budget = Some(cx.spawn(async move |this, cx| {
            timer_executor.timer(AUTO_BUDGET).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation
                    || this.current_track_id != Some(track_id)
                    || budget_cancel.load(Ordering::Acquire)
                    // 持久写一旦开始就必须完成并报告；超时不能掩盖可能已经提交的结果。
                    || budget_write_started.load(Ordering::Acquire)
                {
                    return;
                }
                budget_cancel.store(true, Ordering::Release);
                this.auto_timed_out = true;
                this.auto_network_active = false;
                this.state = LyricsState::Failed(LyricsError::Timeout);
                cx.emit(LyricsEvent::Changed);
                cx.notify();
            });
        }));
        let executor = cx.background_executor().clone();
        let local_track = track.clone();
        let local_write_started = Arc::clone(&write_started);
        self.local_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { load_local(&local_track) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.local_task = None;
                if this.generation != generation
                    || this.current_track_id != Some(track_id)
                    || this.auto_timed_out
                {
                    return;
                }
                match result {
                    Ok(Some((document, path))) => {
                        this.auto_budget = None;
                        this.state = LyricsState::Ready(Arc::new(ResolvedLyrics {
                            track_id,
                            document,
                            origin: LyricOrigin::Sidecar { path },
                        }));
                        cx.emit(LyricsEvent::Changed);
                        cx.notify();
                    }
                    Ok(None)
                        if this.auto_config.enabled
                            && this.auto_config_revision == config_revision =>
                    {
                        this.start_auto_network(
                            track,
                            generation,
                            started,
                            local_write_started,
                            cx,
                        );
                    }
                    Ok(None) => {
                        this.auto_budget = None;
                        this.state = LyricsState::Missing;
                        cx.emit(LyricsEvent::Changed);
                        cx.notify();
                    }
                    Err(error) => this.finish_auto(Err(error), generation, track_id, cx),
                }
            });
        }));
    }

    fn start_auto_network(
        &mut self,
        track: Track,
        generation: u64,
        started: Instant,
        write_started: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        let track_id = track.id;
        let config = self.auto_config.clone();
        let executor = cx.background_executor().clone();
        let service = self.service.clone();
        let service_error = self.service_error.clone();
        let write_lock = Arc::clone(&self.write_lock);
        let cancel = Arc::new(AtomicBool::new(false));
        self.auto_cancel = Some(Arc::clone(&cancel));
        self.auto_network_active = true;
        let worker_cancel = Arc::clone(&cancel);
        let result_cancel = Arc::clone(&cancel);
        self.auto_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    run_auto_network(
                        &track,
                        &config,
                        service.as_ref(),
                        service_error.as_deref(),
                        &worker_cancel,
                        &write_started,
                        started,
                        &write_lock,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_auto(result, generation, track_id, cx);
                if result_cancel.load(Ordering::Acquire) {
                    this.auto_cancel = None;
                }
            });
        }));
    }

    fn finish_auto(
        &mut self,
        result: Result<Option<ResolvedLyrics>, LyricsError>,
        generation: u64,
        track_id: TrackId,
        cx: &mut Context<Self>,
    ) {
        self.auto_budget = None;
        self.auto_network_active = false;
        let cancelled = self
            .auto_cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
            || self.auto_timed_out;
        if !accepts_current(
            track_id,
            generation,
            self.current_track_id,
            self.generation,
            cancelled,
        ) {
            return;
        }
        match result {
            Ok(Some(resolved)) => {
                if let LyricOrigin::Temporary { provider } = &resolved.origin {
                    self.cache
                        .insert(track_id, *provider, Arc::clone(&resolved.document));
                }
                self.state = LyricsState::Ready(Arc::new(resolved));
            }
            Ok(None) => self.state = LyricsState::Missing,
            Err(error) => {
                log::debug!("自动歌词获取失败：{error}");
                self.state = LyricsState::Failed(error);
            }
        }
        cx.emit(LyricsEvent::Changed);
        cx.notify();
    }

    pub fn search(
        &mut self,
        query: SearchQuery,
        providers: Vec<LyricProvider>,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.cancel_manual_internal();
        let generation = self.manual_generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.manual_cancel = Some(Arc::clone(&cancel));
        let executor = cx.background_executor().clone();
        let service = self.service.clone();
        let service_error = self.service_error.clone();
        let worker_cancel = Arc::clone(&cancel);
        let budget_cancel = Arc::clone(&cancel);
        self.manual_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let started = Instant::now();
                    let control = RequestControl::from_flag(
                        Arc::clone(&worker_cancel),
                        Some(started + MANUAL_BUDGET),
                    );
                    let query = validated_search_query(query)?;
                    let service = service.as_ref().ok_or_else(|| {
                        LyricsError::InvalidPayload(
                            service_error.unwrap_or_else(|| "歌词服务不可用".to_owned()),
                        )
                    })?;
                    let result = service.search_with_control(&query, &providers, &control);
                    if worker_cancel.load(Ordering::Acquire) {
                        return Err(LyricsError::Timeout);
                    }
                    budget_result(started, MANUAL_BUDGET, Ok(result))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.manual_budget = None;
                if this.manual_generation != generation || cancel.load(Ordering::Acquire) {
                    return;
                }
                cx.emit(LyricsEvent::SearchFinished { generation, result });
            });
        }));
        let timer_executor = cx.background_executor().clone();
        self.manual_budget = Some(cx.spawn(async move |this, cx| {
            timer_executor.timer(MANUAL_BUDGET).await;
            let _ = this.update(cx, |this, cx| {
                if this.manual_generation != generation || budget_cancel.load(Ordering::Acquire) {
                    return;
                }
                budget_cancel.store(true, Ordering::Release);
                cx.emit(LyricsEvent::SearchFinished {
                    generation,
                    result: Err(LyricsError::Timeout),
                });
            });
        }));
        generation
    }

    pub fn preview(
        &mut self,
        candidate: LyricCandidate,
        providers: Vec<LyricProvider>,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.cancel_manual_internal();
        let generation = self.manual_generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.manual_cancel = Some(Arc::clone(&cancel));
        let executor = cx.background_executor().clone();
        let service = self.service.clone();
        let service_error = self.service_error.clone();
        let worker_cancel = Arc::clone(&cancel);
        let budget_cancel = Arc::clone(&cancel);
        self.manual_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let started = Instant::now();
                    let control = RequestControl::from_flag(
                        Arc::clone(&worker_cancel),
                        Some(started + MANUAL_BUDGET),
                    );
                    let service = service.as_ref().ok_or_else(|| {
                        LyricsError::InvalidPayload(
                            service_error.unwrap_or_else(|| "歌词服务不可用".to_owned()),
                        )
                    })?;
                    let query = SearchQuery {
                        title: candidate.title.clone(),
                        artists: candidate.artists.clone(),
                        album: candidate.album.clone(),
                        duration: candidate.duration,
                    };
                    let result = service
                        .fetch_with_romaji_fallback(&candidate, &query, &providers, &control)
                        .map(Arc::new);
                    if worker_cancel.load(Ordering::Acquire) {
                        return Err(LyricsError::Timeout);
                    }
                    budget_result(started, MANUAL_BUDGET, result)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.manual_budget = None;
                if this.manual_generation != generation || cancel.load(Ordering::Acquire) {
                    return;
                }
                cx.emit(LyricsEvent::PreviewFinished { generation, result });
            });
        }));
        let timer_executor = cx.background_executor().clone();
        self.manual_budget = Some(cx.spawn(async move |this, cx| {
            timer_executor.timer(MANUAL_BUDGET).await;
            let _ = this.update(cx, |this, cx| {
                if this.manual_generation != generation || budget_cancel.load(Ordering::Acquire) {
                    return;
                }
                budget_cancel.store(true, Ordering::Release);
                cx.emit(LyricsEvent::PreviewFinished {
                    generation,
                    result: Err(LyricsError::Timeout),
                });
            });
        }));
        generation
    }

    pub fn cancel_manual(&mut self) {
        // 已提交的持久写必须完成并报告结果，Picker 不应在此期间关闭。
        if !self.applying {
            self.manual_generation = self.manual_generation.wrapping_add(1);
            if let Some(cancel) = &self.manual_cancel {
                cancel.store(true, Ordering::Release);
            }
            self.manual_cancel = None;
            self.manual_task = None;
            self.manual_budget = None;
        }
    }

    fn cancel_manual_internal(&mut self) {
        self.manual_generation = self.manual_generation.wrapping_add(1);
        if let Some(cancel) = &self.manual_cancel {
            cancel.store(true, Ordering::Release);
        }
        self.manual_cancel = None;
        self.manual_task = None;
        self.manual_budget = None;
    }

    /// 临时结果总是进入 LRU；只有仍属于当前曲目时才替换当前状态。
    pub fn apply_temporary(
        &mut self,
        document: Arc<LyricDocument>,
        provider: LyricProvider,
        track_id: TrackId,
    ) -> bool {
        self.cache.insert(track_id, provider, Arc::clone(&document));
        if self.current_track_id == Some(track_id) {
            self.state = LyricsState::Ready(Arc::new(ResolvedLyrics {
                track_id,
                document,
                origin: LyricOrigin::Temporary { provider },
            }));
            true
        } else {
            false
        }
    }

    #[allow(clippy::too_many_arguments, clippy::needless_pass_by_value)]
    pub fn apply(
        &mut self,
        document: Arc<LyricDocument>,
        track: Track,
        provider: LyricProvider,
        save_to_disk: bool,
        replace: Option<ReplaceMode>,
        cx: &mut Context<Self>,
    ) {
        // 只有当前曲的显式选择才能作废自动任务；旧 Picker 曲目的写入不得影响当前播放。
        if should_invalidate_auto_for_apply(self.current_track_id, track.id) {
            self.invalidate_auto();
        }
        self.cancel_manual_internal();
        let track_id = track.id;
        if !save_to_disk {
            let current = self.apply_temporary(Arc::clone(&document), provider, track_id);
            let origin = LyricOrigin::Temporary { provider };
            if current {
                cx.emit(LyricsEvent::Changed);
            }
            cx.emit(LyricsEvent::ApplyFinished {
                track_id,
                result: Ok(origin),
            });
            cx.notify();
            return;
        }
        self.applying = true;
        cx.notify();
        let executor = cx.background_executor().clone();
        let write_lock = Arc::clone(&self.write_lock);
        let generation = self.generation;
        let write_track = track.clone();
        let ui_document = Arc::clone(&document);
        self.apply_task = Some(cx.spawn(async move |this, cx| {
            let outcome = executor
                .spawn(async move {
                    manual_write_under_lock(&write_track, &document, replace, &write_lock)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.applying = false;
                this.apply_task = None;
                match outcome {
                    Ok(ManualWriteOutcome::ConfirmReplace(path)) => {
                        cx.emit(LyricsEvent::ConfirmReplace { track_id, path });
                    }
                    Ok(ManualWriteOutcome::Written(path)) => {
                        let origin = LyricOrigin::Downloaded { provider, path };
                        if this.current_track_id == Some(track_id) && this.generation == generation
                        {
                            this.state = LyricsState::Ready(Arc::new(ResolvedLyrics {
                                track_id,
                                document: ui_document,
                                origin: origin.clone(),
                            }));
                            cx.emit(LyricsEvent::Changed);
                        }
                        cx.emit(LyricsEvent::ApplyFinished {
                            track_id,
                            result: Ok(origin),
                        });
                    }
                    Err(error) => {
                        log::error!("手动歌词写盘失败：{error}");
                        cx.emit(LyricsEvent::ApplyFinished {
                            track_id,
                            result: Err(error),
                        });
                    }
                }
                cx.notify();
            });
        }));
    }
}

fn playback_current_track(playback: &Entity<PlaybackEntity>, cx: &App) -> Option<Track> {
    playback.read(cx).current().cloned()
}

/// 视图/Picker 共用的简短中文错误文案；技术细节只进日志。
pub fn error_message(error: &LyricsError) -> &'static str {
    match error {
        LyricsError::Offline => "网络离线",
        LyricsError::Timeout => "请求超时，请重试",
        LyricsError::RateLimited => "请求过于频繁，请稍后重试",
        LyricsError::AuthorizationRequired | LyricsError::Captcha => "需要验证，请重试或更换来源",
        LyricsError::NotFound => "未找到匹配歌词",
        LyricsError::NoLyrics => "暂无可用歌词",
        LyricsError::InvalidPayload(_) => "歌词格式无效",
        LyricsError::ResponseTooLarge => "歌词过大，已取消",
        LyricsError::InvalidDocument(_) => "歌词时间轴异常，未能写入",
        LyricsError::WriteFailed(_) => "歌词保存失败，请检查权限",
    }
}

#[cfg(test)]
mod tests {
    use super::LyricsEntity;
    use super::{
        AutoConfig, AutoConfigTransition, LocalOutcome, LyricsState, ManualWriteOutcome,
        TemporaryCache, accepts_current, auto_config_transition, auto_search_error, budget_result,
        classify_local, load_local, load_local_with, manual_write_under_lock, replacement_path,
        should_invalidate_auto_for_apply, starts_auto_work, track_query, validated_search_query,
    };
    use crate::entities::PlaybackEvent;
    use crate::platform::{AppContext as _, TestAppContext, test as ui_test};
    use capstan_core::{Track, TrackId, lyrics::load_for_audio_with_path};
    use capstan_lyrics::{
        LyricDocument, LyricProvider, LyricsError, ReplaceMode, SearchQuery, SearchResults,
    };
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn document(text: &str) -> Arc<LyricDocument> {
        Arc::new(LyricDocument {
            lyrics: capstan_core::lyrics::Lyrics {
                lines: vec![capstan_core::lyrics::LyricLine {
                    start: Duration::ZERO,
                    end: Duration::from_secs(1),
                    text: text.into(),
                    translation: None,
                    romaji: None,
                    words: Vec::new(),
                }],
                ..Default::default()
            },
            source_format: capstan_lyrics::SourceFormat::Lrc,
            has_word_timing: false,
            has_translation: false,
            has_romaji: false,
            lrc_preview: format!("[00:00.00]{text}"),
            ass_preview: String::new(),
        })
    }

    fn candidate(provider: LyricProvider, id: &str) -> capstan_lyrics::LyricCandidate {
        capstan_lyrics::LyricCandidate {
            provider,
            provider_song_id: id.into(),
            title: "Song".into(),
            artists: vec!["Artist".into()],
            album: None,
            duration: Some(Duration::from_secs(60)),
            score: 100,
        }
    }

    /// 侧文件里只有原文与译文时不生成罗马音，纯假名的行也不补。
    /// 补出零星几行会让界面亮起「罗马音」开关，而正文大部分为空。
    #[test]
    fn local_lyrics_without_roma_lines_stay_without_romaji() {
        let track = Track::fallback(Path::new("/music/a.flac"));
        let lyrics = capstan_core::lyrics::parse_ass(
            "[Script Info]\nScriptType: v4.00+\n\
             [V4+ Styles]\n\
             Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
             Style: orig,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n\
             Style: ts,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n\
             [Events]\n\
             Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
             Dialogue: 0,00:00:01.00,00:00:03.00,orig,,0,0,0,,いかれてる\n\
             Dialogue: 0,00:00:01.00,00:00:03.00,ts,,0,0,0,,疯了\n\
             Dialogue: 0,00:00:04.00,00:00:06.00,orig,,0,0,0,,東京へ\n",
        );
        let document = super::local_document(&track, &lyrics, Path::new("/music/a.ass"));

        assert!(
            document
                .lyrics
                .lines
                .iter()
                .all(|line| line.romaji.is_none()),
            "本地歌词不该被补出罗马音，纯假名行也一样"
        );
        assert!(!document.has_romaji, "没有罗马音就不该让界面亮起开关");
    }

    /// 侧文件带 `roma` 行时照常附加到原文行上。
    #[test]
    fn local_lyrics_with_roma_lines_keep_them() {
        let track = Track::fallback(Path::new("/music/a.flac"));
        let lyrics = capstan_core::lyrics::parse_ass(
            "[Script Info]\nScriptType: v4.00+\n\
             [V4+ Styles]\n\
             Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
             Style: orig,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n\
             Style: roma,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n\
             [Events]\n\
             Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
             Dialogue: 0,00:00:01.00,00:00:03.00,orig,,0,0,0,,こんにちは\n\
             Dialogue: 0,00:00:01.00,00:00:03.00,roma,,0,0,0,,konnichiwa\n",
        );
        let document = super::local_document(&track, &lyrics, Path::new("/music/a.ass"));

        assert!(document.has_romaji);
        assert_eq!(
            document.lyrics.lines[0].romaji.as_deref(),
            Some("konnichiwa")
        );
    }

    #[test]
    fn romaji_and_size_do_not_change_auto_config() {
        let mut settings = crate::settings::Settings::default();
        let before = AutoConfig::from_settings(&settings);
        settings.lyrics_show_romaji = true;
        settings.lyric_size = crate::settings::LyricSize::Huge;
        assert_eq!(AutoConfig::from_settings(&settings), before);
        settings.lyrics_providers.reverse();
        assert_ne!(AutoConfig::from_settings(&settings), before);
    }

    #[ui_test]
    fn state_changes_notify_entity_observers(cx: &mut TestAppContext) {
        let notifications = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let lyrics = cx.update(|cx| {
            let settings = cx.new(|cx| {
                crate::components::SettingsEntity::new(crate::settings::Settings::default(), cx)
            });
            let playback = cx.new(|_| crate::entities::PlaybackEntity::for_test());
            cx.new(|cx| LyricsEntity::new(playback, settings, cx))
        });
        let counter = std::rc::Rc::clone(&notifications);
        let _observer = cx.update(|cx| {
            cx.observe(&lyrics, move |_, _| {
                counter.set(counter.get() + 1);
            })
        });
        cx.update(|cx| {
            lyrics.update(cx, |entity, cx| {
                entity.begin_track(
                    Track {
                        id: TrackId(1),
                        path: PathBuf::from("missing.flac"),
                        title: "Missing".into(),
                        ..Track::fallback(Path::new("missing.flac"))
                    },
                    cx,
                );
            });
        });
        assert!(notifications.get() > 0, "状态变化必须 notify 观察者");
    }

    #[test]
    fn temporary_cache_is_lru_and_capped_at_64() {
        let mut cache = TemporaryCache::default();
        for index in 0..64u64 {
            cache.insert(TrackId(index), LyricProvider::QqMusic, document("line"));
        }
        cache.get(TrackId(0));
        cache.insert(TrackId(64), LyricProvider::Netease, document("new"));
        assert_eq!(cache.len(), 64);
        assert!(!cache.contains(TrackId(1)));
        assert!(cache.contains(TrackId(0)));
        assert!(cache.contains(TrackId(64)));
    }

    #[test]
    fn temporary_cache_replaces_without_growing_and_tracks_provider() {
        let mut cache = TemporaryCache::default();
        cache.insert(TrackId(7), LyricProvider::QqMusic, document("old"));
        cache.insert(TrackId(7), LyricProvider::Kugou, document("new"));
        assert_eq!(cache.len(), 1);
        let entry = cache.get(TrackId(7)).unwrap();
        assert_eq!(entry.provider, LyricProvider::Kugou);
        assert_eq!(entry.document.lyrics.lines[0].text, "new");
    }

    #[test]
    fn only_track_change_and_restore_start_lyrics_work() {
        assert!(starts_auto_work(&PlaybackEvent::TrackChanged));
        assert!(starts_auto_work(&PlaybackEvent::Restored));
        assert!(!starts_auto_work(&PlaybackEvent::Finished));
        assert!(!starts_auto_work(&PlaybackEvent::StateChanged));
    }

    #[test]
    fn generation_track_and_cancellation_all_guard_current_results() {
        assert!(accepts_current(TrackId(1), 2, Some(TrackId(1)), 2, false));
        assert!(!accepts_current(TrackId(1), 2, Some(TrackId(2)), 2, false));
        assert!(!accepts_current(TrackId(1), 2, Some(TrackId(1)), 3, false));
        assert!(!accepts_current(TrackId(1), 2, Some(TrackId(1)), 2, true));
        assert!(!accepts_current(TrackId(1), 2, None, 2, false));
    }

    #[test]
    fn budget_maps_late_success_and_error_to_timeout() {
        let started = Instant::now().checked_sub(Duration::from_secs(21)).unwrap();
        assert!(matches!(
            budget_result(started, Duration::from_secs(20), Ok(document("late"))),
            Err(LyricsError::Timeout)
        ));
        let late_error = Instant::now().checked_sub(Duration::from_secs(31)).unwrap();
        assert!(matches!(
            budget_result::<Arc<LyricDocument>>(
                late_error,
                Duration::from_secs(30),
                Err(LyricsError::Offline)
            ),
            Err(LyricsError::Timeout)
        ));
    }

    #[test]
    fn budget_preserves_result_at_deadline() {
        let started = Instant::now();
        let result = budget_result(started, Duration::from_secs(20), Ok(document("on time")));
        assert!(result.is_ok());
        assert!(matches!(
            budget_result::<Arc<LyricDocument>>(
                started,
                Duration::from_secs(20),
                Err(LyricsError::Offline)
            ),
            Err(LyricsError::Offline)
        ));
    }

    #[test]
    fn empty_auto_search_reports_first_error_in_provider_order() {
        let providers = [LyricProvider::Netease, LyricProvider::QqMusic];
        let results = SearchResults {
            candidates: Vec::new(),
            errors: vec![
                (LyricProvider::QqMusic, LyricsError::RateLimited),
                (LyricProvider::Netease, LyricsError::Offline),
            ],
        };
        assert!(matches!(
            auto_search_error(&results, &providers),
            LyricsError::Offline
        ));
        assert!(matches!(
            auto_search_error(&SearchResults::default(), &providers),
            LyricsError::NotFound
        ));
    }

    #[test]
    fn existing_but_invalid_local_sidecar_blocks_auto() {
        assert!(matches!(
            classify_local(false, false),
            LocalOutcome::Missing
        ));
        assert!(matches!(classify_local(true, false), LocalOutcome::Corrupt));
        assert!(matches!(classify_local(true, true), LocalOutcome::Ready));
    }

    #[test]
    fn manual_query_uses_track_metadata() {
        let track = Track {
            id: TrackId(1),
            path: PathBuf::from("song.flac"),
            title: "Title".into(),
            artist: Some("A / B".into()),
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(123)),
            ..Track::fallback(PathBuf::from("unused.flac").as_path())
        };
        let query = track_query(&track);
        assert_eq!(query.title, "Title");
        assert_eq!(query.artists, ["A", "B"]);
        assert_eq!(query.album.as_deref(), Some("Album"));
        assert_eq!(query.duration, Some(Duration::from_secs(123)));
    }

    #[test]
    fn manual_apply_confirmation_depends_on_existing_sidecar_and_track() {
        let track = Track::fallback(Path::new("does-not-exist.flac"));
        assert_eq!(replacement_path(&track, Some(ReplaceMode::Backup)), None);
        assert_eq!(replacement_path(&track, Some(ReplaceMode::Overwrite)), None);
        assert_eq!(replacement_path(&track, None), None);
        let candidate = candidate(LyricProvider::QqMusic, "1");
        assert_eq!(candidate.provider, LyricProvider::QqMusic);
    }

    #[test]
    fn manual_search_preserves_full_query_metadata() {
        let query = SearchQuery {
            title: "  Title  ".into(),
            artists: vec![" Artist A ".into(), "Artist B".into()],
            album: Some(" Album ".into()),
            duration: Some(Duration::from_secs(123)),
        };
        assert_eq!(
            validated_search_query(query.clone()).unwrap(),
            SearchQuery {
                title: "Title".into(),
                artists: vec![" Artist A ".into(), "Artist B".into()],
                album: Some(" Album ".into()),
                duration: Some(Duration::from_secs(123)),
            }
        );
    }

    #[test]
    fn manual_search_rejects_only_an_empty_trimmed_title() {
        assert!(matches!(
            validated_search_query(SearchQuery {
                title: " \t\n ".into(),
                artists: vec!["Artist".into()],
                album: Some("Album".into()),
                duration: Some(Duration::from_secs(60)),
            }),
            Err(LyricsError::NotFound)
        ));
    }

    #[test]
    fn enabled_auto_config_changes_publish_a_terminal_state() {
        let current = AutoConfig {
            enabled: true,
            providers: vec![LyricProvider::QqMusic, LyricProvider::Netease],
            save_to_disk: true,
        };
        for next in [
            AutoConfig {
                providers: vec![LyricProvider::Netease, LyricProvider::QqMusic],
                ..current.clone()
            },
            AutoConfig {
                providers: vec![LyricProvider::QqMusic, LyricProvider::Kugou],
                ..current.clone()
            },
            AutoConfig {
                save_to_disk: false,
                ..current.clone()
            },
            AutoConfig {
                enabled: false,
                ..current.clone()
            },
        ] {
            assert_eq!(
                auto_config_transition(&current, &next, true, &LyricsState::Loading),
                AutoConfigTransition::LoadingCancelled
            );
        }
        let disabled = AutoConfig {
            enabled: false,
            ..current.clone()
        };
        assert_eq!(
            auto_config_transition(&current, &current, true, &LyricsState::Loading),
            AutoConfigTransition::Unchanged
        );
        assert_eq!(
            auto_config_transition(&current, &disabled, true, &LyricsState::Missing),
            AutoConfigTransition::Changed
        );
    }

    #[test]
    fn old_track_apply_does_not_invalidate_current_auto_work() {
        assert!(!should_invalidate_auto_for_apply(None, TrackId(1)));
        assert!(!should_invalidate_auto_for_apply(
            Some(TrackId(2)),
            TrackId(1)
        ));
        assert!(should_invalidate_auto_for_apply(
            Some(TrackId(1)),
            TrackId(1)
        ));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "capstan-ui-lyrics-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn track_at(path: PathBuf) -> Track {
        Track {
            id: TrackId(1),
            title: "Title".into(),
            artist: Some("Artist".into()),
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(60)),
            path,
            ..Track::fallback(Path::new("unused.flac"))
        }
    }

    #[test]
    fn local_load_reads_the_sidecar_once() {
        let dir = TempDir::new("load-once");
        let track = track_at(dir.0.join("song.flac"));
        std::fs::write(&track.path, b"audio").unwrap();
        std::fs::write(dir.0.join("song.lrc"), "[00:00.00]line").unwrap();
        let calls = AtomicUsize::new(0);
        let loaded = load_local_with(&track, |track| {
            calls.fetch_add(1, Ordering::Relaxed);
            load_for_audio_with_path(&track.path)
        })
        .unwrap()
        .unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(loaded.0.lyrics.lines[0].text, "line");
    }

    #[test]
    fn uppercase_ass_sidecar_is_loaded_as_ass() {
        let dir = TempDir::new("uppercase-ass");
        let track = track_at(dir.0.join("song.flac"));
        std::fs::write(&track.path, b"audio").unwrap();
        std::fs::write(
            dir.0.join("song.ASS"),
            "[Script Info]\nScriptType: v4.00+\n[Events]\n\
             Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
             Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,line\n",
        )
        .unwrap();
        let (document, path) = load_local(&track).unwrap().unwrap();
        assert!(
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("song.ass"))
        );
        assert_eq!(document.source_format, capstan_lyrics::SourceFormat::Ass);
        assert_eq!(document.lyrics.lines[0].text, "line");
    }

    #[test]
    fn corrupt_and_missing_local_sidecars_remain_distinct() {
        let dir = TempDir::new("local-state");
        let track = track_at(dir.0.join("song.flac"));
        std::fs::write(&track.path, b"audio").unwrap();
        assert_eq!(load_local(&track).unwrap(), None);
        std::fs::write(dir.0.join("song.lrc"), "not timed lyrics").unwrap();
        assert!(matches!(
            load_local(&track),
            Err(LyricsError::InvalidPayload(_))
        ));
    }

    /// 「直接替换」按用户在确认框里的选择走：旧侧文件当场删掉，不留备份。
    #[test]
    fn manual_write_can_replace_without_backup() {
        let dir = TempDir::new("manual-overwrite");
        let track = track_at(dir.0.join("song.flac"));
        std::fs::write(&track.path, b"audio").unwrap();
        std::fs::write(dir.0.join("song.lrc"), "[00:01.00]旧歌词").unwrap();
        let lock = Mutex::new(());

        let outcome = manual_write_under_lock(
            &track,
            &document("manual"),
            Some(ReplaceMode::Overwrite),
            &lock,
        )
        .unwrap();
        assert!(matches!(outcome, ManualWriteOutcome::Written(_)));
        assert!(
            !dir.0.join("song.lrc.capstan-backup").exists(),
            "选了直接替换就不该留下备份"
        );
        let saved = std::fs::read_to_string(dir.0.join("song.lrc")).unwrap();
        assert!(saved.contains("manual"), "旧内容应当被顶掉：{saved}");
    }

    #[test]
    fn sidecar_created_while_manual_write_waits_requires_confirmation() {
        let dir = TempDir::new("manual-race");
        let track = track_at(dir.0.join("song.flac"));
        std::fs::write(&track.path, b"audio").unwrap();
        let automatic = document("automatic");
        let manual = document("manual");
        let lock = Mutex::new(());
        let held = lock.lock().unwrap();
        let outcome = std::thread::scope(|scope| {
            let worker_track = &track;
            let worker_document = &manual;
            let worker_lock = &lock;
            let worker = scope.spawn(move || {
                manual_write_under_lock(worker_track, worker_document, None, worker_lock)
            });
            // 工作线程尚未取得互斥锁，先模拟自动写入完成。
            let automatic_path = capstan_lyrics::write_sidecar(&track.path, &automatic).unwrap();
            drop(held);
            let outcome = worker.join().unwrap().unwrap();
            (outcome, automatic_path)
        });
        let (outcome, automatic_path) = outcome;
        assert_eq!(outcome, ManualWriteOutcome::ConfirmReplace(automatic_path));
        let saved = std::fs::read_to_string(dir.0.join("song.lrc")).unwrap();
        assert!(saved.contains("automatic"));
        assert!(!saved.contains("manual"));
    }
}
