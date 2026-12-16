//! 无锁解码源。解码跑在可复用的后台解码工作线程池 `capstan-decode` 上，
//! 经有界 crossbeam 通道送样本，并通过回收通道复用 PCM 块避免稳态重复分配。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, bounded, unbounded};

use crate::error::{AudioError, Result};
use crate::stream::{ChannelCount, PcmStream, SampleRate, channel_count, sample_rate};

use super::track::TrackDecoder;

/// 畸形文件头即声道数写 0 时，尝试使用立体声。
const DEFAULT_CHANNELS: ChannelCount = channel_count(2);

/// 畸形文件头即采样率写 0 时，直接尝试 48kHz。
const DEFAULT_SAMPLE_RATE: SampleRate = sample_rate(48_000);

const CHUNK: usize = 16_384;

/// 有界通道容量，按块计。约 5 秒 48kHz 立体声 PCM，约 2MB。
const CHANNEL_CAPACITY_CHUNKS: usize = 30;

/// 回收通道容量，由音频通道里的块、生产端持有的一块与消费端持有的一块组成。
const RECYCLE_CAPACITY_CHUNKS: usize = CHANNEL_CAPACITY_CHUNKS + 2;

/// 每读完一个解码块检查停止标志。内置解码器一次最多交付一个包或当前缓存。
const DECODE_BLOCK: usize = 4096;

/// [`WhenEmpty::Wait`] 的单次等待上限，同时是换手时结束延迟的上限：
/// 推送线程阻塞于等待中时收不到取消标志，只能等本轮超时；解码停滞亦由静音后备放行，不可无限等待。
const WAIT_LIMIT: Duration = Duration::from_millis(200);

/// 本地文件解码池保留的常驻线程数，保证当前曲 + 预载双轨并发。
const LOCAL_CORE_WORKERS: usize = 1;
/// 本地文件解码池的线程上限。独立小池，远程源全部卡死也不会占走本地曲目的工作线程。
const LOCAL_MAX_WORKERS: usize = 2;
/// 远程流解码池保留的常驻线程数（覆盖当前曲 + 预载、混音轨双轨并发）。
const REMOTE_CORE_WORKERS: usize = 2;
/// 远程流解码池的线程上限，防止大量同时打开的源把线程数无限撑大。
const REMOTE_MAX_WORKERS: usize = 6;
/// 超出核心数的临时工作线程空闲超过此时长后自动退出。
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(15);

/// 解码任务所属的线程池分类，本地文件与远程流互不占用工作线程。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DecodeClass {
    Local,
    Remote,
}

/// 判定解码器是否应在本地池执行。本地文件与已落盘缓存都能报出总时长；
/// 直播流没有总时长，归入远程池，避免连续卡死的直播源占满所有解码线程。
/// APE/WavPack/Opus 专用解码器只支持本地文件，直接归本地池。
fn class_for(decoder: &TrackDecoder) -> DecodeClass {
    if !matches!(decoder, TrackDecoder::Symphonia(_)) || decoder.total_duration().is_some() {
        DecodeClass::Local
    } else {
        DecodeClass::Remote
    }
}

struct DecodeJob {
    decoder: TrackDecoder,
    sender: Sender<Vec<f32>>,
    recycle_rx: Receiver<Vec<f32>>,
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}

/// 轻量级可复用解码线程池。换曲、seek、预载不再反复创建与销毁 OS 线程；
/// 空闲时工作线程阻塞等待任务，零 CPU 唤醒。本地与远程任务分属不同池，
/// 连续卡死的远程直播源不会连带阻塞本地 FLAC/MP3 解码。
struct DecoderPool {
    tx: Sender<DecodeJob>,
    rx: Receiver<DecodeJob>,
    idle: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    class: DecodeClass,
    core_workers: usize,
    max_workers: usize,
}

impl DecoderPool {
    fn for_class(class: DecodeClass) -> &'static Self {
        static LOCAL: OnceLock<DecoderPool> = OnceLock::new();
        static REMOTE: OnceLock<DecoderPool> = OnceLock::new();
        match class {
            DecodeClass::Local => {
                LOCAL.get_or_init(|| Self::new(class, LOCAL_CORE_WORKERS, LOCAL_MAX_WORKERS))
            }
            DecodeClass::Remote => {
                REMOTE.get_or_init(|| Self::new(class, REMOTE_CORE_WORKERS, REMOTE_MAX_WORKERS))
            }
        }
    }

    fn new(class: DecodeClass, core_workers: usize, max_workers: usize) -> Self {
        let (tx, rx) = unbounded();
        Self {
            tx,
            rx,
            idle: Arc::new(AtomicUsize::new(0)),
            total: Arc::new(AtomicUsize::new(0)),
            class,
            core_workers,
            max_workers,
        }
    }

    fn submit(&self, job: DecodeJob) -> Result<()> {
        // 没有空闲工作线程时按需拉起一条（多为 1–2 条常驻复用）；但并发数触顶后不再增长，
        // 超出部分留在队列里等现有线程空闲后处理，避免把线程数撑爆。
        if self.idle.load(Ordering::Acquire) == 0
            && self.total.load(Ordering::Acquire) < self.max_workers
        {
            self.spawn_worker()?;
        }
        let _ = self.tx.send(job);
        Ok(())
    }

    fn spawn_worker(&self) -> Result<()> {
        let rx = self.rx.clone();
        let idle = Arc::clone(&self.idle);
        let total = Arc::clone(&self.total);
        let core_workers = self.core_workers;
        let max_workers = self.max_workers;
        let pool_name = match self.class {
            DecodeClass::Local => "local",
            DecodeClass::Remote => "remote",
        };
        // 原子地占用一个线程名额，并发提交可能同时读到「未满」，
        // 直接 `fetch_add` 会超发线程。
        let mut reserved = self.total.load(Ordering::Acquire);
        loop {
            if reserved >= max_workers {
                return Ok(());
            }
            match self.total.compare_exchange_weak(
                reserved,
                reserved + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => reserved = actual,
            }
        }
        let worker_id = reserved;
        let spawned = thread::Builder::new()
            .name(format!("capstan-decode-{pool_name}-{worker_id}"))
            .spawn(move || {
                loop {
                    idle.fetch_add(1, Ordering::AcqRel);
                    let is_core = total.load(Ordering::Acquire) <= core_workers;
                    let next = if is_core {
                        rx.recv().ok()
                    } else {
                        rx.recv_timeout(POOL_IDLE_TIMEOUT).ok()
                    };
                    idle.fetch_sub(1, Ordering::AcqRel);

                    if let Some(job) = next {
                        run_decode_job(job);
                    } else {
                        // 空闲超时。用一次原子扣减判定是否真的多余。扣减后剩余数仍不少于核心数
                        // 才退出并保留扣减；否则说明其他临时线程已先退出，将计数加回并保持常驻，
                        // 避免并发超时清空所有工作线程。
                        if total.fetch_sub(1, Ordering::AcqRel) > core_workers {
                            return;
                        }
                        total.fetch_add(1, Ordering::AcqRel);
                    }
                }
            });
        if let Err(err) = spawned {
            self.total.fetch_sub(1, Ordering::AcqRel);
            return Err(AudioError::ThreadSpawn(err));
        }
        Ok(())
    }
}

fn run_decode_job(mut job: DecodeJob) {
    // 让通道欠载时补出的静音落在帧边界，尤其是 6 声道。
    let channels = usize::from(job.decoder.channels().max(1));
    let chunk = (CHUNK / channels).max(1) * channels;
    loop {
        if job.stop.load(Ordering::Relaxed) {
            break;
        }
        let mut batch = job.recycle_rx.try_recv().unwrap_or_default();
        batch.resize(chunk, 0.0);
        let mut written = 0;
        while written < chunk && !job.stop.load(Ordering::Relaxed) {
            let end = (written + DECODE_BLOCK).min(chunk);
            let n = job.decoder.read_interleaved(&mut batch[written..end]);
            if n == 0 {
                break;
            }
            written += n;
        }
        batch.truncate(written);
        if written == 0 || job.sender.send(batch).is_err() {
            break;
        }
        // 只有 EOF、解码错误或取消才会提前结束这一块。
        if written < chunk {
            break;
        }
    }
    job.finished.store(true, Ordering::Release);
    while job.recycle_rx.try_recv().is_ok() {}
}

/// 通道空置、解码尚未跟上时的策略，空时输出的 `0.0` 会被下游当作曲目内容。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WhenEmpty {
    /// 立即输出静音。
    PadWithSilence,
    /// 先等待真实样本，最长 `WAIT_LIMIT`；超时后以静音填补。
    /// 供非实时推送线程使用，它快过解码线程属常态，补白进入环便成为曲目中的静音段。
    Wait,
}

pub struct LockFreeSource {
    receiver: Option<Receiver<Vec<f32>>>,
    /// 消费端把空块送回解码线程的通道。`None` 只出现在测试里。
    recycle: Option<Sender<Vec<f32>>>,
    stop_flag: Arc<AtomicBool>,
    producer_finished: Arc<AtomicBool>,
    channels: u16,
    sample_rate: u32,
    total_duration: Option<Duration>,
    /// 当前正在消费的那一块，发送方只投递非空块。
    chunk: Vec<f32>,
    chunk_pos: usize,
    /// 是否处于欠载态。
    stalled: bool,
    /// 欠载补静音时本帧剩余待输出的采样数。补静音必须凑满一整帧，
    /// 否则一次卡顿就会让后续左右声道永久互换。
    silence_left: usize,
    when_empty: WhenEmpty,
}

impl LockFreeSource {
    /// 构造无锁解码源，提交给可复用解码线程池前先同步 `prefill` 一段，确保起播即有样本可读。
    pub fn new(mut decoder: TrackDecoder, when_empty: WhenEmpty) -> Result<Self> {
        decoder.prefill()?;
        Self::from_prefilled(decoder, when_empty)
    }

    /// 构造已由异步加载器 `prefill` 完毕的解码源，跳过重复预填。
    pub fn from_prefilled(decoder: TrackDecoder, when_empty: WhenEmpty) -> Result<Self> {
        let channels = decoder.channels();
        let sample_rate = decoder.sample_rate();
        let total_duration = decoder.total_duration();

        let (sender, receiver) = bounded(CHANNEL_CAPACITY_CHUNKS);
        let (recycle_tx, recycle_rx) = bounded::<Vec<f32>>(RECYCLE_CAPACITY_CHUNKS);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let producer_finished = Arc::new(AtomicBool::new(false));

        let class = class_for(&decoder);
        DecoderPool::for_class(class).submit(DecodeJob {
            decoder,
            sender,
            recycle_rx,
            stop: Arc::clone(&stop_flag),
            finished: Arc::clone(&producer_finished),
        })?;

        Ok(Self {
            receiver: Some(receiver),
            recycle: Some(recycle_tx),
            stop_flag,
            producer_finished,
            channels,
            sample_rate,
            total_duration,
            chunk: Vec::new(),
            chunk_pos: 0,
            stalled: false,
            silence_left: 0,
            when_empty,
        })
    }

    pub fn producer_finished(&self) -> bool {
        self.producer_finished.load(Ordering::Acquire)
    }

    /// 当前是否依赖静音维持流，表示解码速度跟不上消费。
    pub fn is_stalled(&self) -> bool {
        self.stalled
    }
}

impl Iterator for LockFreeSource {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        if self.silence_left > 0 {
            self.silence_left -= 1;
            return Some(0.0);
        }
        if self.chunk_pos < self.chunk.len() {
            let sample = self.chunk[self.chunk_pos];
            self.chunk_pos += 1;
            return Some(sample);
        }

        match self.fetch() {
            Fetched::Batch(batch) => {
                self.stalled = false;
                self.install(batch);
            }
            Fetched::Done => return None,
            Fetched::Starved => {
                self.stalled = true;
                // 一次欠载补一整帧（`channels` 个采样），保持声道交错对齐。
                self.silence_left = self.frame_width().saturating_sub(1);
                return Some(0.0);
            }
        }

        let first = self.chunk.first().copied()?;
        self.chunk_pos = 1;
        Some(first)
    }
}

/// 取下一块的结果。
enum Fetched {
    Batch(Vec<f32>),
    /// 解码线程已结束且通道已空，本曲播放完毕。
    Done,
    /// 通道空着、解码还没追上。
    Starved,
}

impl LockFreeSource {
    /// 对外汇报的有效声道数。畸形文件头写 0 时 [`PcmStream::channels`] 会回退为
    /// 立体声，欠载补静音必须按同一个值补满整帧，否则一帧只补 1 个采样会让后续
    /// 声道永久错位。
    fn frame_width(&self) -> usize {
        usize::from(self.channels().get())
    }

    /// 换上新块，把刚读完的旧块还给解码线程复用。
    fn install(&mut self, mut batch: Vec<f32>) {
        std::mem::swap(&mut self.chunk, &mut batch);
        if batch.capacity() > 0
            && let Some(recycle) = &self.recycle
        {
            let _ = recycle.try_send(batch);
        }
        self.chunk_pos = 0;
    }

    /// 取下一块。通道空着时按 [`WhenEmpty`] 决定是等待还是直接放弃。
    fn fetch(&self) -> Fetched {
        let Some(receiver) = self.receiver.as_ref() else {
            return Fetched::Done;
        };

        match receiver.try_recv() {
            Ok(batch) => Fetched::Batch(batch),
            Err(TryRecvError::Disconnected) => Fetched::Done,
            Err(TryRecvError::Empty) => {
                if self.finished(receiver) {
                    return Fetched::Done;
                }
                if self.when_empty == WhenEmpty::Wait {
                    match receiver.recv_timeout(WAIT_LIMIT) {
                        Ok(batch) => return Fetched::Batch(batch),
                        Err(RecvTimeoutError::Disconnected) => return Fetched::Done,
                        Err(RecvTimeoutError::Timeout) => {
                            if self.finished(receiver) {
                                return Fetched::Done;
                            }
                        }
                    }
                }
                Fetched::Starved
            }
        }
    }

    fn finished(&self, receiver: &Receiver<Vec<f32>>) -> bool {
        self.producer_finished.load(Ordering::Acquire) && receiver.is_empty()
    }
}

impl PcmStream for LockFreeSource {
    fn channels(&self) -> ChannelCount {
        std::num::NonZeroU16::new(self.channels).unwrap_or(DEFAULT_CHANNELS)
    }

    fn sample_rate(&self) -> SampleRate {
        std::num::NonZeroU32::new(self.sample_rate).unwrap_or(DEFAULT_SAMPLE_RATE)
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn read_interleaved(&mut self, out: &mut [f32]) -> usize {
        let mut written = 0;
        while written < out.len() {
            // 上次调用欠载补静音时缓冲区装不下整帧剩余部分，先在这里补齐。
            // 否则本次 fetch 到的真实帧会接在半帧静音之后，导致后续声道永久偏移。
            if self.silence_left > 0 {
                let take = self.silence_left.min(out.len() - written);
                out[written..written + take].fill(0.0);
                written += take;
                self.silence_left -= take;
                if self.silence_left > 0 {
                    break;
                }
                continue;
            }
            if self.chunk_pos < self.chunk.len() {
                let avail = self.chunk.len() - self.chunk_pos;
                let take = avail.min(out.len() - written);
                out[written..written + take]
                    .copy_from_slice(&self.chunk[self.chunk_pos..self.chunk_pos + take]);
                self.chunk_pos += take;
                written += take;
                continue;
            }
            match self.fetch() {
                Fetched::Batch(batch) => {
                    self.stalled = false;
                    self.install(batch);
                }
                Fetched::Done => break,
                Fetched::Starved => {
                    self.stalled = true;
                    // 欠载补静音必须补完整帧。只写 1 个采样会让后续整首曲目的交错数据
                    // 偏移一个声道（立体声即永久 L/R 互换）。一次补满本次缓冲区剩余
                    // 空间后立即归还控制权，`fetch()` 单次最多阻塞一个 `WAIT_LIMIT`；
                    // 在循环里逐帧补静音会让慢速流把 `read_interleaved` 卡住上千秒，
                    // PushThread 无法检查取消标志。不足一帧的尾部留给下次调用开头补齐。
                    let frame = self.frame_width();
                    let room = out.len() - written;
                    out[written..].fill(0.0);
                    written += room;
                    self.silence_left = (frame - room % frame) % frame;
                    break;
                }
            }
        }
        written
    }
}

impl Drop for LockFreeSource {
    fn drop(&mut self) {
        if self.chunk.capacity() > 0
            && let Some(recycle) = &self.recycle
        {
            let _ = recycle.try_send(std::mem::take(&mut self.chunk));
        }
        self.stop_flag.store(true, Ordering::Relaxed);
        drop(self.receiver.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{Receiver, bounded};

    fn bare(
        receiver: Receiver<Vec<f32>>,
        when_empty: WhenEmpty,
        producer_finished: bool,
    ) -> LockFreeSource {
        LockFreeSource {
            receiver: Some(receiver),
            recycle: None,
            stop_flag: Arc::new(AtomicBool::new(false)),
            producer_finished: Arc::new(AtomicBool::new(producer_finished)),
            channels: 2,
            sample_rate: 48_000,
            total_duration: None,
            chunk: Vec::new(),
            chunk_pos: 0,
            stalled: false,
            silence_left: 0,
            when_empty,
        }
    }

    #[test]
    fn local_and_remote_decoding_use_separate_pools() {
        let local = DecoderPool::for_class(DecodeClass::Local);
        let remote = DecoderPool::for_class(DecodeClass::Remote);
        assert!(
            !std::ptr::eq(local, remote),
            "本地与远程必须使用独立线程池，否则卡死的远程源会占满本地解码线程"
        );
        assert_eq!(local.max_workers, LOCAL_MAX_WORKERS);
        assert_eq!(remote.max_workers, REMOTE_MAX_WORKERS);
        assert_eq!(
            LOCAL_MAX_WORKERS + REMOTE_MAX_WORKERS,
            8,
            "总线程预算保持 8，不放大整体开销"
        );
        assert_eq!(local.core_workers, LOCAL_CORE_WORKERS);
        assert_eq!(remote.core_workers, REMOTE_CORE_WORKERS);
    }

    #[test]
    fn padding_mode_hands_out_silence_instead_of_waiting() {
        let (_sender, receiver) = bounded(4);
        let mut source = bare(receiver, WhenEmpty::PadWithSilence, false);

        assert_eq!(source.next(), Some(0.0));
        assert!(source.is_stalled(), "吐了静音就该报欠载");
    }

    #[test]
    fn waiting_mode_waits_for_real_samples_instead_of_inventing_silence() {
        let (sender, receiver) = bounded(4);
        let mut source = bare(receiver, WhenEmpty::Wait, false);

        let puller = thread::spawn(move || source.next());
        thread::sleep(Duration::from_millis(60));
        assert!(
            !puller.is_finished(),
            "通道空着时应当等着，而不是立刻给出一个补出来的 0.0"
        );

        sender.send(vec![0.5, 0.25]).expect("送一批真样本");
        assert_eq!(
            puller.join().expect("取回结果"),
            Some(0.5),
            "等到的应当是真样本本身"
        );
    }

    #[test]
    fn waiting_mode_still_delivers_the_whole_batch() {
        let (sender, receiver) = bounded(4);
        sender.send(vec![1.0, 2.0, 3.0]).expect("先备一批");
        let mut source = bare(receiver, WhenEmpty::Wait, false);

        let got: Vec<f32> = source.by_ref().take(3).collect();
        assert_eq!(got, vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn waiting_mode_ends_instead_of_waiting_forever() {
        let (_sender, receiver) = bounded(4);
        let mut source = bare(receiver, WhenEmpty::Wait, true);
        assert_eq!(source.next(), None);
    }

    #[test]
    fn waiting_mode_ends_when_the_sender_is_gone() {
        let (sender, receiver) = bounded::<Vec<f32>>(4);
        drop(sender);
        let mut source = bare(receiver, WhenEmpty::Wait, false);
        assert_eq!(source.next(), None);
    }

    #[test]
    fn starvation_pads_whole_frames_so_channels_stay_aligned() {
        let (sender, receiver) = bounded(4);
        let mut source = bare(receiver, WhenEmpty::PadWithSilence, false);

        let mut out = vec![9.0f32; 6];
        assert_eq!(
            source.read_interleaved(&mut out),
            6,
            "欠载应补满整帧，而不是只补 1 个采样"
        );
        assert!(out.iter().all(|sample| *sample == 0.0));
        assert!(source.is_stalled());

        // 真样本必须从帧边界续上，不能因为上次只补了 1 个采样而整体错位。
        sender
            .send(vec![1.0, -1.0, 2.0, -2.0])
            .expect("送一批真样本");
        let mut next = vec![0.0f32; 4];
        assert_eq!(source.read_interleaved(&mut next), 4);
        assert_eq!(next, vec![1.0, -1.0, 2.0, -2.0]);
    }

    #[test]
    fn zero_channel_header_pads_the_stereo_frames_it_reports() {
        let (sender, receiver) = bounded(4);
        let mut source = bare(receiver, WhenEmpty::PadWithSilence, false);
        source.channels = 0;
        assert_eq!(
            source.channels(),
            DEFAULT_CHANNELS,
            "畸形头对外仍按立体声汇报"
        );

        // 缓冲区 5 个采样 = 两个整帧 + 半个帧；剩余半个帧必须在下次读取时先补齐。
        let mut first = vec![9.0f32; 5];
        assert_eq!(source.read_interleaved(&mut first), 5);
        assert!(first.iter().all(|sample| *sample == 0.0));

        sender
            .send(vec![1.0, -1.0, 2.0, -2.0])
            .expect("送一批真样本");
        let mut next = vec![0.0f32; 4];
        assert_eq!(source.read_interleaved(&mut next), 4);
        assert_eq!(
            next,
            vec![0.0, 1.0, -1.0, 2.0],
            "欠载补帧的剩余采样要先补齐，真样本才能从帧边界接上"
        );
    }

    #[test]
    fn consumed_blocks_are_handed_back_for_reuse() {
        let (sender, receiver) = bounded(4);
        let (recycle_tx, recycle_rx) = bounded(RECYCLE_CAPACITY_CHUNKS);
        let mut source = bare(receiver, WhenEmpty::PadWithSilence, false);
        source.recycle = Some(recycle_tx);

        let first = vec![0.25f32; 4096];
        let first_ptr = first.as_ptr();
        sender.send(first).expect("送第一块");
        for _ in 0..4096 {
            assert_eq!(source.next(), Some(0.25));
        }

        sender.send(vec![0.5f32; 4096]).expect("送第二块");
        assert_eq!(source.next(), Some(0.5));

        let returned = recycle_rx.try_recv().expect("旧块应当回到解码线程");
        assert_eq!(
            returned.as_ptr(),
            first_ptr,
            "回到池子的应当就是刚读完的那块，而不是另分配一块"
        );
    }
}
