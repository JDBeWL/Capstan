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
mod tests {
    use super::*;

    fn query() -> SearchQuery {
        SearchQuery {
            title: "Hello".into(),
            artists: vec!["Artist".into()],
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(180)),
        }
    }

    fn candidate(provider: LyricProvider, id: &str) -> LyricCandidate {
        LyricCandidate {
            provider,
            provider_song_id: id.into(),
            title: "Hello".into(),
            artists: vec!["Artist".into()],
            album: (provider != LyricProvider::Kugou).then(|| "Album".into()),
            duration: Some(Duration::from_secs(180)),
            score: 0,
        }
    }

    #[allow(clippy::needless_pass_by_value)] // Test helper forwards a fixture into a response body.
    fn mount_json(server: &TestServer, route: &str, payload: Value) {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_string(payload.to_string()))
            .mount_sync(server);
    }

    #[allow(clippy::needless_pass_by_value)] // Test helper forwards a fixture into a response body.
    fn mount_get_json(server: &TestServer, route: &str, payload: Value) {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_string(payload.to_string()))
            .mount_sync(server);
    }

    fn qq_lyric_xml(content: &str, translation: &str, romaji: &str) -> String {
        format!(
            "<!--<QrcInfos><Lyric_1><content><![CDATA[{content}]]></content>\
             <contentts><![CDATA[{translation}]]></contentts>\
             <contentroma><![CDATA[{romaji}]]></contentroma></Lyric_1></QrcInfos>-->"
        )
    }

    #[test]
    fn qq_search_and_fetch_use_fixed_qrc_ciphertext() {
        let server = TestServer::start();
        mount_json(
            &server,
            "/musicu.fcg",
            test_fixtures::samples()["qq_search"].clone(),
        );
        Mock::given(method("POST"))
            .and(path("/qqmusic/fcgi-bin/lyric_download.fcg"))
            .respond_with(ResponseTemplate::new(200).set_body_string(qq_lyric_xml(
                test_fixtures::QRC_SAMPLE,
                "",
                "",
            )))
            .mount_sync(&server);
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let results = service.search(&query(), &[LyricProvider::QqMusic]);
        assert!(results.errors.is_empty());
        assert_eq!(results.candidates.len(), 2);
        let first = &results.candidates[0];
        assert_eq!(first.provider_song_id, "101");
        assert_eq!(first.title, "Hello");
        assert_eq!(first.artists, ["Artist"]);
        assert_eq!(first.album.as_deref(), Some("Album"));
        assert_eq!(first.duration, Some(Duration::from_secs(181)));
        assert_eq!(first.score, 100);
        assert!(results.candidates[1].score < first.score);

        let document = service.fetch(first).unwrap();
        assert_eq!(document.source_format, SourceFormat::Qrc);
        assert!(document.has_word_timing);
        assert!(!document.lyrics.lines.is_empty());
    }

    #[test]
    fn qq_falls_back_to_lrc_without_losing_original_text() {
        let server = TestServer::start();
        Mock::given(method("POST"))
            .and(path("/qqmusic/fcgi-bin/lyric_download.fcg"))
            .respond_with(ResponseTemplate::new(200).set_body_string(qq_lyric_xml(
                "",
                test_fixtures::TLYRIC_SAMPLE,
                "",
            )))
            .mount_sync(&server);
        mount_get_json(
            &server,
            "/lyric/fcgi-bin/fcg_query_lyric_new.fcg",
            json!({"code": 0, "lyric": test_fixtures::LRC_SAMPLE}),
        );
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let document = service
            .fetch(&candidate(LyricProvider::QqMusic, "101"))
            .unwrap();
        assert_eq!(document.source_format, SourceFormat::Lrc);
        assert_eq!(document.lyrics.lines[0].text, "Hello world");
        assert_eq!(
            document.lyrics.lines[0].translation.as_deref(),
            Some("你好世界")
        );
        assert!(!document.has_word_timing);
    }

    #[test]
    fn qq_malformed_xml_falls_back_to_lrc() {
        let server = TestServer::start();
        Mock::given(method("POST"))
            .and(path("/qqmusic/fcgi-bin/lyric_download.fcg"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(
                    "<!--<QrcInfos><Lyric_1><content><![CDATA[unterminated envelope",
                ),
            )
            .mount_sync(&server);
        mount_get_json(
            &server,
            "/lyric/fcgi-bin/fcg_query_lyric_new.fcg",
            json!({"code": 0, "lyric": test_fixtures::LRC_SAMPLE}),
        );
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let document = service
            .fetch(&candidate(LyricProvider::QqMusic, "101"))
            .unwrap();
        assert_eq!(document.source_format, SourceFormat::Lrc);
        assert_eq!(document.lyrics.lines[0].text, "Hello world");

        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].url.path(),
            "/qqmusic/fcgi-bin/lyric_download.fcg"
        );
        assert_eq!(
            requests[1].url.path(),
            "/lyric/fcgi-bin/fcg_query_lyric_new.fcg"
        );
    }

    #[test]
    fn netease_search_yrc_translation_and_romaji_are_aligned() {
        let server = TestServer::start();
        mount_json(
            &server,
            "/api/search/get/web",
            test_fixtures::samples()["netease_search"].clone(),
        );
        mount_get_json(
            &server,
            "/api/song/lyric/v1",
            json!({
                "code": 200,
                "lrc": {"lyric": test_fixtures::LRC_SAMPLE},
                "yrc": {"lyric": test_fixtures::YRC_SAMPLE},
                "tlyric": {"lyric": test_fixtures::TLYRIC_SAMPLE},
                "romalrc": {"lyric": test_fixtures::ROMALRC_SAMPLE}
            }),
        );
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let results = service.search(&query(), &[LyricProvider::Netease]);
        assert!(results.errors.is_empty());
        assert_eq!(results.candidates.len(), 2);
        assert_eq!(results.candidates[0].provider_song_id, "201");
        assert_eq!(
            results.candidates[0].duration,
            Some(Duration::from_secs(181))
        );
        let document = service.fetch(&results.candidates[0]).unwrap();
        assert_eq!(document.source_format, SourceFormat::Yrc);
        assert!(document.has_word_timing && document.has_translation && document.has_romaji);
        let line = document
            .lyrics
            .lines
            .iter()
            .find(|line| line.start == Duration::from_secs(1))
            .unwrap();
        assert_eq!(line.text, "Hello world");
        assert_eq!(line.translation.as_deref(), Some("你好世界"));
        assert_eq!(line.romaji.as_deref(), Some("hello world"));
        let parsed = capstan_core::lyrics::parse_document(&document.ass_preview);
        let line = parsed
            .lines
            .iter()
            .find(|line| line.start == Duration::from_secs(1))
            .unwrap();
        assert_eq!(line.translation.as_deref(), Some("你好世界"));
        assert_eq!(line.romaji.as_deref(), Some("hello world"));
    }

    #[test]
    fn netease_line_level_yromalrc_is_used_when_yrc_parsing_fails() {
        let server = TestServer::start();
        mount_get_json(
            &server,
            "/api/song/lyric/v1",
            json!({
                "code": 200,
                "lrc": {"lyric": "[00:01.00]Hello world"},
                "yromalrc": {"lyric": "[00:01.00]hello world"}
            }),
        );
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let document = service
            .fetch(&candidate(LyricProvider::Netease, "201"))
            .unwrap();

        assert_eq!(
            document.lyrics.lines[0].romaji.as_deref(),
            Some("hello world")
        );
    }

    #[test]
    fn netease_word_translation_wins_over_legacy_translation() {
        let server = TestServer::start();
        mount_get_json(
            &server,
            "/api/song/lyric/v1",
            json!({
                "code": 200,
                "yrc": {"lyric": test_fixtures::YRC_SAMPLE},
                "ytlrc": {"lyric": "[1000,2000](1000,500,0)你好(1500,500,0)世界\n[4000,1000](4000,500,0)下一行"},
                "ytlyric": {"lyric": "[00:01.00]ignored word translation"},
                "tlyric": {"lyric": test_fixtures::TLYRIC_SAMPLE}
            }),
        );
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let document = service
            .fetch(&candidate(LyricProvider::Netease, "201"))
            .unwrap();
        assert!(document.has_translation);
        let line = document
            .lyrics
            .lines
            .iter()
            .find(|line| line.start == Duration::from_secs(1))
            .unwrap();
        assert_eq!(line.translation.as_deref(), Some("你好世界"));
        assert_eq!(line.words.len(), 2);
    }

    #[test]
    fn netease_falls_back_to_lrc_when_yrc_is_malformed() {
        let server = TestServer::start();
        mount_get_json(
            &server,
            "/api/song/lyric/v1",
            json!({
                "code": 200,
                "lrc": {"lyric": test_fixtures::LRC_SAMPLE},
                "yrc": {"lyric": "not yrc"},
                "tlyric": {"lyric": "[99:99.99]wrong"},
                "romalrc": {"lyric": ""}
            }),
        );
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let document = service
            .fetch(&candidate(LyricProvider::Netease, "201"))
            .unwrap();
        assert_eq!(document.source_format, SourceFormat::Lrc);
        assert_eq!(document.lyrics.lines[0].text, "Hello world");
        assert!(!document.has_translation && !document.has_romaji);
    }

    #[test]
    fn kugou_search_keeps_missing_fields_and_fetches_generated_krc() {
        let server = TestServer::start();
        mount_get_json(
            &server,
            "/search",
            test_fixtures::samples()["kugou_search"].clone(),
        );
        Mock::given(method("GET"))
            .and(path("/download"))
            .and(query_param("fmt", "krc"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(
                    json!({
                        "status": 0, "content": test_fixtures::encode_krc(test_fixtures::KRC_BODY)
                    })
                    .to_string(),
                ),
            )
            .mount_sync(&server);
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let results = service.search(&query(), &[LyricProvider::Kugou]);
        assert!(results.errors.is_empty());
        assert_eq!(results.candidates.len(), 2);
        assert_eq!(results.candidates[0].provider_song_id, "301");
        assert_eq!(results.candidates[0].album, None);
        assert_eq!(
            results.candidates[0].duration,
            Some(Duration::from_secs(180))
        );
        assert_eq!(results.candidates[0].score, 85);
        assert_eq!(results.candidates[1].duration, None);
        assert_eq!(results.candidates[1].album, None);
        let document = service.fetch(&results.candidates[0]).unwrap();
        assert_eq!(document.source_format, SourceFormat::Krc);
        assert!(document.has_word_timing);
        assert_eq!(document.lyrics.lines[0].text, "Hello world");
        assert_eq!(
            document.lyrics.lines[0].words[1].start,
            Duration::from_millis(1500)
        );
        assert!(
            server
                .requests()
                .iter()
                .filter(|request| request.url.path() == "/download")
                .all(|request| {
                    request
                        .url
                        .query_pairs()
                        .any(|(key, value)| key == "accesskey" && value == "key301")
                })
        );
    }

    #[test]
    fn kugou_retries_same_candidate_as_lrc_after_krc_failure() {
        let server = TestServer::start();
        Mock::given(method("GET"))
            .and(path("/download"))
            .and(query_param("fmt", "krc"))
            .respond_with(ResponseTemplate::new(500))
            .mount_sync(&server);
        Mock::given(method("GET"))
            .and(path("/download"))
            .and(query_param("fmt", "lrc"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(
                    json!({
                        "status": 0, "content": test_fixtures::encode_lrc(test_fixtures::LRC_SAMPLE)
                    })
                    .to_string(),
                ),
            )
            .mount_sync(&server);
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let document = service
            .fetch(&candidate(LyricProvider::Kugou, "301"))
            .unwrap();
        assert_eq!(document.source_format, SourceFormat::Lrc);
        assert_eq!(document.lyrics.lines[0].text, "Hello world");
        let requests = server.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.url.path() == "/download")
                .count(),
            3
        );
        assert!(
            requests
                .iter()
                .filter(|request| request.url.path() == "/download")
                .all(|request| {
                    request
                        .url
                        .query_pairs()
                        .any(|(key, value)| key == "id" && value == "301")
                })
        );
    }

    #[test]
    fn kugou_search_without_duration_is_a_visible_error_and_sends_nothing() {
        let server = TestServer::start();
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let mut query = query();
        query.duration = None;
        let results = service.search(&query, &[LyricProvider::Kugou]);
        assert!(results.candidates.is_empty());
        assert!(matches!(
            results.errors.as_slice(),
            [(LyricProvider::Kugou, crate::LyricsError::InvalidPayload(_))]
        ));
        assert!(server.requests().is_empty());
    }

    #[test]
    fn search_isolates_failures_and_preserves_requested_provider_order() {
        let server = TestServer::start();
        Mock::given(method("POST"))
            .and(path("/musicu.fcg"))
            .respond_with(ResponseTemplate::new(500))
            .mount_sync(&server);
        mount_json(
            &server,
            "/api/search/get/web",
            test_fixtures::samples()["netease_search"].clone(),
        );
        mount_get_json(
            &server,
            "/search",
            test_fixtures::samples()["kugou_search"].clone(),
        );
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let results = service.search(
            &query(),
            &[
                LyricProvider::Kugou,
                LyricProvider::QqMusic,
                LyricProvider::Netease,
            ],
        );
        assert_eq!(results.errors.len(), 1);
        assert_eq!(results.errors[0].0, LyricProvider::QqMusic);
        assert_eq!(
            results
                .candidates
                .iter()
                .map(|candidate| candidate.provider)
                .collect::<Vec<_>>(),
            [
                LyricProvider::Kugou,
                LyricProvider::Kugou,
                LyricProvider::Netease,
                LyricProvider::Netease
            ]
        );
    }

    #[test]
    fn each_provider_is_capped_at_ten_candidates() {
        let server = TestServer::start();
        let mut payload = test_fixtures::samples()["netease_search"].clone();
        let first = payload["result"]["songs"][0].clone();
        payload["result"]["songs"] = Value::Array(
            (0..12)
                .map(|index| {
                    let mut song = first.clone();
                    song["id"] = json!(1000 + index);
                    song
                })
                .collect(),
        );
        mount_json(&server, "/api/search/get/web", payload);
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        assert_eq!(
            service
                .search(&query(), &[LyricProvider::Netease])
                .candidates
                .len(),
            10
        );
    }

    #[test]
    fn requests_never_send_cookies_or_local_paths() {
        let server = TestServer::start();
        mount_json(
            &server,
            "/musicu.fcg",
            test_fixtures::samples()["qq_search"].clone(),
        );
        mount_json(
            &server,
            "/api/search/get/web",
            test_fixtures::samples()["netease_search"].clone(),
        );
        // 酷狗先查曲库拿音源 hash，再回落到关键词入口，所以这里两个端点都要就位。
        mount_get_json(
            &server,
            "/api/v3/search/song",
            serde_json::json!({"status": 1, "data": {"info": []}}),
        );
        mount_get_json(
            &server,
            "/search",
            test_fixtures::samples()["kugou_search"].clone(),
        );
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let results = service.search(&query(), &LyricProvider::all());
        assert!(results.errors.is_empty());
        let requests = server.requests();
        assert_eq!(requests.len(), 4, "曲库探一次，三家各搜一次");
        for request in requests {
            assert!(!request.headers.contains_key("cookie"));
            let body = String::from_utf8_lossy(&request.body);
            assert!(!body.contains("D:\\") && !body.contains("D:/"));
            assert!(
                !request.url.as_str().contains("D:\\") && !request.url.as_str().contains("D:/")
            );
            if request.url.path() == "/search" {
                assert!(
                    request
                        .url
                        .query_pairs()
                        .any(|(key, value)| key == "album" && value == "Album")
                );
            } else if request.url.path() == "/musicu.fcg" {
                let payload: Value = request.body_json().unwrap();
                assert_eq!(payload["req"]["param"]["album"], "Album");
                assert_eq!(payload["req"]["param"]["duration"], 180_000);
            } else if request.url.path() == "/api/search/get/web" {
                assert!(body.contains("album=Album"));
                assert!(body.contains("duration=180000"));
            }
        }
    }

    #[test]
    fn romaji_supplement_skips_non_japanese_lyrics() {
        let server = TestServer::start();
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let primary = candidate(LyricProvider::QqMusic, "qq");
        let query = query();
        let lyrics = capstan_core::lyrics::Lyrics {
            lines: vec![capstan_core::lyrics::LyricLine {
                start: Duration::ZERO,
                end: Duration::from_secs(1),
                text: "hello world".into(),
                translation: None,
                romaji: None,
                words: Vec::new(),
            }],
            ..Default::default()
        };
        let document = crate::document::build(
            &lyrics,
            SourceFormat::Qrc,
            "QQ 音乐",
            &crate::DocumentMetadata::default(),
        );

        let supplemented = service.supplement_romaji(
            document,
            &primary,
            &query,
            &[LyricProvider::QqMusic, LyricProvider::Netease],
            &crate::RequestControl::new(),
        );

        assert!(supplemented.lyrics.lines[0].romaji.is_none());
        assert!(server.requests().is_empty());
    }

    #[test]
    fn romaji_supplement_fills_only_missing_lines_from_another_provider() {
        let server = TestServer::start();
        mount_json(
            &server,
            "/api/search/get/web",
            json!({
                "code": 200,
                "result": {"songs": [{
                    "id": 909,
                    "name": "Hello",
                    "artists": [{"name": "Artist Two"}],
                    "album": {"name": "Album"},
                    "duration": 180000
                }]}
            }),
        );
        mount_get_json(
            &server,
            "/api/song/lyric/v1",
            json!({
                "code": 200,
                "lrc": {"lyric": "[00:00.00]first\n[00:01.00]東京"},
                "romalrc": {"lyric": "[00:00.00]one\n[00:01.00]two"}
            }),
        );
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let mut primary = candidate(LyricProvider::QqMusic, "qq");
        primary.artists = vec!["Artist One".into(), "Artist Two".into()];
        let query = SearchQuery {
            title: primary.title.clone(),
            artists: primary.artists.clone(),
            album: primary.album.clone(),
            duration: primary.duration,
        };
        let lyrics = capstan_core::lyrics::Lyrics {
            lines: vec![
                capstan_core::lyrics::LyricLine {
                    start: Duration::ZERO,
                    end: Duration::from_secs(1),
                    text: "first".into(),
                    translation: None,
                    romaji: Some("primary".into()),
                    words: Vec::new(),
                },
                capstan_core::lyrics::LyricLine {
                    start: Duration::from_secs(1),
                    end: Duration::from_secs(2),
                    text: "東京".into(),
                    translation: None,
                    romaji: None,
                    words: Vec::new(),
                },
            ],
            ..Default::default()
        };
        let document = crate::document::build(
            &lyrics,
            SourceFormat::Qrc,
            "QQ 音乐",
            &crate::DocumentMetadata::default(),
        );

        let supplemented = service.supplement_romaji(
            document,
            &primary,
            &query,
            &[LyricProvider::QqMusic, LyricProvider::Netease],
            &crate::RequestControl::new(),
        );

        assert_eq!(supplemented.source_format, SourceFormat::Qrc);
        assert_eq!(supplemented.lyrics.lines[0].text, "first");
        assert_eq!(supplemented.lyrics.lines[1].text, "東京");
        assert_eq!(
            supplemented.lyrics.lines[0].romaji.as_deref(),
            Some("primary")
        );
        assert_eq!(supplemented.lyrics.lines[1].romaji.as_deref(), Some("two"));
    }

    #[test]
    fn empty_provider_results_and_empty_lyrics_have_distinct_errors() {
        let server = TestServer::start();
        mount_json(
            &server,
            "/api/search/get/web",
            json!({"code": 200, "result": {"songs": []}}),
        );
        mount_get_json(
            &server,
            "/api/song/lyric/v1",
            json!({"code": 200, "lrc": {"lyric": ""}, "yrc": {"lyric": ""}}),
        );
        let service = super::LyricsService::for_test(Endpoints::for_test(&server.uri()));
        let results = service.search(&query(), &[LyricProvider::Netease]);
        assert!(matches!(
            results.errors.as_slice(),
            [(LyricProvider::Netease, crate::LyricsError::NotFound)]
        ));
        assert!(matches!(
            service.fetch(&candidate(LyricProvider::Netease, "201")),
            Err(crate::LyricsError::NoLyrics)
        ));
    }
}
