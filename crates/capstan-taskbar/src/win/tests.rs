use super::{
    Art, BACKGROUND, clamp_preview, clamp_request, compose_pixels, force_opaque, icon_size,
    wide_tip, window_alive,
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
    assert_eq!(clamp_preview((8000, 3000)), (4096, 1536));
    assert_eq!(clamp_preview((1276, 769)), (1276, 769));
}

// Win32 任务栏 FFI 的回归测试。重点是两处历史上会触发堆越界读写的长度计算。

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
        // 按 8 位对齐分配会在 20px、24px 上少分配 1/4 到 1/3。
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

#[test]
fn malformed_cover_uses_background() {
    let source = Art {
        width: 4,
        height: 4,
        bgra: vec![0; 3],
    };
    assert_eq!(
        compose_pixels(Some(&source), 1, 1).as_deref(),
        Some(BACKGROUND.as_slice())
    );
}

#[test]
fn icons_follow_dpi_changes() {
    assert_eq!(
        [0, 96, 120, 144, 192, 288, u32::MAX].map(icon_size),
        [16, 16, 20, 24, 32, 48, 48]
    );
}

#[test]
fn hidden_window_dispatches_only_enabled_taskbar_commands_and_closes_on_destroy() {
    use std::rc::Rc;
    use windows::{
        Win32::{
            Foundation::{HWND, LPARAM, WPARAM},
            UI::{
                Shell::THBN_CLICKED,
                WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, SC_MINIMIZE, SIZE_MINIMIZED, SIZE_RESTORED,
                    WINDOW_EX_STYLE, WM_COMMAND, WM_DPICHANGED, WM_SIZE, WM_SYSCOMMAND, WS_POPUP,
                },
            },
        },
        core::w,
    };

    use super::{
        Availability, ID_LIKE, ID_NEXT, ID_PLAY, ID_PREV, Labels, Taskbar, TaskbarAction,
        handle_message, lock,
    };

    struct HiddenWindow(Option<HWND>);
    impl Drop for HiddenWindow {
        fn drop(&mut self) {
            if let Some(hwnd) = self.0 {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("Capstan taskbar test"),
            WS_POPUP,
            0,
            0,
            200,
            100,
            None,
            None,
            None,
            None,
        )
    }
    .expect("create hidden test window");
    let mut window = HiddenWindow(Some(hwnd));
    let labels = Labels {
        prev: "Previous",
        play: "Play",
        pause: "Pause",
        next: "Next",
        like: "Like",
        unlike: "Unlike",
    };
    let handle = hwnd.0 as isize;
    let taskbar = Taskbar::attach(handle, labels).expect("attach without Shell registration");
    assert!(Taskbar::attach(handle, labels).is_none());

    let actions = taskbar.actions();
    let click = |id: u32| {
        handle_message(
            hwnd,
            WM_COMMAND,
            WPARAM(((THBN_CLICKED << 16) | id) as usize),
            LPARAM(0),
        )
    };
    click(ID_PLAY);
    assert!(actions.is_empty());
    assert!(handle_message(hwnd, WM_COMMAND, WPARAM(ID_PLAY as usize), LPARAM(0)).is_none());

    let enabled = Availability {
        prev: true,
        play: true,
        next: true,
        like: true,
    };
    taskbar.set_controls(enabled, true, false);
    let expected = [
        (ID_PREV, TaskbarAction::Prev),
        (ID_PLAY, TaskbarAction::TogglePlay),
        (ID_NEXT, TaskbarAction::Next),
        (ID_LIKE, TaskbarAction::ToggleLike),
    ];
    for (id, action) in expected {
        assert!(click(id).is_some());
        assert_eq!(actions.try_recv(), Ok(action));
    }

    let availability = Availability {
        play: true,
        ..Availability::default()
    };
    taskbar.set_controls(availability, false, false);
    click(ID_PREV);
    click(ID_NEXT);
    click(ID_LIKE);
    assert!(actions.is_empty());
    {
        let shell = lock(&taskbar.shared.buttons);
        assert_eq!(shell.desired.availability, availability);
        assert!(!shell.ready);
        assert!(shell.applied.is_none());
    }

    let first = super::thumbnail(&taskbar.shared, 64).expect("render fallback thumbnail");
    let reused = super::thumbnail(&taskbar.shared, 64).expect("reuse thumbnail");
    assert!(Rc::ptr_eq(&first, &reused));

    taskbar.set_art(Some(art(8, 8, [0, 0, 255, 255])));
    let updated = super::thumbnail(&taskbar.shared, 64).expect("render new cover");
    assert!(!Rc::ptr_eq(&first, &updated));

    // A hidden test window may be unavailable to PrintWindow. Seed an owned
    // bitmap to exercise the snapshot lifetime on every test desktop.
    let snapshot = Rc::new(super::OwnedBitmap(
        super::fallback_preview(&taskbar.shared, 200, 100).expect("render a test snapshot"),
    ));
    *lock(&taskbar.shared.snapshot) = Some(Rc::clone(&snapshot));
    assert!(handle_message(hwnd, WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0)).is_none());
    Taskbar::prepare_minimize(handle);
    assert!(handle_message(hwnd, WM_SIZE, WPARAM(SIZE_MINIMIZED as usize), LPARAM(0)).is_none());
    assert!(
        lock(&taskbar.shared.snapshot)
            .as_ref()
            .is_some_and(|bitmap| Rc::ptr_eq(bitmap, &snapshot))
    );
    let (width, height) = (240, 120);
    let restored_dimensions = LPARAM((height << 16) | width);
    assert!(
        handle_message(
            hwnd,
            WM_SIZE,
            WPARAM(SIZE_RESTORED as usize),
            restored_dimensions,
        )
        .is_none()
    );
    assert!(lock(&taskbar.shared.snapshot).is_none());
    assert_eq!(
        *lock(&taskbar.shared.last_client),
        (width as u32, height as u32)
    );

    *lock(&taskbar.shared.snapshot) = Some(snapshot);
    for (dpi, expected_px) in [(144, 24), (192, 32), (96, 16), (144, 24)] {
        assert!(handle_message(hwnd, WM_DPICHANGED, WPARAM(dpi), LPARAM(0)).is_none());
        assert!(lock(&taskbar.shared.snapshot).is_none());
        assert_eq!(lock(&taskbar.shared.buttons).icon_style.px, expected_px);
    }

    unsafe { DestroyWindow(hwnd) }.expect("destroy test window");
    window.0 = None;
    assert!(!taskbar.alive());
    assert!(actions.is_closed());
    assert!(click(ID_PLAY).is_none());
}
