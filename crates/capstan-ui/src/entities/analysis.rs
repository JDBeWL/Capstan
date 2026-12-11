//! 后台曲目分析实体。管理专用分析线程、三级优先级队列与磁盘缓存。
//! 结果落地后发出 [`AnalysisEvent::Ready`]，不随播放进度轮询重绘。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use capstan_analysis::{Cancel, TrackAnalysis, analyze_file_slice};
use capstan_core::{FileStamp, Track, TrackId};

use crate::persist::PersistenceHandle;
use crate::platform::*;
use crate::store::ReadStore;

/// 任务优先级。数字越小越先执行，顺序为当前曲 > 接下来几首 > 后台整库扫描。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AnalysisPriority {
    High = 0,
    Medium = 1,
    Low = 2,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AnalysisEvent {
    Ready(TrackId),
    Forgotten(Vec<TrackId>),
    /// 启动时从磁盘缓存批量恢复完成，附带已就绪的 `(TrackId, bpm)`。
    Hydrated(Vec<(TrackId, f32)>),
    Failed(TrackId),
}

struct Job {
    id: TrackId,
    path: PathBuf,
    /// CUE 子轨的区间。缺少它会把整张镜像当成一首，BPM 与响度全部失真。
    range: Option<capstan_audio::TrackRange>,
    stamp: FileStamp,
    bpm_tag: Option<f32>,
    priority: AnalysisPriority,
}

struct WorkerOutcome {
    id: TrackId,
    result: Option<Arc<TrackAnalysis>>,
}

struct SharedQueue {
    jobs: Mutex<VecDeque<Job>>,
    queued_ids: Mutex<HashSet<TrackId>>,
    wake: Condvar,
    shutdown: AtomicBool,
    background_enabled: AtomicBool,
    cancel_current: Cancel,
}

impl SharedQueue {
    fn new() -> Self {
        Self {
            jobs: Mutex::new(VecDeque::new()),
            queued_ids: Mutex::new(HashSet::new()),
            wake: Condvar::new(),
            shutdown: AtomicBool::new(false),
            background_enabled: AtomicBool::new(false),
            cancel_current: Cancel::new(),
        }
    }

    fn enqueue(&self, job: Job) {
        let Ok(mut jobs) = self.jobs.lock() else {
            return;
        };
        let Ok(mut ids) = self.queued_ids.lock() else {
            return;
        };
        if ids.contains(&job.id) {
            // 已在队列里时若新请求优先级更高，直接提升并重排。
            if let Some(existing) = jobs.iter_mut().find(|item| item.id == job.id)
                && job.priority < existing.priority
            {
                existing.priority = job.priority;
                let mut vec: Vec<Job> = jobs.drain(..).collect();
                vec.sort_by_key(|item| item.priority);
                jobs.extend(vec);
            }
            return;
        }
        ids.insert(job.id);
        let pos = jobs
            .iter()
            .position(|existing| job.priority < existing.priority)
            .unwrap_or(jobs.len());
        jobs.insert(pos, job);
        self.wake.notify_one();
    }

    fn pop(&self) -> Option<Job> {
        let mut jobs = self.jobs.lock().ok()?;
        loop {
            if self.shutdown.load(Ordering::Acquire) {
                return None;
            }
            if let Some(front) = jobs.front() {
                if front.priority == AnalysisPriority::Low
                    && !self.background_enabled.load(Ordering::Acquire)
                {
                    // 后台整库扫描关闭时跳过低优先级任务，但仍响应高与中优先级任务。
                    let drop_id = front.id;
                    jobs.pop_front();
                    if let Ok(mut ids) = self.queued_ids.lock() {
                        ids.remove(&drop_id);
                    }
                    continue;
                }
                let job = jobs.pop_front()?;
                if let Ok(mut ids) = self.queued_ids.lock() {
                    ids.remove(&job.id);
                }
                return Some(job);
            }
            jobs = self.wake.wait(jobs).ok()?;
        }
    }

    fn clear_low_priority(&self) {
        if let (Ok(mut jobs), Ok(mut ids)) = (self.jobs.lock(), self.queued_ids.lock()) {
            jobs.retain(|job| {
                let keep = job.priority != AnalysisPriority::Low;
                if !keep {
                    ids.remove(&job.id);
                }
                keep
            });
        }
    }
}

pub struct AnalysisEntity {
    results: HashMap<TrackId, Arc<TrackAnalysis>>,
    failed: HashSet<TrackId>,
    queue: Arc<SharedQueue>,
    worker: Option<JoinHandle<()>>,
    persistence: PersistenceHandle,
    _pump: Task<()>,
    _hydrate: Option<Task<()>>,
}

impl EventEmitter<AnalysisEvent> for AnalysisEntity {}

impl AnalysisEntity {
    pub fn new(persistence: PersistenceHandle, cx: &mut Context<Self>) -> Self {
        let queue = Arc::new(SharedQueue::new());
        let (tx, rx) = async_channel::unbounded::<WorkerOutcome>();

        let cache = persistence.open_reader();
        let worker_queue = Arc::clone(&queue);
        let worker_persistence = persistence.clone();
        let worker = thread::Builder::new()
            .name("capstan-analysis".to_owned())
            .spawn(move || run_worker(&worker_queue, cache.as_ref(), &tx, &worker_persistence))
            .ok();

        let pump = cx.spawn(async move |this, cx| {
            // 结果通道是异步的，没有结果时协程挂起，不再每 100ms 唤醒一次。
            while let Ok(first) = rx.recv().await {
                let mut batch = vec![first];
                while let Ok(item) = rx.try_recv() {
                    batch.push(item);
                }
                let alive = this
                    .update(cx, |this, cx| {
                        for item in batch {
                            if let Some(analysis) = item.result {
                                this.failed.remove(&item.id);
                                this.results.insert(item.id, analysis);
                                cx.emit(AnalysisEvent::Ready(item.id));
                            } else {
                                this.failed.insert(item.id);
                                cx.emit(AnalysisEvent::Failed(item.id));
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        Self {
            results: HashMap::new(),
            failed: HashSet::new(),
            queue,
            worker,
            persistence,
            _pump: pump,
            _hydrate: None,
        }
    }

    /// 取内存缓存中的分析结果；未就绪时返回 `None`。
    pub fn get(&self, id: TrackId) -> Option<Arc<TrackAnalysis>> {
        self.results.get(&id).map(Arc::clone)
    }

    /// 是否已经持有该曲目的内存分析结果。
    pub fn is_analyzed(&self, id: TrackId) -> bool {
        self.results.contains_key(&id)
    }

    /// 丢掉这些曲目的内存分析结果，让它们重新可被排队分析。文件内容被替换或曲目被
    /// 移出曲库时都要走这里，因为结果按 id 缓存，不丢的话 [`Self::request`] 会认为
    /// 「已经分析过」，旧 BPM 会一直跟着这个 id。磁盘缓存保留，撤销删除后可直接恢复。
    pub fn forget(&mut self, ids: &[TrackId], cx: &mut Context<Self>) {
        let mut forgotten = Vec::new();
        let mut cleared_failure = false;
        for id in ids {
            if self.results.remove(id).is_some() {
                forgotten.push(*id);
            }
            cleared_failure |= self.failed.remove(id);
        }
        if !forgotten.is_empty() {
            cx.emit(AnalysisEvent::Forgotten(forgotten));
            cx.notify();
        } else if cleared_failure {
            cx.notify();
        }
    }

    /// 取内存缓存中的调性估计结果；未分析或无调性时返回 `None`。
    pub fn key(&self, id: TrackId) -> Option<capstan_analysis::KeyInfo> {
        self.results.get(&id).and_then(|analysis| analysis.key)
    }

    /// 取内存缓存中的 Camelot 调性短码（如 `"8B"`）；未就绪时返回 `None`。
    pub fn camelot(&self, id: TrackId) -> Option<String> {
        self.key(id).map(|info| info.camelot_code())
    }

    /// 从磁盘缓存批量恢复已分析曲目，不触发任何音频解码，用于启动后即刻填充 BPM 与智能混排数据。
    #[allow(clippy::used_underscore_binding)]
    pub fn hydrate_cached(&mut self, tracks: Vec<(TrackId, FileStamp)>, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        let handle = self.persistence.clone();
        self._hydrate = Some(cx.spawn(async move |this, cx| {
            let loaded = executor
                .spawn(async move { load_cached_batch(&handle, &tracks) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let mut bpms = Vec::with_capacity(loaded.len());
                for (id, analysis) in loaded {
                    bpms.push((id, analysis.bpm));
                    this.failed.remove(&id);
                    this.results.entry(id).or_insert(analysis);
                }
                let changed = !bpms.is_empty();
                cx.emit(AnalysisEvent::Hydrated(bpms));
                if changed {
                    cx.notify();
                }
            });
        }));
    }

    /// 通知工作线程停止并取消当前解码。关窗时先调用它，再等短暂超时后退出进程，
    /// 避免 `process::exit` 把仍在上传分析结果的线程直接截断。
    pub fn shutdown(&mut self) {
        self.queue.shutdown.store(true, Ordering::Release);
        self.queue.cancel_current.cancel();
        self.queue.wake.notify_all();
    }

    /// 请求分析一首曲目；已有内存结果或此前失败过时跳过。
    pub fn request(&self, track: &Track, priority: AnalysisPriority) {
        // 远程流没有本地文件可离线扫描，投递进来只会逐条报错。
        if track.is_remote()
            || !track.is_playable()
            || self.results.contains_key(&track.id)
            || self.failed.contains(&track.id)
        {
            return;
        }
        self.queue.enqueue(Job {
            id: track.id,
            path: track.path.clone(),
            range: track
                .cue_range()
                .map(|(start, end)| capstan_audio::TrackRange::new(start, end)),
            stamp: track.stamp,
            bpm_tag: track.bpm_tag,
            priority,
        });
    }

    /// 批量投递后台分析任务。
    pub fn request_batch(&self, tracks: &[Track], priority: AnalysisPriority) {
        for track in tracks {
            self.request(track, priority);
        }
    }

    /// 控制是否允许消费低优先级的整库后台扫描任务。
    pub fn set_background_enabled(&self, enabled: bool) {
        self.queue
            .background_enabled
            .store(enabled, Ordering::Release);
        if enabled {
            self.queue.wake.notify_one();
        } else {
            self.queue.clear_low_priority();
        }
    }

    pub fn analyzed_count(&self) -> usize {
        self.results.len()
    }
}

impl Drop for AnalysisEntity {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn run_worker(
    queue: &SharedQueue,
    cache: Option<&ReadStore>,
    tx: &async_channel::Sender<WorkerOutcome>,
    persistence: &PersistenceHandle,
) {
    while let Some(job) = queue.pop() {
        if queue.shutdown.load(Ordering::Acquire) {
            break;
        }

        if let Some(cache) = cache
            && let Some(hit) = cache.load_analysis(job.id, job.stamp)
        {
            let _ = tx.send_blocking(WorkerOutcome {
                id: job.id,
                result: Some(Arc::new(hit)),
            });
            continue;
        }

        match analyze_file_slice(&job.path, job.range, job.bpm_tag, &queue.cancel_current) {
            Ok(analysis) => {
                let analysis = Arc::new(analysis);
                persistence.save_analysis(job.id, Arc::clone(&analysis));
                let _ = tx.send_blocking(WorkerOutcome {
                    id: job.id,
                    result: Some(analysis),
                });
            }
            Err(capstan_analysis::AnalysisError::Cancelled) => break,
            Err(err) => {
                log::debug!("分析曲目 {} 失败：{err}", job.path.display());
                let _ = tx.send_blocking(WorkerOutcome {
                    id: job.id,
                    result: None,
                });
            }
        }
    }
}

/// 从 SQLite 一次取回仍匹配当前曲库的分析结果，并清掉已经没有曲目认领的行。
/// 曲库还没读回来时（`tracks` 为空）不清理，否则空曲库会把整张分析表误删。
fn load_cached_batch(
    persistence: &PersistenceHandle,
    tracks: &[(TrackId, FileStamp)],
) -> Vec<(TrackId, Arc<TrackAnalysis>)> {
    let known: HashSet<TrackId> = tracks.iter().map(|(id, _)| *id).collect();
    if known.is_empty() {
        return Vec::new();
    }
    let loaded = persistence.load_analysis_batch(tracks);
    persistence.prune_analysis(known);
    loaded
}
