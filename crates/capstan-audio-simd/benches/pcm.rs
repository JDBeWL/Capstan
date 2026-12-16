use std::hint::black_box;

use capstan_audio_simd::decode::{normalize_i32, soft_clip_in_place, stereo_i32};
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

fn decode(c: &mut Criterion) {
    let mut group = c.benchmark_group("decode");
    for len in [257, 4096] {
        let left: Vec<i32> = (0_i32..)
            .take(len)
            .map(|i| i.wrapping_mul(13_317_923))
            .collect();
        let right: Vec<_> = left.iter().rev().copied().collect();
        let mut out = vec![0.0; len * 2];
        group.throughput(Throughput::Elements(len as u64));
        group.bench_function(BenchmarkId::new("normalize_i32", len), |b| {
            b.iter(|| {
                normalize_i32(
                    black_box(&left),
                    black_box(&mut out[..len]),
                    1.0 / 2_147_483_648.0,
                );
            });
        });
        group.bench_function(BenchmarkId::new("stereo_i32", len), |b| {
            b.iter(|| {
                stereo_i32(black_box(&left), black_box(&right), black_box(&mut out));
            });
        });
        let mut clean: Vec<_> = left.iter().map(|&v| v as f32 / 4_294_967_296.0).collect();
        group.bench_function(BenchmarkId::new("soft_clip_clean", len), |b| {
            b.iter(|| {
                soft_clip_in_place(black_box(&mut clean));
            });
        });
    }
    group.finish();
}

criterion_group!(benches, pcm, decode);
criterion_main!(benches);
