//! 本地音频基线，复用解码线程、推送线程和输出环，无需声卡。
//! `cargo run --release -p capstan-audio --example decode_baseline -- <文件> [输出采样率]`
//! 选至少 30 秒长的素材。检查欠载补零时，请用没有静音段的素材。

use std::error::Error;
use std::hint::black_box;
use std::io::{self, Write};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use capstan_audio::push::{DEFAULT_WATERMARK_SECONDS, spawn_stream};
use capstan_audio::{
    LockFreeSource, MixPipeline, OutputFormat, PcmStream as _, ProducerSync, PushThread,
    RingReader, SampleRing, TrackDecoder, WhenEmpty,
};

const TRIALS: usize = 40;
const DECODE_TRIALS: usize = 5;
const DECODE_SECONDS: usize = 30;
const PLAY_SECONDS: u32 = 10;
const DEVICE_PERIOD: Duration = Duration::from_millis(20);
const FIRST_PCM_TIMEOUT: Duration = Duration::from_secs(5);

type BenchResult<T> = Result<T, Box<dyn Error>>;

struct Latency {
    open: Duration,
    prepare: Duration,
    to_ring: Duration,
    total: Duration,
    first_block_has_signal: bool,
}

fn start_push(
    decoder: TrackDecoder,
    format: OutputFormat,
) -> BenchResult<(PushThread, RingReader)> {
    let (_, writer, reader) = SampleRing::new();
    let (source, _) = MixPipeline::build_segment(format, decoder, Duration::ZERO, true)?;
    let sync = ProducerSync::new();
    let push = spawn_stream(
        source,
        writer,
        format.sample_rate,
        format.channels,
        DEFAULT_WATERMARK_SECONDS,
        sync.done_flag(),
        sync.begin_producer(),
    )?;
    Ok((push, reader))
}

fn wait_for_ring(reader: &RingReader) -> io::Result<()> {
    let deadline = Instant::now() + FIRST_PCM_TIMEOUT;
    while reader.pending() == 0 {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "输出环没有收到 PCM",
            ));
        }
        thread::yield_now();
    }
    Ok(())
}

fn measure_latency(path: &Path, format: OutputFormat, position: Duration) -> BenchResult<Latency> {
    let start = Instant::now();
    let mut decoder = TrackDecoder::open(path)?;
    let opened = Instant::now();
    if !position.is_zero() {
        decoder.seek(position)?;
    }
    decoder.prefill()?;
    let prepared = Instant::now();
    let (_push, mut reader) = start_push(decoder, format)?;
    wait_for_ring(&reader)?;
    let first_pcm = Instant::now();
    let mut peek = [0.0; 1024];
    let read = reader.read(&mut peek);
    Ok(Latency {
        open: opened - start,
        prepare: prepared - opened,
        to_ring: first_pcm - prepared,
        total: first_pcm - start,
        first_block_has_signal: peek[..read].iter().any(|&sample| sample != 0.0),
    })
}

fn report_latency(label: &str, trials: &[Latency]) {
    let signal = trials
        .iter()
        .filter(|trial| trial.first_block_has_signal)
        .count();
    print!("{label} trials={} signal={signal}", trials.len());
    for (phase, get_time) in [
        (
            "open",
            (|trial: &Latency| trial.open) as fn(&Latency) -> Duration,
        ),
        ("prepare", |trial: &Latency| trial.prepare),
        ("to_ring", |trial: &Latency| trial.to_ring),
        ("total", |trial: &Latency| trial.total),
    ] {
        let mut times: Vec<_> = trials.iter().map(get_time).collect();
        times.sort_unstable();
        let median = times[(times.len() - 1) / 2]
            .as_secs_f64()
            .midpoint(times[times.len() / 2].as_secs_f64());
        let p95 = times[(times.len() * 95).div_ceil(100) - 1];
        print!(
            " {phase}_ms_p50={:.3} {phase}_ms_p95={:.3}",
            median * 1000.0,
            p95.as_secs_f64() * 1000.0
        );
    }
    println!();
}

fn measure_decode(path: &Path) -> BenchResult<(f64, usize)> {
    let mut decoder = TrackDecoder::open(path)?;
    let samples_per_second = decoder.sample_rate() as usize * usize::from(decoder.channels());
    decoder.prefill()?;
    let mut buffer = vec![0.0; 16_384].into_boxed_slice();
    let mut read = 0;
    let mut padded_reads = 0;
    let target = samples_per_second * DECODE_SECONDS;
    let start = Instant::now();
    let mut source = LockFreeSource::from_prefilled(decoder, WhenEmpty::Wait)?;
    while read < target {
        let want = (target - read).min(buffer.len());
        let count = source.read_interleaved(&mut buffer[..want]);
        if count == 0 {
            break;
        }
        padded_reads += usize::from(source.is_stalled());
        black_box(&buffer[..count]);
        read += count;
    }
    let audio_seconds = read as f64 / samples_per_second as f64;
    Ok((audio_seconds / start.elapsed().as_secs_f64(), padded_reads))
}

fn measure_play(path: &Path, format: OutputFormat) -> BenchResult<()> {
    let mut decoder = TrackDecoder::open(path)?;
    decoder.prefill()?;
    let (_push, mut reader) = start_push(decoder, format)?;
    wait_for_ring(&reader)?;
    let period_frames =
        (u64::from(format.sample_rate) * DEVICE_PERIOD.as_millis() as u64 / 1000) as usize;
    let mut buffer = vec![0.0; period_frames * usize::from(format.channels)];
    let periods = (u128::from(PLAY_SECONDS) * 1000 / DEVICE_PERIOD.as_millis()) as u32;
    let mut short_reads = 0;
    let mut silent_reads = 0;
    println!("play_begin");
    io::stdout().flush()?;
    let start = Instant::now();
    for period in 0..periods {
        thread::sleep((start + DEVICE_PERIOD * period).saturating_duration_since(Instant::now()));
        let read = reader.read(&mut buffer);
        short_reads += usize::from(read < buffer.len());
        silent_reads += usize::from(read > 0 && buffer[..read].iter().all(|&sample| sample == 0.0));
    }
    println!("play_end periods={periods} short_reads={short_reads} silent_reads={silent_reads}");
    Ok(())
}

fn main() -> BenchResult<()> {
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .ok_or("用法：decode_baseline <文件> [输出采样率]")?;
    let path = Path::new(&path);
    let rate = args
        .next()
        .map(|rate| rate.to_string_lossy().parse::<u32>())
        .transpose()?;
    let format = OutputFormat::new(rate.unwrap_or(48_000), 2);

    let first = measure_latency(path, format, Duration::ZERO)?;
    report_latency("first", &[first]);

    // 模拟对当前曲的跳转。WavPack 只在还有音源引用时保留索引和压缩数据缓存。
    let active = TrackDecoder::open(path)?;
    let duration = active.total_duration().ok_or("素材缺少时长")?;
    if duration < Duration::from_secs(DECODE_SECONDS as u64) {
        return Err("请选择至少 30 秒长的素材".into());
    }
    println!(
        "source={} input_hz={} channels={} bytes={} duration_seconds={:.3} output_hz={}",
        active.kind(),
        active.sample_rate(),
        active.channels(),
        path.metadata()?.len(),
        duration.as_secs_f64(),
        format.sample_rate
    );
    let mut starts = Vec::with_capacity(TRIALS);
    let mut seeks = Vec::with_capacity(TRIALS);
    let seek_position = duration / 2;
    for _ in 0..TRIALS {
        starts.push(measure_latency(path, format, Duration::ZERO)?);
        seeks.push(measure_latency(path, format, seek_position)?);
    }
    report_latency("start", &starts);
    report_latency("seek_midpoint", &seeks);

    let mut speeds = Vec::with_capacity(DECODE_TRIALS);
    let mut padded_reads = 0;
    for _ in 0..DECODE_TRIALS {
        let (speed, padded) = measure_decode(path)?;
        speeds.push(speed);
        padded_reads += padded;
    }
    speeds.sort_unstable_by(f64::total_cmp);
    println!(
        "decode trials={DECODE_TRIALS} realtime_factor_p50={:.1} padded_reads={padded_reads}",
        speeds[speeds.len() / 2]
    );
    measure_play(path, format)?;
    drop(active);
    Ok(())
}
