//! 音频内核。cpal 的 `Stream` 不实现 `Send`，音频对象只能活在一条专属线程上，共享输出
//! 与独占输出共用非实时混音管线 [`pipeline::MixPipeline`] 和无锁采样环 [`ring::SampleRing`]。
//! 实时回调零分配、零锁；UI 经 [`PlayerCommand`]、[`PlayerEvent`] 交互，进度走 [`Snapshot`]。

pub mod backend;
pub mod capabilities;
pub mod command;
pub mod decode;
pub mod device;
mod device_monitor;
pub mod error;
pub mod event;
mod loader;
pub mod mix;
mod net;
pub mod pipeline;
mod progressive;
pub mod push;
pub mod ring;
pub mod shared_backend;
pub mod snapshot;
pub mod stream;
mod thread;

pub use backend::{AudioBackend, BackendNotice};
pub use command::PlayerCommand;
pub use decode::{
    ExternalAudioSource, ExternalDecoderFactory, LockFreeSource, RubatoResampleSource,
    SymphoniaDecoder, TrackDecoder, TrackRange, WhenEmpty,
};
pub use device::AudioDeviceInfo;
pub use error::{AudioError, Result};
pub use event::{
    EventReceiver, EventSender, OutputMode, PlaybackState, PlayerEvent, RecvTimeoutError,
    event_channel,
};
pub use mix::{
    Automation, ControlPoint, CurvePreset, MixKind, MixPlan, MixStyle, NextTrack, TempoMode,
};
pub use net::{
    BufferedHttpMediaSource, ByteStreamSource, CustomSourceFactory, HlsMediaSource,
    LiveHttpMediaSource, MediaInput, STREAM_CACHE_BUDGET, UrlGuard, UrlRefresher,
    fetch_remote_bytes, fetch_remote_bytes_guarded, prune_stream_cache, set_stream_cache_budget,
    stream_cache_budget,
};
pub use pipeline::{
    LoadedTrack, MixPipeline, OutputFormat, PreparedNext, PreparedSegment, PreparedTrack,
    ProducerSync, resolve_effective_plan,
};
pub use progressive::{ProgressiveAbort, ProgressiveDownload};
pub use push::PushThread;
pub use ring::{RING_SAMPLES, RingReader, RingWriter, SampleRing};
pub use shared_backend::{MIN_LEAD_SHARED, SharedBackend};
pub use snapshot::{Snapshot, SnapshotView};
pub use stream::{ChannelCount, MemPcmStream, PcmStream, SampleRate, channel_count, sample_rate};

/// 独占模式下混音计划必须提前送达的最小提前量。共享与独占的调度都从这里取值，
/// 装配层不需要为了这个常量依赖具体后端 crate。
pub const MIN_LEAD_EXCLUSIVE: Duration = Duration::from_secs(4);

use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{Sender, unbounded};

use crate::device_monitor::DeviceMonitor;

/// 独占后端工厂，由上层注入。`capstan-audio-exclusive` 依赖本 crate 才能复用解码与混音管线，
/// 本 crate 不能反向依赖它。参数是目标设备的稳定标识，`None` 表示系统默认。
pub type ExclusiveOpenFn = Box<dyn FnMut(Option<&str>) -> Result<Box<dyn AudioBackend>> + Send>;

/// UI 侧持握的句柄，`Send + Clone`；真正的音频资源在它背后那条线程里。
#[derive(Clone)]
pub struct AudioHandle {
    tx: Sender<PlayerCommand>,
    snapshot: Arc<Snapshot>,
    /// 所有克隆共享同一个 owner，只有最后一个句柄析构才会关线程。
    _owner: Arc<OwnerGuard>,
}

/// 设备监视线程挂载于此，随最后一个句柄一同结束。
struct OwnerGuard {
    tx: Sender<PlayerCommand>,
    _monitor: DeviceMonitor,
}

impl Drop for OwnerGuard {
    fn drop(&mut self) {
        let _ = self.tx.send(PlayerCommand::Shutdown);
    }
}

impl AudioHandle {
    /// 启动音频线程。默认使用基于纯 `cpal` 回调的共享后端，`initial_device` 为 `None` 时跟随系统默认设备。
    pub fn spawn(events: EventSender, initial_device: Option<String>) -> Result<Self> {
        Self::spawn_inner(
            events,
            initial_device,
            Box::new(|device| {
                SharedBackend::open_with_device(device)
                    .map(|backend| Box::new(backend) as Box<dyn AudioBackend>)
            }),
            None,
        )
    }

    /// 启动音频线程，并带上独占后端工厂；没有它时 `SetOutputMode` 只会退回共享。
    pub fn spawn_with_exclusive(
        events: EventSender,
        initial_device: Option<String>,
        open_exclusive: ExclusiveOpenFn,
    ) -> Result<Self> {
        Self::spawn_inner(
            events,
            initial_device,
            Box::new(|device| {
                SharedBackend::open_with_device(device)
                    .map(|backend| Box::new(backend) as Box<dyn AudioBackend>)
            }),
            Some(open_exclusive),
        )
    }

    /// 启动音频线程，后端由调用方提供；懒创建，第一条命令才开设备，没声卡也能启动。
    /// 返回 `Err` 只表示资源耗尽；设备打不开是懒创建阶段的事，经 [`PlayerEvent::Error`] 上报。
    pub fn spawn_with<F>(events: EventSender, open: F) -> Result<Self>
    where
        F: FnOnce() -> Result<Box<dyn AudioBackend>> + Send + 'static,
    {
        // 注入式后端只开一次；真实链路可以反复重开，这类工厂不行，重复调用按设备不可用上报。
        let mut once = Some(open);
        let reopen = move |_: Option<&str>| match once.take() {
            Some(open) => open(),
            None => Err(AudioError::DeviceOpen("音频设备不可用".to_owned())),
        };
        Self::spawn_inner(events, None, Box::new(reopen), None)
    }

    fn spawn_inner(
        events: EventSender,
        initial_device: Option<String>,
        open: thread::OpenFn,
        open_exclusive: Option<ExclusiveOpenFn>,
    ) -> Result<Self> {
        let (tx, rx) = unbounded();
        let (signals_tx, signals_rx) = unbounded();
        let snapshot = Arc::new(Snapshot::default());

        let thread_snapshot = Arc::clone(&snapshot);
        std::thread::Builder::new()
            .name("capstan-audio".to_owned())
            .spawn(move || {
                thread::run(
                    &rx,
                    &signals_rx,
                    events,
                    thread_snapshot,
                    initial_device,
                    open,
                    open_exclusive,
                );
            })
            .map_err(AudioError::ThreadSpawn)?;

        let owner = OwnerGuard {
            tx: tx.clone(),
            _monitor: DeviceMonitor::start(signals_tx),
        };

        Ok(Self {
            tx,
            snapshot,
            _owner: Arc::new(owner),
        })
    }

    /// 下发一条命令。音频线程已经退出时静默忽略。
    pub fn send(&self, command: PlayerCommand) {
        let _ = self.tx.send(command);
    }

    /// 无锁快照。进度这种每帧都要读的数据走这里，不走事件队列。
    pub fn snapshot(&self) -> Arc<Snapshot> {
        Arc::clone(&self.snapshot)
    }

    pub fn position(&self) -> Duration {
        self.snapshot.position()
    }

    pub fn duration(&self) -> Duration {
        self.snapshot.duration()
    }

    pub fn volume(&self) -> f32 {
        self.snapshot.volume()
    }
}
