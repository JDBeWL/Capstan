use crate::LyricsError;
use crate::document::from_candidate;
use crate::http::{HttpClient, LYRICS_CAP, RequestControl, SEARCH_CAP, business_error};
use crate::normalize::parse_helper;
use crate::provider::{
    LyricCandidate, LyricProvider, SearchQuery, SourceFormat, duration_millis, names,
    search_keyword, string_value,
};
use capstan_core::lyrics::Lyrics;
use serde_json::Value;

pub(crate) fn search(
    http: &HttpClient,
    query: &SearchQuery,
    control: &RequestControl,
) -> Result<Vec<LyricCandidate>, LyricsError> {
    let mut form = vec![
        ("s", search_keyword(query)),
        ("type", "1".into()),
        ("offset", "0".into()),
        ("limit", "10".into()),
        ("total", "true".into()),
    ];
    if let Some(album) = &query.album {
        form.push(("album", album.clone()));
    }
    if let Some(duration) = query.duration {
        form.push(("duration", duration.as_millis().to_string()));
    }
    let response: Value = http.json_with_control(
        LyricProvider::Netease,
        http.client
            .post(&http.endpoints.netease_search)
            .header(reqwest::header::REFERER, "https://music.163.com/")
            .form(&form),
        SEARCH_CAP,
        control,
    )?;
    if let Some(error) = business_error(&response) {
        return Err(error);
    }
    if response
        .get("code")
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 200 && code != 0)
    {
        return Err(LyricsError::InvalidPayload(
            "Netease search returned a business error".into(),
        ));
    }
    let list = response["result"]["songs"].as_array().ok_or_else(|| {
        LyricsError::InvalidPayload("Netease search response has no songs".into())
    })?;
    let mut candidates = Vec::new();
    for song in list.iter().take(10) {
        let Some(id) = string_value(song, "id") else {
            continue;
        };
        let Some(title) = string_value(song, "name") else {
            continue;
        };
        let mut candidate = LyricCandidate {
            provider: LyricProvider::Netease,
            provider_song_id: id,
            title,
            artists: names(song, "artists"),
            album: string_value(&song["album"], "name"),
            duration: duration_millis(song, "duration"),
            score: 0,
        };
        candidate.score = crate::r#match::score(query, &candidate);
        candidates.push(candidate);
    }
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
    let response: Value = http.json_with_control(
        LyricProvider::Netease,
        http.client
            .get(&http.endpoints.netease_lyric)
            .header(reqwest::header::REFERER, "https://music.163.com/")
            .query(&[
                ("id", candidate.provider_song_id.as_str()),
                ("lv", "-1"),
                ("kv", "-1"),
                ("tv", "-1"),
                ("rv", "-1"),
                ("yv", "-1"),
                ("ytv", "-1"),
                ("yrv", "-1"),
            ]),
        LYRICS_CAP,
        control,
    )?;
    if let Some(error) = business_error(&response) {
        return Err(error);
    }
    if response
        .get("code")
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 200 && code != 0)
    {
        return Err(LyricsError::InvalidPayload(
            "Netease lyric request returned a business error".into(),
        ));
    }

    if response.get("nolyric").and_then(Value::as_bool) == Some(true)
        || response.get("pureMusic").and_then(Value::as_bool) == Some(true)
    {
        return Err(LyricsError::NoLyrics);
    }

    let mut source_format = SourceFormat::Yrc;
    let mut original = field_lyrics(&response, "yrc", true);
    if original.as_ref().is_none_or(Lyrics::is_empty) {
        source_format = SourceFormat::Lrc;
        original = field_lyrics(&response, "lrc", false);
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

    let translation = field_lyrics(&response, "ytlrc", true)
        .or_else(|| field_lyrics(&response, "ytlyric", true))
        .or_else(|| field_lyrics(&response, "tlyric", false));
    if let Some(translation) = translation {
        crate::romanize::align(
            &mut lyrics,
            &translation,
            crate::romanize::AuxiliaryRole::Translation,
        );
    }
    let romaji = field_lyrics(&response, "yromalrc", true)
        .or_else(|| field_lyrics(&response, "yromalrc", false))
        .or_else(|| field_lyrics(&response, "romalrc", false));
    if let Some(romaji) = romaji {
        crate::romanize::align(&mut lyrics, &romaji, crate::romanize::AuxiliaryRole::Romaji);
    }
    from_candidate(lyrics, source_format, candidate)
}

fn field_lyrics(response: &Value, key: &str, word_timed: bool) -> Option<Lyrics> {
    let text = response.get(key)?.get("lyric")?.as_str()?;
    if text.trim().is_empty() {
        return None;
    }
    let format = if word_timed {
        lyrics_helper::LyricsRawTypes::Yrc
    } else {
        lyrics_helper::LyricsRawTypes::Lrc
    };
    let lyrics = parse_helper(text, format).ok()?;
    (!lyrics.is_empty()).then_some(lyrics)
}

#[cfg(test)]
mod tests {
    #[test]
    fn yrc_fixture_has_absolute_word_times() {
        let parsed = lyrics_helper::parse(
            crate::test_fixtures::YRC_SAMPLE,
            lyrics_helper::LyricsRawTypes::Yrc,
        )
        .unwrap();
        let lyrics = crate::normalize::from_helper(&parsed);
        assert!(lyrics.lines.iter().any(|line| line.words.len() > 1));
    }
}
