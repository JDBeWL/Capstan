//! 非实时混音与解码推送线程，将播放链路的输出按块写入无锁采样环。共享输出与独占
//! 输出共用此线程，重采样、声道转换、双轨 EQ、滤镜、回声与 WSOLA 变速全部隔离在
//! 实时音频回调之外。只有「源真的读完了」才置 `done`，取消（切歌、停流、换设备）不算播完。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::error::{AudioError, Result};
use crate::ring::{RING_SAMPLES, RingWriter};
use crate::stream::PcmStream;

/// 默认水位上限（秒）。超过就等输出端消费，不使缓冲无限超前。
pub const DEFAULT_WATERMARK_SECONDS: usize = 2;
/// 水位门控等待的单次上限。取消能被及时看到，全靠在它上面切时间。
const GATE_TICK: Duration = Duration::from_millis(15);
/// 一次搬运的样本数，约 170ms @48k 立体声。
const CHUNK_SAMPLES: usize = 16_384;

pub struct PushThread {
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl PushThread {
    /// 使推送线程结束并等待其退出。
    pub fn join(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PushThread {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 起一条推送线程消费块级 [`PcmStream`]。`done` 写入的是这一代的世代号。
pub fn spawn_stream(
    mut source: Box<dyn PcmStream>,
    writer: RingWriter,
    sample_rate: u32,
    channels: u16,
    watermark_seconds: usize,
    done: Arc<AtomicU64>,
    generation: u64,
) -> Result<PushThread> {
    spawn_with_reader(
        move |buf| source.read_interleaved(buf),
        writer,
        sample_rate,
        channels,
        watermark_seconds,
        done,
        generation,
    )
}

/// 供任意迭代器音源或单测使用的推送线程入口。
pub fn spawn<S>(
    mut source: S,
    writer: RingWriter,
    sample_rate: u32,
    channels: u16,
    done: Arc<AtomicU64>,
    generation: u64,
) -> Result<PushThread>
where
    S: Iterator<Item = f32> + Send + 'static,
{
    spawn_with_reader(
        move |buf| {
            let mut count = 0;
            for slot in buf.iter_mut() {
                let Some(sample) = source.next() else {
                    break;
                };
                *slot = sample;
                count += 1;
            }
            count
        },
        writer,
        sample_rate,
        channels,
        DEFAULT_WATERMARK_SECONDS,
        done,
        generation,
    )
}

fn spawn_with_reader<F>(
    mut read_chunk: F,
    writer: RingWriter,
    sample_rate: u32,
    channels: u16,
    watermark_seconds: usize,
    done: Arc<AtomicU64>,
    generation: u64,
) -> Result<PushThread>
where
    F: FnMut(&mut [f32]) -> usize + Send + 'static,
{
    let cancel = Arc::new(AtomicBool::new(false));
    let thread_cancel = Arc::clone(&cancel);

    let handle = thread::Builder::new()
        .name("capstan-audio-push".to_owned())
        .spawn(move || {
            let channels = usize::from(channels.max(1));
            let per_second = sample_rate as usize * channels;
            let target_secs = watermark_seconds.max(1);
            // 一次搬运的样本数必须对齐到整帧。`ChannelConvertSource::read_interleaved`
            // 会把请求长度向下取整到声道帧，请求 16_384 个采样、输出 6 声道时首轮只回
            // 16_380 个；若把短读当成 EOF，多声道独占直通会立刻提前结束。
            let chunk_samples = (CHUNK_SAMPLES / channels).max(1) * channels;
            // 水位不得取到环容量的上限，否则门控恰好落在「无剩余空间」处，写块将永远无法插入。
            let watermark = (per_second * target_secs)
                .min(RING_SAMPLES.saturating_sub(chunk_samples * 2))
                .max(chunk_samples);

            let mut buffer: Vec<f32> = vec![0.0; chunk_samples];
            let mut exhausted = false;

            loop {
                if thread_cancel.load(Ordering::Relaxed) {
                    break;
                }

                while writer.backlog() >= watermark {
                    if thread_cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(GATE_TICK);
                }

                let got = read_chunk(&mut buffer);
                // 只有真的读到 0 才算播完。欠载、声道对齐与网络抖动都会返回短读，
                // 把短读等同于 EOF 会让多声道与远程流提前结束。
                if got == 0 {
                    exhausted = true;
                    break;
                }

                let written = writer.write(&buffer[..got]);
                if written < got {
                    if written == 0 {
                        log::debug!("音频推送：世代已过期或环已满，停止本线程");
                    } else {
                        log::warn!("音频推送：只写进 {written}/{got} 个采样，水位门控失效");
                    }
                    return;
                }
            }

            if exhausted {
                done.store(generation, Ordering::Release);
            }
        })
        .map_err(AudioError::ThreadSpawn)?;

    Ok(PushThread {
        cancel,
        handle: Some(handle),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::SampleRing;

    const GENERATION: u64 = 1;

    #[test]
    fn every_sample_reaches_the_ring_exactly_once() {
        const TOTAL: usize = 200_000;

        let (ring, writer, mut reader) = SampleRing::new();
        let done = Arc::new(AtomicU64::new(0));
        let push = spawn(
            (0..TOTAL).map(|i| i as f32),
            writer,
            48_000,
            2,
            Arc::clone(&done),
            GENERATION,
        )
        .expect("推送线程应当起得来");

        let mut collected: Vec<f32> = Vec::with_capacity(TOTAL);
        let mut buffer = vec![0.0f32; 4096];
        let mut idle = 0;
        while collected.len() < TOTAL {
            let got = reader.read(&mut buffer);
            if got == 0 {
                if done.load(Ordering::Acquire) == GENERATION && ring.backlog() == 0 {
                    break;
                }
                idle += 1;
                assert!(idle < 2_000, "推送迟迟不结束，可能卡在水位门控上了");
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            collected.extend_from_slice(&buffer[..got]);
        }
        push.join();

        assert_eq!(collected.len(), TOTAL, "样本数不对，说明有丢或有多");
        assert!(
            collected
                .iter()
                .enumerate()
                .all(|(index, sample)| *sample == index as f32),
            "样本顺序被打乱了"
        );
    }

    #[test]
    fn cancelling_stops_the_thread_without_claiming_completion() {
        let (_ring, writer, _reader) = SampleRing::new();
        let done = Arc::new(AtomicU64::new(0));

        let push = spawn(
            std::iter::repeat_n(0.0f32, usize::MAX),
            writer,
            48_000,
            2,
            Arc::clone(&done),
            GENERATION,
        )
        .expect("推送线程应当起得来");

        thread::sleep(Duration::from_millis(30));
        push.join();

        assert_ne!(
            done.load(Ordering::Acquire),
            GENERATION,
            "取消不是「播完了」"
        );
    }

    #[test]
    fn a_source_shorter_than_one_chunk_still_completes() {
        let (_ring, writer, mut reader) = SampleRing::new();
        let done = Arc::new(AtomicU64::new(0));
        let push = spawn(
            vec![0.5f32; 100].into_iter(),
            writer,
            48_000,
            2,
            Arc::clone(&done),
            GENERATION,
        )
        .expect("推送线程应当起得来");

        for _ in 0..200 {
            if done.load(Ordering::Acquire) == GENERATION {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        push.join();

        assert_eq!(done.load(Ordering::Acquire), GENERATION, "读完了就该报完成");
        let mut out = vec![0.0f32; 100];
        assert_eq!(reader.read(&mut out), 100);
        assert!(out.iter().all(|sample| *sample == 0.5));
    }

    #[test]
    fn short_reads_are_not_mistaken_for_end_of_stream() {
        let (_ring, writer, _reader) = SampleRing::new();
        let done = Arc::new(AtomicU64::new(0));
        let mut remaining = vec![0.75f32; 30];

        let push = spawn_with_reader(
            move |buf: &mut [f32]| {
                let take = remaining.len().min(7).min(buf.len());
                for slot in &mut buf[..take] {
                    *slot = remaining.pop().unwrap_or(0.0);
                }
                take
            },
            writer,
            48_000,
            2,
            DEFAULT_WATERMARK_SECONDS,
            Arc::clone(&done),
            GENERATION,
        )
        .expect("推送线程应当起得来");

        for _ in 0..200 {
            if done.load(Ordering::Acquire) == GENERATION {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        push.join();

        assert_eq!(done.load(Ordering::Acquire), GENERATION, "读到 0 才算完成");
    }

    /// 6 声道下 `16_384 % 6 == 4`，只按整块判结束会在首块 `16_380` 个采样后被当成播完。
    #[test]
    fn a_six_channel_stream_longer_than_one_chunk_is_not_cut_short() {
        const TOTAL: usize = 40_000;

        let (ring, writer, mut reader) = SampleRing::new();
        let done = Arc::new(AtomicU64::new(0));
        let push = spawn(
            (0..TOTAL).map(|_| 0.25f32),
            writer,
            48_000,
            6,
            Arc::clone(&done),
            GENERATION,
        )
        .expect("推送线程应当起得来");

        for _ in 0..400 {
            if done.load(Ordering::Acquire) == GENERATION {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        push.join();

        assert_eq!(done.load(Ordering::Acquire), GENERATION, "读完了就该报完成");
        assert_eq!(ring.backlog(), TOTAL, "6 声道流不应在首块后被截断");

        let mut out = vec![0.0f32; TOTAL];
        let mut got = 0;
        while got < TOTAL {
            let read = reader.read(&mut out[got..]);
            if read == 0 {
                break;
            }
            got += read;
        }
        assert_eq!(got, TOTAL, "多声道样本数不对，说明首块后提前 EOF 了");
        assert!(out.iter().all(|sample| *sample == 0.25));
    }

    #[test]
    fn a_track_swap_hands_the_new_buffer_over_intact() {
        const OLD: usize = 100_000;
        const NEW: usize = 40_000;

        let (ring, writer, mut reader) = SampleRing::new();
        let done_old = Arc::new(AtomicU64::new(0));
        let old = spawn(
            std::iter::repeat_n(0.9f32, OLD),
            writer,
            48_000,
            2,
            Arc::clone(&done_old),
            GENERATION,
        )
        .expect("推送线程应当起得来");

        for _ in 0..200 {
            if done_old.load(Ordering::Acquire) == GENERATION {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(ring.backlog(), OLD, "旧世代应当已经把环灌满");

        old.join();
        ring.invalidate();
        let done_new = Arc::new(AtomicU64::new(0));
        let fresh = spawn(
            (0..NEW).map(|index| index as f32),
            SampleRing::writer(&ring),
            48_000,
            2,
            Arc::clone(&done_new),
            GENERATION + 1,
        )
        .expect("推送线程应当起得来");

        for _ in 0..400 {
            if done_new.load(Ordering::Acquire) == GENERATION + 1 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            done_new.load(Ordering::Acquire),
            GENERATION + 1,
            "新推送线程应当已经写完"
        );
        assert_eq!(
            ring.backlog(),
            OLD + NEW,
            "环里应当同时躺着旧世代的残留与新一代的全部样本"
        );

        let mut out = vec![0.0f32; NEW];
        let mut got = 0;
        for _ in 0..400 {
            got += reader.read(&mut out[got..]);
            if got == NEW {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        fresh.join();

        assert_eq!(got, NEW, "新曲目的开头顶掉了 {got}/{NEW} 个样本");
        assert!(
            out.iter()
                .enumerate()
                .all(|(index, sample)| *sample == index as f32),
            "交出来的样本顺序不对，或掺进了旧世代的残留"
        );
    }
}
