use std::hint::black_box;

use capstan_audio_simd::{PcmFormat, write};
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};

fn pcm(c: &mut Criterion) {
    let mut group = c.benchmark_group("pcm");
    for len in [960, 4097] {
        let samples: Vec<_> = (0..len).map(|i| (i as f32 * 0.03125).sin()).collect();
        group.throughput(Throughput::Elements(len as u64));
        for format in [
            PcmFormat::F32,
            PcmFormat::I32,
            PcmFormat::I24,
            PcmFormat::I16,
        ] {
            let mut out = Vec::new();
            write(&samples, format, &mut out);
            group.bench_function(BenchmarkId::new(format!("{format:?}"), len), |b| {
                b.iter(|| {
                    write(black_box(&samples), format, &mut out);
                    black_box(out.as_slice());
                });
            });
        }
    }
    group.finish();
}

criterion_group!(benches, pcm);
criterion_main!(benches);
