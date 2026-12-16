//! 解码层，含解码器、声道转换、软削波、增益包络与无锁线程隔离。
//! 输出是 f32，采样率与声道数由声源决定；重采样与淡入淡出都在解码器和播放器之间的适配链上完成。

mod ape;
mod clip;
mod convert;
mod decoder;
mod dsd;
pub use dsd::DopSource;
mod dsp;
pub mod external;
mod fade;
mod gapless;
mod legacy;
mod matroska;
mod musepack;
mod opus;
mod resample;
mod slice;
mod source;
mod track;
mod tta;
mod wavpack;

pub use clip::SoftClip;
pub use convert::ChannelConvertSource;
pub use decoder::SymphoniaDecoder;
pub use dsp::LfeConfig;
pub use external::{ExternalAudioSource, ExternalDecoderFactory};
pub use fade::{GainControl, GainRamp};
pub use gapless::{
    GaplessSource, GaplessSource as MixSource, GaplessState, NextSlot, Segment, SegmentBoundary,
    new_slot,
};
pub use resample::RubatoResampleSource;
pub use slice::{SliceDecoder, TrackRange, samples_in};
pub use source::{LockFreeSource, WhenEmpty};
pub use track::TrackDecoder;
pub use tta::TtaSource;
