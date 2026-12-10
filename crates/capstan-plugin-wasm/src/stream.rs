//! 宿主 `Read + Seek` 适配的插件自定义字节流。

use super::*;

/// 持有存活 WASM 实例的自定义字节流读取器，把 `read-stream` / `seek-stream` / `close-stream`
/// 适配成宿主原生 `Read + Seek`。
pub(super) struct PluginCustomStream {
    /// 与后端实例缓存共用同一实例，避免每次换曲都重建整套 WASM 实例与 `HttpProxy` 线程。
    pub(super) instance: Arc<Mutex<PluginInstance>>,
    /// 损坏实例驱逐需要访问后端缓存，实例在解码线程也必须能自行清理。
    pub(super) instances: Arc<Mutex<HashMap<String, CachedInstance>>>,
    pub(super) cache_key: String,
    /// 宿主注入的熔断回调，仅在 trap、超时这类可隔离异常时触发。
    pub(super) on_failure: Option<StreamFailureHook>,
    pub(super) handle: u64,
    pub(super) total_len: Option<u64>,
    pub(super) seekable: bool,
    pub(super) offset: u64,
    pub(super) buf: Vec<u8>,
    pub(super) buf_pos: usize,
    pub(super) closed: bool,
}

impl PluginCustomStream {
    /// 流式读取的 trap、超时说明实例 Store 可能已经不一致，驱逐缓存并计入熔断，
    /// 同时标记为已关闭，避免 `Drop` 或后续读取再向损坏或卡死的实例发起调用。
    fn stream_error(&mut self, action: &str, error: &RuntimeError) -> io::Error {
        if matches!(error, RuntimeError::Trap(_) | RuntimeError::Timeout(_)) {
            self.closed = true;
            if let Ok(mut cache) = self.instances.lock() {
                cache.remove(&self.cache_key);
            }
            if let Some(on_failure) = &self.on_failure {
                on_failure(&format!("{action}: {error}"));
            }
        }
        io::Error::other(error.to_string())
    }
}

impl Drop for PluginCustomStream {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let result = self
            .instance
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close_stream(self.handle);
        if let Err(error) = result {
            // `Drop` 不能返回错误，但关闭失败通常意味着 Store 已 trap 或超时后
            // 处于不一致状态；必须驱逐缓存实例，否则下一次换曲会继续复用坏 Store。
            log::warn!(
                "关闭插件自定义字节流失败，驱逐实例 {}：{error}",
                self.cache_key
            );
            if let Ok(mut cache) = self.instances.lock() {
                cache.remove(&self.cache_key);
            }
            if matches!(error, RuntimeError::Trap(_) | RuntimeError::Timeout(_))
                && let Some(on_failure) = &self.on_failure
            {
                on_failure(&format!("close_stream: {error}"));
            }
        }
    }
}

impl Read for PluginCustomStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.closed {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "插件自定义字节流因实例异常已关闭",
            ));
        }
        if out.is_empty() {
            return Ok(0);
        }
        if self.buf_pos >= self.buf.len() {
            let ask = out.len().clamp(16 * 1024, 256 * 1024) as u32;
            let result = self
                .instance
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .read_stream(self.handle, ask);
            let chunk = match result {
                Ok(chunk) => chunk,
                Err(error) => return Err(self.stream_error("read_stream", &error)),
            };
            if chunk.is_empty() {
                return Ok(0);
            }
            // 宿主分配缓冲区时按 `ask` 字节计，恶意插件返回更大的块会让后续
            // 拼接或拷贝越过预期容量。
            if chunk.len() > ask as usize {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "插件返回的数据块超过请求长度",
                ));
            }
            self.buf = chunk;
            self.buf_pos = 0;
        }
        let avail = self.buf.len().saturating_sub(self.buf_pos);
        let take = avail.min(out.len());
        out[..take].copy_from_slice(&self.buf[self.buf_pos..self.buf_pos + take]);
        self.buf_pos += take;
        self.offset = self.offset.saturating_add(take as u64);
        Ok(take)
    }
}

impl Seek for PluginCustomStream {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if self.closed {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "插件自定义字节流因实例异常已关闭",
            ));
        }
        if !self.seekable {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "plugin custom byte stream is not seekable",
            ));
        }
        let target: i128 = match pos {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(delta) => i128::from(self.offset) + i128::from(delta),
            SeekFrom::End(delta) => {
                let len = self.total_len.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::Unsupported,
                        "cannot seek from end without total_len",
                    )
                })?;
                i128::from(len) + i128::from(delta)
            }
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot seek before start of stream",
            ));
        }
        let target = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek offset out of range"))?;
        let result = self
            .instance
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .seek_stream(self.handle, target);
        let actual = match result {
            Ok(actual) => actual,
            Err(error) => return Err(self.stream_error("seek_stream", &error)),
        };
        self.offset = actual;
        self.buf.clear();
        self.buf_pos = 0;
        Ok(actual)
    }
}

impl CustomByteStreamReader for PluginCustomStream {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.total_len
    }
}
