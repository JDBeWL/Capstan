use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use capstan_audio::{MemPcmStream, PcmStream, channel_count, sample_rate};

use super::*;
use crate::device::{OpenStream, RenderStream};
use crate::test_support::{FakeControl, FakeStream, silent_wav};

fn control(controls: &Arc<Mutex<Vec<Arc<FakeControl>>>>, index: usize) -> Arc<FakeControl> {
    Arc::clone(&controls.lock().expect("controls lock")[index])
}

fn wait_position(backend: &ExclusiveBackend, wanted: Duration) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while backend.position() < wanted {
        assert!(
            Instant::now() < deadline,
            "播放位置没有推进到 {wanted:?}，当前 {:?}",
            backend.position()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn exclusive_errors_surface_as_a_single_audio_error_variant() {
    let error = AudioError::from(ExclusiveError::Unsupported("设备不支持".to_owned()));
    assert!(matches!(error, AudioError::Exclusive(_)));
    assert!(
        error.to_string().contains("设备不支持"),
        "原因不能丢：{error}"
    );
}

#[test]
fn a_failed_device_switch_rolls_back_to_the_previous_output() {
    let dir = tempfile::tempdir().expect("临时目录");
    let path = silent_wav(dir.path(), 44_100 * 5);

    let controls = Arc::new(Mutex::new(Vec::new()));
    let devices = Arc::new(Mutex::new(Vec::new()));
    let open: OpenStream = {
        let controls = Arc::clone(&controls);
        let devices = Arc::clone(&devices);
        Box::new(move |device, _| {
            devices
                .lock()
                .expect("devices lock")
                .push(device.map(str::to_owned));
            if device.is_some_and(|id| id.contains("target-B")) {
                return Err(ExclusiveError::Unsupported("设备被占用".to_owned()));
            }
            let control = Arc::new(FakeControl::default());
            controls
                .lock()
                .expect("controls lock")
                .push(Arc::clone(&control));
            Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
        })
    };

    let mut backend = ExclusiveBackend::open_with(None, open).expect("默认设备应当能开流");
    backend.load(&path, true).expect("装载应当成功");
    wait_position(&backend, Duration::from_millis(40));
    let before = backend.position();

    let error = backend
        .set_device(Some("wasapi:{0.0.0.00000000}.{target-B}"))
        .expect_err("新设备被占用时必须报错");
    assert!(error.to_string().contains("设备被占用"), "{error}");

    assert_eq!(
        backend.current_device(),
        None,
        "切换失败后选择必须留在旧设备上"
    );
    assert!(backend.stream_alive, "旧流应当已经重建回来");
    assert!(
        backend
            .pipeline
            .current()
            .is_some_and(|current| current.playing),
        "回滚之后仍应保持播放意图"
    );
    assert_eq!(
        *devices.lock().expect("devices lock"),
        vec![
            None,
            Some("wasapi:{0.0.0.00000000}.{target-B}".to_owned()),
            None,
        ],
        "失败后应当按旧设备重新协商"
    );
    assert!(
        backend.describe_output().contains("44100"),
        "回退后口径应当重新协商：{}",
        backend.describe_output()
    );

    let after = backend.position();
    assert!(
        after >= before,
        "回滚不该让进度倒退：{before:?} → {after:?}"
    );
    wait_position(&backend, after + Duration::from_millis(40));
}

#[test]
fn a_lost_device_is_retried_with_backoff_and_playback_resumes() {
    let dir = tempfile::tempdir().expect("临时目录");
    let path = silent_wav(dir.path(), 44_100 * 10);

    let controls = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let opened = Arc::new(AtomicUsize::new(0));
    let open: OpenStream = {
        let controls = Arc::clone(&controls);
        let attempts = Arc::clone(&attempts);
        let opened = Arc::clone(&opened);
        Box::new(move |_, _| {
            attempts.lock().expect("attempts lock").push(Instant::now());
            if opened.fetch_add(1, Ordering::SeqCst) == 1 {
                return Err(ExclusiveError::Unsupported("设备被占用".to_owned()));
            }
            let control = Arc::new(FakeControl::default());
            controls
                .lock()
                .expect("controls lock")
                .push(Arc::clone(&control));
            Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
        })
    };

    let mut backend = ExclusiveBackend::open_with(None, open).expect("默认设备应当能开流");
    backend.load(&path, true).expect("装载应当成功");
    wait_position(&backend, Duration::from_millis(30));

    control(&controls, 0)
        .fail_write
        .store(true, Ordering::Relaxed);
    let loss_at = Instant::now();

    let mut lost = None;
    while Instant::now() < loss_at + Duration::from_secs(2) {
        backend.tick();
        while let Some(notice) = backend.take_notice() {
            if let BackendNotice::Lost(error) = notice {
                lost = Some(error);
            }
        }
        if lost.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let lost = lost.expect("流中断必须上报");
    assert!(lost.to_string().contains("独占输出中断"), "{lost}");
    assert!(!backend.stream_alive, "上报中断时流应当已经不可用");
    assert!(!backend.is_finished(), "设备断流不能被当成整首放完");

    let mut resumed = false;
    while Instant::now() < loss_at + Duration::from_secs(3) {
        backend.tick();
        while let Some(notice) = backend.take_notice() {
            if matches!(notice, BackendNotice::Resumed) {
                resumed = true;
            }
        }
        if resumed {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(resumed, "设备恢复后应当自动续播");

    let times = attempts.lock().expect("attempts lock").clone();
    assert_eq!(times.len(), 3, "应当是初始 + 两次恢复尝试：{times:?}");
    let first_retry = times[1].duration_since(times[0]);
    assert!(
        first_retry >= Duration::from_millis(200),
        "首次重试必须等退避，不能每拍撞一次：{first_retry:?}"
    );
    let second_retry = times[2].duration_since(times[1]);
    assert!(
        second_retry >= Duration::from_millis(400),
        "失败后应当继续加大间隔：{second_retry:?}"
    );

    let position = backend.position();
    wait_position(&backend, position + Duration::from_millis(40));
}

#[test]
fn auto_mix_disabled_keeps_exclusive_single_segment_and_ignores_set_next() {
    let dir = tempfile::tempdir().expect("临时目录");
    let a = silent_wav(dir.path(), 44_100 * 2);
    let dir_b = tempfile::tempdir().expect("临时目录");
    let b = silent_wav(dir_b.path(), 44_100 * 2);

    let open: OpenStream = Box::new(move |_, _| {
        let control = Arc::new(FakeControl::default());
        Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
    });

    let mut backend = ExclusiveBackend::open_with(None, open).expect("开流");
    backend.load(&a, true).expect("装载");
    assert!(
        !backend.pipeline.has_chain(),
        "默认关闭自动混音时不得包装混音链"
    );

    backend
        .set_next(&a, Some(&NextTrack::gapless(b)))
        .expect("关闭时应为空操作");
    assert!(!backend.pipeline.has_queued_next());
}

#[test]
fn auto_mix_advances_only_after_written_reaches_ring_boundary() {
    let dir_a = tempfile::tempdir().expect("临时目录");
    let dir_b = tempfile::tempdir().expect("临时目录");
    let a = silent_wav(dir_a.path(), 44_100 * 5);
    let b = silent_wav(dir_b.path(), 44_100 * 5);

    let open: OpenStream = Box::new(move |_, _| {
        let control = Arc::new(FakeControl::default());
        Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
    });

    let mut backend = ExclusiveBackend::open_with(None, open).expect("开流");
    backend.set_auto_mix(true);

    let plan = MixPlan {
        kind: capstan_audio::MixKind::Crossfade,
        out_start: Duration::from_millis(150),
        out_end: Duration::from_millis(350),
        in_start: Duration::from_secs(1),
        a_gain: capstan_audio::Automation::preset_out(capstan_audio::CurvePreset::Linear),
        b_gain: capstan_audio::Automation::preset_in(capstan_audio::CurvePreset::Linear),
        ..MixPlan::default()
    };
    backend
        .preview_mix(&a, Duration::ZERO, &b, &plan)
        .expect("试听混音装载");
    assert!(backend.pipeline.has_chain());

    let mut advanced = None;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        backend.tick();
        while let Some(notice) = backend.take_notice() {
            if let BackendNotice::Advanced { path, start, .. } = notice {
                let written = backend.shared.written.load(Ordering::Acquire);
                assert!(
                    written >= 13_000,
                    "上报 Advanced 时 written={written} 尚未消费到边界，未扣除环缓冲延迟"
                );
                advanced = Some((path, start));
            }
        }
        if advanced.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let (path, start) = advanced.expect("应当在消费到达边界后上报 Advanced");
    assert_eq!(path, b);
    assert_eq!(start, Duration::from_secs(1), "新曲起始位置应为 in_start");
    assert!(
        backend.position() >= Duration::from_secs(1),
        "跨段后进度应从 in_start 起算：{:?}",
        backend.position()
    );
}

fn source(samples: &[f32]) -> Box<dyn PcmStream> {
    Box::new(MemPcmStream::new(
        channel_count(2),
        sample_rate(48_000),
        samples.to_owned(),
    ))
}

#[test]
fn the_direct_path_passes_samples_through_unmodified() {
    let input = [0.25f32, -0.5, 0.75, -1.0];
    let mut direct = MixPipeline::shape_output(source(&input), OutputFormat::new(48_000, 2), false);
    for expected in input {
        assert_eq!(direct.next(), Some(expected), "单段直出的首帧必须原样透传");
    }
}

#[test]
fn the_mix_path_still_ramps_in_to_avoid_a_click() {
    let mut ramped =
        MixPipeline::shape_output(source(&[0.25, -0.5]), OutputFormat::new(48_000, 2), true);
    assert_eq!(ramped.next(), Some(0.0), "混音链保留从静音起爬的增益斜坡");
}

#[test]
fn mix_progress_follows_the_device_side_window() {
    let open: OpenStream = Box::new(|_, _| {
        let control = Arc::new(FakeControl::default());
        Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
    });
    let mut backend = ExclusiveBackend::open_with(None, open).expect("开流");
    assert_eq!(backend.mix_progress(), 0.0, "没有混音窗口时恒为 0");

    backend.pipeline.set_active_mix_window(Some((1_000, 3_000)));
    backend.shared.written.store(1_000, Ordering::SeqCst);
    assert!(backend.mix_progress().abs() < 1e-6);

    backend.shared.written.store(2_000, Ordering::SeqCst);
    assert!((backend.mix_progress() - 0.5).abs() < 1e-6);

    backend.shared.written.store(3_000, Ordering::SeqCst);
    assert_eq!(backend.mix_progress(), 1.0);

    backend.shared.written.store(9_000, Ordering::SeqCst);
    assert_eq!(backend.mix_progress(), 1.0, "越过窗口后不得超出 1.0");
}
