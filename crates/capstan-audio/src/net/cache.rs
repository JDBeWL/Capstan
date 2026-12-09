//! 流媒体磁盘缓存，包括预算、LRU 淘汰、原子写入与缓存键。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::blocking::Response;

use capstan_net_guard::DeadlineReader;

use crate::error::{AudioError, Result};

use super::sources::{
    CancelCheck, CancelReader, ProgressCallback, download_ratio, map_stream_error,
};

/// 默认流媒体磁盘缓存上限（768 MB，占默认 1 GB 统一缓存预算的 75%），超出后按最近修改时间淘汰到 75%。
pub const STREAM_CACHE_BUDGET: u64 = 768 * 1024 * 1024;
/// 单条远程媒体落盘硬上限（1 GiB）。缓存预算管总量，这里防止单个异常响应或
/// 无限流在预算核算之前就把磁盘写满。
pub const MAX_STREAM_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
/// 单次下载与拼接的整体截止时间，防止慢速滴流绕过单请求超时。
pub(crate) const STREAM_DOWNLOAD_DEADLINE: Duration = Duration::from_secs(600);
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static ACTIVE_STREAM_BUDGET: AtomicU64 = AtomicU64::new(STREAM_CACHE_BUDGET);

/// 动态调整流媒体磁盘缓存预算（由设置面板的统一缓存上限驱动）。
pub fn set_stream_cache_budget(bytes: u64) {
    ACTIVE_STREAM_BUDGET.store(bytes.max(64 * 1024 * 1024), Ordering::Relaxed);
}

/// 当前生效的流媒体磁盘缓存预算。
#[must_use]
pub fn stream_cache_budget() -> u64 {
    ACTIVE_STREAM_BUDGET.load(Ordering::Relaxed)
}

/// 按最近修改时间淘汰超出 `budget` 的 `.media` 缓存文件，同时清理崩溃或强退留下的过期 `.tmp`。
pub fn prune_stream_cache(dir: &Path, budget: u64) {
    prune_stream_cache_keeping(dir, budget, None);
}

/// 与 [`prune_stream_cache`] 相同，但始终保留 `keep` 指向的文件。
/// 刚落盘与刚打开的缓存必须受保护，否则单曲大于预算时会被自己触发的一次淘汰立刻删掉。
pub(crate) fn prune_stream_cache_keeping(dir: &Path, budget: u64, keep: Option<&Path>) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total = 0u64;
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        // 下载线程已分离且 release 启用 `panic = "abort"`，强退会留下 `.<name>.pid.seq.tmp`。
        // 超过一小时的临时文件不可能还有活跃下载，直接清理，避免永久占用磁盘。
        if path.extension().is_some_and(|ext| ext == "tmp") {
            let stale = metadata
                .modified()
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= Duration::from_secs(3600));
            if stale {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        if path.extension().is_none_or(|ext| ext != "media") {
            continue;
        }
        if keep.is_some_and(|keep| keep == path) {
            total = total.saturating_add(metadata.len());
            files.push((
                metadata.modified().unwrap_or(UNIX_EPOCH),
                metadata.len(),
                path,
            ));
            continue;
        }
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        total = total.saturating_add(metadata.len());
        files.push((modified, metadata.len(), path));
    }
    if total <= budget {
        return;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    let target = budget / 4 * 3;
    for (_, size, path) in files {
        if total <= target {
            break;
        }
        if keep.is_some_and(|keep| keep == path) {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

/// 206 部分响应只有在覆盖整个文件（`bytes 0-(total-1)/total`）时才能当作完整媒体落盘。
/// 某些 CDN 对开放式 Range 只返回首个分片，若直接缓存会被永久当成残缺文件复用。
pub(super) fn ensure_partial_content_is_complete(response: &Response) -> Result<()> {
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return Ok(());
    }
    let Some(value) = response.headers().get(reqwest::header::CONTENT_RANGE) else {
        return Err(AudioError::Network(
            "服务器返回 206 但缺少 Content-Range，拒绝缓存".to_owned(),
        ));
    };
    let value = value
        .to_str()
        .map_err(|_| AudioError::Network("Content-Range 不是合法文本".to_owned()))?;
    let complete = value
        .trim()
        .strip_prefix("bytes")
        .map(str::trim)
        .and_then(|rest| rest.split_once('/'))
        .and_then(|(range, total)| {
            let (start, end) = range.split_once('-')?;
            let start: u64 = start.trim().parse().ok()?;
            let end: u64 = end.trim().parse().ok()?;
            let total: u64 = total.trim().parse().ok()?;
            Some(start == 0 && end.checked_add(1) == Some(total))
        })
        .unwrap_or(false);
    if !complete {
        return Err(AudioError::Network(format!(
            "服务器返回了不完整的 206 分片（{value}），拒绝缓存"
        )));
    }
    Ok(())
}

pub(super) fn stream_to_cache(
    response: &mut Response,
    cache: &Path,
    limit: u64,
    cancel: CancelCheck<'_>,
    on_progress: ProgressCallback<'_>,
) -> Result<()> {
    let tmp = temp_cache_path(cache);
    let deadline = Instant::now() + STREAM_DOWNLOAD_DEADLINE;
    let result = (|| -> Result<()> {
        ensure_partial_content_is_complete(response)?;
        let declared = response.content_length();
        if declared.is_some_and(|len| len > limit) {
            return Err(AudioError::Network(format!(
                "远程媒体超过 {limit} 字节上限"
            )));
        }
        let mut out = File::create(&tmp).map_err(AudioError::FileOpen)?;
        let mut reader = CancelReader {
            inner: DeadlineReader::new(response.take(limit.saturating_add(1)), deadline),
            cancel,
        };
        let mut buf = vec![0u8; 64 * 1024];
        let mut copied = 0u64;
        let mut last_ratio = -1.0f32;
        let mut last_emit = Instant::now();
        loop {
            let read = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(map_stream_error(err)),
            };
            out.write_all(&buf[..read]).map_err(AudioError::FileOpen)?;
            copied = copied.saturating_add(read as u64);
            if copied > limit {
                return Err(AudioError::Network(format!(
                    "远程媒体超过 {limit} 字节上限"
                )));
            }
            if let (Some(report), Some(expected)) = (on_progress, declared.filter(|&len| len > 0)) {
                let ratio = download_ratio(copied, expected);
                let now = Instant::now();
                if last_ratio < 0.0
                    || (ratio - last_ratio) >= 0.02
                    || now.duration_since(last_emit) >= Duration::from_millis(120)
                {
                    last_ratio = ratio;
                    last_emit = now;
                    report(ratio);
                }
            }
        }
        out.flush().map_err(AudioError::FileOpen)?;
        // 服务端声明了长度就必须收满，否则说明连接提前中断或被分片响应截断。
        // 不校验会把残缺文件原子重命名成 `.media`，之后一直当作完整缓存复用。
        if let Some(expected) = declared
            && copied != expected
        {
            return Err(AudioError::Network(format!(
                "远程媒体传输不完整：期望 {expected} 字节，实际 {copied} 字节"
            )));
        }
        if let (Some(report), Some(_)) = (on_progress, declared.filter(|&len| len > 0))
            && last_ratio < 1.0
        {
            report(1.0);
        }
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, cache) {
        let _ = fs::remove_file(&tmp);
        return Err(AudioError::FileOpen(err));
    }
    Ok(())
}

/// 命中流媒体磁盘缓存时刷新修改时间，使 `prune_stream_cache` 按真实 LRU 而非写入顺序淘汰。
pub(super) fn touch_cache_file(path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

pub(crate) fn temp_cache_path(cache: &Path) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = cache
        .file_name()
        .map_or_else(|| "media".to_owned(), |n| n.to_string_lossy().into_owned());
    cache.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()))
}

/// 跨版本稳定的 FNV-1a 缓存键，避免 `DefaultHasher` 随 Rust 升级失效。
pub(super) fn cache_file(dir: &Path, key: &str) -> PathBuf {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    dir.join(format!("{hash:016x}.media"))
}
