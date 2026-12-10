//! 渐进式 HTTP 磁盘流（边缓冲边播放 + 完整落盘缓存）。
//!
//! 点播流拿到 `Content-Length` 后起后台线程顺序写入临时文件，读取端通过
//! `Mutex + Condvar` 跟踪已写入偏移 `written`。首包满 256 KiB 即可交由解码器探测
//! 并开播，后台继续下满整首后原子转正为 `streams/<hash>.media`。同路径在途下载
//! 通过弱引用表复用，播放中拖动进度条不会重复建连，换曲或停止时立即唤醒并中止。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use capstan_net_guard::DeadlineReader;
use reqwest::blocking::Response;
use symphonia::core::io::MediaSource;

use crate::error::{AudioError, Result};
use crate::net::{
    BufferedHttpMediaSource, CancelCheck, CancelReader, MAX_STREAM_DOWNLOAD_BYTES,
    ProgressCallback, STREAM_DOWNLOAD_DEADLINE, download_ratio, map_stream_error,
    prune_stream_cache_keeping, stream_cache_budget, temp_cache_path,
};

/// 交给 Symphonia 探测与预填前的最小首包预热字节数（256 KiB）。
/// 足够覆盖绝大多数 FLAC/MP3/Ogg/faststart M4A 文件头与开播前几秒音频，避免探测期频繁等锁。
const INITIAL_PREBUFFER_BYTES: u64 = 256 * 1024;
/// 读端阻塞等待网络字节超过该阈值才视为「缓冲卡顿」，防止瞬时包间隙让 UI 闪烁「缓冲中」。
const STALL_GRACE: Duration = Duration::from_millis(150);
/// 条件变量等待周期，确保读端取消标志在极短窗口内必然被观测到。
const READ_WAIT_POLL: Duration = Duration::from_millis(25);

type ActiveMap = Mutex<HashMap<PathBuf, Weak<ProgressiveDownload>>>;
static ACTIVE_DOWNLOADS: OnceLock<ActiveMap> = OnceLock::new();

fn active_downloads() -> &'static ActiveMap {
    ACTIVE_DOWNLOADS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Debug)]
pub(crate) struct DownloadSnapshot {
    pub(crate) ratio: f32,
    pub(crate) completed: bool,
    pub(crate) stalled: bool,
    pub(crate) error: Option<String>,
    pub(crate) cancelled: bool,
}

/// 装载与跳转准备期的世代令牌。在 `AudioLoader` 探测、跳转或预填阻塞等待网络字节期间，
/// 一旦用户再次拖动进度条推进 `latest` 世代，旧准备任务会在 25ms 内被唤醒让路，
/// 同时不打断正在播放的推送线程也不中止后台下载。
#[derive(Clone)]
pub(crate) struct PrepareToken {
    latest: Arc<AtomicU64>,
    generation: u64,
}

impl PrepareToken {
    pub(crate) fn new(latest: Arc<AtomicU64>, generation: u64) -> Self {
        Self { latest, generation }
    }

    fn is_stale(&self) -> bool {
        self.latest.load(Ordering::Acquire) != self.generation
    }
}

/// 单个读端的独立中止句柄，用于同一曲目 Seek 或换曲时立即唤醒旧 `PushThread` 的阻塞读，
/// 而不破坏正在复用的后台下载任务。
#[derive(Clone, Debug)]
pub struct ProgressiveAbort {
    aborted: Arc<AtomicBool>,
    in_prepare: Arc<AtomicBool>,
    download: Arc<ProgressiveDownload>,
}

impl ProgressiveAbort {
    pub(crate) fn abort(&self) {
        self.aborted.store(true, Ordering::Release);
        self.download.cv.notify_all();
    }

    /// 退出 `AudioLoader` 准备阶段、转入播放推送阶段后解除世代令牌检查，
    /// 避免后续同一曲目 Seek 在新流尚未就绪前提前掐断当前播放中的音频。
    pub(crate) fn finish_prepare(&self) {
        self.in_prepare.store(false, Ordering::Release);
    }
}

#[derive(Debug)]
struct DownloadState {
    written: u64,
    completed: bool,
    committed: bool,
    error: Option<String>,
    waiting_readers: usize,
    stall_since: Option<Instant>,
}

#[derive(Debug)]
pub struct ProgressiveDownload {
    cache_dir: PathBuf,
    final_path: PathBuf,
    temp_path: PathBuf,
    total_len: u64,
    state: Mutex<DownloadState>,
    cv: Condvar,
    cancelled: AtomicBool,
}

impl ProgressiveDownload {
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.completed && guard.error.is_none() {
                guard.error = Some("下载已取消".to_owned());
            }
        }
        remove_active_if_same(&self.final_path, self);
        self.cv.notify_all();
    }

    pub(crate) fn snapshot(&self) -> DownloadSnapshot {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let cancelled = self.cancelled.load(Ordering::Acquire);
        let stalled = !guard.completed
            && guard.error.is_none()
            && !cancelled
            && guard
                .stall_since
                .is_some_and(|since| since.elapsed() >= STALL_GRACE);
        DownloadSnapshot {
            ratio: download_ratio(guard.written, self.total_len),
            completed: guard.completed,
            stalled,
            error: guard.error.clone(),
            cancelled,
        }
    }

    fn open_readable_file(&self) -> io::Result<File> {
        File::open(&self.temp_path).or_else(|_| File::open(&self.final_path))
    }

    fn try_commit_temp(&self) -> bool {
        if fs::rename(&self.temp_path, &self.final_path).is_ok() {
            // 保护刚转正的文件，单曲大于预算时不能被自身触发的本次淘汰立即删除。
            prune_stream_cache_keeping(
                &self.cache_dir,
                stream_cache_budget(),
                Some(&self.final_path),
            );
            return true;
        }
        if self.final_path.is_file() {
            let _ = fs::remove_file(&self.temp_path);
            return true;
        }
        false
    }
}

impl Drop for ProgressiveDownload {
    fn drop(&mut self) {
        remove_active_if_same(&self.final_path, self);
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.completed && !guard.committed {
            let _ = self.try_commit_temp();
        } else if !guard.completed {
            let _ = fs::remove_file(&self.temp_path);
        }
    }
}

fn remove_active_if_same(final_path: &Path, target: *const ProgressiveDownload) {
    let mut map = active_downloads()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let should_remove = map
        .get(final_path)
        .is_some_and(|weak| weak.as_ptr() == target || weak.strong_count() == 0);
    if should_remove {
        map.remove(final_path);
    }
}

/// 尝试复用到指定最终缓存路径的在途下载；只有未取消、未出错的任务允许复用。
pub(crate) fn attach_in_flight(
    final_path: &Path,
    prepare_token: Option<PrepareToken>,
) -> Option<(
    Box<dyn MediaSource>,
    Arc<ProgressiveDownload>,
    ProgressiveAbort,
)> {
    let download = {
        let mut map = active_downloads()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let upgraded = map.get(final_path).and_then(Weak::upgrade);
        if upgraded.is_none() {
            map.remove(final_path);
        }
        upgraded?
    };
    if download.cancelled.load(Ordering::Acquire) {
        return None;
    }
    {
        let guard = download
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.error.is_some() {
            return None;
        }
    }
    let (source, abort) =
        ProgressiveHttpMediaSource::attach(Arc::clone(&download), prepare_token).ok()?;
    Some((Box::new(source) as Box<dyn MediaSource>, download, abort))
}

/// 中止指定最终缓存路径对应的在途渐进下载（换曲、停止、退出时调用）。
pub(crate) fn cancel_for_path(final_path: &Path) {
    let download = {
        let mut map = active_downloads()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        map.remove(final_path).and_then(|weak| weak.upgrade())
    };
    if let Some(download) = download {
        download.cancel();
    }
}

pub(crate) enum ProgressiveStart {
    /// 文件很小（或预热期间即已完成并转正），直接返回本地缓存源。
    Cached(Box<dyn MediaSource>),
    /// 仍在后台继续下载，返回渐进流源与生命周期控制句柄。
    Streaming {
        source: Box<dyn MediaSource>,
        download: Arc<ProgressiveDownload>,
        reader_abort: ProgressiveAbort,
    },
}

/// 从已建立连接的点播响应启动渐进下载，先等到首包预热完成即可返回解码，
/// 后台继续把剩余字节落盘并在完成后原子转正为 `.media` 缓存文件。
pub(crate) fn start_progressive(
    response: Response,
    cache_dir: &Path,
    final_path: &Path,
    total_len: u64,
    cancel: CancelCheck<'_>,
    on_progress: ProgressCallback<'_>,
    prepare_token: Option<PrepareToken>,
) -> Result<ProgressiveStart> {
    if total_len == 0 {
        return Err(AudioError::Network("远程媒体内容长度为 0".to_owned()));
    }
    if total_len > MAX_STREAM_DOWNLOAD_BYTES {
        return Err(AudioError::Network(format!(
            "远程媒体超过 {MAX_STREAM_DOWNLOAD_BYTES} 字节上限"
        )));
    }
    // 建连与预热期间用户可能已经换曲，启动后台线程前先检查一次，避免为废弃曲目开下载。
    if cancel.is_some_and(|check| check()) {
        return Err(AudioError::Network("下载已取消".to_owned()));
    }

    let temp_path = temp_cache_path(final_path);
    let out = File::create(&temp_path).map_err(AudioError::FileOpen)?;
    let download = Arc::new(ProgressiveDownload {
        cache_dir: cache_dir.to_path_buf(),
        final_path: final_path.to_path_buf(),
        temp_path,
        total_len,
        state: Mutex::new(DownloadState {
            written: 0,
            completed: false,
            committed: false,
            error: None,
            waiting_readers: 0,
            stall_since: None,
        }),
        cv: Condvar::new(),
        cancelled: AtomicBool::new(false),
    });

    {
        let mut map = active_downloads()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        map.insert(final_path.to_path_buf(), Arc::downgrade(&download));
    }

    let writer_dl = Arc::clone(&download);
    thread::Builder::new()
        .name("capstan-audio-download".to_owned())
        .spawn(move || run_download_writer(&writer_dl, response, out))
        .map_err(|err| {
            download.cancel();
            AudioError::ThreadSpawn(err)
        })?;

    // 等首包（最多 256 KiB）到达后再交给 Symphonia 探测，小文件则在此直接完成转正。
    let prebuffer_target = total_len.min(INITIAL_PREBUFFER_BYTES);
    let mut last_ratio = -1.0f32;
    let mut guard = download
        .state
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    loop {
        if let Some(report) = on_progress
            && guard.written > 0
        {
            let ratio = download_ratio(guard.written, total_len);
            if (ratio >= 0.01 && (last_ratio < 0.0 || (ratio - last_ratio) >= 0.02))
                || guard.completed
            {
                last_ratio = ratio;
                report(ratio);
            }
        }
        if let Some(err) = guard.error.clone() {
            return Err(AudioError::Network(err));
        }
        if guard.completed || guard.written >= prebuffer_target {
            break;
        }
        if cancel.is_some_and(|check| check()) {
            drop(guard);
            download.cancel();
            return Err(AudioError::Network("下载已取消".to_owned()));
        }
        let (next, _) = download
            .cv
            .wait_timeout(guard, READ_WAIT_POLL)
            .unwrap_or_else(PoisonError::into_inner);
        guard = next;
    }

    let already_cached = guard.completed && guard.committed && final_path.is_file();
    if let Some(report) = on_progress
        && guard.completed
        && last_ratio < 1.0
    {
        report(1.0);
    }
    drop(guard);

    // 预热等待期间世代可能已经推进，退出前再确认一次，别把废弃下载交给推送线程。
    if cancel.is_some_and(|check| check()) {
        download.cancel();
        return Err(AudioError::Network("下载已取消".to_owned()));
    }

    if already_cached {
        let source = BufferedHttpMediaSource::from_cache(final_path)?;
        return Ok(ProgressiveStart::Cached(
            Box::new(source) as Box<dyn MediaSource>
        ));
    }

    let (source, reader_abort) =
        ProgressiveHttpMediaSource::attach(Arc::clone(&download), prepare_token)?;
    Ok(ProgressiveStart::Streaming {
        source: Box::new(source) as Box<dyn MediaSource>,
        download,
        reader_abort,
    })
}

fn run_download_writer(download: &Arc<ProgressiveDownload>, response: Response, mut out: File) {
    let deadline = Instant::now() + STREAM_DOWNLOAD_DEADLINE;
    let total_len = download.total_len;
    let limit = total_len.min(MAX_STREAM_DOWNLOAD_BYTES);
    let cancel_check = || download.cancelled.load(Ordering::Acquire);
    let mut reader = CancelReader {
        inner: DeadlineReader::new(response.take(limit.saturating_add(1)), deadline),
        cancel: Some(&cancel_check),
    };
    let mut buf = vec![0u8; 64 * 1024];
    let mut copied = 0u64;

    let write_outcome: Result<()> = (|| {
        loop {
            let read = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(map_stream_error(err)),
            };
            out.write_all(&buf[..read]).map_err(AudioError::FileOpen)?;
            copied = copied.saturating_add(read as u64);
            if copied > MAX_STREAM_DOWNLOAD_BYTES {
                return Err(AudioError::Network(format!(
                    "远程媒体超过 {MAX_STREAM_DOWNLOAD_BYTES} 字节上限"
                )));
            }
            {
                let mut guard = download
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                guard.written = copied;
            }
            download.cv.notify_all();
        }
        out.flush().map_err(AudioError::FileOpen)?;
        if copied != total_len {
            return Err(AudioError::Network(format!(
                "远程媒体传输不完整：期望 {total_len} 字节，实际 {copied} 字节"
            )));
        }
        Ok(())
    })();

    // 先关闭写句柄再尝试原子转正为 `.media`，Windows 上可避免自身写句柄阻碍重命名。
    drop(out);

    match write_outcome {
        Ok(()) => {
            let committed = download.try_commit_temp();
            {
                let mut guard = download
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                guard.written = total_len;
                guard.committed = committed;
                guard.completed = true;
                guard.stall_since = None;
            }
            if committed {
                remove_active_if_same(&download.final_path, Arc::as_ptr(download));
            }
            download.cv.notify_all();
        }
        Err(err) => {
            {
                let mut guard = download
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if guard.error.is_none() {
                    guard.error = Some(err.to_string());
                }
                guard.stall_since = None;
            }
            remove_active_if_same(&download.final_path, Arc::as_ptr(download));
            download.cv.notify_all();
        }
    }
}

struct WaitingGuard<'a> {
    download: &'a ProgressiveDownload,
    active: bool,
}

impl<'a> WaitingGuard<'a> {
    fn enter(download: &'a ProgressiveDownload, guard: &mut DownloadState) -> Self {
        if guard.waiting_readers == 0 {
            guard.stall_since = Some(Instant::now());
        }
        guard.waiting_readers += 1;
        Self {
            download,
            active: true,
        }
    }

    fn exit(&mut self, guard: &mut DownloadState) {
        if self.active {
            self.active = false;
            guard.waiting_readers = guard.waiting_readers.saturating_sub(1);
            if guard.waiting_readers == 0 {
                guard.stall_since = None;
            }
        }
    }
}

impl Drop for WaitingGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut guard = self
                .download
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.exit(&mut guard);
        }
    }
}

/// 面向 Symphonia 的可 seek 渐进流读取端。
/// 所有位置计算以已知 `total_len` 为准，不会因底层临时文件尚未写满而算错 `SeekFrom::End`。
/// 字段顺序即析构顺序，`file` 必须在 `download` 之前，确保 Windows 上先关闭读句柄，
/// `ProgressiveDownload::drop` 再去 rename/remove 临时文件时不会被自身句柄阻塞。
pub(crate) struct ProgressiveHttpMediaSource {
    file: File,
    download: Arc<ProgressiveDownload>,
    file_pos: u64,
    pos: u64,
    aborted: Arc<AtomicBool>,
    in_prepare: Arc<AtomicBool>,
    prepare_token: Option<PrepareToken>,
}

impl ProgressiveHttpMediaSource {
    fn attach(
        download: Arc<ProgressiveDownload>,
        prepare_token: Option<PrepareToken>,
    ) -> Result<(Self, ProgressiveAbort)> {
        let file = download
            .open_readable_file()
            .map_err(AudioError::FileOpen)?;
        let aborted = Arc::new(AtomicBool::new(false));
        let in_prepare = Arc::new(AtomicBool::new(prepare_token.is_some()));
        let handle = ProgressiveAbort {
            aborted: Arc::clone(&aborted),
            in_prepare: Arc::clone(&in_prepare),
            download: Arc::clone(&download),
        };
        Ok((
            Self {
                download,
                file,
                file_pos: 0,
                pos: 0,
                aborted,
                in_prepare,
                prepare_token,
            },
            handle,
        ))
    }

    fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
            || self.download.cancelled.load(Ordering::Acquire)
            || (self.in_prepare.load(Ordering::Acquire)
                && self
                    .prepare_token
                    .as_ref()
                    .is_some_and(PrepareToken::is_stale))
    }

    fn wait_until_available(&self) -> io::Result<u64> {
        let mut guard = self
            .download
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        if self.pos >= self.download.total_len {
            // 已读到文件末尾，短暂等待后台线程把最后一次转正收尾，再返回 EOF。
            let finish_deadline = Instant::now() + Duration::from_secs(2);
            while !guard.completed
                && guard.error.is_none()
                && !self.is_aborted()
                && Instant::now() < finish_deadline
            {
                let (next, _) = self
                    .download
                    .cv
                    .wait_timeout(guard, READ_WAIT_POLL)
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next;
            }
            return Ok(self.download.total_len);
        }

        if guard.written > self.pos {
            return Ok(guard.written);
        }

        let mut wait_guard = WaitingGuard::enter(&self.download, &mut guard);
        while guard.written <= self.pos && !guard.completed && guard.error.is_none() {
            if self.is_aborted() {
                wait_guard.exit(&mut guard);
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "读取已取消",
                ));
            }
            let (next, _) = self
                .download
                .cv
                .wait_timeout(guard, READ_WAIT_POLL)
                .unwrap_or_else(PoisonError::into_inner);
            guard = next;
        }
        wait_guard.exit(&mut guard);

        if self.is_aborted() {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "读取已取消",
            ));
        }
        if guard.written > self.pos {
            return Ok(guard.written);
        }
        if let Some(err) = &guard.error {
            // 不能用 `UnexpectedEof`，解码器会把它当成正常播完，进而自动跳下一首。
            // 下载中途失败必须当作连接中断上报，才能让 UI 停在错误态而不是换曲。
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, err.clone()));
        }
        Ok(guard.written)
    }
}

impl Read for ProgressiveHttpMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let avail = self.wait_until_available()?;
        if self.pos >= self.download.total_len || self.pos >= avail {
            return Ok(0);
        }
        if self.file_pos != self.pos {
            self.file.seek(SeekFrom::Start(self.pos))?;
            self.file_pos = self.pos;
        }
        let max_len = (avail - self.pos).min(buf.len() as u64) as usize;
        let read = self.file.read(&mut buf[..max_len])?;
        self.pos = self.pos.saturating_add(read as u64);
        self.file_pos = self.pos;
        Ok(read)
    }
}

impl Seek for ProgressiveHttpMediaSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target: i128 = match pos {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(delta) => i128::from(self.pos) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(self.download.total_len) + i128::from(delta),
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek 偏移不能小于 0",
            ));
        }
        self.pos = u64::try_from(target).unwrap_or(u64::MAX);
        Ok(self.pos)
    }
}

impl MediaSource for ProgressiveHttpMediaSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.download.total_len)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{ProgressiveStart, attach_in_flight, cancel_for_path, start_progressive};

    /// 启动一个可控、分两段推送数据的本地 HTTP 服务，第一段发完后停在门闩上，
    /// 用来严格证明「第二段还没发完之前，渐进流就已经可以打开并读取播放」。
    fn spawn_gated_http_server(
        first_chunk: Vec<u8>,
        second_chunk: Vec<u8>,
    ) -> (String, Arc<(Mutex<bool>, Condvar)>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定本地端口");
        let addr = listener.local_addr().expect("本地地址");
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let server_gate = Arc::clone(&gate);
        let total = first_chunk.len() + second_chunk.len();

        thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf);
            let header =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n");
            if stream.write_all(header.as_bytes()).is_err() {
                return;
            }
            if stream.write_all(&first_chunk).is_err() {
                return;
            }
            let _ = stream.flush();

            let (lock, cv) = &*server_gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                let (next, timeout) = cv.wait_timeout(released, Duration::from_secs(5)).unwrap();
                released = next;
                if timeout.timed_out() {
                    return;
                }
            }
            let _ = stream.write_all(&second_chunk);
            let _ = stream.flush();
        });

        (format!("http://{addr}/track.bin"), gate)
    }

    #[test]
    fn progressive_stream_starts_before_full_download_and_commits_cache() {
        let temp = tempfile::tempdir().unwrap();
        let final_path = temp.path().join("track.media");
        let first = vec![0x11u8; 300 * 1024];
        let second = vec![0x22u8; 300 * 1024];
        let (url, gate) = spawn_gated_http_server(first.clone(), second.clone());

        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        let response = client.get(&url).send().unwrap();

        let started = start_progressive(
            response,
            temp.path(),
            &final_path,
            (first.len() + second.len()) as u64,
            None,
            None,
            None,
        )
        .expect("应仅等首包就返回");

        let ProgressiveStart::Streaming {
            mut source,
            download,
            ..
        } = started
        else {
            panic!("大文件在第二段未发出前应处于渐进流状态");
        };

        // 此时第二段尚未释放，读端应已能立刻读出前 256 KiB 数据。
        assert!(!download.snapshot().completed);
        let mut head = vec![0u8; 256 * 1024];
        source.read_exact(&mut head).unwrap();
        assert!(head.iter().all(|&b| b == 0x11));

        // 同时验证同路径在途复用与读端独立中止，新开第二个读端跳到尾部等待，然后中止它不影响下载。
        let (mut second_reader, _dl2, abort2) =
            attach_in_flight(&final_path, None).expect("同路径应复用在途下载");
        second_reader.seek(SeekFrom::End(-64)).unwrap();
        let abort_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            abort2.abort();
        });
        let mut tail_buf = [0u8; 64];
        let abort_err = second_reader
            .read(&mut tail_buf)
            .expect_err("独立中止应立即唤醒阻塞读");
        assert_eq!(abort_err.kind(), std::io::ErrorKind::ConnectionAborted);
        abort_thread.join().unwrap();
        drop(second_reader);

        // 验证快速连续拖动进度条时，PrepareToken 世代推进能唤醒阻塞准备读端且不破坏下载。
        let latest = Arc::new(std::sync::atomic::AtomicU64::new(7));
        let token = super::PrepareToken::new(Arc::clone(&latest), 7);
        let (mut seek_reader, _dl3, _abort3) =
            attach_in_flight(&final_path, Some(token)).expect("同路径应复用在途下载");
        seek_reader.seek(SeekFrom::End(-32)).unwrap();
        let bumper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            latest.store(8, std::sync::atomic::Ordering::Release);
        });
        let seek_err = seek_reader
            .read(&mut tail_buf[..32])
            .expect_err("世代推进应唤醒旧准备读端");
        assert_eq!(seek_err.kind(), std::io::ErrorKind::ConnectionAborted);
        bumper.join().unwrap();
        drop(seek_reader);

        // 释放第二段，原读端顺滑读完剩余字节并自动转正 `.media` 缓存文件。
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let mut rest = Vec::new();
        source.read_to_end(&mut rest).unwrap();
        assert_eq!(rest.len(), (first.len() - 256 * 1024) + second.len());
        assert!(
            rest[..(first.len() - 256 * 1024)]
                .iter()
                .all(|&b| b == 0x11)
        );
        assert!(
            rest[(first.len() - 256 * 1024)..]
                .iter()
                .all(|&b| b == 0x22)
        );

        drop(source);
        drop(download);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !final_path.is_file() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(final_path.is_file(), "下载完成后应自动转正为磁盘缓存");
        assert_eq!(
            std::fs::metadata(&final_path).unwrap().len(),
            (first.len() + second.len()) as u64
        );
    }

    #[test]
    fn cancelling_progressive_download_wakes_reader_and_cleans_temp() {
        let temp = tempfile::tempdir().unwrap();
        let final_path = temp.path().join("cancel.media");
        let first = vec![0xAAu8; 300 * 1024];
        let second = vec![0xBBu8; 300 * 1024];
        let (url, gate) = spawn_gated_http_server(first.clone(), second.clone());

        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        let response = client.get(&url).send().unwrap();

        let ProgressiveStart::Streaming {
            mut source,
            download,
            ..
        } = start_progressive(
            response,
            temp.path(),
            &final_path,
            (first.len() + second.len()) as u64,
            None,
            None,
            None,
        )
        .unwrap()
        else {
            panic!("应进入渐进下载态");
        };

        source
            .seek(SeekFrom::Start((first.len() + 1024) as u64))
            .unwrap();
        let path_for_cancel = final_path.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            cancel_for_path(&path_for_cancel);
        });
        let mut buf = [0u8; 32];
        let err = source.read(&mut buf).expect_err("取消下载应立即唤醒阻塞读");
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionAborted);
        canceller.join().unwrap();

        // 释放服务端门闩让后台写线程迅速收尾并触发 Drop 清理临时文件。
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        drop(source);
        drop(download);

        let deadline = Instant::now() + Duration::from_secs(2);
        while std::fs::read_dir(temp.path()).unwrap().next().is_some() && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!final_path.is_file(), "未完成下载不得转正成正式缓存");
        assert!(
            std::fs::read_dir(temp.path()).unwrap().next().is_none(),
            "取消后应清理临时文件"
        );
    }
}
