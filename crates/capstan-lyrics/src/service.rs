#[cfg(test)]
use crate::Endpoints;
use crate::provider::{
    DynamicLyricCandidate, ExternalLyricProvider, LyricCandidate, LyricProvider, LyricProviderId,
    SearchQuery,
};
use crate::{HttpClient, LyricDocument, LyricsError, RequestControl};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, RwLock};
use wana_kana::IsJapaneseChar;

#[cfg(test)]
use crate::provider::SourceFormat;
#[cfg(test)]
use crate::test_fixtures;
#[cfg(test)]
use crate::test_support::{MountExt, TestServer};
#[cfg(test)]
use serde_json::{Value, json};
#[cfg(test)]
use std::time::Duration;
#[cfg(test)]
use wiremock::matchers::{method, path, query_param};
#[cfg(test)]
use wiremock::{Mock, ResponseTemplate};

/// 酷狗 accesskey 缓存上限。长时运行下只保留最近用过的若干条，避免无界增长。
const KUGOU_ACCESSKEY_CAP: usize = 256;

/// 同时维护插入顺序的有界映射，命中时把键移到队尾，队首即最久未用。
#[derive(Debug, Default)]
struct AccessKeys {
    entries: HashMap<String, String>,
    order: VecDeque<String>,
}

impl AccessKeys {
    fn insert(&mut self, id: String, key: String) {
        if self.entries.insert(id.clone(), key).is_some() {
            self.order.retain(|existing| existing != &id);
        }
        self.order.push_back(id);
        while self.entries.len() > KUGOU_ACCESSKEY_CAP {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    fn get(&mut self, id: &str) -> Option<String> {
        let key = self.entries.get(id)?.clone();
        self.order.retain(|existing| existing != id);
        self.order.push_back(id.to_owned());
        Some(key)
    }
}

/// 动态歌词提供方注册表。内置三源始终可用，插件源通过 [`Self::register`] 动态挂载与卸载。
#[derive(Default)]
pub struct LyricProviderRegistry {
    external: RwLock<Vec<Arc<dyn ExternalLyricProvider>>>,
}

impl fmt::Debug for LyricProviderRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self
            .external
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("LyricProviderRegistry")
            .field("external_count", &count)
            .finish()
    }
}

impl LyricProviderRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册或按同 ID 替换一个外部歌词提供方。
    pub fn register(&self, provider: Arc<dyn ExternalLyricProvider>) {
        let mut guard = self
            .external
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|existing| existing.id() != provider.id());
        guard.push(provider);
    }

    /// 卸载指定 ID 的外部歌词提供方，返回是否确实存在并移除。
    pub fn unregister(&self, id: &LyricProviderId) -> bool {
        let mut guard = self
            .external
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.len();
        guard.retain(|existing| existing.id() != id);
        guard.len() != before
    }

    #[must_use]
    pub fn get(&self, id: &LyricProviderId) -> Option<Arc<dyn ExternalLyricProvider>> {
        self.external
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|provider| provider.id() == id)
            .cloned()
    }

    /// 返回所有可用提供方（内置三源在前，外部插件源按注册顺序接续）。
    #[must_use]
    pub fn list(&self) -> Vec<(LyricProviderId, String)> {
        let mut out: Vec<(LyricProviderId, String)> = LyricProvider::all()
            .into_iter()
            .map(|builtin| (builtin.into(), builtin.label().to_owned()))
            .collect();
        let guard = self
            .external
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for provider in guard.iter() {
            out.push((provider.id().clone(), provider.label().to_owned()));
        }
        out
    }

    #[must_use]
    pub fn label_of(&self, id: &LyricProviderId) -> String {
        if let Some(builtin) = id.as_builtin() {
            return builtin.label().to_owned();
        }
        self.get(id)
            .map_or_else(|| id.as_str().to_owned(), |p| p.label().to_owned())
    }
}

/// UI-free facade shared by automatic fetching and the manual picker.
#[derive(Debug)]
pub struct LyricsService {
    http: HttpClient,
    kugou_accesskeys: Mutex<AccessKeys>,
    registry: LyricProviderRegistry,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub candidates: Vec<LyricCandidate>,
    pub errors: Vec<(LyricProvider, LyricsError)>,
}

/// 面向内置 + 插件动态歌词源的搜索结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DynamicSearchResults {
    pub candidates: Vec<DynamicLyricCandidate>,
    pub errors: Vec<(LyricProviderId, LyricsError)>,
}

impl LyricsService {
    pub fn new() -> Result<Self, LyricsError> {
        Ok(Self {
            http: HttpClient::new()?,
            kugou_accesskeys: Mutex::new(AccessKeys::default()),
            registry: LyricProviderRegistry::new(),
        })
    }

    #[cfg(test)]
    pub fn for_test(endpoints: Endpoints) -> Self {
        Self {
            http: HttpClient::for_test_endpoints(endpoints),
            kugou_accesskeys: Mutex::new(AccessKeys::default()),
            registry: LyricProviderRegistry::new(),
        }
    }

    pub fn registry(&self) -> &LyricProviderRegistry {
        &self.registry
    }

    pub fn register_provider(&self, provider: Arc<dyn ExternalLyricProvider>) {
        self.registry.register(provider);
    }

    pub fn unregister_provider(&self, id: &LyricProviderId) -> bool {
        self.registry.unregister(id)
    }

    #[must_use]
    pub fn registered_providers(&self) -> Vec<(LyricProviderId, String)> {
        self.registry.list()
    }

    pub fn search(&self, query: &SearchQuery, providers: &[LyricProvider]) -> SearchResults {
        self.search_with_control(query, providers, &RequestControl::new())
    }

    pub fn search_with_control(
        &self,
        query: &SearchQuery,
        providers: &[LyricProvider],
        control: &RequestControl,
    ) -> SearchResults {
        let mut selected = Vec::new();
        for provider in providers {
            if !selected.contains(provider) {
                selected.push(*provider);
            }
        }
        std::thread::scope(|scope| {
            let handles: Vec<_> = selected
                .iter()
                .copied()
                .map(|provider| {
                    let service = &self;
                    let query = &query;
                    (
                        provider,
                        scope.spawn(move || match provider {
                            LyricProvider::QqMusic => {
                                crate::qq::search(&service.http, query, control).map(|items| {
                                    items
                                        .into_iter()
                                        .map(|item| (item, None))
                                        .collect::<Vec<_>>()
                                })
                            }
                            LyricProvider::Netease => {
                                crate::netease::search(&service.http, query, control).map(|items| {
                                    items
                                        .into_iter()
                                        .map(|item| (item, None))
                                        .collect::<Vec<_>>()
                                })
                            }
                            LyricProvider::Kugou => {
                                crate::kugou::search(&service.http, query, control).map(|items| {
                                    items
                                        .into_iter()
                                        .map(|item| (item.candidate, Some(item.accesskey)))
                                        .collect::<Vec<_>>()
                                })
                            }
                        }),
                    )
                })
                .collect();
            let mut results = SearchResults::default();
            for (provider, handle) in handles {
                match handle.join() {
                    Ok(Ok(items)) => {
                        for (candidate, accesskey) in items {
                            if let Some(accesskey) = accesskey {
                                let mut keys = self
                                    .kugou_accesskeys
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                keys.insert(candidate.provider_song_id.clone(), accesskey);
                            }
                            results.candidates.push(candidate);
                        }
                    }
                    Ok(Err(error)) => results.errors.push((provider, error)),
                    Err(_) => results.errors.push((
                        provider,
                        LyricsError::InvalidPayload("provider task panicked".into()),
                    )),
                }
            }
            results
        })
    }

    pub fn fetch(&self, candidate: &LyricCandidate) -> Result<crate::LyricDocument, LyricsError> {
        self.fetch_with_control(candidate, &RequestControl::new())
    }

    pub fn fetch_with_control(
        &self,
        candidate: &LyricCandidate,
        control: &RequestControl,
    ) -> Result<crate::LyricDocument, LyricsError> {
        match candidate.provider {
            LyricProvider::QqMusic => crate::qq::fetch(&self.http, candidate, control),
            LyricProvider::Netease => crate::netease::fetch(&self.http, candidate, control),
            LyricProvider::Kugou => {
                let accesskey = self
                    .kugou_accesskeys
                    .lock()
                    .map_err(|_| {
                        LyricsError::InvalidPayload("Kugou accesskey cache is poisoned".into())
                    })?
                    .get(&candidate.provider_song_id);
                crate::kugou::fetch(&self.http, candidate, accesskey.as_deref(), control)
            }
        }
    }

    pub fn fetch_with_romaji_fallback(
        &self,
        candidate: &LyricCandidate,
        query: &SearchQuery,
        providers: &[LyricProvider],
        control: &RequestControl,
    ) -> Result<LyricDocument, LyricsError> {
        let document = self.fetch_with_control(candidate, control)?;
        Ok(self.supplement_romaji(document, candidate, query, providers, control))
    }

    /// 跨内置源与外部插件源并行检索歌词，单个提供方失败或 panic 不影响其余提供方。
    pub fn search_dynamic(
        &self,
        query: &SearchQuery,
        providers: &[LyricProviderId],
        control: &RequestControl,
    ) -> DynamicSearchResults {
        let mut selected: Vec<LyricProviderId> = Vec::new();
        for provider in providers {
            if !selected.contains(provider) {
                selected.push(provider.clone());
            }
        }
        std::thread::scope(|scope| {
            let handles: Vec<_> = selected
                .into_iter()
                .map(|provider_id| {
                    let service = &self;
                    let query = &query;
                    let id_clone = provider_id.clone();
                    (
                        provider_id,
                        scope.spawn(move || -> Result<Vec<(DynamicLyricCandidate, Option<String>)>, LyricsError> {
                            if let Some(builtin) = id_clone.as_builtin() {
                                let res = service.search_with_control(query, &[builtin], control);
                                if let Some((_, err)) = res.errors.into_iter().next() {
                                    return Err(err);
                                }
                                return Ok(res
                                    .candidates
                                    .into_iter()
                                    .map(|c| (DynamicLyricCandidate::from(c), None))
                                    .collect());
                            }
                            let Some(external) = service.registry.get(&id_clone) else {
                                return Err(LyricsError::NotFound);
                            };
                            external
                                .search(query, control)
                                .map(|items| items.into_iter().map(|c| (c, None)).collect())
                        }),
                    )
                })
                .collect();

            let mut results = DynamicSearchResults::default();
            for (provider_id, handle) in handles {
                match handle.join() {
                    Ok(Ok(items)) => {
                        for (candidate, _) in items {
                            results.candidates.push(candidate);
                        }
                    }
                    Ok(Err(error)) => results.errors.push((provider_id, error)),
                    Err(_) => results.errors.push((
                        provider_id,
                        LyricsError::InvalidPayload("provider task panicked".into()),
                    )),
                }
            }
            results
        })
    }

    /// 拉取动态候选歌词，内置源走原路径，外部源分派至注册的 [`ExternalLyricProvider`]。
    pub fn fetch_dynamic(
        &self,
        candidate: &DynamicLyricCandidate,
        control: &RequestControl,
    ) -> Result<LyricDocument, LyricsError> {
        if let Some(builtin) = candidate.to_builtin() {
            return self.fetch_with_control(&builtin, control);
        }
        let external = self
            .registry
            .get(&candidate.provider)
            .ok_or(LyricsError::NotFound)?;
        external.fetch(candidate, control)
    }

    fn supplement_romaji(
        &self,
        document: LyricDocument,
        primary: &LyricCandidate,
        query: &SearchQuery,
        providers: &[LyricProvider],
        control: &RequestControl,
    ) -> LyricDocument {
        if document.lyrics.lines.is_empty()
            || romaji_count(&document.lyrics) == document.lyrics.lines.len()
            || !document.lyrics.lines.iter().any(|line| {
                line.text
                    .chars()
                    .any(|character| character.is_kana() || character.is_kanji())
            })
        {
            return document;
        }
        let others: Vec<_> = providers
            .iter()
            .copied()
            .filter(|provider| *provider != primary.provider)
            .collect();
        if others.is_empty() {
            return document;
        }
        let results = self.search_with_control(query, &others, control);
        let mut candidates: Vec<_> = results
            .candidates
            .into_iter()
            .filter(|candidate| crate::r#match::romaji_source_eligible(query, candidate))
            .collect();
        candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.score));
        let mut lyrics = document.lyrics.clone();
        let mut changed = false;
        for candidate in candidates.into_iter().take(3) {
            if control.check().is_err() {
                break;
            }
            let Ok(extra) = self.fetch_with_control(&candidate, control) else {
                continue;
            };
            let before = romaji_count(&lyrics);
            crate::romanize::align_romaji_segmented(&mut lyrics, &extra.lyrics);
            changed |= romaji_count(&lyrics) > before;
            if romaji_count(&lyrics) == lyrics.lines.len() {
                break;
            }
        }
        if !changed {
            return document;
        }
        let metadata = crate::DocumentMetadata {
            title: lyrics.title.clone(),
            artist: lyrics.artist.clone(),
            album: lyrics.album.clone(),
        };
        crate::document::build(
            &lyrics,
            document.source_format,
            primary.provider.label(),
            &metadata,
        )
    }
}

fn romaji_count(lyrics: &capstan_core::lyrics::Lyrics) -> usize {
    lyrics
        .lines
        .iter()
        .filter(|line| {
            line.romaji
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
        })
        .count()
}

#[cfg(test)]
mod tests;
