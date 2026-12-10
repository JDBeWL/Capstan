//! 媒体流抽象，以及插件返回流的权限校验。

use std::io::{Read, Seek};

use capstan_plugin_api::{HlsStream, HttpStream, StreamSpec};

use crate::gate::PermissionGate;
use crate::plugin::LoadedPlugin;

use super::backend::CallError;

/// 插件自定义字节流（`custom-byte-stream`）的宿主侧读取抽象。
/// 实现者通常持有对应插件的存活实例，并在 `Drop` 时调用 `close-stream` 释放句柄。
pub trait CustomByteStreamReader: Read + Seek + Send {
    fn is_seekable(&self) -> bool;

    fn byte_len(&self) -> Option<u64>;
}

/// 打开后的自定义字节流，附带容器提示与直播标记。
pub struct OpenedCustomStream {
    pub format_hint: Option<String>,
    pub live: bool,
    pub reader: Box<dyn CustomByteStreamReader>,
}

/// 插件解码器返回的基础音频规格，与 `capstan:decoder@0.3.0` 的 `stream-info` 对齐。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginAudioStreamInfo {
    pub format: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub bit_depth: Option<u8>,
    pub total_frames: Option<u64>,
}

/// 插件单次 `decode` 返回的交错 `f32` PCM 块。
#[derive(Clone, Debug)]
pub struct PluginDecodedChunk {
    pub frames: u32,
    pub interleaved_f32: Vec<f32>,
    pub is_eof: bool,
}

/// 单个本地音频文件的隔离解码会话（`capstan:decoder@0.3.0`）。
/// 每个会话持有独立 `Store` 与只读文件视图，播放、预载与分析线程各自持有，互不抢锁。
pub trait PluginAudioDecoder: Send {
    fn info(&self) -> &PluginAudioStreamInfo;

    fn decode(&mut self, max_frames: u32) -> Result<PluginDecodedChunk, CallError>;

    fn seek(&mut self, target_frame: u64) -> Result<u64, CallError>;

    fn close(&mut self);
}

/// 解析并校验权限后的可播放媒体流。
pub enum OpenedStream {
    Http(HttpStream),
    Hls(HlsStream),
    Custom(OpenedCustomStream),
}

pub(super) fn authorize_stream_spec(
    plugin: &LoadedPlugin,
    stream: &StreamSpec,
) -> Result<(), CallError> {
    let gate = PermissionGate::new(plugin.id().as_str(), plugin.permissions.clone());
    match stream {
        StreamSpec::Http(http) => gate
            .authorize_media_url(&http.url)
            .map(|_| ())
            .map_err(|error| CallError::plugin(error.to_string())),
        StreamSpec::Hls(hls) => gate
            .authorize_media_url(&hls.playlist_url)
            .map(|_| ())
            .map_err(|error| CallError::plugin(error.to_string())),
        StreamSpec::CustomByteStream(_) => Ok(()),
    }
}

pub(super) fn authorize_opened_stream(
    plugin: &LoadedPlugin,
    stream: &OpenedStream,
) -> Result<(), CallError> {
    let gate = PermissionGate::new(plugin.id().as_str(), plugin.permissions.clone());
    match stream {
        OpenedStream::Http(http) => gate
            .authorize_media_url(&http.url)
            .map(|_| ())
            .map_err(|error| CallError::plugin(error.to_string())),
        OpenedStream::Hls(hls) => gate
            .authorize_media_url(&hls.playlist_url)
            .map(|_| ())
            .map_err(|error| CallError::plugin(error.to_string())),
        OpenedStream::Custom(_) => Ok(()),
    }
}
