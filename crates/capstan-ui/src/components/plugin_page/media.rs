//! 插件页与插件详情共享的媒体条目辅助函数，以及宿主字节流到音频源的适配器。
//! 放在独立子模块里，避免 `plugin_page.rs` 继续膨胀。

use std::io::{self, Read, Seek, SeekFrom};

use capstan_audio::ByteStreamSource;
use capstan_plugin_api::{MediaItem, MediaKind};
use capstan_plugin_host::CustomByteStreamReader;

/// 把宿主侧 [`CustomByteStreamReader`] 适配为 `capstan-audio` 的 [`ByteStreamSource`]。
pub(super) struct HostCustomByteSource(pub(super) Box<dyn CustomByteStreamReader>);

impl Read for HostCustomByteSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for HostCustomByteSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.0.seek(pos)
    }
}

impl ByteStreamSource for HostCustomByteSource {
    fn is_seekable(&self) -> bool {
        self.0.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.0.byte_len()
    }
}

/// 从插件媒体条目的扩展字段中提取专辑节点 ID。
pub(crate) fn item_album_id(item: &MediaItem) -> Option<String> {
    if item.kind == MediaKind::Album {
        return Some(item.id.as_str().to_owned());
    }
    item.extra
        .get("album_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// 从插件媒体条目的扩展字段中提取 `(艺术家名, 远程艺术家 ID)` 列表。
pub(crate) fn item_artist_links(item: &MediaItem) -> Vec<(String, String)> {
    if let Some(raw) = item.extra.get("artist_links")
        && let Ok(parsed) = serde_json::from_str::<Vec<(String, String)>>(raw)
    {
        let links: Vec<(String, String)> = parsed
            .into_iter()
            .filter(|(name, id)| !name.trim().is_empty() && !id.trim().is_empty())
            .collect();
        if !links.is_empty() {
            return links;
        }
    }
    if item.kind == MediaKind::Artist {
        return vec![(item.title.clone(), item.id.as_str().to_owned())];
    }
    if let Some(aid) = item
        .extra
        .get("artist_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let name = crate::components::artist_links::clickable_artists(item.artist.as_deref())
            .into_iter()
            .next()
            .or(item.artist.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&item.title);
        return vec![(name.to_owned(), aid.to_owned())];
    }
    Vec::new()
}

/// 从插件媒体条目按艺术家名匹配对应的远程艺术家节点 ID。
pub(crate) fn item_artist_id_for(item: &MediaItem, name: &str) -> Option<String> {
    let needle = name.trim();
    if needle.is_empty() {
        return None;
    }
    let links = item_artist_links(item);
    if let Some((_, id)) = links
        .iter()
        .find(|(label, _)| label.trim().eq_ignore_ascii_case(needle))
    {
        return Some(id.clone());
    }
    if links.len() == 1 && capstan_core::artist_keys_str(item.artist.as_deref()).len() <= 1 {
        return Some(links[0].1.clone());
    }
    None
}
