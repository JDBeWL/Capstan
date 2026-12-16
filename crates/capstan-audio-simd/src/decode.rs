//! 解码侧的块运算。向量指令只处理完整块，尾部与标量读取共用计算规则。

const THRESHOLD: f32 = 0.95;
const I32_GAIN: f32 = 1.0 / 2_147_483_648.0;

/// 将有符号整数转成交错 PCM。gain 为满刻度的倒数（2 的负整数次幂）。
pub fn normalize_i32(src: &[i32], dst: &mut [f32], gain: f32) {
    assert_eq!(src.len(), dst.len());
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if src.len() >= 16 && is_x86_feature_detected!("avx2") {
        // SAFETY: CPU 支持 AVX2，长度已核对。
        return unsafe { x86::normalize(src, dst, gain) };
    }
    // SSE2 / NEON 下固定步幅的连续转换可直接自动向量化。
    normalize_scalar(src, dst, gain);
}

#[inline]
fn normalize_scalar(src: &[i32], dst: &mut [f32], gain: f32) {
    for (d, &s) in dst.iter_mut().zip(src) {
        *d = s as f32 * gain;
    }
}

/// 把左右声道平面交错写到目标区域，同时完成整数归一化。
/// 单一循环便于编译器将双路加载、转换和交错合并，避免临时 PCM。
#[inline]
fn stereo<T: Copy>(left: &[T], right: &[T], dst: &mut [f32], convert: impl Fn(T) -> f32) {
    assert_eq!(left.len(), right.len());
    assert_eq!(dst.len(), left.len() * 2);
    for ((pair, &l), &r) in dst.as_chunks_mut::<2>().0.iter_mut().zip(left).zip(right) {
        *pair = [convert(l), convert(r)];
    }
}

pub fn stereo_i16(left: &[i16], right: &[i16], dst: &mut [f32]) {
    stereo(left, right, dst, |x| f32::from(x) * (1.0 / 32768.0));
}

pub fn stereo_f32(left: &[f32], right: &[f32], dst: &mut [f32]) {
    stereo(left, right, dst, |x| x);
}

pub fn stereo_i32(left: &[i32], right: &[i32], dst: &mut [f32]) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if left.len() >= 16 && is_x86_feature_detected!("avx2") {
        // SAFETY: CPU 支持 AVX2，内核只访问完整的输入输出块。
        return unsafe { x86::stereo_i32(left, right, dst) };
    }
    stereo(left, right, dst, |x| x as f32 * I32_GAIN);
}

/// 软削波的标量基准。未越过阈值的采样保持原位模式。
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    let magnitude = x.abs();
    if magnitude <= THRESHOLD {
        return x;
    }
    let over = (magnitude - THRESHOLD) / (1.0 - THRESHOLD);
    (THRESHOLD + (1.0 - THRESHOLD) * (over * 0.5).tanh()).copysign(x)
}

#[inline]
fn clip_scalar(samples: &mut [f32]) {
    for x in samples {
        *x = soft_clip(*x);
    }
}

/// 向量比较整块采样，只有越过阈值的块需要执行标量 tanh。
pub fn soft_clip_in_place(samples: &mut [f32]) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if samples.len() >= 8 {
        if is_x86_feature_detected!("avx2") {
            // SAFETY: 已确认 CPU 支持相应指令。
            return unsafe { x86::clip_avx2(samples) };
        }
        if is_x86_feature_detected!("sse2") {
            // SAFETY: 已确认 CPU 支持相应指令。
            return unsafe { x86::clip_sse2(samples) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        // SAFETY: 已确认 CPU 支持 NEON。
        return unsafe { clip_neon(samples) };
    }
    clip_scalar(samples);
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn clip_neon(samples: &mut [f32]) {
    use std::arch::aarch64::*;
    let (blocks, tail) = samples.as_chunks_mut::<4>();
    for block in blocks {
        // SAFETY: 每个 block 都有四个连续的 f32，vld1q 不要求额外对齐。
        let x = unsafe { vld1q_f32(block.as_ptr()) };
        let ok = vcleq_f32(vabsq_f32(x), vdupq_n_f32(THRESHOLD));
        if vminvq_u32(ok) == 0 {
            clip_scalar(block);
        }
    }
    clip_scalar(tail);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86 {
    use super::{THRESHOLD, clip_scalar, normalize_scalar, stereo};
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn normalize(src: &[i32], dst: &mut [f32], gain: f32) {
        let (input, rest) = src.as_chunks::<8>();
        let (out, tail) = dst.as_chunks_mut::<8>();
        let scale = _mm256_set1_ps(gain);
        for (a, b) in input.iter().zip(out) {
            // SAFETY: 两个数组各有八个元素，loadu/storeu 接受未对齐地址。
            unsafe {
                let ints = _mm256_loadu_si256(a.as_ptr().cast());
                _mm256_storeu_ps(
                    b.as_mut_ptr(),
                    _mm256_mul_ps(_mm256_cvtepi32_ps(ints), scale),
                );
            }
        }
        normalize_scalar(rest, tail, gain);
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn stereo_i32(left: &[i32], right: &[i32], dst: &mut [f32]) {
        assert_eq!(left.len(), right.len());
        assert_eq!(dst.len(), left.len() * 2);
        let (l, lr) = left.as_chunks::<8>();
        let (r, rr) = right.as_chunks::<8>();
        let (out, tail) = dst.as_chunks_mut::<16>();
        let gain = _mm256_set1_ps(super::I32_GAIN);
        for ((a, b), pair) in l.iter().zip(r).zip(out) {
            // SAFETY: 两路各读 8 个 i32，输出块有 16 个 f32。
            unsafe {
                let x = _mm256_cvtepi32_ps(_mm256_loadu_si256(a.as_ptr().cast()));
                let y = _mm256_cvtepi32_ps(_mm256_loadu_si256(b.as_ptr().cast()));
                let lo = _mm256_mul_ps(_mm256_unpacklo_ps(x, y), gain);
                let hi = _mm256_mul_ps(_mm256_unpackhi_ps(x, y), gain);
                _mm256_storeu_ps(pair.as_mut_ptr(), _mm256_permute2f128_ps::<0x20>(lo, hi));
                _mm256_storeu_ps(
                    pair.as_mut_ptr().add(8),
                    _mm256_permute2f128_ps::<0x31>(lo, hi),
                );
            }
        }
        stereo(lr, rr, tail, |x| x as f32 * super::I32_GAIN);
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn clip_avx2(samples: &mut [f32]) {
        let (blocks, tail) = samples.as_chunks_mut::<8>();
        let threshold = _mm256_set1_ps(THRESHOLD);
        for block in blocks {
            // SAFETY: 每次恰好读取八个 f32。无序比较也让 NaN 走标量路径。
            let x = unsafe { _mm256_loadu_ps(block.as_ptr()) };
            let abs = _mm256_andnot_ps(_mm256_set1_ps(-0.0), x);
            let mask = _mm256_cmp_ps::<{ _CMP_LE_OQ }>(abs, threshold);
            if _mm256_movemask_ps(mask) != 0xff {
                clip_scalar(block);
            }
        }
        clip_scalar(tail);
    }

    #[target_feature(enable = "sse2")]
    pub(super) unsafe fn clip_sse2(samples: &mut [f32]) {
        let (blocks, tail) = samples.as_chunks_mut::<4>();
        let threshold = _mm_set1_ps(THRESHOLD);
        for block in blocks {
            // SAFETY: 每次恰好读取四个 f32。
            let x = unsafe { _mm_loadu_ps(block.as_ptr()) };
            let abs = _mm_andnot_ps(_mm_set1_ps(-0.0), x);
            if _mm_movemask_ps(_mm_cmple_ps(abs, threshold)) != 0xf {
                clip_scalar(block);
            }
        }
        clip_scalar(tail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_conversion_and_stereo_match_reference_on_unaligned_tails() {
        let mut data: Vec<i32> = (0_i32..140).map(|i| i.wrapping_mul(136_453_773)).collect();
        data[1..8].copy_from_slice(&[i32::MIN, i32::MAX, -1, 0, 1, (1 << 24) + 1, -(1 << 24) - 1]);
        for n in 0..=65 {
            let left = &data[1..=n];
            let right = &data[69..69 + n];
            let mut buffer = vec![123.0; n * 2 + 2];
            for gain in [1.0 / 128.0, 1.0 / 32_768.0, 1.0 / 8_388_608.0, I32_GAIN] {
                normalize_i32(left, &mut buffer[1..=n], gain);
                for (&input, &value) in left.iter().zip(&buffer[1..]) {
                    assert_eq!(value.to_bits(), (input as f32 / gain.recip()).to_bits());
                }
            }
            stereo_i32(left, right, &mut buffer[1..=2 * n]);
            assert_eq!(buffer[0], 123.0);
            assert_eq!(buffer[2 * n + 1], 123.0);
            for i in 0..n {
                for (ch, value) in [left[i], right[i]].into_iter().enumerate() {
                    let expected = (f64::from(value) / 2_147_483_648.0) as f32;
                    assert_eq!(buffer[1 + 2 * i + ch].to_bits(), expected.to_bits());
                }
            }
        }
    }

    #[test]
    fn stereo_preserves_float_bits_and_signed_extrema() {
        let mut output = [0.0; 4];
        stereo_i16(&[i16::MIN, -1], &[0, i16::MAX], &mut output);
        assert_eq!(output, [-1.0, 0.0, -1.0 / 32768.0, 32767.0 / 32768.0]);
        let nan = f32::from_bits(0xffc0_1234);
        stereo_f32(&[nan, -0.0], &[f32::INFINITY, 1.5], &mut output);
        assert_eq!(
            output.map(f32::to_bits),
            [nan, f32::INFINITY, -0.0, 1.5].map(f32::to_bits)
        );
    }

    #[test]
    fn clip_matches_scalar_on_every_lane_including_sse2() {
        let probes = [
            -0.0,
            0.0,
            0.95,
            -0.95,
            0.950_01,
            -1.3,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        for n in 0..=35 {
            for lane in 0..n {
                for value in probes {
                    let mut input = vec![0.3; n + 2];
                    input[1 + lane] = value;
                    let expected = input
                        .iter()
                        .map(|&x| soft_clip(x).to_bits())
                        .collect::<Vec<_>>();
                    let mut output = input.clone();
                    soft_clip_in_place(&mut output[1..=n]);
                    assert!(
                        output
                            .iter()
                            .map(|x| x.to_bits())
                            .eq(expected.iter().copied())
                    );
                    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                    if is_x86_feature_detected!("sse2") {
                        // SAFETY: 单独覆盖 AVX2 主机上的 SSE2 后备路径。
                        unsafe {
                            x86::clip_sse2(&mut input[1..=n]);
                        }
                        assert!(
                            input
                                .iter()
                                .map(|x| x.to_bits())
                                .eq(expected.iter().copied())
                        );
                    }
                }
            }
        }
    }
}
