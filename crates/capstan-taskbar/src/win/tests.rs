use super::{
    Art, BACKGROUND, clamp_preview, clamp_request, compose_pixels, force_opaque, wide_tip,
    window_alive,
};

fn art(width: u32, height: u32, color: [u8; 4]) -> Art {
    Art {
        width,
        height,
        bgra: color.repeat(width as usize * height as usize),
    }
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let index = ((y * width + x) * 4) as usize;
    pixels[index..index + 4].try_into().expect("四个通道")
}

#[test]
fn contain_letterboxes_instead_of_cropping() {
    let source = art(100, 50, [0, 0, 255, 255]);
    let pixels = compose_pixels(Some(&source), 200, 200).expect("应能合成");

    assert_eq!(pixel(&pixels, 200, 0, 0), BACKGROUND, "上边应留底色");
    assert_eq!(pixel(&pixels, 200, 0, 49), BACKGROUND, "上边留白 50px");
    assert_eq!(
        pixel(&pixels, 200, 100, 50),
        [0, 0, 255, 255],
        "封面应从第 50 行开始，颜色不能被底色带偏"
    );
    assert_eq!(pixel(&pixels, 200, 100, 149), [0, 0, 255, 255]);
    assert_eq!(pixel(&pixels, 200, 0, 150), BACKGROUND, "下边留白 50px");
}

#[test]
fn square_art_fills_a_square_thumbnail() {
    let source = art(100, 100, [0, 0, 255, 255]);
    let pixels = compose_pixels(Some(&source), 200, 200).expect("应能合成");

    for (x, y) in [(0, 0), (199, 0), (0, 199), (199, 199)] {
        assert_eq!(
            pixel(&pixels, 200, x, y),
            [0, 0, 255, 255],
            "四角 {x},{y} 应被方形封面铺满"
        );
    }
}

#[test]
fn translucent_art_is_composited_over_the_background() {
    let source = art(10, 10, [0, 0, 0, 128]);
    let pixels = compose_pixels(Some(&source), 10, 10).expect("应能合成");

    let expected = (u32::from(BACKGROUND[0]) * 127 / 255) as u8;
    assert_eq!(
        pixel(&pixels, 10, 0, 0),
        [expected, expected, expected, 255]
    );
}

#[test]
fn missing_art_is_pure_background() {
    let pixels = compose_pixels(None, 8, 8).expect("应能合成");
    assert!(pixels.as_chunks::<4>().0.iter().all(|px| *px == BACKGROUND));
}

#[test]
fn tips_are_nul_terminated_and_truncated() {
    let tip = wide_tip("上一曲");
    assert_eq!(&tip[..3], &[0x4E0A, 0x4E00, 0x66F2]);
    assert_eq!(tip[3], 0, "tooltip 必须以 NUL 结尾");

    let tip = wide_tip(&"字".repeat(300));
    assert_eq!(tip[258], 0x5B57, "第 259 个字符应保留");
    assert_eq!(tip[259], 0, "超长 tooltip 必须留 NUL");
}

#[test]
fn tips_never_split_a_surrogate_pair() {
    // 259 个 UTF-16 单元只装得下 129 个完整字符（258 单元），第 130 个代理对整体丢弃，
    // 不能留下孤立的高位代理。
    let tip = wide_tip(&"😀".repeat(200));
    assert_eq!(tip[256], 0xD83D, "第 129 个字符的高位代理");
    assert_eq!(tip[257], 0xDE00, "第 129 个字符的低位代理");
    assert_eq!(tip[258], 0, "剩余位置必须是 NUL");
    assert_eq!(tip[259], 0);

    // 带奇数长度前缀时，后续代理对同样保持完整。
    let tip = wide_tip(&format!("a{}", "😀".repeat(200)));
    assert_eq!(tip[1], 0xD83D);
    assert_eq!(tip[2], 0xDE00);
}

#[test]
fn printed_pixels_are_forced_opaque() {
    let mut bgra = vec![0u8, 0, 0, 0, 9, 9, 9, 128, 7, 7, 7, 1];
    force_opaque(&mut bgra);
    assert_eq!(&bgra, &[0, 0, 0, 255, 9, 9, 9, 255, 7, 7, 7, 255]);
}

#[test]
fn destroyed_or_reused_handles_are_not_alive() {
    use std::{ptr, sync::atomic::AtomicBool};

    use windows::Win32::Foundation::HWND;

    let null = HWND(ptr::null_mut());
    let dead = AtomicBool::new(false);
    let live = AtomicBool::new(true);
    assert!(!window_alive(null, &dead), "已销毁的窗口必须短路");
    // 存活标志为真但句柄无效（已销毁或从未创建）时，`IsWindow` 仍要拒绝。
    assert!(!window_alive(null, &live));
}

#[test]
fn odd_requests_fall_back_to_a_usable_size() {
    assert_eq!(clamp_request(0, 120), (256, 256));
    assert_eq!(clamp_request(120, 0), (256, 256));
    assert_eq!(clamp_request(4000, 3000), (1024, 1024));
    assert_eq!(clamp_request(160, 120), (160, 120));
}

#[test]
fn preview_sizes_are_clamped() {
    assert_eq!(clamp_preview((0, 0)), (1, 1));
    assert_eq!(clamp_preview((8000, 3000)), (4096, 3000));
    assert_eq!(clamp_preview((1276, 769)), (1276, 769));
}
