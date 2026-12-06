//! WIT 生成类型与宿主 API 类型之间的转换。
//! 从 `lib.rs` 抽出，避免绑定与运行时逻辑继续堆在同一个文件里。

use super::*;

pub(super) fn api_nav_page(page: NavPage) -> ApiNavPage {
    ApiNavPage {
        id: page.id,
        title: page.title,
        icon: page.icon,
    }
}

pub(super) fn api_source_status(status: WitSourceStatus) -> ApiSourceStatus {
    ApiSourceStatus {
        connected: status.connected,
        supports_auth: status.supports_auth,
        summary: status.summary,
        account_name: status.account_name,
        avatar_url: status.avatar_url,
    }
}

pub(super) fn api_media_item(item: WitItem) -> Option<ApiItem> {
    let id = capstan_plugin_api::MediaItemId::parse(item.id).ok()?;
    let kind = match item.kind {
        WitKind::Track => ApiKind::Track,
        WitKind::Album => ApiKind::Album,
        WitKind::Artist => ApiKind::Artist,
        WitKind::Playlist => ApiKind::Playlist,
        WitKind::Folder => ApiKind::Folder,
        WitKind::Radio => ApiKind::Radio,
        WitKind::Unknown => ApiKind::Unknown,
    };
    Some(ApiItem {
        id,
        kind,
        title: item.title,
        subtitle: item.subtitle,
        artist: item.artist,
        album: item.album,
        duration_ms: item.duration_ms,
        cover_url: item.cover_url,
        track_no: item.track_no,
        disc_no: item.disc_no,
        year: item.year,
        format_hint: item.format_hint,
        bitrate_kbps: item.bitrate_kbps,
        is_live: item.is_live,
        extra: item.extra.into_iter().collect(),
    })
}

pub(super) fn api_stream(stream: WitStream) -> ApiStream {
    match stream {
        WitStream::Http(http) => ApiStream::Http(HttpStream {
            url: http.url,
            headers: http.headers,
            format_hint: http.format_hint,
            bitrate_kbps: http.bitrate_kbps,
            duration_ms: http.duration_ms,
            seekable: http.seekable,
            is_live: http.is_live,
            expires_at_unix: http.expires_at_unix,
        }),
        WitStream::Hls(hls) => ApiStream::Hls(HlsStream {
            playlist_url: hls.playlist_url,
            headers: hls.headers,
            is_live: hls.is_live,
        }),
        WitStream::CustomByteStream(custom) => {
            ApiStream::CustomByteStream(capstan_plugin_api::CustomByteStream {
                handle: custom.handle,
                format_hint: custom.format_hint,
                total_len: custom.total_len,
                seekable: custom.seekable,
            })
        }
    }
}

pub(super) type ItemLookup = fn(&mut PluginInstance, &str) -> Result<Option<WitItem>, RuntimeError>;

pub(super) fn unsupported_capability(name: &str) -> RuntimeError {
    RuntimeError::Plugin(format!("插件未导出 {name} 接口"))
}

pub(super) fn media_item_from(item: media_bindings::capstan::plugin::types::MediaItem) -> WitItem {
    use media_bindings::capstan::plugin::types::MediaKind;
    WitItem {
        id: item.id,
        kind: match item.kind {
            MediaKind::Track => WitKind::Track,
            MediaKind::Album => WitKind::Album,
            MediaKind::Artist => WitKind::Artist,
            MediaKind::Playlist => WitKind::Playlist,
            MediaKind::Folder => WitKind::Folder,
            MediaKind::Radio => WitKind::Radio,
            MediaKind::Unknown => WitKind::Unknown,
        },
        title: item.title,
        subtitle: item.subtitle,
        artist: item.artist,
        album: item.album,
        duration_ms: item.duration_ms,
        cover_url: item.cover_url,
        track_no: item.track_no,
        disc_no: item.disc_no,
        year: item.year,
        format_hint: item.format_hint,
        bitrate_kbps: item.bitrate_kbps,
        is_live: item.is_live,
        extra: item.extra,
    }
}

pub(super) fn page_from(page: media_bindings::capstan::plugin::types::Page) -> WitPage {
    WitPage {
        items: page.items.into_iter().map(media_item_from).collect(),
        next_cursor: page.next_cursor,
    }
}

pub(super) fn stream_from(stream: media_bindings::capstan::plugin::types::StreamSpec) -> WitStream {
    use bindings::capstan::plugin::types::{CustomByteStream, HlsStream, HttpStream};
    use media_bindings::capstan::plugin::types::StreamSpec;
    match stream {
        StreamSpec::Http(http) => WitStream::Http(HttpStream {
            url: http.url,
            headers: http.headers,
            format_hint: http.format_hint,
            bitrate_kbps: http.bitrate_kbps,
            duration_ms: http.duration_ms,
            seekable: http.seekable,
            is_live: http.is_live,
            expires_at_unix: http.expires_at_unix,
        }),
        StreamSpec::Hls(hls) => WitStream::Hls(HlsStream {
            playlist_url: hls.playlist_url,
            headers: hls.headers,
            is_live: hls.is_live,
        }),
        StreamSpec::CustomByteStream(custom) => WitStream::CustomByteStream(CustomByteStream {
            handle: custom.handle,
            format_hint: custom.format_hint,
            total_len: custom.total_len,
            seekable: custom.seekable,
        }),
    }
}

pub(super) fn nav_page_from(
    page: ui_bindings::exports::capstan::plugin::ui_contribution::NavPage,
) -> NavPage {
    NavPage {
        id: page.id,
        title: page.title,
        icon: page.icon,
    }
}

pub(super) fn source_status_from(
    status: ui_bindings::exports::capstan::plugin::ui_contribution::SourceStatus,
) -> WitSourceStatus {
    WitSourceStatus {
        connected: status.connected,
        supports_auth: status.supports_auth,
        summary: status.summary,
        account_name: status.account_name,
        avatar_url: status.avatar_url,
    }
}

pub(super) fn page_request_to(
    request: &WitPageRequest,
) -> ui_bindings::exports::capstan::plugin::ui_contribution::PageRequest {
    ui_bindings::exports::capstan::plugin::ui_contribution::PageRequest {
        page_id: request.page_id.clone(),
        cursor: request.cursor.clone(),
        query: request.query.clone(),
    }
}

pub(super) fn block_from(
    block: ui_bindings::exports::capstan::plugin::ui_contribution::Block,
) -> WitBlock {
    use bindings::exports::capstan::plugin::ui_contribution::Action;
    use ui_bindings::exports::capstan::plugin::ui_contribution::BlockKind;
    WitBlock {
        kind: match block.kind {
            BlockKind::Heading => WitBlockKind::Heading,
            BlockKind::Paragraph => WitBlockKind::Paragraph,
            BlockKind::SearchBar => WitBlockKind::SearchBar,
            BlockKind::Shelf => WitBlockKind::Shelf,
            BlockKind::HeroRow => WitBlockKind::HeroRow,
            BlockKind::QuickGrid => WitBlockKind::QuickGrid,
            BlockKind::Tabs => WitBlockKind::Tabs,
            BlockKind::Banner => WitBlockKind::Banner,
            BlockKind::Button => WitBlockKind::Button,
            BlockKind::TrackTable => WitBlockKind::TrackTable,
            BlockKind::CardGrid => WitBlockKind::CardGrid,
            BlockKind::QrCode => WitBlockKind::QrCode,
            BlockKind::Image => WitBlockKind::Image,
        },
        text: block.text,
        item_ids: block.item_ids,
        actions: block
            .actions
            .into_iter()
            .map(|action| Action {
                id: action.id,
                label: action.label,
                primary: action.primary,
            })
            .collect(),
        image_bytes: block.image_bytes,
        poll_interval_ms: block.poll_interval_ms,
    }
}

pub(super) fn probe_info_from(
    info: decoder_bindings::exports::capstan::plugin::audio_decoder::ProbeInfo,
) -> ProbeInfo {
    ProbeInfo {
        format: info.format,
        sample_rate: info.sample_rate,
        channels: info.channels,
    }
}

pub(super) fn decoded_chunk_from(
    chunk: decoder_bindings::exports::capstan::plugin::audio_decoder::DecodedChunk,
) -> DecodedChunk {
    DecodedChunk {
        sample_rate: chunk.sample_rate,
        channels: chunk.channels,
        frames: chunk.frames,
        interleaved_f32: chunk.interleaved_f32,
        is_last: chunk.is_last,
    }
}

pub(super) fn dsp_processor_info_from(
    info: dsp_bindings::exports::capstan::plugin::dsp::ProcessorInfo,
) -> DspProcessorInfo {
    DspProcessorInfo {
        id: info.id,
        name: info.name,
        latency_frames: info.latency_frames,
    }
}

pub(super) fn dsp_parameter_from(
    parameter: dsp_bindings::exports::capstan::plugin::dsp::Parameter,
) -> DspParameter {
    use bindings::exports::capstan::plugin::dsp::ParameterKind;
    use dsp_bindings::exports::capstan::plugin::dsp::ParameterKind as SourceKind;
    DspParameter {
        key: parameter.key,
        label: parameter.label,
        kind: match parameter.kind {
            SourceKind::Float => ParameterKind::Float,
            SourceKind::Integer => ParameterKind::Integer,
            SourceKind::Boolean => ParameterKind::Boolean,
            SourceKind::Choice => ParameterKind::Choice,
        },
        min: parameter.min,
        max: parameter.max,
        default: parameter.default,
        choices: parameter.choices,
    }
}

pub(super) fn lyric_document_from(
    document: lyrics_bindings::exports::capstan::plugin::lyrics_provider::LyricDocument,
) -> LyricDocument {
    use bindings::exports::capstan::plugin::lyrics_provider::{LyricLine, LyricWord};
    LyricDocument {
        lines: document
            .lines
            .into_iter()
            .map(|line| LyricLine {
                start_ms: line.start_ms,
                end_ms: line.end_ms,
                words: line
                    .words
                    .into_iter()
                    .map(|word| LyricWord {
                        start_ms: word.start_ms,
                        end_ms: word.end_ms,
                        text: word.text,
                    })
                    .collect(),
                translation: line.translation,
                romaji: line.romaji,
            })
            .collect(),
        offset_ms: document.offset_ms,
        synced: document.synced,
    }
}

pub(super) fn cover_from(
    cover: metadata_bindings::exports::capstan::plugin::metadata_provider::Cover,
) -> Cover {
    Cover {
        bytes: cover.bytes,
        mime: cover.mime,
    }
}

pub(super) fn tag_completion_from(
    tags: metadata_bindings::exports::capstan::plugin::metadata_provider::TagCompletion,
) -> TagCompletion {
    TagCompletion {
        title: tags.title,
        artist: tags.artist,
        album: tags.album,
        year: tags.year,
    }
}
