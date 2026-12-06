//! Win32 任务栏 FFI 的回归测试。重点是两处历史上会触发堆越界读写的长度计算。

use windows::Win32::Graphics::Gdi::DeleteObject;

use super::{create_dib, dib_len, mono_bitmap_stride};

#[test]
fn mono_stride_matches_gdi_word_alignment() {
    // 覆盖 100% ~ 300% 缩放下实际会出现的图标像素尺寸。
    for px in [1u32, 8, 16, 20, 24, 32, 36, 40, 48] {
        let stride = mono_bitmap_stride(px);
        assert_eq!(
            stride,
            (px as usize).div_ceil(16) * 2,
            "{px}px 的单色位图行步长必须按 16 位 WORD 对齐"
        );
        assert_eq!(stride % 2, 0);
        // 旧实现按 8 位对齐分配，在 20px / 24px 上会少分配 1/4 ~ 1/3。
        assert!(stride >= (px as usize).div_ceil(8));
    }
    assert_eq!(mono_bitmap_stride(20), 4);
    assert_eq!(mono_bitmap_stride(24), 4);
    assert_eq!(mono_bitmap_stride(48), 6);
}

#[test]
fn dib_length_uses_checked_arithmetic() {
    assert_eq!(dib_len(20, 20), Some(1_600));
    assert_eq!(dib_len(0, 0), Some(0));
    assert_eq!(dib_len(u32::MAX, u32::MAX), None);
}

#[test]
fn create_dib_rejects_short_slices_and_accepts_padded_ones() {
    // 4x4 需要 64 字节，少一个字节都必须拒绝，绝不能继续拷贝。
    assert!(create_dib(4, 4, &[0u8; 63]).is_none());

    let exact = create_dib(4, 4, &[7u8; 64]).expect("精确长度应成功");
    // SAFETY: `exact` 是本测试刚创建的 DIB 句柄，尚未释放。
    unsafe {
        let _ = DeleteObject(exact.into());
    }

    // 超长切片只会拷贝 DIB 需要的 64 字节，不再按 `pixels.len()` 写穿缓冲区。
    let padded = create_dib(4, 4, &[7u8; 4096]).expect("带 padding 的切片应成功");
    // SAFETY: 同上。
    unsafe {
        let _ = DeleteObject(padded.into());
    }
}
