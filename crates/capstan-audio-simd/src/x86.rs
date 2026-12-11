//! The x86 conversions use the default MXCSR rounding mode (nearest, ties to even).

#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

use super::{PcmFormat, blocks, write_simd};

pub(super) fn write(samples: &[f32], format: PcmFormat, out: &mut Vec<u8>) -> bool {
    let len = samples.len();
    if len >= 8 && is_x86_feature_detected!("avx2") {
        let (width, padding, kernel): (_, _, super::Kernel) = match format {
            PcmFormat::I32 => (8, 0, i32),
            PcmFormat::I24 => (8, 8, i24),
            PcmFormat::I16 if len >= 16 => (16, 0, i16),
            _ => return write_sse2(samples, format, out),
        };
        // SAFETY: AVX2 is available and the width and padding match each kernel.
        unsafe { write_simd(samples, format, out, width, padding, kernel) };
        return true;
    }
    write_sse2(samples, format, out)
}

fn write_sse2(samples: &[f32], format: PcmFormat, out: &mut Vec<u8>) -> bool {
    let (width, kernel): (_, super::Kernel) = match format {
        PcmFormat::I32 => (4, i32_sse2),
        PcmFormat::I16 => (8, i16_sse2),
        _ => return false,
    };
    if samples.len() < width || !is_x86_feature_detected!("sse2") {
        return false;
    }
    // SAFETY: SSE2 is available and each kernel writes exactly its block width.
    unsafe { write_simd(samples, format, out, width, 0, kernel) };
    true
}

#[target_feature(enable = "avx2")]
unsafe fn scaled_avx2(src: *const f32, scale: __m256) -> __m256 {
    let raw = unsafe { _mm256_loadu_ps(src) };
    let clean = _mm256_andnot_ps(_mm256_cmp_ps::<{ _CMP_UNORD_Q }>(raw, raw), raw);
    let clamped = _mm256_min_ps(
        _mm256_max_ps(clean, _mm256_set1_ps(-1.0)),
        _mm256_set1_ps(1.0),
    );
    _mm256_mul_ps(clamped, scale)
}

#[target_feature(enable = "avx2")]
unsafe fn i32(samples: &[f32], dst: *mut u8) {
    let scale = _mm256_set1_ps(PcmFormat::I32.full_scale());
    for index in blocks(samples.len(), 8) {
        unsafe {
            let scaled = scaled_avx2(samples.as_ptr().add(index), scale);
            let converted = _mm256_cvtps_epi32(scaled);
            // +1.0 converts to the overflow sentinel INT_MIN. Flip all bits to get INT_MAX.
            let overflow = _mm256_cmp_ps::<{ _CMP_GE_OQ }>(scaled, scale);
            let fixed = _mm256_xor_si256(converted, _mm256_castps_si256(overflow));
            _mm256_storeu_si256(dst.add(index * 4).cast(), fixed);
        }
    }
}

#[target_feature(enable = "avx2")]
unsafe fn i24(samples: &[f32], dst: *mut u8) {
    let scale = _mm256_set1_ps(PcmFormat::I24.full_scale());
    let ceiling = _mm256_set1_epi32(8_388_607);
    // Drop each i32's high byte, leaving 12 bytes in each 128-bit lane.
    let shuffle = _mm256_broadcastsi128_si256(_mm_setr_epi8(
        0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1,
    ));
    let order = _mm256_setr_epi32(0, 1, 2, 4, 5, 6, 3, 7);
    for index in blocks(samples.len(), 8) {
        unsafe {
            let scaled = scaled_avx2(samples.as_ptr().add(index), scale);
            let converted = _mm256_min_epi32(_mm256_cvtps_epi32(scaled), ceiling);
            let packed = _mm256_shuffle_epi8(converted, shuffle);
            let ordered = _mm256_permutevar8x32_epi32(packed, order);
            // The next block overwrites the extra bytes, or they stay in spare capacity.
            _mm256_storeu_si256(dst.add(index * 3).cast(), ordered);
        }
    }
}

#[target_feature(enable = "avx2")]
unsafe fn i16(samples: &[f32], dst: *mut u8) {
    let scale = _mm256_set1_ps(PcmFormat::I16.full_scale());
    for index in blocks(samples.len(), 16) {
        unsafe {
            let src = samples.as_ptr().add(index);
            let a = _mm256_cvtps_epi32(scaled_avx2(src, scale));
            let b = _mm256_cvtps_epi32(scaled_avx2(src.add(8), scale));
            let packed = _mm256_packs_epi32(a, b);
            let ordered = _mm256_permute4x64_epi64::<0b11_01_10_00>(packed);
            _mm256_storeu_si256(dst.add(index * 2).cast(), ordered);
        }
    }
}

#[target_feature(enable = "sse2")]
unsafe fn scaled_sse2(src: *const f32, scale: __m128) -> __m128 {
    let raw = unsafe { _mm_loadu_ps(src) };
    let clean = _mm_andnot_ps(_mm_cmpunord_ps(raw, raw), raw);
    let clamped = _mm_min_ps(_mm_max_ps(clean, _mm_set1_ps(-1.0)), _mm_set1_ps(1.0));
    _mm_mul_ps(clamped, scale)
}

#[target_feature(enable = "sse2")]
unsafe fn i32_sse2(samples: &[f32], dst: *mut u8) {
    let scale = _mm_set1_ps(PcmFormat::I32.full_scale());
    for index in blocks(samples.len(), 4) {
        unsafe {
            let scaled = scaled_sse2(samples.as_ptr().add(index), scale);
            let converted = _mm_cvtps_epi32(scaled);
            let overflow = _mm_castps_si128(_mm_cmpge_ps(scaled, scale));
            let fixed = _mm_xor_si128(converted, overflow);
            _mm_storeu_si128(dst.add(index * 4).cast(), fixed);
        }
    }
}

#[target_feature(enable = "sse2")]
unsafe fn i16_sse2(samples: &[f32], dst: *mut u8) {
    let scale = _mm_set1_ps(PcmFormat::I16.full_scale());
    for index in blocks(samples.len(), 8) {
        unsafe {
            let src = samples.as_ptr().add(index);
            let a = _mm_cvtps_epi32(scaled_sse2(src, scale));
            let b = _mm_cvtps_epi32(scaled_sse2(src.add(4), scale));
            _mm_storeu_si128(dst.add(index * 2).cast(), _mm_packs_epi32(a, b));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse2_matches_scalar_even_when_avx2_is_available() {
        if !is_x86_feature_detected!("sse2") {
            return;
        }
        super::super::tests::check_integer_kernels(write_sse2, &[PcmFormat::I16, PcmFormat::I32]);
    }
}
