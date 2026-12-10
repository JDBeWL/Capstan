//! HLS 播放列表解析与分片落盘。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Instant;

use url::Url;

use capstan_net_guard::DeadlineReader;

use crate::error::{AudioError, Result};

use super::cache::{MAX_STREAM_DOWNLOAD_BYTES, STREAM_DOWNLOAD_DEADLINE, temp_cache_path};
use super::guard::{UrlGuard, guard_allows_private, guard_url, media_client, send_with_redirects};
use super::sources::{
    CancelCheck, CancelReader, ProgressCallback, download_ratio, is_cancelled, map_stream_error,
};

/// m3u8 文本上限；正常播放列表远小于此值。
const MAX_HLS_PLAYLIST_BYTES: usize = 2 * 1024 * 1024;
/// 单个 HLS 播放列表允许的分片数。
pub(super) const MAX_HLS_SEGMENTS: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Playlist {
    Master(Vec<Url>),
    Media(Vec<Url>),
}

pub(super) fn parse_playlist(base: &Url, text: &str) -> Result<Playlist> {
    let mut variants = Vec::new();
    let mut segments = Vec::new();
    let mut expect_variant = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-STREAM-INF") {
            expect_variant = true;
            continue;
        }
        if line.starts_with("#EXT-X-KEY") {
            return Err(AudioError::Unsupported("加密 HLS".to_owned()));
        }
        if line.starts_with('#') {
            continue;
        }
        let url = base
            .join(line)
            .map_err(|error| AudioError::Network(error.to_string()))?;
        if expect_variant {
            variants.push(url);
            expect_variant = false;
        } else {
            segments.push(url);
        }
    }
    if variants.is_empty() {
        Ok(Playlist::Media(segments))
    } else {
        Ok(Playlist::Master(variants))
    }
}

pub(super) fn materialize_hls(
    url: &str,
    cache: &Path,
    headers: &[(String, String)],
    guard: Option<&UrlGuard>,
    cancel: CancelCheck<'_>,
    on_progress: ProgressCallback<'_>,
) -> Result<()> {
    let allow_private = guard_allows_private(guard) || cfg!(test);
    let client = media_client(allow_private)?;
    let deadline = Instant::now() + STREAM_DOWNLOAD_DEADLINE;
    let base = Url::parse(url).map_err(|error| AudioError::Network(error.to_string()))?;
    let mut current = base;
    for _ in 0..2 {
        if Instant::now() >= deadline {
            return Err(AudioError::Network("HLS 下载超时".to_owned()));
        }
        if is_cancelled(cancel) {
            return Err(AudioError::Network("下载已取消".to_owned()));
        }
        guard_url(guard, current.as_str())?;
        let response = send_with_redirects(
            client,
            url,
            current.as_str(),
            headers,
            false,
            guard,
            allow_private,
        )?;
        if !response.status().is_success() {
            return Err(AudioError::Network(format!(
                "{current} 返回 HTTP {}",
                response.status()
            )));
        }
        // 相对分片地址要以重定向后的最终地址为基准解析。
        let effective = response.url().clone();
        let mut text = String::new();
        let mut playlist_reader = CancelReader {
            inner: DeadlineReader::new(response.take(MAX_HLS_PLAYLIST_BYTES as u64 + 1), deadline),
            cancel,
        };
        playlist_reader
            .read_to_string(&mut text)
            .map_err(map_stream_error)?;
        if text.len() > MAX_HLS_PLAYLIST_BYTES {
            return Err(AudioError::Network(format!(
                "HLS 播放列表超过 {MAX_HLS_PLAYLIST_BYTES} 字节上限"
            )));
        }
        match parse_playlist(&effective, &text)? {
            Playlist::Master(variants) => {
                current = variants
                    .into_iter()
                    .next()
                    .ok_or_else(|| AudioError::Network("HLS master 没有变体".to_owned()))?;
            }
            Playlist::Media(segments) => {
                if segments.is_empty() {
                    return Err(AudioError::Network("HLS 播放列表没有片段".to_owned()));
                }
                if segments.len() > MAX_HLS_SEGMENTS {
                    return Err(AudioError::Network(format!(
                        "HLS 分片数 {} 超过 {MAX_HLS_SEGMENTS} 上限",
                        segments.len()
                    )));
                }
                let tmp = temp_cache_path(cache);
                let total_segments = segments.len() as u64;
                let write_result = (|| -> Result<()> {
                    let mut out = File::create(&tmp).map_err(AudioError::FileOpen)?;
                    let mut written = 0u64;
                    for (index, segment) in segments.into_iter().enumerate() {
                        if Instant::now() >= deadline {
                            return Err(AudioError::Network("HLS 下载超时".to_owned()));
                        }
                        // 每个分片之间检查一次，换曲与退出时不必等整份 HLS 拼完。
                        if is_cancelled(cancel) {
                            return Err(AudioError::Network("下载已取消".to_owned()));
                        }
                        // 分片地址来自播放列表文本，必须逐个过权限与 SSRF 门控。
                        let resp = send_with_redirects(
                            client,
                            url,
                            segment.as_str(),
                            headers,
                            false,
                            guard,
                            allow_private,
                        )?;
                        if !resp.status().is_success() {
                            return Err(AudioError::Network(format!(
                                "{segment} 返回 HTTP {}",
                                resp.status()
                            )));
                        }
                        if resp.content_length().is_some_and(|len| {
                            written.saturating_add(len) > MAX_STREAM_DOWNLOAD_BYTES
                        }) {
                            return Err(AudioError::Network(format!(
                                "HLS 分片总量超过 {MAX_STREAM_DOWNLOAD_BYTES} 字节上限"
                            )));
                        }
                        let remaining = MAX_STREAM_DOWNLOAD_BYTES.saturating_sub(written);
                        let mut reader = CancelReader {
                            inner: DeadlineReader::new(
                                resp.take(remaining.saturating_add(1)),
                                deadline,
                            ),
                            cancel,
                        };
                        let copied =
                            std::io::copy(&mut reader, &mut out).map_err(map_stream_error)?;
                        written = written.saturating_add(copied);
                        if written > MAX_STREAM_DOWNLOAD_BYTES {
                            return Err(AudioError::Network(format!(
                                "HLS 分片总量超过 {MAX_STREAM_DOWNLOAD_BYTES} 字节上限"
                            )));
                        }
                        if let Some(report) = on_progress {
                            report(download_ratio((index as u64) + 1, total_segments));
                        }
                    }
                    out.flush().map_err(AudioError::FileOpen)?;
                    Ok(())
                })();
                if let Err(err) = write_result {
                    let _ = fs::remove_file(&tmp);
                    return Err(err);
                }
                if let Err(err) = fs::rename(&tmp, cache) {
                    let _ = fs::remove_file(&tmp);
                    return Err(AudioError::FileOpen(err));
                }
                return Ok(());
            }
        }
    }
    Err(AudioError::Network("HLS 播放列表层级过深".to_owned()))
}
