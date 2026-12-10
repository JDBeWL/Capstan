//! 后台异步文件打开、跳转与预填工作线程（`capstan-audio-loader`）。将磁盘打开、
//! 容器索引（如 `WavPack` 整文件读取）与 `prefill` 从控制线程剥离，确保慢盘或大文件
//! 换曲期间仍能微秒级响应暂停、音量与快速换曲；世代号 `load_gen` 与 `preload_gen` 丢弃过期请求。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, unbounded};

use crate::decode::TrackDecoder;
use crate::error::{AudioError, Result};
use crate::mix::{MixPlan, NextTrack};
use crate::net::MediaInput;
use crate::pipeline::{PreparedNext, PreparedTrack};
use crate::progressive::{PrepareToken, ProgressiveAbort, ProgressiveDownload};

pub(crate) struct PreparedLoad {
    pub(crate) track: PreparedTrack,
    pub(crate) download: Option<Arc<ProgressiveDownload>>,
    pub(crate) reader_abort: Option<ProgressiveAbort>,
}

pub(crate) enum LoadRequest {
    Load {
        generation: u64,
        input: MediaInput,
        start: Duration,
        autoplay: bool,
    },
    Seek {
        generation: u64,
        input: MediaInput,
        position: Duration,
    },
    Preload {
        generation: u64,
        after: PathBuf,
        next: NextTrack,
        in_start: Duration,
    },
    PreviewMix {
        generation: u64,
        from: PathBuf,
        from_start: Duration,
        to: PathBuf,
        plan: MixPlan,
    },
}

pub(crate) enum LoadResponse {
    Buffering {
        generation: u64,
        ratio: f32,
    },
    Loaded {
        generation: u64,
        input: MediaInput,
        autoplay: bool,
        result: Result<Box<PreparedLoad>>,
    },
    Sought {
        generation: u64,
        result: Result<Box<PreparedLoad>>,
    },
    Preloaded {
        generation: u64,
        after: PathBuf,
        result: Result<Box<PreparedNext>>,
    },
    PreviewReady {
        generation: u64,
        from_path: PathBuf,
        plan: Box<MixPlan>,
        result: Result<Box<(PreparedTrack, PreparedTrack)>>,
    },
}

pub(crate) struct AudioLoader {
    tx: Option<Sender<LoadRequest>>,
    rx: Receiver<LoadResponse>,
    latest_load: Arc<AtomicU64>,
    latest_preload: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl AudioLoader {
    pub(crate) fn spawn() -> Self {
        let (req_tx, req_rx) = unbounded::<LoadRequest>();
        let (resp_tx, resp_rx) = unbounded::<LoadResponse>();
        let latest_load = Arc::new(AtomicU64::new(0));
        let latest_preload = Arc::new(AtomicU64::new(0));

        let load_gen = Arc::clone(&latest_load);
        let preload_gen = Arc::clone(&latest_preload);
        let handle = thread::Builder::new()
            .name("capstan-audio-loader".to_owned())
            .spawn(move || run_loader(&req_rx, &resp_tx, &load_gen, &preload_gen))
            .ok();

        let tx = handle.is_some().then_some(req_tx);
        Self {
            tx,
            rx: resp_rx,
            latest_load,
            latest_preload,
            handle,
        }
    }

    pub(crate) fn receiver(&self) -> &Receiver<LoadResponse> {
        &self.rx
    }

    pub(crate) fn is_available(&self) -> bool {
        self.tx.is_some()
    }

    pub(crate) fn next_load_gen(&self) -> u64 {
        self.latest_load.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn current_load_gen(&self) -> u64 {
        self.latest_load.load(Ordering::Acquire)
    }

    pub(crate) fn next_preload_gen(&self) -> u64 {
        self.latest_preload.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn current_preload_gen(&self) -> u64 {
        self.latest_preload.load(Ordering::Acquire)
    }

    /// 作废所有在途加载与预载请求（如停止、切设备、切输出模式时）。
    pub(crate) fn cancel_all(&self) {
        self.latest_load.fetch_add(1, Ordering::AcqRel);
        self.latest_preload.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn cancel_preload(&self) {
        self.latest_preload.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn send(&self, req: LoadRequest) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(req).is_ok())
    }
}

impl Drop for AudioLoader {
    fn drop(&mut self) {
        self.cancel_all();
        // 关闭发送端让工作线程从 `recv()` 自然退出。
        drop(self.tx.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn prepare_input(
    input: &MediaInput,
    start: Duration,
    cancel: Option<&dyn Fn() -> bool>,
    on_progress: Option<&dyn Fn(f32)>,
) -> Result<PreparedLoad> {
    prepare_input_with_token(input, start, cancel, on_progress, None)
}

fn prepare_input_with_token(
    input: &MediaInput,
    start: Duration,
    cancel: Option<&dyn Fn() -> bool>,
    on_progress: Option<&dyn Fn(f32)>,
    prepare_token: Option<PrepareToken>,
) -> Result<PreparedLoad> {
    let (mut decoder, download, reader_abort) =
        TrackDecoder::open_input_progressive(input, cancel, on_progress, prepare_token)?;
    let duration = decoder.total_duration().unwrap_or(Duration::ZERO);
    let target = if input.is_live() {
        Duration::ZERO
    } else if duration > Duration::ZERO {
        start.min(duration)
    } else {
        start
    };
    if !target.is_zero()
        && let Err(err) = decoder.seek(target)
    {
        if let Some(abort) = &reader_abort {
            abort.abort();
        }
        return Err(err);
    }
    if let Err(err) = decoder.prefill() {
        if let Some(abort) = &reader_abort {
            abort.abort();
        }
        return Err(err);
    }
    if let Some(abort) = &reader_abort {
        abort.finish_prepare();
    }
    Ok(PreparedLoad {
        track: PreparedTrack {
            path: input.display_path(),
            track_id: input.track_id(),
            decoder,
            duration,
            start: target,
        },
        download,
        reader_abort,
    })
}

fn prepare_track(path: &Path, start: Duration) -> Result<PreparedTrack> {
    prepare_input(&MediaInput::local(path), start, None, None).map(|loaded| loaded.track)
}

fn run_loader(
    rx: &Receiver<LoadRequest>,
    tx: &Sender<LoadResponse>,
    latest_load: &Arc<AtomicU64>,
    latest_preload: &Arc<AtomicU64>,
) {
    while let Ok(request) = rx.recv() {
        match request {
            LoadRequest::Load {
                generation,
                input,
                start,
                autoplay,
            } => {
                if latest_load.load(Ordering::Acquire) != generation {
                    continue;
                }
                // 把世代检查传给下载层，换曲或退出时正在进行的远程缓存下载能立刻中断，
                // 不必等 300s/600s 超时。
                let cancel = || latest_load.load(Ordering::Acquire) != generation;
                let progress = |ratio: f32| {
                    if latest_load.load(Ordering::Acquire) == generation {
                        let _ = tx.send(LoadResponse::Buffering { generation, ratio });
                    }
                };
                let token = PrepareToken::new(Arc::clone(latest_load), generation);
                let result = prepare_input_with_token(
                    &input,
                    start,
                    Some(&cancel),
                    Some(&progress),
                    Some(token),
                )
                .map(Box::new);
                if latest_load.load(Ordering::Acquire) != generation {
                    if let Ok(loaded) = result
                        && let Some(abort) = &loaded.reader_abort
                    {
                        abort.abort();
                    }
                    continue;
                }
                let _ = tx.send(LoadResponse::Loaded {
                    generation,
                    input,
                    autoplay,
                    result,
                });
            }
            LoadRequest::Seek {
                generation,
                input,
                position,
            } => {
                if latest_load.load(Ordering::Acquire) != generation {
                    continue;
                }
                let cancel = || latest_load.load(Ordering::Acquire) != generation;
                let token = PrepareToken::new(Arc::clone(latest_load), generation);
                let result =
                    prepare_input_with_token(&input, position, Some(&cancel), None, Some(token))
                        .map(Box::new);
                if latest_load.load(Ordering::Acquire) != generation {
                    if let Ok(loaded) = result
                        && let Some(abort) = &loaded.reader_abort
                    {
                        abort.abort();
                    }
                    continue;
                }
                let _ = tx.send(LoadResponse::Sought { generation, result });
            }
            LoadRequest::Preload {
                generation,
                after,
                next,
                in_start,
            } => {
                if latest_preload.load(Ordering::Acquire) != generation {
                    continue;
                }
                // 预载同样要能随换曲与退出中断，远程流的下载会阻塞在解码器里。
                let cancel = || latest_preload.load(Ordering::Acquire) != generation;
                let token = PrepareToken::new(Arc::clone(latest_preload), generation);
                // 有完整媒体入口时按入口打开，保留请求头、格式提示与续签回调；
                // 只有旧调用方未提供入口时才退回本地路径。
                let result = match next.input.as_ref() {
                    Some(input) => {
                        prepare_input_with_token(input, in_start, Some(&cancel), None, Some(token))
                    }
                    None => prepare_input_with_token(
                        &MediaInput::local(&next.path),
                        in_start,
                        Some(&cancel),
                        None,
                        Some(token),
                    ),
                }
                .map(|loaded| {
                    let prepared = loaded.track;
                    Box::new(PreparedNext {
                        next,
                        decoder: prepared.decoder,
                        in_start: prepared.start,
                        download: loaded.download,
                        reader_abort: loaded.reader_abort,
                    })
                });
                if latest_preload.load(Ordering::Acquire) != generation {
                    // 预载过期时，中止其读端并取消后台下载，别让已废弃的曲目继续下载。
                    if let Ok(prepared) = result {
                        prepared.cancel_handles();
                    }
                    continue;
                }
                let _ = tx.send(LoadResponse::Preloaded {
                    generation,
                    after,
                    result,
                });
            }
            LoadRequest::PreviewMix {
                generation,
                from,
                from_start,
                to,
                plan,
            } => {
                if latest_load.load(Ordering::Acquire) != generation {
                    continue;
                }
                let result = (|| -> Result<Box<(PreparedTrack, PreparedTrack)>> {
                    let from_track = prepare_track(&from, from_start)?;
                    if latest_load.load(Ordering::Acquire) != generation {
                        return Err(AudioError::Decode("预览请求已过期".to_owned()));
                    }
                    let to_track = prepare_track(&to, plan.in_start)?;
                    Ok(Box::new((from_track, to_track)))
                })();
                if latest_load.load(Ordering::Acquire) != generation {
                    continue;
                }
                let _ = tx.send(LoadResponse::PreviewReady {
                    generation,
                    from_path: from,
                    plan: Box::new(plan),
                    result,
                });
            }
        }
    }
}
