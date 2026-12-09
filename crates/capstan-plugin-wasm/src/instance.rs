//! 一次已实例化的插件及其导出调用封装，以及 WIT 块到宿主 UI 块的转换。

use super::*;

/// 一次已实例化的插件。所有导出调用均附带 epoch 超时守卫与错误映射。
/// 能力句柄按组件实际导出可选加载，缺失能力返回 unsupported。
pub struct PluginInstance {
    pub store: Store<HostState>,
    pub(super) media: Option<media_bindings::MediaSourcePlugin>,
    pub(super) decoder: Option<decoder_bindings::AudioDecoderPlugin>,
    pub(super) dsp: Option<dsp_bindings::DspPlugin>,
    pub(super) lyrics: Option<lyrics_bindings::LyricsProviderPlugin>,
    pub(super) metadata: Option<metadata_bindings::MetadataProviderPlugin>,
    pub(super) ui: Option<ui_bindings::UiContributionPlugin>,
    pub(super) events: Option<events_bindings::EventsPlugin>,
    pub(super) timeout: Duration,
    /// 整次复合操作（如页面渲染）的总截止时间；`None` 时每次导出各用一份完整预算。
    pub(super) deadline: Option<Instant>,
    /// 与运行时共享的活跃调用门闩，只在导出调用执行期间唤醒 epoch ticker。
    pub(super) epoch_gate: Arc<EpochGate>,
}

impl PluginInstance {
    // --- media-source ---

    pub fn list_roots(&mut self) -> Result<Vec<WitItem>, RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_list_roots(&mut self.store)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|items| items.into_iter().map(media_item_from).collect())
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn browse(
        &mut self,
        node_id: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<WitPage, RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_browse(&mut self.store, node_id, cursor, limit)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(page_from)
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn search(
        &mut self,
        query: &str,
        scope: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<WitPage, RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_search(&mut self.store, query, scope, cursor, limit)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(page_from)
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_track(&mut self, item_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_get_track(&mut self.store, item_id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|item| item.map(media_item_from))
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_collection(&mut self, collection_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_get_collection(&mut self.store, collection_id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|item| item.map(media_item_from))
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_album(&mut self, album_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_get_album(&mut self.store, album_id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|item| item.map(media_item_from))
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn get_artist(&mut self, artist_id: &str) -> Result<Option<WitItem>, RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_get_artist(&mut self.store, artist_id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|item| item.map(media_item_from))
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn resolve_stream(
        &mut self,
        item_id: &str,
        quality: WitQuality,
    ) -> Result<WitStream, RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let quality = media_bindings::capstan::plugin::types::QualityPreference {
            max_bitrate_kbps: quality.max_bitrate_kbps,
            prefer_lossless: quality.prefer_lossless,
        };
        let result = media
            .capstan_plugin_media_source()
            .call_resolve_stream(&mut self.store, item_id, quality)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(stream_from)
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn read_stream(&mut self, handle: u64, max_bytes: u32) -> Result<Vec<u8>, RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_read_stream(&mut self.store, handle, max_bytes)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn seek_stream(&mut self, handle: u64, offset: u64) -> Result<u64, RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_seek_stream(&mut self.store, handle, offset)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn close_stream(&mut self, handle: u64) -> Result<(), RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_close_stream(&mut self.store, handle)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn sync_like(&mut self, item_id: &str, liked: bool) -> Result<(), RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_sync_like(&mut self.store, item_id, liked)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn report_play(&mut self, item_id: &str, played_ms: u64) -> Result<(), RuntimeError> {
        let _active = self.arm()?;
        let Some(media) = self.media.as_mut() else {
            return Err(unsupported_capability("media-source"));
        };
        let result = media
            .capstan_plugin_media_source()
            .call_report_play(&mut self.store, item_id, played_ms)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    // --- audio-decoder ---

    pub fn probe_decoder(
        &mut self,
        header: &[u8],
        file_name: &str,
    ) -> Result<Option<ProbeInfo>, RuntimeError> {
        let _active = self.arm()?;
        let Some(decoder) = self.decoder.as_mut() else {
            return Err(unsupported_capability("audio-decoder"));
        };
        let result = decoder
            .capstan_plugin_audio_decoder()
            .call_probe(&mut self.store, header, file_name)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|info| info.map(probe_info_from))
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn open_decoder(&mut self, total_len: Option<u64>) -> Result<u64, RuntimeError> {
        let _active = self.arm()?;
        let Some(decoder) = self.decoder.as_mut() else {
            return Err(unsupported_capability("audio-decoder"));
        };
        let result = decoder
            .capstan_plugin_audio_decoder()
            .call_open(&mut self.store, total_len)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn decode_chunk(
        &mut self,
        handle: u64,
        max_frames: u32,
    ) -> Result<DecodedChunk, RuntimeError> {
        let _active = self.arm()?;
        let Some(decoder) = self.decoder.as_mut() else {
            return Err(unsupported_capability("audio-decoder"));
        };
        let result = decoder
            .capstan_plugin_audio_decoder()
            .call_decode(&mut self.store, handle, max_frames)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(decoded_chunk_from)
            .map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn seek_decoder(&mut self, handle: u64, frame: u64) -> Result<u64, RuntimeError> {
        let _active = self.arm()?;
        let Some(decoder) = self.decoder.as_mut() else {
            return Err(unsupported_capability("audio-decoder"));
        };
        let result = decoder
            .capstan_plugin_audio_decoder()
            .call_seek(&mut self.store, handle, frame)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    pub fn close_decoder(&mut self, handle: u64) -> Result<(), RuntimeError> {
        let _active = self.arm()?;
        let Some(decoder) = self.decoder.as_mut() else {
            return Err(unsupported_capability("audio-decoder"));
        };
        let result = decoder
            .capstan_plugin_audio_decoder()
            .call_close(&mut self.store, handle)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(|error| RuntimeError::Plugin(error.message))
    }

    // --- dsp ---

    pub fn list_dsp_processors(&mut self) -> Result<Vec<DspProcessorInfo>, RuntimeError> {
        let _active = self.arm()?;
        let Some(dsp) = self.dsp.as_mut() else {
            return Err(unsupported_capability("dsp"));
        };
        dsp.capstan_plugin_dsp()
            .call_list_processors(&mut self.store)
            .map(|items| items.into_iter().map(dsp_processor_info_from).collect())
            .map_err(|error| self.call_error(&error))
    }

    pub fn describe_dsp(&mut self, id: &str) -> Result<Vec<DspParameter>, RuntimeError> {
        let _active = self.arm()?;
        let Some(dsp) = self.dsp.as_mut() else {
            return Err(unsupported_capability("dsp"));
        };
        let result = dsp
            .capstan_plugin_dsp()
            .call_describe(&mut self.store, id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|params| params.into_iter().map(dsp_parameter_from).collect())
            .map_err(RuntimeError::Plugin)
    }

    pub fn configure_dsp(
        &mut self,
        id: &str,
        params: &[(String, String)],
    ) -> Result<(), RuntimeError> {
        let _active = self.arm()?;
        let Some(dsp) = self.dsp.as_mut() else {
            return Err(unsupported_capability("dsp"));
        };
        let result = dsp
            .capstan_plugin_dsp()
            .call_configure(&mut self.store, id, params)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
    }

    pub fn process_dsp(
        &mut self,
        id: &str,
        sample_rate: u32,
        channels: u16,
        interleaved_f32: &[f32],
    ) -> Result<Vec<f32>, RuntimeError> {
        let _active = self.arm()?;
        let Some(dsp) = self.dsp.as_mut() else {
            return Err(unsupported_capability("dsp"));
        };
        let result = dsp
            .capstan_plugin_dsp()
            .call_process(&mut self.store, id, sample_rate, channels, interleaved_f32)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
    }

    // --- lyrics-provider ---

    pub fn search_lyrics(
        &mut self,
        title: &str,
        artist: &str,
        album: Option<&str>,
        duration_ms: Option<u64>,
    ) -> Result<Vec<String>, RuntimeError> {
        let _active = self.arm()?;
        let Some(lyrics) = self.lyrics.as_mut() else {
            return Err(unsupported_capability("lyrics-provider"));
        };
        let result = lyrics
            .capstan_plugin_lyrics_provider()
            .call_search(&mut self.store, title, artist, album, duration_ms)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
    }

    pub fn fetch_lyrics(&mut self, candidate_id: &str) -> Result<LyricDocument, RuntimeError> {
        let _active = self.arm()?;
        let Some(lyrics) = self.lyrics.as_mut() else {
            return Err(unsupported_capability("lyrics-provider"));
        };
        let result = lyrics
            .capstan_plugin_lyrics_provider()
            .call_fetch(&mut self.store, candidate_id)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(lyric_document_from)
            .map_err(RuntimeError::Plugin)
    }

    // --- metadata-provider ---

    pub fn fetch_cover(
        &mut self,
        artist: &str,
        album: &str,
    ) -> Result<Option<Cover>, RuntimeError> {
        let _active = self.arm()?;
        let Some(metadata) = self.metadata.as_mut() else {
            return Err(unsupported_capability("metadata-provider"));
        };
        let result = metadata
            .capstan_plugin_metadata_provider()
            .call_fetch_cover(&mut self.store, artist, album)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|cover| cover.map(cover_from))
            .map_err(RuntimeError::Plugin)
    }

    pub fn complete_tags(
        &mut self,
        title: &str,
        artist: &str,
        album: &str,
    ) -> Result<Option<TagCompletion>, RuntimeError> {
        let _active = self.arm()?;
        let Some(metadata) = self.metadata.as_mut() else {
            return Err(unsupported_capability("metadata-provider"));
        };
        let result = metadata
            .capstan_plugin_metadata_provider()
            .call_complete_tags(&mut self.store, title, artist, album)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|tags| tags.map(tag_completion_from))
            .map_err(RuntimeError::Plugin)
    }

    // --- ui-contribution ---

    pub fn ui_status(&mut self) -> Result<WitSourceStatus, RuntimeError> {
        let _active = self.arm()?;
        let Some(ui) = self.ui.as_mut() else {
            return Err(unsupported_capability("ui-contribution"));
        };
        ui.capstan_plugin_ui_contribution()
            .call_status(&mut self.store)
            .map(source_status_from)
            .map_err(|error| self.call_error(&error))
    }

    pub fn ui_pages(&mut self) -> Result<Vec<NavPage>, RuntimeError> {
        let _active = self.arm()?;
        let Some(ui) = self.ui.as_mut() else {
            return Err(unsupported_capability("ui-contribution"));
        };
        ui.capstan_plugin_ui_contribution()
            .call_pages(&mut self.store)
            .map(|pages| pages.into_iter().map(nav_page_from).collect())
            .map_err(|error| self.call_error(&error))
    }

    pub fn ui_render(&mut self, request: &WitPageRequest) -> Result<Vec<WitBlock>, RuntimeError> {
        let _active = self.arm()?;
        let Some(ui) = self.ui.as_mut() else {
            return Err(unsupported_capability("ui-contribution"));
        };
        let request = page_request_to(request);
        let result = ui
            .capstan_plugin_ui_contribution()
            .call_render(&mut self.store, &request)
            .map_err(|error| self.call_error(&error))?;
        result
            .map(|blocks| blocks.into_iter().map(block_from).collect())
            .map_err(RuntimeError::Plugin)
    }

    pub fn ui_on_action(&mut self, action_id: &str, payload: &str) -> Result<(), RuntimeError> {
        let _active = self.arm()?;
        let Some(ui) = self.ui.as_mut() else {
            return Err(unsupported_capability("ui-contribution"));
        };
        let result = ui
            .capstan_plugin_ui_contribution()
            .call_on_action(&mut self.store, action_id, payload)
            .map_err(|error| self.call_error(&error))?;
        result.map_err(RuntimeError::Plugin)
    }

    // --- events ---

    pub fn deliver_event(&mut self, event: &WitHostEvent) -> Result<(), RuntimeError> {
        let _active = self.arm()?;
        let Some(events) = self.events.as_mut() else {
            return Err(unsupported_capability("events"));
        };
        let event = events_bindings::exports::capstan::plugin::events::HostEvent {
            kind: event.kind.clone(),
            payload_json: event.payload_json.clone(),
        };
        events
            .capstan_plugin_events()
            .call_on_event(&mut self.store, &event)
            .map_err(|error| self.call_error(&error))
    }

    #[must_use]
    pub fn logs(&self) -> &[String] {
        self.store.data().logs()
    }

    /// 为一次复合操作开启总预算，期间所有导出调用共享同一截止时间。
    pub fn begin_budget(&mut self) {
        self.deadline = Some(Instant::now() + self.timeout);
    }

    pub fn end_budget(&mut self) {
        self.deadline = None;
    }

    #[must_use]
    pub fn budget_exhausted(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn arm(&mut self) -> Result<ActiveCall, RuntimeError> {
        // 先登记活跃调用，ticker 才会开始推进 epoch；预算耗尽直接返回时守卫随即释放。
        let active = self.epoch_gate.begin();
        if self.budget_exhausted() {
            return Err(RuntimeError::Timeout(self.timeout));
        }
        let budget = self.deadline.map_or(self.timeout, |deadline| {
            deadline.saturating_duration_since(Instant::now())
        });
        let ticks = (budget.as_millis() / 5).max(1) as u64;
        self.store
            .epoch_deadline_callback(|_| Err(wasmtime::Error::msg("capstan-epoch-timeout")));
        self.store.set_epoch_deadline(ticks);
        Ok(active)
    }

    fn call_error(&self, error: &wasmtime::Error) -> RuntimeError {
        let debug = format!("{error:?}");
        if debug.contains("capstan-epoch-timeout") {
            RuntimeError::Timeout(self.timeout)
        } else {
            RuntimeError::Trap(error.to_string())
        }
    }
}

/// 按文件头嗅探图片格式。WIT 的图片块没有 MIME 字段，宿主此前一律标成
/// `image/png`，JPEG/WebP 会被送进错误的解码路径；无法识别时回退 PNG，
/// 让 UI 解码失败后显示占位图，而不是把任意字节当图片直接信任。
pub(super) fn sniff_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WEBP"[..]) {
        "image/webp"
    } else {
        "image/png"
    }
}

pub(super) fn block_to_api(
    instance: &mut PluginInstance,
    block: WitBlock,
) -> Result<Block, CallError> {
    let mut items = Vec::new();
    for item_id in &block.item_ids {
        if let Some(item) = resolve_media_item(instance, item_id)? {
            items.push(item);
        }
    }
    let actions: Vec<CardAction> = block
        .actions
        .iter()
        .map(|action| CardAction {
            id: action.id.clone(),
            label: action.label.clone(),
            primary: action.primary,
        })
        .collect();
    let cards: Vec<Card> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| Card {
            id: item.id.as_str().to_owned(),
            title: item.title.clone(),
            subtitle: item
                .subtitle
                .clone()
                .or_else(|| item.artist.clone())
                .or_else(|| item.album.clone()),
            cover_url: item.cover_url.clone(),
            action_id: actions
                .get(idx)
                .or_else(|| actions.first())
                .map(|action| action.id.clone()),
        })
        .collect();
    let action_id = actions
        .first()
        .map(|action| action.id.clone())
        .unwrap_or_default();
    let action_primary = actions.first().is_none_or(|action| action.primary);

    Ok(match block.kind {
        WitBlockKind::Heading => Block::Heading {
            text: block.text,
            level: 2,
        },
        WitBlockKind::Paragraph => Block::Paragraph { text: block.text },
        WitBlockKind::SearchBar => Block::SearchBar {
            placeholder: block.text,
            action_id,
        },
        WitBlockKind::Shelf => Block::Shelf {
            title: block.text,
            cards,
        },
        WitBlockKind::HeroRow => Block::HeroRow { cards },
        WitBlockKind::QuickGrid => Block::QuickGrid { cards },
        WitBlockKind::Tabs => Block::Tabs {
            tabs: actions
                .into_iter()
                .map(|action| Tab {
                    id: action.id,
                    label: action.label,
                    selected: action.primary,
                })
                .collect(),
        },
        WitBlockKind::Banner => {
            let (tone, text) = if let Some(rest) = block.text.strip_prefix("success:") {
                (
                    capstan_plugin_api::ui::BannerTone::Success,
                    rest.trim().to_owned(),
                )
            } else if let Some(rest) = block.text.strip_prefix("warning:") {
                (
                    capstan_plugin_api::ui::BannerTone::Warning,
                    rest.trim().to_owned(),
                )
            } else if let Some(rest) = block.text.strip_prefix("error:") {
                (
                    capstan_plugin_api::ui::BannerTone::Error,
                    rest.trim().to_owned(),
                )
            } else {
                (capstan_plugin_api::ui::BannerTone::Info, block.text)
            };
            Block::Banner { text, tone }
        }
        WitBlockKind::Button => Block::Button {
            label: block.text,
            action_id,
            primary: action_primary,
        },
        WitBlockKind::TrackTable => Block::TrackTable { items },
        WitBlockKind::CardGrid => Block::CardGrid { cards },
        WitBlockKind::QrCode => {
            let (data, caption) = match block.text.split_once('\n') {
                Some((head, tail)) if !tail.trim().is_empty() => {
                    (head.trim().to_owned(), Some(tail.trim().to_owned()))
                }
                _ => (block.text, None),
            };
            Block::QrCode {
                data,
                caption,
                poll_interval_ms: block.poll_interval_ms,
            }
        }
        WitBlockKind::Image => {
            // 图片字节会常驻 `Block` 缓存并进入 UI 解码器；必须在进入宿主前设上限。
            let bytes = block.image_bytes.unwrap_or_default();
            if bytes.len() > MAX_BLOCK_IMAGE_BYTES {
                return Err(CallError::new(
                    CallErrorKind::Other,
                    "插件图片块超过大小上限",
                ));
            }
            Block::Image {
                mime: sniff_image_mime(&bytes).to_owned(),
                bytes,
                alt: (!block.text.trim().is_empty()).then_some(block.text),
                poll_interval_ms: block.poll_interval_ms,
            }
        }
    })
}
