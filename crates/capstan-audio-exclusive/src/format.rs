//! 跨平台共享的独占格式描述与渲染流接口。
//! 具体 WASAPI 实现在 Windows 的 `device`/`render` 模块，其他平台由 `stub` 返回不可用错误。

use capstan_audio_simd::PcmFormat;

use crate::error::Result;

/// 协商出来的独占格式。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExclusiveFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: PcmFormat,
    /// 一个采样帧的字节数，等于声道数 × 每个采样的字节数。
    pub block_align: u16,
}

impl ExclusiveFormat {
    /// 口径与声源完全一致。中间不做重采样也不做声道转换，样本原样进硬件。
    pub const fn is_bit_perfect_for(self, sample_rate: u32, channels: u16) -> bool {
        self.sample_rate == sample_rate && self.channels == channels
    }

    /// 采样格式的文字形式，供日志与界面展示。
    pub const fn describe(self) -> &'static str {
        match self.samples {
            PcmFormat::F32 => "32-bit float",
            PcmFormat::I32 => "32-bit int",
            PcmFormat::I24 => "24-bit int",
            PcmFormat::I16 => "16-bit int",
        }
    }
}

/// 渲染线程的设备操作；Windows 上由 device 模块的 `ExclusiveStream` 实现。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) trait RenderStream {
    fn format(&self) -> ExclusiveFormat;
    fn device_name(&self) -> &str;
    fn device_endpoint(&self) -> &str;
    fn start(&self) -> Result<()>;
    fn stop(&self) -> Result<()>;
    /// `Ok(true)` 是设备事件已触发，`Ok(false)` 是等到超时；后者是正常轮询，不是故障。
    fn wait_event(&self, timeout_ms: u32) -> Result<bool>;
    fn buffer_frames(&self) -> usize;
    fn probe(&self) -> Result<()>;
    fn available_frames(&self) -> Result<usize>;
    fn write(&self, frames: usize, payload: &[u8]) -> Result<()>;
}
