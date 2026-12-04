use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::components::SettingsEntity;
use crate::entities::{PlaybackEntity, PlaybackEvent};
use crate::platform::*;
use crate::settings::Settings;
use capstan_core::lyrics::{LyricLine, LyricWord, Lyrics, load_for_audio_with_path};
use capstan_core::{Track, TrackId, artist_keys_str, sidecar_path};
use capstan_lyrics::{
    DocumentMetadata, DynamicLyricCandidate, ExternalLyricProvider, LyricCandidate, LyricDocument,
    LyricProvider, LyricProviderId, LyricsError, LyricsService, ReplaceMode, RequestControl,
    SearchQuery, SearchResults, SourceFormat, auto_candidates, auto_eligible, write_sidecar,
    write_sidecar_with,
};
use capstan_plugin_host::{PluginHostManager, PluginLyricDocument};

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
    PluginTemporary {
        provider_name: String,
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
            Self::PluginTemporary { provider_name } => write!(f, "插件 · {provider_name}"),
            Self::Downloaded { provider, .. } => write!(f, "{provider}"),
        }
    }
}

/// 将已启用且声明 `lyrics.provider` 权限的插件桥接进 `capstan-lyrics` 动态注册表。
struct PluginLyricAdapter {
    id: LyricProviderId,
    plugin_id: String,
    label: String,
    host: Arc<PluginHostManager>,
}

impl ExternalLyricProvider for PluginLyricAdapter {
    fn id(&self) -> &LyricProviderId {
        &self.id
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn search(
        &self,
        query: &SearchQuery,
        control: &RequestControl,
    ) -> Result<Vec<DynamicLyricCandidate>, LyricsError> {
        control.check()?;
        let artist = query.artists.join(", ");
        let duration_ms = query.duration.map(|d| d.as_millis() as u64);
        let ids = self
            .host
            .search_lyrics(
                &self.plugin_id,
                &query.title,
                &artist,
                query.album.as_deref(),
                duration_ms,
            )
            .map_err(|error| LyricsError::InvalidPayload(error.to_string()))?;
        Ok(ids
            .into_iter()
            .enumerate()
            .map(|(idx, candidate_id)| DynamicLyricCandidate {
                provider: self.id.clone(),
                provider_song_id: candidate_id,
                title: query.title.clone(),
                artists: query.artists.clone(),
                album: query.album.clone(),
                duration: query.duration,
                score: 90u8.saturating_sub((idx as u8).saturating_mul(5)),
            })
            .collect())
    }

    fn fetch(
        &self,
        candidate: &DynamicLyricCandidate,
        control: &RequestControl,
    ) -> Result<LyricDocument, LyricsError> {
        control.check()?;
        let raw = self
            .host
            .fetch_lyrics(&self.plugin_id, &candidate.provider_song_id)
            .map_err(|error| LyricsError::InvalidPayload(error.to_string()))?;
        plugin_lyric_to_document(&raw, &self.label, candidate)
    }
}

fn plugin_lyric_to_document(
    raw: &PluginLyricDocument,
    label: &str,
    candidate: &DynamicLyricCandidate,
) -> Result<LyricDocument, LyricsError> {
    let offset = i64::from(raw.offset_ms);
    let shift = |ms: u32| -> Duration {
        let adjusted = (i64::from(ms) + offset).max(0) as u64;
        Duration::from_millis(adjusted)
    };
    let mut lines: Vec<LyricLine> = raw
        .lines
        .iter()
        .map(|line| {
            let text: String = line.words.iter().map(|w| w.text.as_str()).collect();
            let words: Vec<LyricWord> = if line.words.len() > 1 {
                line.words
                    .iter()
                    .map(|w| LyricWord {
                        start: shift(w.start_ms),
                        end: shift(w.end_ms),
                        text: w.text.clone(),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            LyricLine {
                start: shift(line.start_ms),
                end: shift(line.end_ms),
                text,
                translation: line
                    .translation
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                romaji: line
                    .romaji
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                words,
            }
        })
        .filter(|line| !line.text.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return Err(LyricsError::NoLyrics);
    }
    lines.sort_by_key(|line| line.start);
    let lyrics = Lyrics {
        lines,
        title: Some(candidate.title.clone()),
        artist: (!candidate.artists.is_empty()).then(|| candidate.artists.join(", ")),
        album: candidate.album.clone(),
    };
    let metadata = DocumentMetadata {
        title: lyrics.title.clone(),
        artist: lyrics.artist.clone(),
        album: lyrics.album.clone(),
    };
    Ok(capstan_lyrics::document::build(
        &lyrics,
        SourceFormat::Lrc,
        label,
        &metadata,
    ))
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
    origin: LyricOrigin,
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

    fn insert(&mut self, id: TrackId, origin: LyricOrigin, document: Arc<LyricDocument>) {
        if self.entries.contains_key(&id) {
            self.order.retain(|item| *item != id);
        }
        self.order.push_back(id);
        self.entries.insert(id, CacheEntry { document, origin });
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

#[allow(clippy::too_many_arguments)]
fn run_auto_network(
    track: &Track,
    config: &AutoConfig,
    service: Option<&Arc<LyricsService>>,
    service_error: Option<&str>,
    plugin_host: Option<&Arc<PluginHostManager>>,
    cancel: &Arc<AtomicBool>,
    write_started: &AtomicBool,
    started: Instant,
    write_lock: &Mutex<()>,
) -> Result<Option<ResolvedLyrics>, LyricsError> {
    check_auto_stage(cancel, started)?;
    let control = RequestControl::from_flag(Arc::clone(cancel), Some(started + AUTO_BUDGET));
    let query = track_query(track);

    // 插件/流媒体曲目直接使用来源插件歌词，不受本地音乐歌词源设置开关约束。
    if track.is_remote() {
        if let (Some(host), Some((plugin_id, item_id))) = (plugin_host, track.plugin_origin())
            && let Some(direct) = try_direct_plugin_lyrics(track, &query, host, plugin_id, item_id)
        {
            return Ok(Some(direct));
        }
        if let Some(service) = service
            && let Some(plugin_hit) = try_plugin_auto_lyrics(track, &query, service, &control)
        {
            return Ok(Some(plugin_hit));
        }
        return Ok(None);
    }

    let service = service.ok_or_else(|| {
        LyricsError::InvalidPayload(service_error.unwrap_or("歌词服务不可用").to_owned())
    })?;
    check_auto_stage(cancel, started)?;
    let results = service.search_with_control(&query, &config.providers, &control);
    check_auto_stage(cancel, started)?;
    let candidates = auto_candidates(&query, &results.candidates);
    if candidates.is_empty() {
        if let Some(plugin_hit) = try_plugin_auto_lyrics(track, &query, service, &control) {
            return Ok(Some(plugin_hit));
        }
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
        if !config.save_to_disk || track.is_remote() {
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
    if let Some(plugin_hit) = try_plugin_auto_lyrics(track, &query, service, &control) {
        return Ok(Some(plugin_hit));
    }
    Err(LyricsError::NotFound)
}

fn try_direct_plugin_lyrics(
    track: &Track,
    query: &SearchQuery,
    host: &PluginHostManager,
    plugin_id: &str,
    item_id: &str,
) -> Option<ResolvedLyrics> {
    let provider_name = host
        .lyrics_providers()
        .into_iter()
        .find(|(id, _)| id == plugin_id)
        .map(|(_, name)| name)?;
    let raw = host.fetch_lyrics(plugin_id, item_id).ok()?;
    let candidate = DynamicLyricCandidate {
        provider: LyricProviderId::new(format!("plugin:{plugin_id}")),
        provider_song_id: item_id.to_owned(),
        title: query.title.clone(),
        artists: query.artists.clone(),
        album: query.album.clone(),
        duration: query.duration,
        score: 100,
    };
    let document = plugin_lyric_to_document(&raw, &provider_name, &candidate).ok()?;
    (!document.lyrics.is_empty()).then(|| ResolvedLyrics {
        track_id: track.id,
        document: Arc::new(document),
        origin: LyricOrigin::PluginTemporary { provider_name },
    })
}

fn try_plugin_auto_lyrics(
    track: &Track,
    query: &SearchQuery,
    service: &LyricsService,
    control: &RequestControl,
) -> Option<ResolvedLyrics> {
    let preferred_provider = track
        .plugin_origin()
        .map(|(plugin_id, _)| LyricProviderId::new(format!("plugin:{plugin_id}")));
    let mut external_ids: Vec<(LyricProviderId, String)> = service
        .registered_providers()
        .into_iter()
        .filter(|(id, _)| id.as_builtin().is_none())
        .collect();
    if external_ids.is_empty() {
        return None;
    }
    if let Some(pref) = &preferred_provider
        && let Some(pos) = external_ids.iter().position(|(id, _)| id == pref)
    {
        let item = external_ids.remove(pos);
        external_ids.insert(0, item);
    }
    let ids: Vec<LyricProviderId> = external_ids.iter().map(|(id, _)| id.clone()).collect();
    let results = service.search_dynamic(query, &ids, control);
    for candidate in results.candidates.into_iter().take(3) {
        if let Ok(document) = service.fetch_dynamic(&candidate, control)
            && !document.lyrics.is_empty()
        {
            let provider_name = service.registry().label_of(&candidate.provider);
            return Some(ResolvedLyrics {
                track_id: track.id,
                document: Arc::new(document),
                origin: LyricOrigin::PluginTemporary { provider_name },
            });
        }
    }
    None
}

/// 歌词任务唯一所有者。网络、本地解析和磁盘写入都不在 UI/音频线程执行。
pub struct LyricsEntity {
    service: Option<Arc<LyricsService>>,
    service_error: Option<String>,
    plugin_host: Option<Arc<PluginHostManager>>,
    registered_plugin_ids: Vec<LyricProviderId>,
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
            plugin_host: None,
            registered_plugin_ids: Vec::new(),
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

    /// 绑定插件宿主管理器，并立即把已启用的歌词插件注册到 [`LyricsService`]。
    pub fn set_plugin_host(&mut self, host: Option<Arc<PluginHostManager>>) {
        self.plugin_host = host;
        self.sync_plugin_providers();
    }

    /// 根据当前插件启停状态同步 `LyricProviderRegistry` 中的插件歌词提供方。
    pub fn sync_plugin_providers(&mut self) {
        let Some(service) = &self.service else {
            return;
        };
        for old in self.registered_plugin_ids.drain(..) {
            service.unregister_provider(&old);
        }
        let Some(host) = &self.plugin_host else {
            return;
        };
        for (plugin_id, plugin_name) in host.lyrics_providers() {
            let provider_id = LyricProviderId::new(format!("plugin:{plugin_id}"));
            service.register_provider(Arc::new(PluginLyricAdapter {
                id: provider_id.clone(),
                plugin_id,
                label: plugin_name,
                host: Arc::clone(host),
            }));
            self.registered_plugin_ids.push(provider_id);
        }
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
                origin: entry.origin.clone(),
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
        // 远程/插件曲目跳过本地侧文件扫描与本地音乐歌词开关，直接向来源插件请求歌词。
        if track.is_remote() {
            self.start_auto_network(track, generation, started, write_started, cx);
            return;
        }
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
        let plugin_host = self.plugin_host.clone();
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
                        plugin_host.as_ref(),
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
                if matches!(
                    &resolved.origin,
                    LyricOrigin::Temporary { .. } | LyricOrigin::PluginTemporary { .. }
                ) {
                    self.cache.insert(
                        track_id,
                        resolved.origin.clone(),
                        Arc::clone(&resolved.document),
                    );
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
        let origin = LyricOrigin::Temporary { provider };
        self.cache
            .insert(track_id, origin.clone(), Arc::clone(&document));
        if self.current_track_id == Some(track_id) {
            self.state = LyricsState::Ready(Arc::new(ResolvedLyrics {
                track_id,
                document,
                origin,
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
mod tests;
