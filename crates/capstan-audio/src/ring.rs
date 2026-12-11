//! 音频输出的世代化无锁采样环。非实时推送线程写，实时输出端（共享 cpal 回调或
//! 独占 WASAPI 渲染线程）读，底层基于 `rtrb` SPSC 环。写世代用于拦截换曲或 seek 时
//! 旧推送线程醒来后写入的上一段样本；生产者半环只在控制线程与推送线程之间交接。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rtrb::{Consumer, Producer, RingBuffer};

/// 环按「最坏情况约 2 秒」一次性分配，192kHz × 8 声道 × 2s。
/// 容量必须在协商格式之前定下来（环比设备先建好），所以按上限给；实际水位由推送线程的门控决定。
pub const RING_SAMPLES: usize = 192_000 * 8 * 2;

pub struct SampleRing {
    producer: Mutex<Producer<f32>>,
    /// 世代号，[`SampleRing::invalidate`] 每调用一次加一。
    epoch: AtomicU64,
    /// 累计写入的样本数（绝对游标）。作废时用它算出「读端还欠多少样本」。
    total_pushed: AtomicU64,
    /// 作废时刻的绝对写入位置，读端需要丢弃到该位置为止。
    /// 不能用「相对积压量」，否则会与实时消费线程的并发弹出重复扣减。
    discard_until: AtomicU64,
}

/// 推送线程持有的写入端。
pub struct RingWriter {
    epoch: u64,
    ring: Arc<SampleRing>,
}

/// 实时输出端持有的读取端。
pub struct RingReader {
    consumer: Consumer<f32>,
    epoch: u64,
    /// 已被本读端消费（含丢弃）的绝对样本数。
    total_read: u64,
    ring: Arc<SampleRing>,
}

impl SampleRing {
    /// 建环，返回共享状态与两个端；两个端各自只应由一条线程使用。
    pub fn new() -> (Arc<Self>, RingWriter, RingReader) {
        let (producer, consumer) = RingBuffer::new(RING_SAMPLES);
        let ring = Arc::new(Self {
            producer: Mutex::new(producer),
            epoch: AtomicU64::new(0),
            total_pushed: AtomicU64::new(0),
            discard_until: AtomicU64::new(0),
        });

        let writer = Self::writer(&ring);
        let reader = RingReader {
            consumer,
            epoch: 0,
            total_read: 0,
            ring: Arc::clone(&ring),
        };
        (ring, writer, reader)
    }

    /// 给一条新的推送线程取写入端。同一时刻只应存在一个。
    pub fn writer(ring: &Arc<Self>) -> RingWriter {
        RingWriter {
            epoch: ring.epoch(),
            ring: Arc::clone(ring),
        }
    }

    /// 作废当前世代。作废后环里的样本会被读取端丢弃，仍持有旧世代的写入端从此无法写入数据。
    /// 作废之后写进来的属于新世代，照常交付。
    pub fn invalidate(&self) {
        let _producer = self.lock();
        // 与写入端共用同一个生产者锁，拿到的 `total_pushed` 与环内实际样本严格对应。
        let total = self.total_pushed.load(Ordering::Acquire);
        self.discard_until.store(total, Ordering::Release);
        self.epoch.fetch_add(1, Ordering::Release);
    }

    /// 已经写进去但还没被读走的样本数。
    pub fn backlog(&self) -> usize {
        let producer = self.lock();
        producer.buffer().capacity() - producer.slots()
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// 锁中毒仅表示某个持有者 panic 过，环本身仍可正常使用。
    fn lock(&self) -> MutexGuard<'_, Producer<f32>> {
        self.producer.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RingWriter {
    /// 已经写进去但还没被读走的样本数，水位门控用它。
    pub fn backlog(&self) -> usize {
        self.ring.backlog()
    }

    /// 写入一批采样，返回实际写入的个数。返回 0 有两种含义，调用方均应结束写入：
    /// 世代已过期（本线程的样本作废），或环已满（水位门控失效，属异常路径）。
    pub fn write(&self, samples: &[f32]) -> usize {
        let mut producer = self.ring.lock();
        if self.epoch != self.ring.epoch() {
            return 0;
        }

        let take = producer.slots().min(samples.len());
        if take == 0 {
            return 0;
        }
        if producer.push_entire_slice(&samples[..take]).is_err() {
            return 0;
        }
        // 与 push 同处生产者锁内，`invalidate` 读到的绝对值不会跳过或重复。
        self.ring
            .total_pushed
            .fetch_add(take as u64, Ordering::Release);
        take
    }
}

impl RingReader {
    pub fn pending(&self) -> usize {
        self.consumer.slots()
    }

    /// 读一批采样，返回读到的个数；不足的部分由调用方补静音。
    /// 本方法全程无锁、无堆分配，可直接在实时音频回调线程调用。
    pub fn read(&mut self, out: &mut [f32]) -> usize {
        self.discard_stale();
        self.read_available(out)
    }

    /// 读取当前读端代次的样本，将作废的残留留给显式的淡出或丢弃。
    pub fn read_current(&mut self, out: &mut [f32]) -> usize {
        // 先取得可读量。如果此后发生作废，已取得的范围也不会包含新代次的数据。
        let available = self.consumer.slots().min(out.len());
        if self.ring.epoch() != self.epoch {
            return 0;
        }
        self.read_available(&mut out[..available])
    }

    /// 暂取作废边界以前的残留，用于独占流的跳转淡出。
    pub fn read_stale(&mut self, out: &mut [f32]) -> usize {
        if self.ring.epoch() == self.epoch {
            return 0;
        }
        let until = self.ring.discard_until.load(Ordering::Acquire);
        let stale = usize::try_from(until.saturating_sub(self.total_read)).unwrap_or(usize::MAX);
        let take = stale.min(out.len());
        self.read_available(&mut out[..take])
    }

    fn read_available(&mut self, out: &mut [f32]) -> usize {
        let take = self.consumer.slots().min(out.len());
        if take == 0 {
            return 0;
        }
        if self.consumer.pop_entire_slice(&mut out[..take]).is_err() {
            return 0;
        }
        self.total_read = self.total_read.saturating_add(take as u64);
        take
    }

    /// 只丢弃当前世代之前的残留样本，不消费新世代样本。暂停或静音时实时回调不再
    /// 取样本，若不作废旧世代，残留会一直占着水位，使新推送线程判定环已满而停止
    /// 推送，恢复播放瞬间就会欠载。本方法无锁、无堆分配，可在实时回调线程调用。
    pub fn discard_stale(&mut self) {
        let epoch = self.ring.epoch();
        if epoch == self.epoch {
            return;
        }
        self.epoch = epoch;
        // 绝对游标，只丢弃「作废点减已消费量」，不会重复丢弃上一轮已经丢过的样本，
        // 也不会把作废后新写入的新世代样本吞掉。
        let until = self.ring.discard_until.load(Ordering::Acquire);
        let stale = usize::try_from(until.saturating_sub(self.total_read)).unwrap_or(usize::MAX);
        self.discard(stale);
    }

    /// 丢掉 `count` 个样本（不足就只丢环里现有的）。只推进读索引，不拷贝样本。
    fn discard(&mut self, mut count: usize) {
        let mut discarded = 0usize;
        while count > 0 {
            let take = self.consumer.slots().min(count);
            if take == 0 {
                break;
            }
            let Ok(chunk) = self.consumer.read_chunk(take) else {
                break;
            };
            chunk.commit_all();
            count -= take;
            discarded = discarded.saturating_add(take);
        }
        self.total_read = self.total_read.saturating_add(discarded as u64);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn samples_come_out_in_order() {
        let (_ring, writer, mut reader) = SampleRing::new();

        let sent: Vec<f32> = (0..1000).map(|i| i as f32).collect();
        assert_eq!(writer.write(&sent), 1000);

        let mut out = vec![0.0f32; 1000];
        assert_eq!(reader.read(&mut out), 1000);
        assert_eq!(out, sent);
    }

    #[test]
    fn a_write_larger_than_the_ring_is_clamped_not_dropped() {
        let (ring, writer, mut reader) = SampleRing::new();
        let huge = vec![1.0f32; RING_SAMPLES + 500];

        assert_eq!(writer.write(&huge), RING_SAMPLES);
        assert_eq!(ring.backlog(), RING_SAMPLES);

        let mut out = vec![0.0f32; RING_SAMPLES];
        assert_eq!(reader.read(&mut out), RING_SAMPLES);
        assert!(out.iter().all(|sample| *sample == 1.0));
        assert_eq!(ring.backlog(), 0);
    }

    #[test]
    fn a_full_ring_reports_zero_written() {
        let (_ring, writer, _reader) = SampleRing::new();
        assert_eq!(writer.write(&vec![0.5f32; RING_SAMPLES]), RING_SAMPLES);
        assert_eq!(writer.write(&[0.1, 0.2]), 0, "满了就该写不进去");
    }

    #[test]
    fn a_swap_discards_only_what_was_there_before_it() {
        let (ring, writer, mut reader) = SampleRing::new();
        assert_eq!(writer.write(&[0.9f32; 512]), 512);

        ring.invalidate();

        let fresh = SampleRing::writer(&ring);
        assert_eq!(fresh.write(&[0.25f32; 1024]), 1024);

        let mut out = vec![0.0f32; 1024];
        assert_eq!(
            reader.read(&mut out),
            1024,
            "新世代的样本必须在第一次读时就交出来"
        );
        assert!(
            out.iter().all(|sample| *sample == 0.25),
            "交出来的应当是新一代的样本，旧世代的残留一个都不该混进来"
        );
        assert_eq!(ring.backlog(), 0);
    }

    #[test]
    fn back_to_back_swaps_do_not_stack_up() {
        let (ring, writer, mut reader) = SampleRing::new();
        writer.write(&[0.5f32; 300]);
        ring.invalidate();

        let first = SampleRing::writer(&ring);
        first.write(&[0.6f32; 700]);
        ring.invalidate();

        let second = SampleRing::writer(&ring);
        second.write(&[0.7f32; 400]);

        let mut out = vec![0.0f32; 400];
        assert_eq!(reader.read(&mut out), 400);
        assert!(out.iter().all(|sample| *sample == 0.7));
    }

    #[test]
    fn an_invalidated_generation_can_neither_write_nor_read_stale_samples() {
        let (ring, writer, mut reader) = SampleRing::new();
        assert_eq!(writer.write(&[0.9f32; 512]), 512);

        ring.invalidate();

        assert_eq!(writer.write(&[0.1]), 0, "旧世代不该还能写进去");

        let mut out = vec![0.0f32; 512];
        assert_eq!(reader.read(&mut out), 0);
        assert!(
            out.iter().all(|sample| *sample == 0.0),
            "旧世代的样本不该被交出去"
        );
    }

    #[test]
    fn a_new_generation_works_again_after_invalidation() {
        let (ring, writer, mut reader) = SampleRing::new();
        writer.write(&[1.0; 8]);
        ring.invalidate();

        let mut out = vec![0.0f32; 8];
        reader.read(&mut out);

        let fresh = SampleRing::writer(&ring);
        assert_eq!(fresh.write(&[0.25; 8]), 8);
        assert_eq!(reader.read(&mut out), 8);
        assert!(out.iter().all(|sample| *sample == 0.25));
    }

    #[test]
    fn backlog_tracks_what_is_still_unread() {
        let (ring, writer, mut reader) = SampleRing::new();
        writer.write(&[0.0; 256]);
        assert_eq!(writer.backlog(), 256);
        assert_eq!(ring.backlog(), 256);

        let mut out = vec![0.0f32; 100];
        reader.read(&mut out);
        assert_eq!(writer.backlog(), 156);
    }

    #[test]
    fn discarding_stale_samples_works_across_the_ring_wrap() {
        let (ring, writer, mut reader) = SampleRing::new();
        let block = vec![0.9f32; 4096];
        let mut left = RING_SAMPLES - 1000;
        while left > 0 {
            let take = left.min(block.len());
            assert_eq!(writer.write(&block[..take]), take);
            left -= take;
        }

        ring.invalidate();
        let fresh = SampleRing::writer(&ring);
        assert_eq!(fresh.write(&[0.1f32; 500]), 500);

        let mut out = vec![0.0f32; 500];
        assert_eq!(reader.read(&mut out), 500);
        assert!(out.iter().all(|sample| *sample == 0.1));
        assert_eq!(ring.backlog(), 0);
    }

    fn filled_stale_ring() -> (Arc<SampleRing>, RingReader) {
        let (ring, writer, reader) = SampleRing::new();
        let block = vec![0.5f32; 65_536];
        let mut left = RING_SAMPLES;
        while left > 0 {
            let take = left.min(block.len());
            assert_eq!(writer.write(&block[..take]), take);
            left -= take;
        }
        ring.invalidate();
        (ring, reader)
    }

    #[test]
    #[ignore = "性能基准，手动运行"]
    fn advancing_the_read_index_beats_copying_stale_samples_out() {
        const ROUNDS: u32 = 20;
        let mut advanced = Duration::ZERO;
        let mut copied = Duration::ZERO;

        for _ in 0..ROUNDS {
            let (_, mut reader) = filled_stale_ring();
            let start = Instant::now();
            assert_eq!(reader.read(&mut [0.0f32; 1]), 0);
            advanced += start.elapsed();
        }

        for _ in 0..ROUNDS {
            let (_, mut reader) = filled_stale_ring();
            let start = Instant::now();
            let mut scratch = [0.0f32; 4096];
            let mut left = RING_SAMPLES;
            while left > 0 {
                let take = reader.consumer.slots().min(scratch.len()).min(left);
                if take == 0 {
                    break;
                }
                reader
                    .consumer
                    .pop_entire_slice(&mut scratch[..take])
                    .expect("丢弃样本");
                left -= take;
            }
            assert_eq!(reader.read(&mut [0.0f32; 1]), 0);
            copied += start.elapsed();
        }

        println!("丢弃整环 {ROUNDS} 次：直接推进读索引 {advanced:?}，逐块拷贝 {copied:?}");
    }
}
