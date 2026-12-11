use std::arch::aarch64::*;

use super::{Kernel, PcmFormat, blocks, write_simd};

pub(super) fn write(samples: &[f32], format: PcmFormat, out: &mut Vec<u8>) -> bool {
    let (width, padding, kernel): (_, _, Kernel) = match format {
        PcmFormat::I32 => (4, 0, i32),
        PcmFormat::I24 => (4, 4, i24),
        PcmFormat::I16 => (8, 0, i16),
        PcmFormat::F32 => return false,
    };
    if samples.len() < width || !std::arch::is_aarch64_feature_detected!("neon") {
        return false;
    }
    // SAFETY: NEON is available and the width and padding match each kernel.
    unsafe { write_simd(samples, format, out, width, padding, kernel) };
    true
}

#[target_feature(enable = "neon")]
unsafe fn quantize(src: *const f32, scale: f32) -> int32x4_t {
    let raw = unsafe { vld1q_f32(src) };
    // FCVTNS rounds ties to even, saturates, and maps NaN to zero.
    vcvtnq_s32_f32(vmulq_n_f32(raw, scale))
}

#[target_feature(enable = "neon")]
unsafe fn i32(samples: &[f32], dst: *mut u8) {
    let scale = PcmFormat::I32.full_scale();
    for index in blocks(samples.len(), 4) {
        unsafe {
            let values = quantize(samples.as_ptr().add(index), scale);
            vst1q_u8(dst.add(index * 4), vreinterpretq_u8_s32(values));
        }
    }
}

#[target_feature(enable = "neon")]
unsafe fn i24(samples: &[f32], dst: *mut u8) {
    let scale = PcmFormat::I24.full_scale();
    let floor = vdupq_n_s32(-8_388_608);
    let ceiling = vdupq_n_s32(8_388_607);
    let order = [0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 255, 255, 255, 255];
    let indices = unsafe { vld1q_u8(order.as_ptr()) };
    for index in blocks(samples.len(), 4) {
        unsafe {
            let values = quantize(samples.as_ptr().add(index), scale);
            let clamped = vminq_s32(vmaxq_s32(values, floor), ceiling);
            let packed = vqtbl1q_u8(vreinterpretq_u8_s32(clamped), indices);
            vst1q_u8(dst.add(index * 3), packed);
        }
    }
}

#[target_feature(enable = "neon")]
unsafe fn i16(samples: &[f32], dst: *mut u8) {
    let scale = PcmFormat::I16.full_scale();
    for index in blocks(samples.len(), 8) {
        unsafe {
            let src = samples.as_ptr().add(index);
            let a = quantize(src, scale);
            let b = quantize(src.add(4), scale);
            let packed = vqmovn_high_s32(vqmovn_s32(a), b);
            vst1q_u8(dst.add(index * 2), vreinterpretq_u8_s16(packed));
        }
    }
}
