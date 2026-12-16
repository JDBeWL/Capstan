//! 外部（插件）解码器的解耦边界。
//!
//! `capstan-audio` 不认识 `wasmtime`、也不认识插件宿主。它只要求一个按 `f32`
//! 交错输出、能跳转、能报时长的音源。装配层（`capstan-app`）把插件宿主的
//! `WasmAudioSource` 包成 [`ExternalAudioSource`] 注入这里，于是 `.tak` 这类
//! 内置引擎解不了的格式也能走同一套 `SliceDecoder`，自动获得 CUE 区间截断、
//! 精准跳转、无缝衔接与离线分析。

use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use capstan_core::Signature;

use crate::error::Result;

/// 外部解码器产出的音源。语义与内置解码器一致，逐样本交错输出 `f32`。
pub trait ExternalAudioSource: Iterator<Item = f32> + Send {
    /// 原始 DSD 位采样率。
    fn dsd_rate(&self) -> Option<u32> {
        None
    }
    fn kind(&self) -> &'static str;
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;

    /// 声源声道数（不做下混）。
    fn source_channels(&self) -> u16 {
        self.channels()
    }

    fn total_duration(&self) -> Option<Duration>;

    /// 跳到 `time`。实现可直接定位到目标帧并丢弃帧内前导样本。
    fn seek(&mut self, time: Duration) -> Result<()>;

    /// 解出首批样本，让「文件根本打不开」在建链阶段暴露。
    fn prefill(&mut self) -> Result<()>;

    /// 可由具备内部 PCM 缓冲的解码器覆盖。
    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        for (i, sample) in out.iter_mut().enumerate() {
            let Some(value) = self.next() else { return i };
            *sample = value;
        }
        out.len()
    }
}

/// 插件解码器工厂。返回 `None` 表示没有匹配该格式的插件；
/// `Some(Err(..))` 表示找到了插件但打开失败，必须报错而不是静默回退。
pub type ExternalDecoderFactory = Arc<
    dyn Fn(&Path, Option<Signature>) -> Option<Result<Box<dyn ExternalAudioSource>>> + Send + Sync,
>;

fn registry() -> &'static RwLock<Option<ExternalDecoderFactory>> {
    static REGISTRY: OnceLock<RwLock<Option<ExternalDecoderFactory>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(None))
}

/// 由装配层在启动时注入。重复注入以后来的为准（插件启停会换一套可用格式）。
pub fn install(factory: ExternalDecoderFactory) {
    if let Ok(mut slot) = registry().write() {
        *slot = Some(factory);
    }
}

/// 撤销注入。安全模式或全部解码插件停用时调用。
pub fn uninstall() {
    if let Ok(mut slot) = registry().write() {
        *slot = None;
    }
}

/// 当前是否已装配外部解码器。
#[must_use]
pub fn is_installed() -> bool {
    registry().read().is_ok_and(|slot| slot.is_some())
}

/// 尝试用外部解码器打开。未装配工厂时返回 `None`，调用方按「格式不支持」处理。
pub(crate) fn open(
    path: &Path,
    signature: Option<Signature>,
) -> Option<Result<Box<dyn ExternalAudioSource>>> {
    let factory = registry().read().ok()?.clone()?;
    factory(path, signature)
}
