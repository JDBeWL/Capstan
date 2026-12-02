use crate::provider::{LyricCandidate, LyricProvider, SearchQuery};
use crate::{Endpoints, HttpClient, LyricDocument, LyricsError, RequestControl};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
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

/// UI-free facade shared by automatic fetching and the manual picker.
#[derive(Debug)]
pub struct LyricsService {
    http: HttpClient,
    kugou_accesskeys: Mutex<AccessKeys>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub candidates: Vec<LyricCandidate>,
    pub errors: Vec<(LyricProvider, LyricsError)>,
}

impl LyricsService {
    pub fn new() -> Result<Self, LyricsError> {
        Ok(Self {
            http: HttpClient::new()?,
            kugou_accesskeys: Mutex::new(AccessKeys::default()),
        })
    }

    pub fn for_test(endpoints: Endpoints) -> Self {
        Self {
            http: HttpClient::for_test_endpoints(endpoints),
            kugou_accesskeys: Mutex::new(AccessKeys::default()),
        }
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
