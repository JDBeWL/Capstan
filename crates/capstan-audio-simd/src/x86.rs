//! `x86` / `x86_64` 的 PCM 内核，整个 crate 只有这里出现 `unsafe`。
//! 与标量基准的舍入差别是刻意的。`cvtps` 就近取偶，标量 `.round()` 就近取远，最多差一个最低位。
//! NaN 必须显式置零。标量的 `as` 给出 0，而 SIMD `min`/`max` 折向另一侧操作数变成满刻度值；饱和值两条路径一致。

#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

use std::sync::LazyLock;

/// 向量宽度（样本数）。AVX2 八路，SSE2 四路。
const AVX2_LANES: usize = 8;
const SSE2_LANES: usize = 4;

/// 能整块交给 SIMD 的前缀长度，剩下的尾巴由标量补齐。
pub(super) const fn head_len(len: usize, lanes: usize) -> usize {
    len / lanes * lanes
}

pub(super) const fn avx2_lanes() -> usize {
    AVX2_LANES
}

pub(super) const fn sse2_lanes() -> usize {
    SSE2_LANES
}

pub(super) fn avx2_available() -> bool {
    static AVAILABLE: LazyLock<bool> = LazyLock::new(|| is_x86_feature_detected!("avx2"));
    *AVAILABLE
}

pub(super) fn sse2_available() -> bool {
    static AVAILABLE: LazyLock<bool> = LazyLock::new(|| is_x86_feature_detected!("sse2"));
    *AVAILABLE
}

/// 将样本量化为 32 位整数并追加到 `out`。
///
/// # Safety
/// `samples.len()` 必须为 [`AVX2_LANES`] 的整数倍；调用方须确认 CPU 支持 AVX2。
#[target_feature(enable = "avx2")]
pub(super) unsafe fn i32(samples: &[f32], out: &mut Vec<u8>) {
    debug_assert_eq!(samples.len() % AVX2_LANES, 0);

    let base = out.len();
    out.resize(base + samples.len() * 4, 0);

    let negative = _mm256_set1_ps(-1.0);
    let positive = _mm256_set1_ps(1.0);
    let scale = _mm256_set1_ps(2_147_483_648.0);
    let ceiling = _mm256_set1_epi32(i32::MAX);

    // SAFETY: 调用方已确认 CPU 支持 AVX2；`base` 之后是刚 resize 出来的
    // `samples.len() * 4` 字节，按 8 个采样一轮正好写满，不会越界。
    unsafe {
        let dst = out.as_mut_ptr().add(base);

        let mut index = 0;
        while index < samples.len() {
            let raw = _mm256_loadu_ps(samples.as_ptr().add(index));
            // min/max 遇 NaN 会折成满刻度，先置零。
            let raw = _mm256_andnot_ps(_mm256_cmp_ps::<{ _CMP_UNORD_Q }>(raw, raw), raw);
            let clamped = _mm256_min_ps(_mm256_max_ps(raw, negative), positive);
            let scaled = _mm256_mul_ps(clamped, scale);
            // +1.0 正好算到 2^31，越界时 cvtps 给的是 INT_MIN，必须补成 INT_MAX。
            let overflow = _mm256_cmp_ps::<{ _CMP_GE_OQ }>(scaled, scale);
            let converted = _mm256_cvtps_epi32(scaled);
            let fixed = _mm256_blendv_epi8(converted, ceiling, _mm256_castps_si256(overflow));

            _mm256_storeu_si256(dst.add(index * 4).cast::<__m256i>(), fixed);
            index += AVX2_LANES;
        }
    }
}

/// 将样本量化为 16 位整数并追加到 `out`。
///
/// # Safety
/// `samples.len()` 必须为 [`AVX2_LANES`] 的整数倍；调用方须确认 CPU 支持 AVX2。
#[target_feature(enable = "avx2")]
pub(super) unsafe fn i16(samples: &[f32], out: &mut Vec<u8>) {
    debug_assert_eq!(samples.len() % AVX2_LANES, 0);

    let base = out.len();
    out.resize(base + samples.len() * 2, 0);

    let negative = _mm256_set1_ps(-1.0);
    let positive = _mm256_set1_ps(1.0);
    let scale = _mm256_set1_ps(32_768.0);

    // SAFETY: 同 `i32`，每轮写 8 个采样 = 16 字节。
    unsafe {
        let dst = out.as_mut_ptr().add(base);

        let mut index = 0;
        while index < samples.len() {
            let raw = _mm256_loadu_ps(samples.as_ptr().add(index));
            // min/max 遇 NaN 会折成满刻度，先置零。
            let raw = _mm256_andnot_ps(_mm256_cmp_ps::<{ _CMP_UNORD_Q }>(raw, raw), raw);
            let clamped = _mm256_min_ps(_mm256_max_ps(raw, negative), positive);
            let converted = _mm256_cvtps_epi32(_mm256_mul_ps(clamped, scale));

            // `packs` 自带饱和，+1.0 算出来的 32768 会落回 32767，与标量的饱和转换一致。
            // 结果按 128 位通道交错，把两个通道的低 64 位前后拼起来才是有序的 8 个 i16。
            let packed = _mm256_packs_epi32(converted, converted);
            let ordered = _mm256_permute4x64_epi64::<0b0000_1000>(packed);
            _mm_storeu_si128(
                dst.add(index * 2).cast::<__m128i>(),
                _mm256_castsi256_si128(ordered),
            );
            index += AVX2_LANES;
        }
    }
}

/// 将样本量化为 32 位整数并追加到 `out`，作为 AVX2 不可用时的退路。
///
/// # Safety
/// `samples.len()` 必须为 [`SSE2_LANES`] 的整数倍；调用方须确认 CPU 支持 SSE2。
#[target_feature(enable = "sse2")]
pub(super) unsafe fn i32_sse2(samples: &[f32], out: &mut Vec<u8>) {
    debug_assert_eq!(samples.len() % SSE2_LANES, 0);

    let base = out.len();
    out.resize(base + samples.len() * 4, 0);

    let negative = _mm_set1_ps(-1.0);
    let positive = _mm_set1_ps(1.0);
    let scale = _mm_set1_ps(2_147_483_648.0);
    let ceiling = _mm_set1_epi32(i32::MAX);

    // SAFETY: 调用方已确认 CPU 支持 SSE2；写入区间同 `i32`，每轮 4 个采样 = 16 字节。
    unsafe {
        let dst = out.as_mut_ptr().add(base);

        let mut index = 0;
        while index < samples.len() {
            let raw = _mm_loadu_ps(samples.as_ptr().add(index));
            // min/max 遇 NaN 会折成满刻度，先置零。
            let raw = _mm_andnot_ps(_mm_cmpunord_ps(raw, raw), raw);
            let clamped = _mm_min_ps(_mm_max_ps(raw, negative), positive);
            let scaled = _mm_mul_ps(clamped, scale);
            let converted = _mm_cvtps_epi32(scaled);
            // SSE2 没有 blendv，用掩码位运算做选择。
            let overflow = _mm_castps_si128(_mm_cmpge_ps(scaled, scale));
            let fixed = _mm_or_si128(
                _mm_and_si128(overflow, ceiling),
                _mm_andnot_si128(overflow, converted),
            );

            _mm_storeu_si128(dst.add(index * 4).cast::<__m128i>(), fixed);
            index += SSE2_LANES;
        }
    }
}

/// 将样本量化为 16 位整数并追加到 `out`，作为 AVX2 不可用时的退路。
///
/// # Safety
/// `samples.len()` 必须为 [`SSE2_LANES`] 的整数倍；调用方须确认 CPU 支持 SSE2。
#[target_feature(enable = "sse2")]
pub(super) unsafe fn i16_sse2(samples: &[f32], out: &mut Vec<u8>) {
    debug_assert_eq!(samples.len() % SSE2_LANES, 0);

    let base = out.len();
    out.resize(base + samples.len() * 2, 0);

    let negative = _mm_set1_ps(-1.0);
    let positive = _mm_set1_ps(1.0);
    let scale = _mm_set1_ps(32_768.0);

    // SAFETY: 调用方已确认 CPU 支持 SSE2；每轮写 4 个采样 = 8 字节。
    unsafe {
        let dst = out.as_mut_ptr().add(base);

        let mut index = 0;
        while index < samples.len() {
            let raw = _mm_loadu_ps(samples.as_ptr().add(index));
            // min/max 遇 NaN 会折成满刻度，先置零。
            let raw = _mm_andnot_ps(_mm_cmpunord_ps(raw, raw), raw);
            let clamped = _mm_min_ps(_mm_max_ps(raw, negative), positive);
            let converted = _mm_cvtps_epi32(_mm_mul_ps(clamped, scale));

            // packs 自带饱和。8 个 i16 里前 4 个就是结果，低 64 位直接存。
            let packed = _mm_packs_epi32(converted, converted);
            _mm_storel_epi64(dst.add(index * 2).cast::<__m128i>(), packed);
            index += SSE2_LANES;
        }
    }
}
