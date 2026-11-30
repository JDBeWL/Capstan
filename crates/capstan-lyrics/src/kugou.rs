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

pub(crate) struct KugouCandidate {
    pub candidate: LyricCandidate,
    pub accesskey: String,
}

pub(crate) fn search(
    http: &HttpClient,
    query: &SearchQuery,
    control: &RequestControl,
) -> Result<Vec<KugouCandidate>, LyricsError> {
    let duration = query
        .duration
        .ok_or_else(|| LyricsError::InvalidPayload("酷狗歌词搜索需要曲目时长".into()))?;
    let keyword = search_keyword(query);
    let timelength = duration.as_millis().to_string();
    let mut params = vec![
        ("ver".to_owned(), "1".to_owned()),
        ("man".to_owned(), "yes".to_owned()),
        ("client".to_owned(), "pc".to_owned()),
        ("keyword".to_owned(), keyword),
        ("hash".to_owned(), String::new()),
        ("timelength".to_owned(), timelength),
    ];
    if let Some(album) = &query.album {
        params.push(("album".to_owned(), album.clone()));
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
    let list = response["candidates"].as_array().ok_or_else(|| {
        LyricsError::InvalidPayload("Kugou search response has no candidates".into())
    })?;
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
        let artists = string_value(item, "singer")
            .map(|singer| {
                capstan_core::artist_keys_str(Some(&singer))
                    .into_iter()
                    .filter(|artist| *artist != capstan_core::UNKNOWN_ARTIST)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut candidate = LyricCandidate {
            provider: LyricProvider::Kugou,
            provider_song_id: id,
            title,
            artists,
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
    if candidates.is_empty() {
        Err(LyricsError::NotFound)
    } else {
        candidates.sort_by_key(|item| std::cmp::Reverse(item.candidate.score));
        Ok(candidates)
    }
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
    {
        Ok(lyrics) => from_candidate(lyrics, SourceFormat::Krc, candidate),
        Err(LyricsError::InvalidPayload(_) | LyricsError::NoLyrics | LyricsError::NotFound) => {
            let content = download(http, candidate, accesskey, "lrc", control)?;
            let lyrics = decode_lrc(&content)?;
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
    let text = lyrics_helper::decrypt_krc(content)
        .ok_or_else(|| LyricsError::InvalidPayload("cannot decrypt KRC payload".into()))?;
    let lyrics = parse_helper(&text, lyrics_helper::LyricsRawTypes::Krc)?;
    if lyrics.is_empty() {
        Err(LyricsError::NoLyrics)
    } else {
        Ok(lyrics)
    }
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
