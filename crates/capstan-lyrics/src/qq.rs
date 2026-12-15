use crate::LyricsError;
use crate::document::from_candidate;
use crate::http::{HttpClient, LYRICS_CAP, RequestControl, SEARCH_CAP, business_error};
use crate::normalize::parse_helper;
use crate::provider::{
    LyricCandidate, LyricProvider, SearchQuery, SourceFormat, duration_seconds, names,
    search_keyword, string_value,
};
use base64::Engine;
use capstan_core::lyrics::Lyrics;
use lyrics_helper::parsers::xml_utils::{XmlNode, create};
use serde_json::{Value, json};

/// QRC 压缩载荷的输入上限（base64 文本长度）。再大基本只能是恶意构造的炸弹。
const MAX_ENCRYPTED_QRC_BYTES: usize = 256 * 1024;

pub(crate) fn search(
    http: &HttpClient,
    query: &SearchQuery,
    control: &RequestControl,
) -> Result<Vec<LyricCandidate>, LyricsError> {
    let mut param = serde_json::Map::new();
    param.insert("query".into(), json!(search_keyword(query)));
    param.insert("page_num".into(), json!(1));
    param.insert("num_per_page".into(), json!(10));
    param.insert("search_type".into(), json!(0));
    param.insert("remoteplace".into(), json!("txt.newclient.top"));
    param.insert("searchid".into(), json!(""));
    param.insert("grp".into(), json!(1));
    if let Some(album) = &query.album {
        param.insert("album".into(), json!(album));
    }
    if let Some(duration) = query.duration {
        param.insert("duration".into(), json!(duration.as_millis()));
    }
    let payload = json!({
        // `ct: 24` 匿名搜索会被服务端静默过滤为空列表，`ct: 26` 保持返回完整曲目结果。
        "comm": {"ct": 26, "cv": 0},
        "req": {
            "method": "DoSearchForQQMusicDesktop",
            "module": "music.search.SearchCgiService",
            "param": param,
        }
    });
    let response: Value = http.json_with_control(
        LyricProvider::QqMusic,
        http.client
            .post(&http.endpoints.qq_music_search)
            .header(reqwest::header::REFERER, "https://y.qq.com/")
            .json(&payload),
        SEARCH_CAP,
        control,
    )?;
    if let Some(error) = business_error(&response["req"]) {
        return Err(error);
    }
    let list = response["req"]["data"]["body"]["song"]["list"]
        .as_array()
        .ok_or_else(|| LyricsError::InvalidPayload("QQ search response has no song list".into()))?;
    let mut candidates = Vec::new();
    for song in list.iter().take(10) {
        let Some(id) = string_value(song, "id").or_else(|| string_value(song, "mid")) else {
            continue;
        };
        let Some(title) = string_value(song, "name") else {
            continue;
        };
        let candidate = LyricCandidate {
            provider: LyricProvider::QqMusic,
            provider_song_id: id,
            title,
            artists: names(song, "singer"),
            album: string_value(&song["album"], "name"),
            duration: duration_seconds(song, "interval"),
            score: 0,
        };
        let mut candidate = candidate;
        candidate.score = crate::r#match::score(query, &candidate);
        candidates.push(candidate);
    }
    if candidates.is_empty() {
        candidates = fallback_search(http, query, control)?;
    }
    finish_search(candidates)
}

fn fallback_search(
    http: &HttpClient,
    query: &SearchQuery,
    control: &RequestControl,
) -> Result<Vec<LyricCandidate>, LyricsError> {
    let response: Value = http.json_with_control(
        LyricProvider::QqMusic,
        http.client
            .get(&http.endpoints.qq_search_fallback)
            .header(reqwest::header::REFERER, "https://y.qq.com/")
            .query(&[
                ("w", search_keyword(query)),
                ("format", "json".into()),
                ("n", "10".into()),
                ("p", "1".into()),
                ("t", "0".into()),
                ("remoteplace", "txt.yqq.song".into()),
                ("platform", "yqq.json".into()),
            ]),
        SEARCH_CAP,
        control,
    )?;
    if let Some(error) = business_error(&response) {
        return Err(error);
    }
    let list = [
        &response["data"]["song"]["list"],
        &response["data"]["song"]["itemlist"],
        &response["song"]["itemlist"],
    ]
    .into_iter()
    .find_map(Value::as_array)
    .ok_or_else(|| LyricsError::InvalidPayload("QQ fallback search has no song list".into()))?;
    let mut candidates = Vec::new();
    for song in list.iter().take(10) {
        let Some(id) = string_value(song, "songid").or_else(|| string_value(song, "songmid"))
        else {
            continue;
        };
        let Some(title) = string_value(song, "songname") else {
            continue;
        };
        let artists = match &song["singer"] {
            Value::String(singer) if !singer.trim().is_empty() => vec![singer.clone()],
            Value::Array(singers) => singers
                .iter()
                .filter_map(|singer| string_value(singer, "name"))
                .collect(),
            _ => Vec::new(),
        };
        let mut candidate = LyricCandidate {
            provider: LyricProvider::QqMusic,
            provider_song_id: id,
            title,
            artists,
            album: string_value(song, "albumname"),
            duration: duration_seconds(song, "interval"),
            score: 0,
        };
        candidate.score = crate::r#match::score(query, &candidate);
        candidates.push(candidate);
    }
    Ok(candidates)
}

fn finish_search(mut candidates: Vec<LyricCandidate>) -> Result<Vec<LyricCandidate>, LyricsError> {
    if candidates.is_empty() {
        Err(LyricsError::NotFound)
    } else {
        candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.score));
        Ok(candidates)
    }
}

pub(crate) fn fetch(
    http: &HttpClient,
    candidate: &LyricCandidate,
    control: &RequestControl,
) -> Result<crate::LyricDocument, LyricsError> {
    let id = candidate.provider_song_id.as_str();
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(LyricsError::InvalidPayload(
            "QQ lyrics require a numeric song id".into(),
        ));
    }
    let bytes = http.bytes_with_control(
        LyricProvider::QqMusic,
        http.client
            .post(&http.endpoints.qq_lyric_download)
            .header(reqwest::header::REFERER, "https://y.qq.com/")
            .form(&[
                ("version", "15"),
                ("miniversion", "100"),
                ("lrctype", "4"),
                ("musicid", id),
            ]),
        LYRICS_CAP,
        control,
    )?;
    let xml = String::from_utf8(bytes)
        .map_err(|error| LyricsError::InvalidPayload(format!("invalid QQ QRC XML: {error}")))?;
    if contains_forbidden_xml(&xml) {
        return Err(forbidden_xml_error());
    }
    let envelope = parse_qrc_envelope(&xml).unwrap_or_default();

    let mut original = None;
    let mut source_format = SourceFormat::Qrc;
    if let Some(text) = envelope
        .content
        .as_deref()
        .filter(|text| !text.trim().is_empty())
        .and_then(decrypt_qrc_bounded)
    {
        if contains_forbidden_xml(&text) {
            return Err(forbidden_xml_error());
        }
        let text = if looks_like_xml(&text) {
            extract_qrc_xml(&text).unwrap_or_default()
        } else {
            text
        };
        if let Ok(lyrics) = parse_helper(&text, lyrics_helper::LyricsRawTypes::Qrc)
            && !lyrics.is_empty()
        {
            original = Some(lyrics);
        }
    }
    if original.is_none() {
        source_format = SourceFormat::Lrc;
        let fallback: Value = http.json_with_control(
            LyricProvider::QqMusic,
            http.client
                .get(&http.endpoints.qq_lrc)
                .header(reqwest::header::REFERER, "https://y.qq.com/")
                .query(&[("musicid", id), ("format", "json"), ("nobase64", "1")]),
            LYRICS_CAP,
            control,
        )?;
        let lyric = fallback
            .get("lyric")
            .or_else(|| fallback.get("content"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let lyrics = decode_lrc_payload(lyric)?;
        if lyrics.is_empty() {
            return Err(LyricsError::NoLyrics);
        }
        original = Some(lyrics);
    }

    let mut lyrics = original
        .filter(|lyrics| {
            !lyrics.is_empty()
                && crate::normalize::has_substantive_lyrics(
                    lyrics,
                    Some(&candidate.title),
                    &candidate.artists,
                )
        })
        .ok_or(LyricsError::NoLyrics)?;
    if let Some(translation) = envelope
        .translation
        .as_deref()
        .and_then(|text| parse_auxiliary(text, false))
    {
        crate::romanize::align(
            &mut lyrics,
            &translation,
            crate::romanize::AuxiliaryRole::Translation,
        );
    }
    if let Some(romaji) = envelope
        .romaji
        .as_deref()
        .and_then(|text| parse_auxiliary(text, true))
    {
        crate::romanize::align(&mut lyrics, &romaji, crate::romanize::AuxiliaryRole::Romaji);
    }
    from_candidate(lyrics, source_format, candidate)
}

#[derive(Default)]
struct QrcEnvelope {
    content: Option<String>,
    translation: Option<String>,
    romaji: Option<String>,
}

fn parse_qrc_envelope(xml: &str) -> Result<QrcEnvelope, LyricsError> {
    if contains_forbidden_xml(xml) {
        return Err(forbidden_xml_error());
    }
    let trimmed = xml.trim();
    let xml = trimmed
        .strip_prefix("<!--")
        .and_then(|text| text.strip_suffix("-->"))
        .unwrap_or(trimmed);
    let document =
        create(xml).ok_or_else(|| LyricsError::InvalidPayload("invalid QRC XML".into()))?;
    Ok(QrcEnvelope {
        content: find_xml_text(&document, "content"),
        translation: find_xml_text(&document, "contentts"),
        romaji: find_xml_text(&document, "contentroma"),
    })
}

fn find_xml_text(node: &XmlNode, name: &str) -> Option<String> {
    if node.name.eq_ignore_ascii_case(name) {
        return Some(node.inner_text());
    }
    node.children
        .iter()
        .find_map(|child| find_xml_text(child, name))
}

fn decode_lrc_payload(raw: &str) -> Result<Lyrics, LyricsError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Lyrics::default());
    }
    let parsed_plain = parse_helper(raw, lyrics_helper::LyricsRawTypes::Lrc);
    if let Ok(lyrics) = &parsed_plain
        && !lyrics.is_empty()
    {
        return Ok(lyrics.clone());
    }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(trimmed) else {
        // 仅含 `[ti:...]` 等标签头的纯音乐明文 LRC 解析为空，不得再走 Base64 报错为格式无效。
        if parsed_plain.is_ok() && trimmed.contains('[') {
            return Ok(Lyrics::default());
        }
        return Err(LyricsError::InvalidPayload(
            "invalid QQ LRC payload: neither plain LRC nor valid base64".into(),
        ));
    };
    let text = String::from_utf8(bytes).unwrap_or_else(|error| {
        encoding_rs::GB18030
            .decode_without_bom_handling(error.as_bytes())
            .0
            .into_owned()
    });
    parse_helper(&text, lyrics_helper::LyricsRawTypes::Lrc)
}

/// 解开 QRC 压缩载荷并校验解压结果上限。
///
/// QRC 载荷依次经过十六进制解码、3DES 解密与 zlib 解压。这里用带输出上限的
/// 本实现替代 `lyrics_helper::decrypt_qrc`，避免恶意高压缩比载荷在读入内存后
/// 才被判断超限。
fn decrypt_qrc_bounded(raw: &str) -> Option<String> {
    if raw.len() > MAX_ENCRYPTED_QRC_BYTES {
        return None;
    }
    crate::decompress::qrc_decrypt_limited(raw).ok()
}

fn parse_auxiliary(raw: &str, encrypted: bool) -> Option<Lyrics> {
    let text = if encrypted {
        decrypt_qrc_bounded(raw)?
    } else {
        raw.to_owned()
    };
    let text = if looks_like_xml(&text) {
        extract_qrc_xml(&text).ok()?
    } else {
        text
    };
    let format = if encrypted {
        lyrics_helper::LyricsRawTypes::Qrc
    } else {
        lyrics_helper::LyricsRawTypes::Lrc
    };
    let lyrics = parse_helper(&text, format).ok()?;
    (!lyrics.is_empty()).then_some(lyrics)
}

fn looks_like_xml(text: &str) -> bool {
    text.trim_start().starts_with('<')
}

fn contains_forbidden_xml(xml: &str) -> bool {
    let uppercase = xml.to_ascii_uppercase();
    uppercase.contains("<!DOCTYPE") || uppercase.contains("<!ENTITY")
}

fn forbidden_xml_error() -> LyricsError {
    LyricsError::InvalidPayload("QRC XML contains a forbidden DTD or ENTITY".into())
}

fn extract_qrc_xml(xml: &str) -> Result<String, LyricsError> {
    if contains_forbidden_xml(xml) {
        return Err(forbidden_xml_error());
    }
    let document =
        create(xml).ok_or_else(|| LyricsError::InvalidPayload("invalid QRC XML".into()))?;
    find_lyric_content(&document)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| LyricsError::InvalidPayload("QRC XML has no LyricContent".into()))
}

fn find_lyric_content(node: &XmlNode) -> Option<String> {
    if node.name.eq_ignore_ascii_case("LyricContent") {
        return Some(node.inner_text());
    }
    if node.name.starts_with("Lyric_")
        && let Some(content) = node.attribute("LyricContent")
    {
        return Some(content.to_owned());
    }
    node.children.iter().find_map(find_lyric_content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MountExt, TestServer};
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    fn query() -> SearchQuery {
        SearchQuery {
            title: "Hello".into(),
            artists: vec!["Artist".into()],
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(180)),
        }
    }

    fn candidate() -> LyricCandidate {
        LyricCandidate {
            provider: LyricProvider::QqMusic,
            provider_song_id: "718475".into(),
            title: "Hello".into(),
            artists: vec!["Artist".into()],
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(181)),
            score: 0,
        }
    }

    #[test]
    fn empty_primary_search_falls_back_and_maps_anonymous_fields() {
        let server = TestServer::start();
        Mock::given(method("POST"))
            .and(path("/musicu.fcg"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"req":{"code":0,"data":{"body":{"song":{"list":[]}}}}}"#),
            )
            .mount_sync(&server);
        Mock::given(method("GET"))
            .and(path("/search_for_qq_cp"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"code":0,"data":{"song":{"list":[{
                    "songid":718475,"songmid":"0027oMO61wWi55","songname":"Hello",
                    "singer":[{"name":"Artist"}],"albumname":"Album","interval":181
                }]}}}"#,
            ))
            .mount_sync(&server);
        let http = HttpClient::for_test(&server.uri());
        let candidates = search(&http, &query(), &RequestControl::new()).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].provider_song_id, "718475");
        assert_eq!(candidates[0].title, "Hello");
        assert_eq!(candidates[0].artists, ["Artist"]);
        assert_eq!(candidates[0].album.as_deref(), Some("Album"));
        assert_eq!(candidates[0].duration, Some(Duration::from_secs(181)));
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        let fallback = requests
            .iter()
            .find(|request| request.url.path() == "/search_for_qq_cp")
            .unwrap();
        let params: std::collections::HashMap<_, _> =
            fallback.url.query_pairs().into_owned().collect();
        for key in ["w", "format", "n", "p", "t", "remoteplace", "platform"] {
            assert!(params.contains_key(key), "missing {key}");
        }
        assert_eq!(params["format"], "json");
        assert_eq!(params["n"], "10");
        assert_eq!(params["remoteplace"], "txt.yqq.song");
        assert_eq!(params["platform"], "yqq.json");
        let primary = requests
            .iter()
            .find(|request| request.url.path() == "/musicu.fcg")
            .unwrap();
        let payload: Value = primary.body_json().unwrap();
        assert_eq!(payload["comm"]["ct"], 26);
        let params = &payload["req"]["param"];
        assert_eq!(params["page_num"], 1);
        assert!(params.get("page_no").is_none());
        assert_eq!(params["remoteplace"], "txt.newclient.top");
        assert_eq!(params["searchid"], "");
        assert_eq!(params["grp"], 1);
    }

    #[test]
    fn xml_wrapped_qrc_fetch_decrypts_words_translation_and_romaji() {
        let server = TestServer::start();
        let encrypted = "25aed4780cb1848b0b702a30b7ba3d7a235b496547086a82e7671334ea79daa54360caecfe39958c4dac9d5451bcb5ac5637ce985fc17286417a0db3427d21d3e8c45c13123f9f655e4fb4d07a65b3f0b320584cbc5614b33e9609773d8a14f431bfeb5a094289b0";
        let romaji = "25aed4780cb1848b0b702a30b7ba3d7a235b496547086a82e7671334ea79daa54360caecfe39958c4dac9d5451bcb5ac5637ce985fc17286417a0db3427d21d3e8c45c13123f9f655e4fb4d07a65b3f0b320584cbc5614b33e9609773d8a14f431bfeb5a094289b0";
        let xml = format!(
            "<!--<QrcInfos><Lyric_1><content><![CDATA[{encrypted}]]></content>\
<contentts><![CDATA[[00:00.00]你好]]></contentts>\
<contentroma><![CDATA[{romaji}]]></contentroma></Lyric_1></QrcInfos>-->"
        );
        Mock::given(method("POST"))
            .and(path("/qqmusic/fcgi-bin/lyric_download.fcg"))
            .respond_with(ResponseTemplate::new(200).set_body_string(xml.clone()))
            .mount_sync(&server);
        let http = HttpClient::for_test(&server.uri());
        let document = fetch(&http, &candidate(), &RequestControl::new()).unwrap();
        assert_eq!(document.source_format, SourceFormat::Qrc);
        assert!(document.has_word_timing);
        assert_eq!(document.lyrics.lines[0].text, "Hi there");
        assert_eq!(
            document.lyrics.lines[0].translation.as_deref(),
            Some("你好")
        );
        assert_eq!(document.lyrics.lines[0].romaji.as_deref(), Some("Hi there"));
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let body = String::from_utf8_lossy(&requests[0].body);
        for field in [
            "version=15",
            "miniversion=100",
            "lrctype=4",
            "musicid=718475",
        ] {
            assert!(body.contains(field), "missing form field {field}: {body}");
        }
        assert!(!body.contains("songmid"));
    }

    #[test]
    fn qrc_payload_beyond_input_cap_is_dropped() {
        let oversized = "ab".repeat(MAX_ENCRYPTED_QRC_BYTES / 2 + 1);
        assert!(super::decrypt_qrc_bounded(&oversized).is_none());
    }

    #[test]
    fn qrc_sample_decrypts_within_the_size_limit() {
        assert!(super::decrypt_qrc_bounded(crate::test_fixtures::QRC_SAMPLE).is_some());
    }

    #[test]
    fn base64_gb18030_lrc_is_decoded_after_utf8_fails() {
        let lyrics =
            super::decode_lrc_payload("WzAwOjAxLjAwXcTjusPKwL3nClswMDowNC4wMF3PwtK70NA=").unwrap();
        assert_eq!(lyrics.lines[0].text, "你好世界");
        assert_eq!(lyrics.lines[1].text, "下一行");
    }

    #[test]
    fn qrc_xml_is_safely_extracted() {
        let xml = r#"<?xml version="1.0"?><QrcInfos><Lyric_1 LyricContent="[0,1000]Hi(0,500) there(500,500)"/></QrcInfos>"#;
        assert_eq!(
            super::extract_qrc_xml(xml).unwrap(),
            "[0,1000]Hi(0,500) there(500,500)"
        );
    }

    #[test]
    fn qrc_xml_rejects_dtd_and_entities() {
        for xml in [
            r#"<!DOCTYPE qrc [<!ENTITY x "boom">]><QrcInfos><Lyric_1 LyricContent="&x;"/></QrcInfos>"#,
            r#"<!ENTITY x "boom"><QrcInfos/>"#,
        ] {
            assert!(matches!(
                super::extract_qrc_xml(xml),
                Err(LyricsError::InvalidPayload(_))
            ));
        }
    }

    #[test]
    fn metadata_only_plain_lrc_is_empty_not_invalid_payload() {
        let lyrics = super::decode_lrc_payload("[ti:Instrumental]\n[ar:Artist]\n[offset:0]")
            .expect("仅含标签头的明文 LRC 应归类为无歌词而非格式无效");
        assert!(lyrics.is_empty());
    }

    #[test]
    fn real_qq_command_envelope_with_malformed_miniversion_tag_parses() {
        let xml = format!(
            "<!--\n<command-lable-xwl78-qq-music>\n\
            <cmd value=\"1031\" verson=\"4\"><miniversion=\"1\" /><result>0</result>\
            <lyric musicid=\"711805585\">\
            <content><![CDATA[{}]]></content>\
            <contentts><![CDATA[[00:00.00]你好]]></contentts>\
            <contentroma><![CDATA[{}]]></contentroma>\
            </lyric></cmd>\n</command-lable-xwl78-qq-music>\n-->",
            crate::test_fixtures::QRC_SAMPLE,
            crate::test_fixtures::QRC_SAMPLE,
        );
        let envelope = super::parse_qrc_envelope(&xml).unwrap();
        assert_eq!(
            envelope.content.as_deref(),
            Some(crate::test_fixtures::QRC_SAMPLE)
        );
        assert_eq!(envelope.translation.as_deref(), Some("[00:00.00]你好"));
        assert_eq!(
            envelope.romaji.as_deref(),
            Some(crate::test_fixtures::QRC_SAMPLE)
        );
    }
}
