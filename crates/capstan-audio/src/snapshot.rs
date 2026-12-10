use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use crate::event::PlaybackState;

/// 缓冲进度未知时的哨兵值（如正在建立连接或直播流）。
const BUFFERED_UNKNOWN: u16 = u16::MAX;

/// 一致性快照视图，经由无锁序列锁（seqlock）一次读出，杜绝换曲瞬间读到
/// 「新曲目 duration 配旧曲目 position」的跨曲撕裂帧。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapshotView {
    pub track_epoch: u64,
    pub position: Duration,
    pub duration: Duration,
    pub state: PlaybackState,
    pub volume: f32,
    pub mixing: bool,
    pub mix_progress: f32,
    pub buffering: bool,
    pub buffered_ratio: Option<f32>,
}

impl SnapshotView {
    /// 已播比例，`0.0..=1.0`。时长未知时返回 0。
    pub fn progress(self) -> f32 {
        let total = self.duration.as_secs_f32();
        if total <= 0.0 {
            return 0.0;
        }
        (self.position.as_secs_f32() / total).clamp(0.0, 1.0)
    }
}

/// 播放状态的无锁快照。音频线程写入，渲染线程随时无锁读取。
/// 内部使用偶数与奇数序列号（seqlock）保护多字段联动写入，并带单调递增的 `track_epoch`。
#[derive(Debug)]
pub struct Snapshot {
    /// 序列锁，偶数为稳定态，奇数为写入中。单写多读无需互斥量。
    seq: AtomicU64,
    /// 曲目代次，每次装载新曲目、试听混音或无缝与混音换段时递增。
    track_epoch: AtomicU64,
    position_ms: AtomicU64,
    duration_ms: AtomicU64,
    state: AtomicU8,
    /// `f32::to_bits` 的结果。
    volume_bits: AtomicU32,
    /// 当前是否处于双轨混音叠加期。
    mixing: AtomicBool,
    /// 混音已走比例，千分比存整数，`0..=1000`。未混音时为 0。
    mix_progress_milli: AtomicU16,
    /// 当前是否正在缓冲远程与慢速媒体。
    buffering: AtomicBool,
    /// 缓冲比例千分比，`0..=1000`；[`BUFFERED_UNKNOWN`] 表示不确定。
    buffered_milli: AtomicU16,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            seq: AtomicU64::new(0),
            track_epoch: AtomicU64::new(0),
            position_ms: AtomicU64::new(0),
            duration_ms: AtomicU64::new(0),
            state: AtomicU8::new(PlaybackState::Idle.as_u8()),
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            mixing: AtomicBool::new(false),
            mix_progress_milli: AtomicU16::new(0),
            buffering: AtomicBool::new(false),
            buffered_milli: AtomicU16::new(BUFFERED_UNKNOWN),
        }
    }
}

impl Snapshot {
    #[inline]
    fn write_locked(&self, f: impl FnOnce()) {
        // 写入方只有音频线程；仍用 fetch_add 保证在跨线程乐观写（如 restore）时也不破坏奇偶不变量。
        let prev = self.seq.fetch_add(1, Ordering::Acquire);
        debug_assert_eq!(prev % 2, 0, "Snapshot 写路径并发重入");
        std::sync::atomic::fence(Ordering::Release);
        f();
        self.seq.fetch_add(1, Ordering::Release);
    }

    /// 原子切换曲目元数据，避免读者看到新曲目 `duration` 搭配旧曲目 `position`。
    pub fn begin_track(&self, position: Duration, duration: Duration, state: PlaybackState) -> u64 {
        let mut epoch = 0;
        self.write_locked(|| {
            epoch = self.track_epoch.fetch_add(1, Ordering::Relaxed) + 1;
            self.position_ms
                .store(position.as_millis() as u64, Ordering::Relaxed);
            self.duration_ms
                .store(duration.as_millis() as u64, Ordering::Relaxed);
            self.state.store(state.as_u8(), Ordering::Relaxed);
            self.mixing.store(false, Ordering::Relaxed);
            self.mix_progress_milli.store(0, Ordering::Relaxed);
            self.buffering.store(false, Ordering::Relaxed);
            self.buffered_milli
                .store(BUFFERED_UNKNOWN, Ordering::Relaxed);
        });
        epoch
    }

    /// 原子推进一拍的播放位置与混音进度。
    pub fn update_frame(&self, position: Duration, mixing: bool, mix_progress: f32) {
        let milli = (mix_progress.clamp(0.0, 1.0) * 1000.0).round() as u16;
        self.write_locked(|| {
            self.position_ms
                .store(position.as_millis() as u64, Ordering::Relaxed);
            self.mixing.store(mixing, Ordering::Relaxed);
            self.mix_progress_milli.store(milli, Ordering::Relaxed);
        });
    }

    /// 无锁一致性读取整份快照。写入窗口极短（几条 Relaxed store），自旋通常 0 次即成功。
    pub fn read_consistent(&self) -> SnapshotView {
        for _ in 0..64 {
            let s1 = self.seq.load(Ordering::Acquire);
            if !s1.is_multiple_of(2) {
                std::hint::spin_loop();
                continue;
            }
            let view = self.read_raw();
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Acquire);
            if s1 == s2 {
                return view;
            }
        }
        self.read_raw()
    }

    fn read_raw(&self) -> SnapshotView {
        SnapshotView {
            track_epoch: self.track_epoch.load(Ordering::Relaxed),
            position: Duration::from_millis(self.position_ms.load(Ordering::Relaxed)),
            duration: Duration::from_millis(self.duration_ms.load(Ordering::Relaxed)),
            state: PlaybackState::from_u8(self.state.load(Ordering::Relaxed)),
            volume: f32::from_bits(self.volume_bits.load(Ordering::Relaxed)),
            mixing: self.mixing.load(Ordering::Relaxed),
            mix_progress: f32::from(self.mix_progress_milli.load(Ordering::Relaxed)) / 1000.0,
            buffering: self.buffering.load(Ordering::Relaxed),
            buffered_ratio: decode_buffered(self.buffered_milli.load(Ordering::Relaxed)),
        }
    }

    pub fn track_epoch(&self) -> u64 {
        self.track_epoch.load(Ordering::Acquire)
    }

    pub fn position(&self) -> Duration {
        Duration::from_millis(self.position_ms.load(Ordering::Relaxed))
    }

    pub fn set_position(&self, value: Duration) {
        self.position_ms
            .store(value.as_millis() as u64, Ordering::Relaxed);
    }

    pub fn duration(&self) -> Duration {
        Duration::from_millis(self.duration_ms.load(Ordering::Relaxed))
    }

    pub fn set_duration(&self, value: Duration) {
        self.duration_ms
            .store(value.as_millis() as u64, Ordering::Relaxed);
    }

    pub fn state(&self) -> PlaybackState {
        PlaybackState::from_u8(self.state.load(Ordering::Relaxed))
    }

    pub fn set_state(&self, value: PlaybackState) {
        self.state.store(value.as_u8(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    pub fn set_volume(&self, value: f32) {
        self.volume_bits
            .store(value.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn is_mixing(&self) -> bool {
        self.mixing.load(Ordering::Relaxed)
    }

    pub fn set_mixing(&self, active: bool) {
        self.mixing.store(active, Ordering::Relaxed);
    }

    /// 双轨混音已走比例，`0.0..=1.0`。未混音时恒为 0。
    pub fn mix_progress(&self) -> f32 {
        f32::from(self.mix_progress_milli.load(Ordering::Relaxed)) / 1000.0
    }

    pub fn set_mix_progress(&self, value: f32) {
        let milli = (value.clamp(0.0, 1.0) * 1000.0).round() as u16;
        self.mix_progress_milli.store(milli, Ordering::Relaxed);
    }

    pub fn is_buffering(&self) -> bool {
        self.buffering.load(Ordering::Relaxed)
    }

    pub fn buffered_ratio(&self) -> Option<f32> {
        decode_buffered(self.buffered_milli.load(Ordering::Relaxed))
    }

    pub fn set_buffering(&self, active: bool, ratio: Option<f32>) {
        let raw = encode_buffered(ratio);
        self.write_locked(|| {
            self.buffering.store(active, Ordering::Relaxed);
            self.buffered_milli.store(raw, Ordering::Relaxed);
        });
    }

    /// 已播比例，`0.0..=1.0`。通过一致性视图计算，避免换曲瞬间新旧曲目错配。
    pub fn progress(&self) -> f32 {
        self.read_consistent().progress()
    }
}

fn encode_buffered(ratio: Option<f32>) -> u16 {
    match ratio {
        Some(value) if value.is_finite() => (value.clamp(0.0, 1.0) * 1000.0).round() as u16,
        _ => BUFFERED_UNKNOWN,
    }
}

fn decode_buffered(raw: u16) -> Option<f32> {
    (raw != BUFFERED_UNKNOWN).then(|| f32::from(raw.min(1000)) / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_progress_round_trips_and_clamps() {
        let snapshot = Snapshot::default();
        assert_eq!(snapshot.mix_progress(), 0.0);
        snapshot.set_mix_progress(0.625);
        assert!((snapshot.mix_progress() - 0.625).abs() < 0.002);
        snapshot.set_mix_progress(2.0);
        assert_eq!(snapshot.mix_progress(), 1.0);
        snapshot.set_mix_progress(f32::NAN);
        assert!(snapshot.mix_progress().is_finite());
    }

    #[test]
    fn round_trips_state_through_atomic() {
        let s = Snapshot::default();
        assert_eq!(s.state(), PlaybackState::Idle);
        s.set_state(PlaybackState::Playing);
        assert_eq!(s.state(), PlaybackState::Playing);
    }

    #[test]
    fn volume_round_trips_and_clamps() {
        let s = Snapshot::default();
        assert_eq!(s.volume(), 1.0, "默认音量应当是满格");
        s.set_volume(0.42);
        assert!((s.volume() - 0.42).abs() < f32::EPSILON);
        s.set_volume(9.0);
        assert_eq!(s.volume(), 1.0, "音量需要被夹在合法区间");
    }

    #[test]
    fn progress_handles_unknown_duration() {
        let s = Snapshot::default();
        assert_eq!(s.progress(), 0.0, "时长未知时不应产生 NaN");
        s.set_duration(Duration::from_secs(200));
        s.set_position(Duration::from_secs(50));
        assert!((s.progress() - 0.25).abs() < 1e-6);
    }

    #[test]
    fn begin_track_updates_epoch_and_fields_consistently() {
        let s = Snapshot::default();
        assert_eq!(s.track_epoch(), 0);
        let e1 = s.begin_track(
            Duration::from_secs(12),
            Duration::from_secs(240),
            PlaybackState::Playing,
        );
        assert_eq!(e1, 1);
        let view = s.read_consistent();
        assert_eq!(view.track_epoch, 1);
        assert_eq!(view.position, Duration::from_secs(12));
        assert_eq!(view.duration, Duration::from_secs(240));
        assert_eq!(view.state, PlaybackState::Playing);
        assert!((view.progress() - 0.05).abs() < 1e-6);
        assert!(!view.buffering);
        assert_eq!(view.buffered_ratio, None);
    }

    #[test]
    fn buffering_round_trips_and_clears_on_new_track() {
        let s = Snapshot::default();
        assert!(!s.is_buffering());
        assert_eq!(s.buffered_ratio(), None);

        s.set_buffering(true, Some(0.42));
        let view = s.read_consistent();
        assert!(view.buffering);
        assert!((view.buffered_ratio.unwrap() - 0.42).abs() < 0.002);

        s.set_buffering(true, None);
        assert!(s.is_buffering());
        assert_eq!(s.buffered_ratio(), None);

        s.begin_track(
            Duration::ZERO,
            Duration::from_secs(10),
            PlaybackState::Playing,
        );
        assert!(!s.is_buffering());
        assert_eq!(s.buffered_ratio(), None);
    }
}
