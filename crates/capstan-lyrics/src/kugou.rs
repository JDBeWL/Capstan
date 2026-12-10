use crate::LyricsError;
use crate::document::from_candidate;
use crate::http::{HttpClient, LYRICS_CAP, RequestControl, SEARCH_CAP, business_error};
use crate::normalize::parse_helper;
use crate::provider::{
    LyricCandidate, LyricProvider, SearchQuery, SourceFormat, duration_millis, search_keyword,
    string_value,
};
use base64::Engine;
use capstan_core::lyrics::Lyrics;
use serde_json::Value;
use std::time::Duration;

/// KRC 加密载荷的输入上限，防止压缩炸弹。
const MAX_ENCRYPTED_KRC_BYTES: usize = 512 * 1024;

pub(crate) struct KugouCandidate {
    pub candidate: LyricCandidate,
    pub accesskey: String,
}

/// 一次检索最多试几份音源。同一首歌在酷狗曲库里有多个 hash（原版、试听、LIVE…），
/// 命中的那份才带歌词；试多了只是白等节流，两次足够覆盖常见情形。
const HASH_LOOKUPS: usize = 2;

/// 曲库检索返回的条目。只有 hash 能定位歌词，其余字段用于挑选最像本地曲目的那份。
struct SongHit {
    hash: String,
    title: String,
    artists: Vec<String>,
    duration: Option<Duration>,
}

pub(crate) fn search(
    http: &HttpClient,
    query: &SearchQuery,
    control: &RequestControl,
) -> Result<Vec<KugouCandidate>, LyricsError> {
    let duration = query
        .duration
        .ok_or_else(|| LyricsError::InvalidPayload("酷狗歌词搜索需要曲目时长".into()))?;
    // 主路径先在曲库里找到对应曲目，拿它的音源 hash，再按 hash 取歌词。
    // 歌词接口只对「官方推荐」那一小部分词条建了关键词索引，日文歌、OST、翻唱几乎
    // 只有 UGC 词条，不带 hash 一律返回空数组。不管换什么关键词都搜不到。
    let mut candidates = match by_hash(http, query, duration, control) {
        Ok(items) => items,
        // 曲库那条链路不通时退回关键词，别把整条路堵死；取消与超时必须原样上报，
        // 否则用户点「取消」之后还会多跑一次请求。
        Err(error) if matches!(error, LyricsError::Timeout) => return Err(error),
        Err(_) => Vec::new(),
    };
    if candidates.is_empty() {
        candidates = by_keyword(http, query, duration, control)?;
    }
    if candidates.is_empty() {
        return Err(LyricsError::NotFound);
    }
    candidates.sort_by_key(|item| std::cmp::Reverse(item.candidate.score));
    Ok(candidates)
}

/// 关键词入口。它按歌名整串匹配，带上歌手名就整条对不上，所以只传标题。
fn by_keyword(
    http: &HttpClient,
    query: &SearchQuery,
    duration: Duration,
    control: &RequestControl,
) -> Result<Vec<KugouCandidate>, LyricsError> {
    let title = query.title.trim();
    let keyword = if title.is_empty() {
        search_keyword(query)
    } else {
        title.to_owned()
    };
    request(http, query, &keyword, "", duration, control)
}

/// 按音源 hash 取歌词。曲库条目按与本地曲目的匹配度排序，依次尝试。
fn by_hash(
    http: &HttpClient,
    query: &SearchQuery,
    duration: Duration,
    control: &RequestControl,
) -> Result<Vec<KugouCandidate>, LyricsError> {
    let hits = song_hits(http, query, control)?;
    for hit in rank_hits(&hits, query, duration)
        .into_iter()
        .take(HASH_LOOKUPS)
    {
        let timelength = hit.duration.unwrap_or(duration);
        let found = request(http, query, "", &hit.hash, timelength, control)?;
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// 曲库检索（`api/v3/search/song`）。返回的是音源条目，不是歌词。
fn song_hits(
    http: &HttpClient,
    query: &SearchQuery,
    control: &RequestControl,
) -> Result<Vec<SongHit>, LyricsError> {
    let keyword = search_keyword(query);
    let response: Value = http.json_with_control(
        LyricProvider::Kugou,
        http.client.get(&http.endpoints.kugou_song_search).query(&[
            ("format", "json"),
            ("keyword", keyword.as_str()),
            ("page", "1"),
            ("pagesize", "8"),
            ("showtype", "1"),
        ]),
        SEARCH_CAP,
        control,
    )?;
    if let Some(error) = business_error(&response) {
        return Err(error);
    }
    Ok(song_hits_from(&response))
}

fn song_hits_from(response: &Value) -> Vec<SongHit> {
    let Some(list) = response["data"]["info"].as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|item| {
            Some(SongHit {
                hash: string_value(item, "hash")?,
                title: string_value(item, "songname").unwrap_or_default(),
                artists: artist_list(string_value(item, "singername").as_deref()),
                // 曲库的时长单位是秒，歌词接口是毫秒，这里统一换成 `Duration`。
                duration: item
                    .get("duration")
                    .and_then(Value::as_u64)
                    .map(Duration::from_secs),
            })
        })
        .collect()
}

/// 同一首歌的多份音源按匹配度排序。试听版、翻唱、LIVE 都会被排到后面，
/// 排在前面的那份通常就是原曲。
fn rank_hits<'a>(hits: &'a [SongHit], query: &SearchQuery, fallback: Duration) -> Vec<&'a SongHit> {
    let mut scored: Vec<(u8, &SongHit)> = hits
        .iter()
        .map(|hit| {
            let candidate = LyricCandidate {
                provider: LyricProvider::Kugou,
                provider_song_id: hit.hash.clone(),
                title: hit.title.clone(),
                artists: hit.artists.clone(),
                album: None,
                duration: Some(hit.duration.unwrap_or(fallback)),
                score: 0,
            };
            (crate::r#match::score(query, &candidate), hit)
        })
        .collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, hit)| hit).collect()
}

fn artist_list(singer: Option<&str>) -> Vec<String> {
    singer
        .map(|singer| {
            capstan_core::artist_keys_str(Some(singer))
                .into_iter()
                .filter(|artist| *artist != capstan_core::UNKNOWN_ARTIST)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// 歌词接口。`keyword` 与 `hash` 二选一。有关键词走关键词索引，有 hash 走词条定位。
fn request(
    http: &HttpClient,
    query: &SearchQuery,
    keyword: &str,
    hash: &str,
    timelength: Duration,
    control: &RequestControl,
) -> Result<Vec<KugouCandidate>, LyricsError> {
    let mut params = vec![
        ("ver".to_owned(), "1".to_owned()),
        ("man".to_owned(), "yes".to_owned()),
        ("client".to_owned(), "pc".to_owned()),
        ("hash".to_owned(), hash.to_owned()),
        ("timelength".to_owned(), timelength.as_millis().to_string()),
    ];
    if !keyword.trim().is_empty() {
        params.push(("keyword".to_owned(), keyword.to_owned()));
        // 专辑只在关键词检索里用于收窄，按 hash 定位时没有意义。
        if let Some(album) = &query.album {
            params.push(("album".to_owned(), album.clone()));
        }
    }
    let response: Value = http.json_with_control(
        LyricProvider::Kugou,
        http.client.get(&http.endpoints.kugou_search).query(&params),
        SEARCH_CAP,
        control,
    )?;
    if let Some(error) = business_error(&response) {
        return Err(error);
    }
    if response
        .get("status")
        .and_then(Value::as_i64)
        .is_some_and(|status| !matches!(status, 0 | 200))
    {
        return Err(LyricsError::InvalidPayload(
            "Kugou search returned a business error".into(),
        ));
    }
    let Some(list) = response["candidates"].as_array() else {
        return Ok(Vec::new());
    };
    let mut candidates = Vec::new();
    for item in list.iter().take(10) {
        let Some(id) = string_value(item, "id") else {
            continue;
        };
        let Some(accesskey) = string_value(item, "accesskey") else {
            continue;
        };
        let Some(title) = string_value(item, "song") else {
            continue;
        };
        let mut candidate = LyricCandidate {
            provider: LyricProvider::Kugou,
            provider_song_id: id,
            title,
            artists: artist_list(string_value(item, "singer").as_deref()),
            album: None,
            duration: duration_millis(item, "duration"),
            score: 0,
        };
        candidate.score = crate::r#match::score(query, &candidate);
        candidates.push(KugouCandidate {
            candidate,
            accesskey,
        });
    }
    Ok(candidates)
}

pub(crate) fn fetch(
    http: &HttpClient,
    candidate: &LyricCandidate,
    accesskey: Option<&str>,
    control: &RequestControl,
) -> Result<crate::LyricDocument, LyricsError> {
    if candidate.provider_song_id.is_empty() {
        return Err(LyricsError::InvalidPayload(
            "Kugou candidate has no id".into(),
        ));
    }
    match download(http, candidate, accesskey, "krc", control)
        .and_then(|content| decode_krc(&content))
        .and_then(|lyrics| {
            if crate::normalize::has_substantive_lyrics(
                &lyrics,
                Some(&candidate.title),
                &candidate.artists,
            ) {
                Ok(lyrics)
            } else {
                Err(LyricsError::NoLyrics)
            }
        }) {
        Ok(lyrics) => from_candidate(lyrics, SourceFormat::Krc, candidate),
        Err(LyricsError::InvalidPayload(_) | LyricsError::NoLyrics | LyricsError::NotFound) => {
            let content = download(http, candidate, accesskey, "lrc", control)?;
            let lyrics = decode_lrc(&content)?;
            if !crate::normalize::has_substantive_lyrics(
                &lyrics,
                Some(&candidate.title),
                &candidate.artists,
            ) {
                return Err(LyricsError::NoLyrics);
            }
            from_candidate(lyrics, SourceFormat::Lrc, candidate)
        }
        Err(error) => Err(error),
    }
}

fn download(
    http: &HttpClient,
    candidate: &LyricCandidate,
    accesskey: Option<&str>,
    format: &str,
    control: &RequestControl,
) -> Result<String, LyricsError> {
    let response: Value = http.json_with_control(
        LyricProvider::Kugou,
        http.client.get(&http.endpoints.kugou_download).query(&[
            ("ver", "1"),
            ("client", "pc"),
            ("id", candidate.provider_song_id.as_str()),
            ("accesskey", accesskey.unwrap_or_default()),
            ("charset", "utf8"),
            ("fmt", format),
        ]),
        LYRICS_CAP,
        control,
    )?;
    if let Some(error) = business_error(&response) {
        return Err(error);
    }
    if response
        .get("status")
        .and_then(Value::as_i64)
        .is_some_and(|status| !matches!(status, 0 | 200))
    {
        return Err(LyricsError::InvalidPayload(
            "Kugou download returned a business error".into(),
        ));
    }
    response
        .get("content")
        .and_then(Value::as_str)
        .filter(|content| !content.trim().is_empty())
        .map(str::to_owned)
        .ok_or(LyricsError::NoLyrics)
}

fn decode_krc(content: &str) -> Result<Lyrics, LyricsError> {
    if content.len() > MAX_ENCRYPTED_KRC_BYTES {
        return Err(LyricsError::InvalidPayload(
            "KRC payload exceeds size limit".into(),
        ));
    }
    ensure_krc_output_bounded(content)?;
    let text = lyrics_helper::decrypt_krc(content)
        .ok_or_else(|| LyricsError::InvalidPayload("cannot decrypt KRC payload".into()))?;
    let lyrics = parse_helper(&text, lyrics_helper::LyricsRawTypes::Krc)?;
    if lyrics.is_empty() {
        Err(LyricsError::NoLyrics)
    } else {
        Ok(lyrics)
    }
}

/// KRC 的解密链是 Base64 → 跳过 `krc1` 魔数 → XOR → zlib。`lyrics_helper` 解压时
/// 不带输出上限，所以先按同一流程做一次限量解压，把 zlib 炸弹挡在解密之前。
fn ensure_krc_output_bounded(content: &str) -> Result<(), LyricsError> {
    const MAGIC_LEN: usize = 4;
    const KEY: [u8; 16] = [
        0x40, 0x47, 0x61, 0x77, 0x5e, 0x32, 0x74, 0x47, 0x51, 0x36, 0x31, 0x2d, 0xce, 0xd2, 0x6e,
        0x69,
    ];
    let encrypted = base64::engine::general_purpose::STANDARD
        .decode(content.trim())
        .map_err(|_| LyricsError::InvalidPayload("invalid KRC payload".into()))?;
    let body = encrypted
        .get(MAGIC_LEN..)
        .filter(|body| !body.is_empty())
        .ok_or_else(|| LyricsError::InvalidPayload("truncated KRC payload".into()))?;
    let compressed: Vec<u8> = body
        .iter()
        .zip(KEY.iter().cycle())
        .map(|(byte, key)| byte ^ key)
        .collect();
    crate::decompress::zlib_decompress_limited(
        &compressed,
        crate::decompress::MAX_DECOMPRESSED_LYRICS_BYTES,
    )?;
    Ok(())
}

fn decode_lrc(content: &str) -> Result<Lyrics, LyricsError> {
    if let Ok(lyrics) = parse_helper(content, lyrics_helper::LyricsRawTypes::Lrc)
        && !lyrics.is_empty()
    {
        return Ok(lyrics);
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(content.trim())
        .map_err(|error| {
            LyricsError::InvalidPayload(format!("invalid Kugou LRC payload: {error}"))
        })?;
    let text = String::from_utf8(bytes).map_err(|error| {
        LyricsError::InvalidPayload(format!("invalid Kugou LRC encoding: {error}"))
    })?;
    let lyrics = parse_helper(&text, lyrics_helper::LyricsRawTypes::Lrc)?;
    if lyrics.is_empty() {
        Err(LyricsError::NoLyrics)
    } else {
        Ok(lyrics)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MountExt, TestServer};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    fn query() -> SearchQuery {
        SearchQuery {
            title: "Hello".into(),
            artists: vec!["Artist".into()],
            album: None,
            duration: Some(std::time::Duration::from_secs(180)),
        }
    }

    fn candidate() -> LyricCandidate {
        LyricCandidate {
            provider: LyricProvider::Kugou,
            provider_song_id: "301".into(),
            title: "Hello".into(),
            artists: vec!["Artist".into()],
            album: None,
            duration: Some(std::time::Duration::from_secs(180)),
            score: 0,
        }
    }

    #[test]
    fn live_success_status_accepts_zero_and_two_hundred_for_search_and_download() {
        for status in [0, 200] {
            let server = TestServer::start();
            Mock::given(method("GET"))
                .and(path("/search"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_string(
                        json!({"status": status, "candidates": [{
                            "id": "301", "accesskey": "key", "song": "Hello",
                            "singer": "Artist", "duration": 180000
                        }]})
                        .to_string(),
                    ),
                )
                .mount_sync(&server);
            Mock::given(method("GET"))
                .and(path("/download"))
                .respond_with(ResponseTemplate::new(200).set_body_string(
                    json!({"status": status, "content": "[00:01.00]Hello world"}).to_string(),
                ))
                .mount_sync(&server);
            let http = HttpClient::for_test(&server.uri());
            let found = search(&http, &query(), &RequestControl::new()).unwrap();
            assert_eq!(found[0].candidate.provider_song_id, "301");
            let document = fetch(
                &http,
                &found[0].candidate,
                Some("key"),
                &RequestControl::new(),
            )
            .unwrap();
            assert_eq!(document.source_format, SourceFormat::Lrc);
        }
    }

    #[test]
    fn nonzero_live_status_is_a_business_error_for_search_and_download() {
        let server = TestServer::start();
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(r#"{"status":1,"candidates":[]}"#),
            )
            .mount_sync(&server);
        Mock::given(method("GET"))
            .and(path("/download"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(r#"{"status":1,"content":"ignored"}"#),
            )
            .mount_sync(&server);
        let http = HttpClient::for_test(&server.uri());
        assert!(matches!(
            search(&http, &query(), &RequestControl::new()),
            Err(LyricsError::InvalidPayload(_))
        ));
        assert!(matches!(
            download(
                &http,
                &candidate(),
                Some("key"),
                "lrc",
                &RequestControl::new()
            ),
            Err(LyricsError::InvalidPayload(_))
        ));
    }

    /// 歌词接口只按音源 hash 索引。曲库里 18 秒的试听版排在后面，先试的是时长对得上的
    /// 那份；命中之后不该再去碰关键词入口。
    #[test]
    fn 曲库命中哈希后按哈希取词() {
        let server = TestServer::start();
        Mock::given(method("GET"))
            .and(path("/api/v3/search/song"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                json!({"status": 1, "data": {"info": [
                    {"hash": "short", "duration": 69, "songname": "Hello", "singername": "Artist"},
                    {"hash": "full", "duration": 180, "songname": "Hello", "singername": "Artist"}
                ]}})
                .to_string(),
            ))
            .mount_sync(&server);
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(|request: &wiremock::Request| {
                let hash = request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "hash")
                    .map(|(_, value)| value.into_owned())
                    .unwrap_or_default();
                let body = if hash == "full" {
                    json!({"status": 200, "candidates": [{
                        "id": "302", "accesskey": "key", "song": "Hello",
                        "singer": "Artist", "duration": 180000
                    }]})
                } else {
                    json!({"status": 200, "candidates": []})
                };
                ResponseTemplate::new(200).set_body_string(body.to_string())
            })
            .mount_sync(&server);

        let http = HttpClient::for_test(&server.uri());
        let found = search(&http, &query(), &RequestControl::new()).unwrap();
        assert_eq!(found[0].candidate.provider_song_id, "302");

        let requests = server.requests();
        let lyric_queries: Vec<String> = requests
            .iter()
            .filter(|request| request.url.path() == "/search")
            .map(|request| request.url.query().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(lyric_queries.len(), 1, "第一份音源就命中，不该再试别的");
        assert!(
            lyric_queries[0].contains("hash=full"),
            "时长为 180 s 的那份才是原曲：{}",
            lyric_queries[0]
        );
    }

    /// 关键词入口按歌名整串匹配，带上歌手名就一条都对不上。回落到它时必须只传歌名。
    #[test]
    fn 关键词回落只传歌名() {
        let server = TestServer::start();
        Mock::given(method("GET"))
            .and(path("/api/v3/search/song"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(json!({"status": 1, "data": {"info": []}}).to_string()),
            )
            .mount_sync(&server);
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(test_fixtures_sample().to_string()),
            )
            .mount_sync(&server);

        let http = HttpClient::for_test(&server.uri());
        let found = search(&http, &query(), &RequestControl::new()).unwrap();
        assert_eq!(found.len(), 2);

        let requests = server.requests();
        let keyword = requests
            .iter()
            .find(|request| request.url.path() == "/search")
            .and_then(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "keyword")
                    .map(|(_, value)| value.into_owned())
            })
            .expect("关键词入口必须带 keyword");
        assert_eq!(keyword, "Hello", "带歌手名会整串对不上：{keyword}");
    }

    fn test_fixtures_sample() -> serde_json::Value {
        json!({"status": 200, "candidates": [
            {"id": "301", "accesskey": "k1", "song": "Hello", "singer": "Artist", "duration": 180000},
            {"id": "302", "accesskey": "k2", "song": "Hello", "singer": "Other", "duration": 180000}
        ]})
    }

    #[test]
    fn 曲库条目的秒数换成时长() {
        let hits = song_hits_from(&json!({"data": {"info": [
            {"hash": "abc", "duration": 261, "songname": "夜に駆ける", "singername": "YOASOBI"},
            {"songname": "没有哈希的条目不算数"}
        ]}}));
        assert_eq!(hits.len(), 1, "没有 hash 的条目定位不到歌词");
        assert_eq!(hits[0].duration, Some(Duration::from_secs(261)));
        assert_eq!(hits[0].artists, ["YOASOBI"]);
        assert!(song_hits_from(&json!({"data": {}})).is_empty());
    }

    /// 高压缩比的 KRC 正文在解密前必须被拦下，不能等 `read_to_end` 把整段膨胀完。
    #[test]
    fn decompression_bomb_is_rejected_before_krc_decryption() {
        let body = "a".repeat(17 * 1024 * 1024);
        let encoded = crate::test_fixtures::encode_krc(&body);
        assert!(
            encoded.len() < MAX_ENCRYPTED_KRC_BYTES,
            "压缩后仍应小于密文上限"
        );
        assert!(matches!(
            super::decode_krc(&encoded),
            Err(LyricsError::InvalidPayload(_))
        ));
    }

    #[test]
    fn generated_krc_fixture_decrypts_to_absolute_words() {
        let encoded = crate::test_fixtures::encode_krc(crate::test_fixtures::KRC_BODY);
        let lyrics = super::decode_krc(&encoded).unwrap();
        assert_eq!(lyrics.lines[0].text, "Hello world");
        assert_eq!(
            lyrics.lines[0].words[1].start,
            std::time::Duration::from_millis(1500)
        );
    }
}
