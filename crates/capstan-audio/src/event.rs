use std::path::PathBuf;
use std::time::Duration;

use crate::device::AudioDeviceInfo;

/// 播放状态。`as_u8` / `from_u8` 的数值映射会存进原子量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PlaybackState {
    /// 还没有装载任何曲目或音频设备不可用。
    #[default]
    Idle,
    /// 已装载但停在开头。
    Paused,
    Playing,
    Stopped,
}

impl PlaybackState {
    pub const fn as_u8(self) -> u8 {
        match self {
            PlaybackState::Idle => 0,
            PlaybackState::Paused => 1,
            PlaybackState::Playing => 2,
            PlaybackState::Stopped => 3,
        }
    }

    pub const fn from_u8(value: u8) -> Self {
        match value {
            1 => PlaybackState::Paused,
            2 => PlaybackState::Playing,
            3 => PlaybackState::Stopped,
            _ => PlaybackState::Idle,
        }
    }

    pub const fn is_playing(self) -> bool {
        matches!(self, PlaybackState::Playing)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OutputMode {
    /// 经过系统混音器（默认）。采样率与格式由混音器决定。
    #[default]
    Shared,
    /// WASAPI 独占。应用直接把样本写进设备缓冲，协商到的口径能对上声源时是位完美直出。
    Exclusive,
}

impl OutputMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Shared => "共享",
            Self::Exclusive => "独占",
        }
    }
}

/// 音频线程到 UI 的事件，只承载语义变化；高频进度走 [`crate::Snapshot`]，否则每秒 20 条消息会使 UI 通知过载。
#[derive(Clone, Debug, PartialEq)]
pub enum PlayerEvent {
    /// 曲目装载完成，附带解码出的时长。
    Loaded {
        path: PathBuf,
        /// 曲目身份。CUE 子轨共用音频路径，只能靠它区分；本地或远程整轨入口为 `None`。
        track_id: Option<capstan_core::TrackId>,
        duration: Duration,
    },
    State(PlaybackState),
    /// 一首曲目自然播放结束。由 UI 决定下一曲还是循环。
    Ended,
    /// 已无缝或混音接入预载的下一首。`start` 为新曲目起始媒体位置。
    TrackStarted {
        path: PathBuf,
        track_id: Option<capstan_core::TrackId>,
        duration: Duration,
        start: Duration,
    },
    Volume(f32),
    /// 全部可用输出设备。切换设备、插拔设备后都会重新发一份。
    Devices(Vec<AudioDeviceInfo>),
    /// 当前生效的输出设备变了。`id` 为 `None` 表示跟随系统默认。
    DeviceChanged {
        id: Option<String>,
        name: String,
    },
    /// 实际生效的输出模式变了。`detail` 是独占协商到的口径（共享模式或还没协商到时为空）。
    OutputModeChanged {
        mode: OutputMode,
        detail: String,
    },
    /// 网络流或慢速媒体正在缓冲。`ratio` 为 `None` 表示进度不定（如直播流或正在建立连接）。
    /// `epoch` 是音频线程发送时的曲目代次，用于让界面丢弃换曲后迟到的旧曲目事件。
    Buffering {
        active: bool,
        ratio: Option<f32>,
        epoch: u64,
    },
    Error(String),
    /// 出声未中断、但已偏离用户所选设备的降级（设备被拔掉、独占退回共享）。
    /// 与 [`Self::Error`] 分开，降级不该把播放状态打回 `Idle`。
    Notice(String),
}

/// 事件通道的发送端。音频线程用同步的 [`EventSender::send`]，UI 侧用异步的
/// [`EventReceiver::recv`]，空闲时不会因定时轮询而醒来。
#[derive(Clone, Debug)]
pub struct EventSender(async_channel::Sender<PlayerEvent>);

/// 事件通道的接收端，供 UI 协程 `await`。
#[derive(Clone, Debug)]
pub struct EventReceiver(async_channel::Receiver<PlayerEvent>);

/// 新建一条无界事件通道。音频线程只在曲目状态变化时发事件，不会积压。
pub fn event_channel() -> (EventSender, EventReceiver) {
    let (tx, rx) = async_channel::unbounded();
    (EventSender(tx), EventReceiver(rx))
}

impl EventSender {
    /// 从音频控制线程同步发送。接收端全部关闭时返回事件本身，以便调用方忽略错误。
    pub fn send(&self, event: PlayerEvent) -> std::result::Result<(), PlayerEvent> {
        self.0
            .send_blocking(event)
            .map_err(async_channel::SendError::into_inner)
    }
}

impl EventReceiver {
    /// 等待下一条事件；通道关闭时返回 `None`。
    pub async fn recv(&self) -> Option<PlayerEvent> {
        self.0.recv().await.ok()
    }

    /// 非阻塞取事件，用于 await 返回后把同批积压一次排空。
    pub fn try_recv(&self) -> Option<PlayerEvent> {
        self.0.try_recv().ok()
    }

    /// 同步等待一段有限时间。仅供测试与无异步运行时的宿主使用。
    pub fn recv_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<PlayerEvent, RecvTimeoutError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(event) = self.try_recv() {
                return Ok(event);
            }
            if self.is_closed() {
                return Err(RecvTimeoutError::Disconnected);
            }
            if std::time::Instant::now() >= deadline {
                return Err(RecvTimeoutError::Timeout);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

/// [`EventReceiver::recv_timeout`] 的超时与断开原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecvTimeoutError {
    Timeout,
    Disconnected,
}
