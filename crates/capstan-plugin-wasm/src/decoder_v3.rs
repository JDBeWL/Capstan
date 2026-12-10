//! `capstan:decoder@0.3.0` 独立解码会话。
//!
//! 每次打开一个本地媒体文件（播放、预载、分析）都会实例化一份独立的 WASM `Store`，
//! 只绑定这一个文件的只读句柄（`host-media-io`），无网络、无存储、无凭据访问，
//! 且每次 `open` / `decode` / `seek` 独立计 2 秒 epoch 预算：
//! 60 分钟的整轨不会超时，坏文件里的死循环也会在 2 秒内被安全打断。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use capstan_plugin_host::{
    CallError, PluginAudioDecoder, PluginAudioStreamInfo, PluginDecodedChunk, StreamFailureHook,
};
use wasmtime::Store;
use wasmtime::component::Component;

use crate::bindings::decoder_v3_bindings::{
    self, capstan::decoder::host_media_io::Host as MediaIoHost,
    capstan::plugin::host_log::Host as DecoderLogHost,
};
use crate::epoch::{EPOCH_TICK_INTERVAL, EpochGate};
use crate::runtime::{PluginRuntime, RuntimeError, call_error, instance_limits};

/// `host-media-io::read-at` 单次读取上限（1 MiB）。
pub(super) const MAX_READ_AT_BYTES: u32 = 1024 * 1024;
/// 单次 `open` / `decode` / `seek` 调用的 epoch 预算上限（2 秒）。
const DECODER_CALL_TIMEOUT: Duration = Duration::from_secs(2);
/// 单次 `decode` 请求帧数上限，防止 guest 分配失控。
const MAX_DECODE_CHUNK_FRAMES: u32 = 65_536;
/// 解码会话允许的最大声道数。
const MAX_DECODER_CHANNELS: u16 = 16;
/// 日志软上限，与 `imports.rs` 对齐。
const MAX_PLUGIN_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LOG_LINE_BYTES: usize = 8 * 1024;

/// 单个解码会话的宿主状态。除绑定的只读文件与日志外不暴露任何宿主资源。
pub(super) struct DecoderHostState {
    plugin_id: String,
    file: Option<File>,
    file_len: Option<u64>,
    log_path: Option<PathBuf>,
    pub(super) limits: wasmtime::StoreLimits,
}

impl DecoderHostState {
    pub(super) fn new_probe(plugin_id: impl Into<String>, log_path: Option<PathBuf>) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            file: None,
            file_len: None,
            log_path,
            limits: instance_limits(),
        }
    }

    pub(super) fn new_file(
        plugin_id: impl Into<String>,
        file: File,
        file_len: u64,
        log_path: Option<PathBuf>,
    ) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            file: Some(file),
            file_len: Some(file_len),
            log_path,
            limits: instance_limits(),
        }
    }

    fn append_log_file(&self, line: &str) {
        let Some(path) = &self.log_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let truncate = fs::metadata(path)
            .is_ok_and(|meta| meta.len().saturating_add(line.len() as u64) > MAX_PLUGIN_LOG_BYTES);
        let mut options = OpenOptions::new();
        options.create(true).write(true);
        if truncate {
            options.truncate(true);
        } else {
            options.append(true);
        }
        if let Ok(mut file) = options.open(path) {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs());
            let _ = writeln!(file, "[{timestamp}] {line}");
        }
    }
}

impl MediaIoHost for DecoderHostState {
    fn read_at(&mut self, offset: u64, max_bytes: u32) -> Result<Vec<u8>, String> {
        if max_bytes == 0 {
            return Ok(Vec::new());
        }
        if max_bytes > MAX_READ_AT_BYTES {
            return Err(format!(
                "read-at 请求 {max_bytes} 字节，超过 {MAX_READ_AT_BYTES} 字节上限"
            ));
        }
        let Some(file) = self.file.as_mut() else {
            return Err("当前解码会话未绑定媒体文件".to_owned());
        };
        let file_len = self.file_len.unwrap_or(0);
        if offset >= file_len {
            return Ok(Vec::new());
        }
        let remaining = file_len - offset;
        let to_read = usize::try_from(remaining.min(u64::from(max_bytes))).unwrap_or(0);
        if to_read == 0 {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(|error| format!("媒体定位失败：{error}"))?;
        let mut buf = vec![0u8; to_read];
        let mut filled = 0usize;
        while filled < to_read {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(format!("媒体读取失败：{error}")),
            }
        }
        buf.truncate(filled);
        Ok(buf)
    }

    fn byte_len(&mut self) -> Option<u64> {
        self.file_len
    }
}

impl DecoderLogHost for DecoderHostState {
    fn log(&mut self, level: String, message: String) {
        let level_trimmed = truncate_utf8(&level, 32);
        let msg_budget = MAX_LOG_LINE_BYTES.saturating_sub(level_trimmed.len() + 4);
        let msg_trimmed = truncate_utf8(&message, msg_budget);
        let line = format!("[{level_trimmed}] {msg_trimmed}");
        self.append_log_file(&line);
        match level_trimmed.to_ascii_lowercase().as_str() {
            "error" => log::error!("[plugin:{}] {msg_trimmed}", self.plugin_id),
            "warn" | "warning" => log::warn!("[plugin:{}] {msg_trimmed}", self.plugin_id),
            "info" => log::info!("[plugin:{}] {msg_trimmed}", self.plugin_id),
            _ => log::debug!("[plugin:{}] {msg_trimmed}", self.plugin_id),
        }
    }
}

fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

/// 单个本地音频文件的 WASM 解码会话。
pub struct WasmDecoderSession {
    store: Store<DecoderHostState>,
    bindings: decoder_v3_bindings::AudioDecoderPlugin,
    info: PluginAudioStreamInfo,
    epoch_gate: Arc<EpochGate>,
    call_timeout: Duration,
    on_failure: Option<StreamFailureHook>,
    closed: bool,
}

impl WasmDecoderSession {
    /// 打开一份本地媒体文件的独立解码会话。只向插件传递文件名（不暴露目录路径）。
    pub(super) fn open(
        runtime: &PluginRuntime,
        component: &Component,
        plugin_id: &str,
        log_path: Option<PathBuf>,
        path: &Path,
        on_failure: Option<StreamFailureHook>,
    ) -> Result<Self, RuntimeError> {
        let file = File::open(path)?;
        let file_len = file.metadata()?.len();
        let file_name = path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let call_timeout = runtime.timeout().min(DECODER_CALL_TIMEOUT);
        let epoch_gate = runtime.epoch_gate();

        let state = DecoderHostState::new_file(plugin_id, file, file_len, log_path);
        let mut store = Store::new(runtime.engine(), state);
        store.limiter(|state| &mut state.limits);
        arm_store(&mut store, call_timeout);

        let _active = epoch_gate.begin();
        let bindings = decoder_v3_bindings::AudioDecoderPlugin::instantiate(
            &mut store,
            component,
            runtime.decoder_v3_linker(),
        )
        .map_err(|error| classify_instantiate_error(&error, call_timeout))?;

        arm_store(&mut store, call_timeout);
        let stream_info = bindings
            .capstan_decoder_audio_decoder()
            .call_open(&mut store, &file_name)
            .map_err(|error| classify_call_error(&error, call_timeout))?
            .map_err(RuntimeError::Plugin)?;

        if stream_info.sample_rate == 0
            || stream_info.channels == 0
            || stream_info.channels > MAX_DECODER_CHANNELS
        {
            return Err(RuntimeError::Plugin(format!(
                "解码插件返回非法音频规格：{}Hz / {}ch",
                stream_info.sample_rate, stream_info.channels
            )));
        }

        Ok(Self {
            store,
            bindings,
            info: PluginAudioStreamInfo {
                format: stream_info.format,
                sample_rate: stream_info.sample_rate,
                channels: stream_info.channels,
                bit_depth: stream_info.bit_depth,
                total_frames: stream_info.total_frames,
            },
            epoch_gate,
            call_timeout,
            on_failure,
            closed: false,
        })
    }

    /// 校验一个 `capstan:decoder@0.3.0` 组件是否能正确链接并实例化（不打开任何文件）。
    pub(super) fn probe(
        runtime: &PluginRuntime,
        component: &Component,
        plugin_id: &str,
        log_path: Option<PathBuf>,
    ) -> Result<(), RuntimeError> {
        let call_timeout = runtime.timeout().min(DECODER_CALL_TIMEOUT);
        let epoch_gate = runtime.epoch_gate();
        let state = DecoderHostState::new_probe(plugin_id, log_path);
        let mut store = Store::new(runtime.engine(), state);
        store.limiter(|state| &mut state.limits);
        arm_store(&mut store, call_timeout);

        let _active = epoch_gate.begin();
        decoder_v3_bindings::AudioDecoderPlugin::instantiate(
            &mut store,
            component,
            runtime.decoder_v3_linker(),
        )
        .map_err(|error| classify_instantiate_error(&error, call_timeout))?;
        Ok(())
    }

    fn report_failure(&self, error: &RuntimeError) {
        if matches!(
            error,
            RuntimeError::Trap(_) | RuntimeError::Timeout(_) | RuntimeError::Instantiate(_)
        ) && let Some(hook) = &self.on_failure
        {
            hook(&error.to_string());
        }
    }
}

impl PluginAudioDecoder for WasmDecoderSession {
    fn info(&self) -> &PluginAudioStreamInfo {
        &self.info
    }

    fn decode(&mut self, max_frames: u32) -> Result<PluginDecodedChunk, CallError> {
        if self.closed {
            return Ok(PluginDecodedChunk {
                frames: 0,
                interleaved_f32: Vec::new(),
                is_eof: true,
            });
        }
        let max_frames = max_frames.clamp(1, MAX_DECODE_CHUNK_FRAMES);
        arm_store(&mut self.store, self.call_timeout);
        let _active = self.epoch_gate.begin();
        let outcome = self
            .bindings
            .capstan_decoder_audio_decoder()
            .call_decode(&mut self.store, max_frames)
            .map_err(|error| classify_call_error(&error, self.call_timeout))
            .and_then(|res| res.map_err(RuntimeError::Plugin));
        let chunk = match outcome {
            Ok(chunk) => chunk,
            Err(error) => {
                self.report_failure(&error);
                return Err(call_error(error));
            }
        };
        let expected = usize::try_from(chunk.frames)
            .ok()
            .and_then(|frames| frames.checked_mul(usize::from(self.info.channels)));
        if expected != Some(chunk.interleaved_f32.len()) {
            return Err(CallError::plugin(format!(
                "解码插件返回帧数与样本长度不匹配：frames={} channels={} samples={}",
                chunk.frames,
                self.info.channels,
                chunk.interleaved_f32.len()
            )));
        }
        Ok(PluginDecodedChunk {
            frames: chunk.frames,
            interleaved_f32: chunk.interleaved_f32,
            is_eof: chunk.is_eof,
        })
    }

    fn seek(&mut self, target_frame: u64) -> Result<u64, CallError> {
        if self.closed {
            return Err(CallError::plugin("解码会话已关闭"));
        }
        arm_store(&mut self.store, self.call_timeout);
        let _active = self.epoch_gate.begin();
        let outcome = self
            .bindings
            .capstan_decoder_audio_decoder()
            .call_seek(&mut self.store, target_frame)
            .map_err(|error| classify_call_error(&error, self.call_timeout))
            .and_then(|res| res.map_err(RuntimeError::Plugin));
        match outcome {
            Ok(actual) => Ok(actual),
            Err(error) => {
                self.report_failure(&error);
                Err(call_error(error))
            }
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        arm_store(
            &mut self.store,
            Duration::from_millis(500).min(self.call_timeout),
        );
        let _active = self.epoch_gate.begin();
        let _ = self
            .bindings
            .capstan_decoder_audio_decoder()
            .call_close(&mut self.store);
    }
}

impl Drop for WasmDecoderSession {
    fn drop(&mut self) {
        self.close();
    }
}

fn arm_store(store: &mut Store<DecoderHostState>, timeout: Duration) {
    let ticks = (timeout.as_millis() / EPOCH_TICK_INTERVAL.as_millis()).max(1) as u64;
    store.epoch_deadline_callback(|_| Err(wasmtime::Error::msg("capstan-epoch-timeout")));
    store.set_epoch_deadline(ticks);
}

fn classify_instantiate_error(error: &wasmtime::Error, timeout: Duration) -> RuntimeError {
    let debug = format!("{error:?}");
    if debug.contains("capstan-epoch-timeout") {
        RuntimeError::Timeout(timeout)
    } else {
        RuntimeError::Instantiate(error.to_string())
    }
}

fn classify_call_error(error: &wasmtime::Error, timeout: Duration) -> RuntimeError {
    let debug = format!("{error:?}");
    if debug.contains("capstan-epoch-timeout") {
        RuntimeError::Timeout(timeout)
    } else {
        RuntimeError::Trap(debug)
    }
}
