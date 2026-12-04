//! 纯 Rust ISO/IEC 18004 二维码编码与位图渲染器（Byte 模式，ECC-M，Version 1..=20）。
//!
//! 专为插件声明式扫码登录（`Block::QrCode`）设计，零额外依赖：
//! - 最高支持 666 字节 UTF-8 URL/载荷（足以覆盖主流平台扫码登录链接）；
//! - 自动挑选最小版本、执行 GF(256) Reed-Solomon 纠错、评估 8 种掩码并择优；
//! - 输出带 4 模块纯白静区的整数倍缩放 `RenderImage`，确保在浅色与深色主题下均可被手机秒扫。

use std::sync::Arc;

use crate::platform::*;

/// 单个版本的 ECC-M 块参数（ISO/IEC 18004 Table 9）。
#[derive(Clone, Copy)]
struct VersionSpec {
    version: u8,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
}

impl VersionSpec {
    const fn total_data_codewords(self) -> usize {
        self.g1_blocks * self.g1_data + self.g2_blocks * self.g2_data
    }

    const fn total_blocks(self) -> usize {
        self.g1_blocks + self.g2_blocks
    }

    const fn size(self) -> usize {
        17 + 4 * self.version as usize
    }

    /// Byte 模式下的最大可编码字节数（含 4 位模式头 + 8/16 位长度头）。
    const fn byte_capacity(self) -> usize {
        let header_bits = if self.version <= 9 { 12 } else { 20 };
        let total_bits = self.total_data_codewords() * 8;
        (total_bits.saturating_sub(header_bits)) / 8
    }
}

/// Version 1..=20，ECC Level M（15% 纠错能力）。
const SPECS_M: [VersionSpec; 20] = [
    VersionSpec {
        version: 1,
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data: 16,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 2,
        ec_per_block: 16,
        g1_blocks: 1,
        g1_data: 28,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 3,
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data: 44,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 4,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 32,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 5,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 43,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 6,
        ec_per_block: 16,
        g1_blocks: 4,
        g1_data: 27,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 7,
        ec_per_block: 18,
        g1_blocks: 4,
        g1_data: 31,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 8,
        ec_per_block: 22,
        g1_blocks: 2,
        g1_data: 38,
        g2_blocks: 2,
        g2_data: 39,
    },
    VersionSpec {
        version: 9,
        ec_per_block: 22,
        g1_blocks: 3,
        g1_data: 36,
        g2_blocks: 2,
        g2_data: 37,
    },
    VersionSpec {
        version: 10,
        ec_per_block: 26,
        g1_blocks: 4,
        g1_data: 43,
        g2_blocks: 1,
        g2_data: 44,
    },
    VersionSpec {
        version: 11,
        ec_per_block: 30,
        g1_blocks: 1,
        g1_data: 50,
        g2_blocks: 4,
        g2_data: 51,
    },
    VersionSpec {
        version: 12,
        ec_per_block: 22,
        g1_blocks: 6,
        g1_data: 36,
        g2_blocks: 2,
        g2_data: 37,
    },
    VersionSpec {
        version: 13,
        ec_per_block: 22,
        g1_blocks: 8,
        g1_data: 37,
        g2_blocks: 1,
        g2_data: 38,
    },
    VersionSpec {
        version: 14,
        ec_per_block: 24,
        g1_blocks: 4,
        g1_data: 40,
        g2_blocks: 5,
        g2_data: 41,
    },
    VersionSpec {
        version: 15,
        ec_per_block: 24,
        g1_blocks: 5,
        g1_data: 41,
        g2_blocks: 5,
        g2_data: 42,
    },
    VersionSpec {
        version: 16,
        ec_per_block: 28,
        g1_blocks: 7,
        g1_data: 45,
        g2_blocks: 3,
        g2_data: 46,
    },
    VersionSpec {
        version: 17,
        ec_per_block: 28,
        g1_blocks: 10,
        g1_data: 46,
        g2_blocks: 1,
        g2_data: 47,
    },
    VersionSpec {
        version: 18,
        ec_per_block: 26,
        g1_blocks: 9,
        g1_data: 43,
        g2_blocks: 4,
        g2_data: 44,
    },
    VersionSpec {
        version: 19,
        ec_per_block: 26,
        g1_blocks: 3,
        g1_data: 44,
        g2_blocks: 11,
        g2_data: 45,
    },
    VersionSpec {
        version: 20,
        ec_per_block: 26,
        g1_blocks: 3,
        g1_data: 41,
        g2_blocks: 13,
        g2_data: 42,
    },
];

/// 编码完成的二维二维码矩阵（`true` 表示深色模块）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    pub version: u8,
    pub size: usize,
    modules: Vec<bool>,
}

impl QrMatrix {
    #[must_use]
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }
}

/// 将任意 UTF-8 字节编码为 ECC-M 二维码矩阵；超出 Version 20 容量（666 字节）或为空时返回 `None`。
#[must_use]
pub fn encode(data: &[u8]) -> Option<QrMatrix> {
    if data.is_empty() {
        return None;
    }
    let spec = SPECS_M
        .iter()
        .copied()
        .find(|spec| data.len() <= spec.byte_capacity())?;
    let data_codewords = encode_byte_data(data, spec);
    let final_codewords = interleave_with_ec(&data_codewords, spec);

    let size = spec.size();
    let mut base = vec![false; size * size];
    let mut is_function = vec![false; size * size];

    draw_function_patterns(spec.version, size, &mut base, &mut is_function);
    draw_codewords(&final_codewords, size, &mut base, &is_function);

    let mut best_mask = 0u8;
    let mut best_penalty = u32::MAX;
    let mut best_modules = Vec::new();
    for mask in 0u8..8 {
        let mut candidate = base.clone();
        apply_mask(mask, size, &mut candidate, &is_function);
        draw_format_bits(mask, size, &mut candidate);
        let penalty = penalty_score(size, &candidate);
        if penalty < best_penalty {
            best_penalty = penalty;
            best_mask = mask;
            best_modules = candidate;
        }
    }
    let _ = best_mask;
    Some(QrMatrix {
        version: spec.version,
        size,
        modules: best_modules,
    })
}

/// 将文本渲染为带 4 模块纯白静区的清晰 `RenderImage`，适合 GPUI `img(...)` 直接展示。
#[must_use]
pub fn render_qr_image(text: &str, target_px: u32) -> Option<(Arc<RenderImage>, u32)> {
    let matrix = encode(text.as_bytes())?;
    let quiet = 4usize;
    let total_modules = matrix.size + quiet * 2;
    let scale = (target_px as usize / total_modules).max(2);
    let img_px = (total_modules * scale) as u32;
    let mut rgba = image::RgbaImage::from_pixel(img_px, img_px, image::Rgba([255, 255, 255, 255]));
    let black = image::Rgba([16, 16, 20, 255]);
    for y in 0..matrix.size {
        for x in 0..matrix.size {
            if matrix.get(x, y) {
                let px0 = ((x + quiet) * scale) as u32;
                let py0 = ((y + quiet) * scale) as u32;
                for dy in 0..scale as u32 {
                    for dx in 0..scale as u32 {
                        rgba.put_pixel(px0 + dx, py0 + dy, black);
                    }
                }
            }
        }
    }
    let frame = image::Frame::new(rgba);
    Some((Arc::new(RenderImage::new([frame])), img_px))
}

fn push_bits(bits: &mut Vec<bool>, value: u32, count: usize) {
    for shift in (0..count).rev() {
        bits.push(((value >> shift) & 1) != 0);
    }
}

fn encode_byte_data(data: &[u8], spec: VersionSpec) -> Vec<u8> {
    let cap_bits = spec.total_data_codewords() * 8;
    let mut bits = Vec::with_capacity(cap_bits);
    // Byte 模式标识 0100
    push_bits(&mut bits, 0b0100, 4);
    let count_bits = if spec.version <= 9 { 8 } else { 16 };
    push_bits(&mut bits, data.len() as u32, count_bits);
    for &byte in data {
        push_bits(&mut bits, u32::from(byte), 8);
    }
    // 终止符最多 4 位 0
    let term = (cap_bits - bits.len()).min(4);
    bits.extend(std::iter::repeat_n(false, term));
    // 补齐到字节边界
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }
    let mut bytes = Vec::with_capacity(spec.total_data_codewords());
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        bytes.push(byte);
    }
    let mut pad = 0xECu8;
    while bytes.len() < spec.total_data_codewords() {
        bytes.push(pad);
        pad = if pad == 0xEC { 0x11 } else { 0xEC };
    }
    bytes
}

fn gf_mul(mut x: u8, mut y: u8) -> u8 {
    let mut z = 0u8;
    for _ in 0..8 {
        if (y & 1) != 0 {
            z ^= x;
        }
        let carry = (x & 0x80) != 0;
        x <<= 1;
        if carry {
            x ^= 0x1D;
        }
        y >>= 1;
    }
    z
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for idx in 0..degree {
            poly[idx] = gf_mul(poly[idx], root);
            if idx + 1 < degree {
                poly[idx] ^= poly[idx + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    poly
}

fn rs_remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let mut result = vec![0u8; divisor.len()];
    for &byte in data {
        let factor = byte ^ result[0];
        result.rotate_left(1);
        if let Some(last) = result.last_mut() {
            *last = 0;
        }
        for (slot, &coeff) in result.iter_mut().zip(divisor.iter()) {
            *slot ^= gf_mul(coeff, factor);
        }
    }
    result
}

fn interleave_with_ec(data: &[u8], spec: VersionSpec) -> Vec<u8> {
    let divisor = rs_generator(spec.ec_per_block);
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.total_blocks());
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.total_blocks());
    let mut offset = 0usize;
    for _ in 0..spec.g1_blocks {
        let slice = &data[offset..offset + spec.g1_data];
        offset += spec.g1_data;
        ec_blocks.push(rs_remainder(slice, &divisor));
        data_blocks.push(slice);
    }
    for _ in 0..spec.g2_blocks {
        let slice = &data[offset..offset + spec.g2_data];
        offset += spec.g2_data;
        ec_blocks.push(rs_remainder(slice, &divisor));
        data_blocks.push(slice);
    }
    let max_data = spec.g1_data.max(spec.g2_data);
    let mut out =
        Vec::with_capacity(spec.total_data_codewords() + spec.total_blocks() * spec.ec_per_block);
    for col in 0..max_data {
        for block in &data_blocks {
            if let Some(&byte) = block.get(col) {
                out.push(byte);
            }
        }
    }
    for col in 0..spec.ec_per_block {
        for ec in &ec_blocks {
            out.push(ec[col]);
        }
    }
    out
}

fn set_fn(
    size: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
    x: usize,
    y: usize,
    dark: bool,
) {
    let idx = y * size + x;
    modules[idx] = dark;
    is_function[idx] = true;
}

fn draw_finder(size: usize, modules: &mut [bool], is_function: &mut [bool], cx: isize, cy: isize) {
    for dy in -4..=4 {
        for dx in -4..=4 {
            let x = cx + dx;
            let y = cy + dy;
            if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
                let dist = dx.abs().max(dy.abs());
                let dark = dist != 2 && dist != 4;
                set_fn(size, modules, is_function, x as usize, y as usize, dark);
            }
        }
    }
}

fn draw_alignment(
    size: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
    cx: usize,
    cy: usize,
) {
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let dist = dx.abs().max(dy.abs());
            let dark = dist != 1;
            set_fn(
                size,
                modules,
                is_function,
                (cx.cast_signed() + dx).cast_unsigned(),
                (cy.cast_signed() + dy).cast_unsigned(),
                dark,
            );
        }
    }
}

fn alignment_positions(version: u8, size: usize) -> Vec<usize> {
    if version == 1 {
        return Vec::new();
    }
    let num = (version as usize) / 7 + 2;
    let step = if version == 32 {
        26
    } else {
        ((version as usize * 4 + num * 2 + 1) / (num * 2 - 2)) * 2
    };
    let mut coords = Vec::with_capacity(num);
    coords.push(6);
    let mut pos = size - 7;
    let mut tail = Vec::with_capacity(num - 1);
    for _ in 1..num {
        tail.push(pos);
        pos = pos.saturating_sub(step);
    }
    tail.reverse();
    coords.extend(tail);
    coords
}

fn draw_function_patterns(
    version: u8,
    size: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
) {
    // 定时线
    for i in 0..size {
        set_fn(size, modules, is_function, 6, i, i % 2 == 0);
        set_fn(size, modules, is_function, i, 6, i % 2 == 0);
    }
    // 三个定位框（含 1 模块白色分隔）
    draw_finder(size, modules, is_function, 3, 3);
    draw_finder(size, modules, is_function, (size - 4).cast_signed(), 3);
    draw_finder(size, modules, is_function, 3, (size - 4).cast_signed());

    // 对齐图形
    let coords = alignment_positions(version, size);
    let last = coords.len().saturating_sub(1);
    for (iy, &cy) in coords.iter().enumerate() {
        for (ix, &cx) in coords.iter().enumerate() {
            let in_finder = (ix == 0 && (iy == 0 || iy == last)) || (ix == last && iy == 0);
            if !in_finder {
                draw_alignment(size, modules, is_function, cx, cy);
            }
        }
    }

    // 格式信息占位 + 固定深色模块
    draw_format_bits_placeholder(size, modules, is_function);
    set_fn(size, modules, is_function, 8, size - 8, true);

    // Version >= 7 的 18 位版本信息
    if version >= 7 {
        draw_version_bits(version, size, modules, is_function);
    }
}

fn draw_format_bits_placeholder(size: usize, modules: &mut [bool], is_function: &mut [bool]) {
    for i in 0..=5 {
        set_fn(size, modules, is_function, 8, i, false);
    }
    set_fn(size, modules, is_function, 8, 7, false);
    set_fn(size, modules, is_function, 8, 8, false);
    set_fn(size, modules, is_function, 7, 8, false);
    for i in 0..6 {
        set_fn(size, modules, is_function, 5 - i, 8, false);
    }
    for i in 0..8 {
        set_fn(size, modules, is_function, size - 1 - i, 8, false);
    }
    for i in 0..7 {
        set_fn(size, modules, is_function, 8, size - 7 + i, false);
    }
}

fn draw_format_bits(mask: u8, size: usize, modules: &mut [bool]) {
    // ECC Level M 格式位前缀为 0b00
    let data = u32::from(mask & 0b111);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;

    let bit = |index: usize| ((bits >> index) & 1) != 0;
    for i in 0..=5 {
        modules[i * size + 8] = bit(i);
    }
    modules[7 * size + 8] = bit(6);
    modules[8 * size + 8] = bit(7);
    modules[8 * size + 7] = bit(8);
    for i in 9..15 {
        modules[8 * size + (14 - i)] = bit(i);
    }
    for i in 0..8 {
        modules[8 * size + (size - 1 - i)] = bit(i);
    }
    for i in 8..15 {
        modules[(size - 15 + i) * size + 8] = bit(i);
    }
    modules[(size - 8) * size + 8] = true;
}

fn draw_version_bits(version: u8, size: usize, modules: &mut [bool], is_function: &mut [bool]) {
    let mut rem = u32::from(version);
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    let bits = (u32::from(version) << 12) | rem;
    for i in 0..18 {
        let dark = ((bits >> i) & 1) != 0;
        let a = size - 11 + (i % 3);
        let b = i / 3;
        set_fn(size, modules, is_function, a, b, dark);
        set_fn(size, modules, is_function, b, a, dark);
    }
}

fn draw_codewords(data: &[u8], size: usize, modules: &mut [bool], is_function: &[bool]) {
    let mut bit_idx = 0usize;
    let total_bits = data.len() * 8;
    let mut right = size.cast_signed() - 1;
    let mut upward = true;
    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let x = (right - dx) as usize;
                let idx = y * size + x;
                if !is_function[idx] {
                    let dark = if bit_idx < total_bits {
                        let byte = data[bit_idx / 8];
                        ((byte >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    modules[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn apply_mask(mask: u8, size: usize, modules: &mut [bool], is_function: &[bool]) {
    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            if is_function[idx] {
                continue;
            }
            let invert = match mask {
                0 => (x + y).is_multiple_of(2),
                1 => y.is_multiple_of(2),
                2 => x.is_multiple_of(3),
                3 => (x + y).is_multiple_of(3),
                4 => (x / 3 + y / 2).is_multiple_of(2),
                5 => (x * y) % 2 + (x * y) % 3 == 0,
                6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
                7 => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
                _ => false,
            };
            if invert {
                modules[idx] = !modules[idx];
            }
        }
    }
}

fn penalty_score(size: usize, modules: &[bool]) -> u32 {
    const P1: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const P2: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    let mut penalty = 0u32;

    // 规则 1：同行/同列连续 5 个及以上同色模块
    for y in 0..size {
        let mut run_color = modules[y * size];
        let mut run_len = 1u32;
        for x in 1..size {
            let color = modules[y * size + x];
            if color == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_color = color;
                run_len = 1;
            }
        }
    }
    for x in 0..size {
        let mut run_color = modules[x];
        let mut run_len = 1u32;
        for y in 1..size {
            let color = modules[y * size + x];
            if color == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_color = color;
                run_len = 1;
            }
        }
    }

    // 规则 2：2x2 同色块
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = modules[y * size + x];
            if c == modules[y * size + x + 1]
                && c == modules[(y + 1) * size + x]
                && c == modules[(y + 1) * size + x + 1]
            {
                penalty += 3;
            }
        }
    }

    // 规则 3：类定位符 1:1:3:1:1 模式
    for y in 0..size {
        for x in 0..=size.saturating_sub(11) {
            let slice = &modules[y * size + x..y * size + x + 11];
            if slice == P1 || slice == P2 {
                penalty += 40;
            }
        }
    }
    for x in 0..size {
        for y in 0..=size.saturating_sub(11) {
            let mut match1 = true;
            let mut match2 = true;
            for k in 0..11 {
                let c = modules[(y + k) * size + x];
                if c != P1[k] {
                    match1 = false;
                }
                if c != P2[k] {
                    match2 = false;
                }
            }
            if match1 || match2 {
                penalty += 40;
            }
        }
    }

    // 规则 4：深色比例偏离 50%
    let dark = modules.iter().filter(|&&m| m).count();
    let total = modules.len();
    let k = ((dark * 20).abs_diff(total * 10)) / total;
    penalty += (k as u32) * 10;
    penalty
}

#[cfg(test)]
mod tests {
    use super::{encode, render_qr_image};

    #[test]
    fn encodes_short_and_long_login_urls_with_valid_finder_and_timing() {
        let short = encode(b"https://music.example.com/qr?key=abc123").expect("短链接");
        assert!(short.version <= 4);
        assert_eq!(short.size, 17 + 4 * short.version as usize);
        // 左上角 7x7 定位框中心 3x3 必须全深色，外框全深色
        assert!(short.get(0, 0));
        assert!(short.get(3, 3));
        assert!(!short.get(1, 1));
        assert!(!short.get(7, 0));
        // 固定深色模块 (8, size - 8)
        assert!(short.get(8, short.size - 8));
        // 定时线交替
        assert!(short.get(8, 6));
        assert!(!short.get(9, 6));

        let long_url = format!("https://login.example.com/auth?token={}", "a".repeat(260));
        let long = encode(long_url.as_bytes()).expect("长链接应升级版本");
        assert!(long.version >= 11);
        assert!(long.get(8, long.size - 8));
    }

    #[test]
    fn rejects_empty_and_oversized_payloads_and_renders_bitmap() {
        assert!(encode(b"").is_none());
        assert!(encode(&vec![b'x'; 700]).is_none());

        let (image, px) = render_qr_image("https://music.163.com/login?codekey=test", 192)
            .expect("生成二维码位图");
        assert!(px >= 100);
        let _ = image;
    }
}
