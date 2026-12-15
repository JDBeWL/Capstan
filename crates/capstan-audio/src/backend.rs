use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::error::{AudioError, Result};
use crate::mix::{MixPlan, NextTrack};
use crate::pipeline::{PreparedNext, PreparedTrack};
use crate::progressive::{ProgressiveAbort, ProgressiveDownload};

/// 后端在运行中异步产生、需要音频线程改写播放状态的信号。
#[derive(Debug)]
pub enum BackendNotice {
    /// 输出链路中途失效，后端已停止写设备并尝试自行恢复。
    Lost(AudioError),
    /// 链路已自行重建并继续播放；音频线程应当把状态改回「播放中」。
    Resumed,
    /// 已无缝或混音接入预载的下一首。`start` 为新曲目的起始媒体位置（非零表示从入点切入）。
    Advanced {
        path: PathBuf,
        /// 曲目身份。同一镜像的 CUE 子轨共用一个 `path`，上层据此推进高亮与歌词。
        track_id: Option<capstan_core::TrackId>,
        duration: Duration,
        start: Duration,
        /// 预载阶段建立的渐进下载；接管后继续上报缓冲进度并在换曲与停止时取消。
        download: Option<Arc<ProgressiveDownload>>,
        /// 预载阶段的读端中止句柄；接管后用于唤醒阻塞读，避免换曲时卡住推送线程。
        reader_abort: Option<ProgressiveAbort>,
    },
}

/// 音频后端的抽象边界。实现者可以是 `!Send` 的，只在音频线程内部构造和使用。
pub trait AudioBackend: 'static {
    /// 是否希望控制线程把文件打开、定位与预填下放到后台异步加载线程。
    /// 真实磁盘后端返回 `true`，单元测试里的假后端保持 `false`。
    fn prefers_async_prepare(&self) -> bool {
        false
    }

    /// 装载曲目。返回解码出的时长，未知时返回 `Duration::ZERO`。
    fn load(&mut self, path: &Path, autoplay: bool) -> Result<Duration>;

    /// 装载已由后台加载器打开并预填完毕的曲目。不支持时退回同步 [`Self::load`]。
    fn load_prepared(&mut self, prepared: PreparedTrack, autoplay: bool) -> Result<Duration> {
        let duration = self.load(&prepared.path, autoplay)?;
        if !prepared.start.is_zero() {
            self.seek(prepared.start)?;
        }
        Ok(duration)
    }

    /// 预载下一段，供自然播完无缝衔接或按计划自动混音。`after` 是调用方记录的当前曲目，
    /// 不匹配即视为过期命令。不支持预载的后端按空操作处理。
    fn set_next(&mut self, after: &Path, next: Option<&NextTrack>) -> Result<()> {
        let _ = (after, next);
        Ok(())
    }

    /// 安装已由后台加载器预备好的下一段。默认退回 [`Self::set_next`]。
    fn set_next_prepared(&mut self, after: &Path, prepared: Option<PreparedNext>) -> Result<()> {
        let next = prepared.as_ref().map(|p| &p.next);
        let result = self.set_next(after, next);
        // 默认实现用不到异步预载的解码器，同时取消其后台下载，避免废弃曲目继续下载。
        if let Some(prepared) = prepared {
            prepared.cancel_handles();
        }
        result
    }

    /// 试听一段过渡。从 `from` 的 `from_start` 起播，立即挂载 `to` 与 `plan`。
    /// 不支持试听的后端退回从头装载 `from`。
    fn preview_mix(
        &mut self,
        from: &Path,
        from_start: Duration,
        to: &Path,
        plan: &MixPlan,
    ) -> Result<Duration> {
        let _ = (to, plan);
        let duration = self.load(from, true)?;
        if !from_start.is_zero() {
            self.seek(from_start)?;
        }
        Ok(duration)
    }

    /// 试听已由后台加载器预备好的过渡。默认退回 [`Self::preview_mix`]。
    fn preview_mix_prepared(
        &mut self,
        from: PreparedTrack,
        to: PreparedTrack,
        plan: &MixPlan,
    ) -> Result<Duration> {
        self.preview_mix(&from.path, from.start, &to.path, plan)
    }

    fn set_dop_device(&mut self, _device: Option<String>) -> Result<()> {
        Ok(())
    }

    /// 自动混音总开关。独占后端据此决定是否包装双轨混音链；关闭时维持位完美单段链。
    fn set_auto_mix(&mut self, enabled: bool) {
        let _ = enabled;
    }

    /// 当前是否处于双轨叠加过渡中。
    fn is_mixing(&self) -> bool {
        false
    }

    /// 双轨混音已走比例，`0.0..=1.0`；不分轨的后端恒为 0。
    fn mix_progress(&self) -> f32 {
        0.0
    }

    /// 开始（或继续）播放当前曲目。重播是按当前曲目重建音源链路，可能失败，
    /// 返回 `Err` 时上层必须把状态退回「未在播放」并显示错误。
    fn play(&mut self) -> Result<()>;

    fn pause(&mut self);

    fn stop(&mut self);

    fn seek(&mut self, position: Duration) -> Result<()>;

    /// 使用已由后台加载器打开并定位好的解码器完成跳转。默认退回 [`Self::seek`]。
    fn seek_prepared(&mut self, prepared: PreparedTrack) -> Result<()> {
        self.seek(prepared.start)
    }

    fn set_volume(&mut self, volume: f32);

    fn position(&self) -> Duration;

    /// 当前队列是否已放空，用于判定「曲目自然播放完毕」。
    fn is_finished(&self) -> bool;

    /// 是否仍有需要按拍推进的挂起任务（如淡出交接、旧流回收、失联退避重试）。
    /// 控制线程据此决定空闲时是否可进入完全阻塞等待。
    fn has_pending_work(&self) -> bool {
        false
    }

    /// 切换输出设备，`None` 表示跟随系统默认。正在播放的曲目要在新设备上接着放。
    fn set_device(&mut self, device: Option<&str>) -> Result<()> {
        let _ = device;
        Ok(())
    }

    /// 当前输出设备的稳定标识；跟随系统默认或未知时返回 `None`。
    fn current_device(&self) -> Option<String> {
        None
    }

    /// 换设备时是否交叉淡化。
    fn set_smooth_switch(&mut self, enabled: bool) {
        let _ = enabled;
    }

    /// 每拍调用一次，让后端处理需要时间的收尾（淡出、挂起的交接）。
    fn tick(&mut self) {}

    /// 取走一条运行期通知。设备中途失联这类事件无法从命令返回值里带出来，只能这样上浮。
    fn take_notice(&mut self) -> Option<BackendNotice> {
        None
    }

    /// 后端对自身输出口径的描述，供界面展示。独占模式返回协商得到的采样率、声道数、位深；
    /// 共享模式返回空串，因其口径由系统混音器决定，报出无意义。
    fn describe_output(&self) -> String {
        String::new()
    }
}
