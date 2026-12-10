use super::*;

struct DummyStream;
impl SharedOutputStream for DummyStream {}

fn fake_open(
    format: OutputFormat,
) -> (OpenSharedFn, Arc<std::sync::Mutex<Option<CallbackRender>>>) {
    let holder = Arc::new(std::sync::Mutex::new(None));
    let slot = Arc::clone(&holder);
    let open: OpenSharedFn = Box::new(move |device, reader, state| {
        let render = CallbackRender::new(reader, state, format);
        *slot.lock().expect("holder lock") = Some(render);
        Ok((
            Box::new(DummyStream) as Box<dyn SharedOutputStream>,
            format,
            device.map(str::to_owned),
        ))
    });
    (open, holder)
}

#[test]
fn rt_callback_outputs_silence_when_paused_without_draining_ring() {
    let (_ring, writer, reader) = SampleRing::new();
    let sync = ProducerSync::new();
    let state = Arc::new(SharedSinkState::new(sync, 1.0));
    let mut cb = CallbackRender::new(reader, state, OutputFormat::new(48_000, 2));

    writer.write(&[0.5f32; 256]);
    let mut out = [1.0f32; 128];
    cb.fill(&mut out);

    assert!(out.iter().all(|s| *s == 0.0), "暂停态必须输出纯静音");
    assert_eq!(writer.backlog(), 256, "暂停态不得消耗采样环");
}

#[test]
fn rt_callback_ramps_and_reports_finished_after_drain() {
    let (_ring, writer, reader) = SampleRing::new();
    let sync = ProducerSync::new();
    let generation = sync.begin_producer();
    let state = Arc::new(SharedSinkState::new(sync.clone(), 1.0));
    state.flush(true);
    let mut cb = CallbackRender::new(reader, Arc::clone(&state), OutputFormat::new(1000, 2));

    writer.write(&[0.5f32; 400]);
    sync.done_flag().store(generation, Ordering::Release);

    let mut out = vec![0.0f32; 400];
    cb.fill(&mut out);
    assert_eq!(out[0], 0.0, "首帧应从 0 平滑爬升");
    assert!((out[399] - 0.5).abs() < 1e-4, "淡入结束后应达到目标电平");

    // 排空后补一小段静音以等待硬件缓冲播完（20ms @ 1000Hz = 20 帧）。
    let mut tail = vec![0.0f32; 80];
    cb.fill(&mut tail);
    assert!(state.is_finished(), "推送结束且环排空后应上报 finished");
}

#[test]
fn flush_ignores_a_stale_finished_epoch() {
    let sync = ProducerSync::new();
    let state = Arc::new(SharedSinkState::new(sync, 1.0));
    state.flush(true);
    let stale_epoch = state.flush_epoch.load(Ordering::Acquire);
    state.finished_epoch.store(stale_epoch, Ordering::Release);
    assert!(state.is_finished(), "当前代次排空后应播完");

    // 换曲进入新代次，旧曲目的 finished 必须失效。
    state.flush(true);
    assert!(
        !state.is_finished(),
        "flush 后新曲不能沿用旧代次的 finished"
    );

    // 旧代次的 RT 回调迟到写入，不能把新曲目误标为播完。
    state.finished_epoch.store(stale_epoch, Ordering::Release);
    assert!(!state.is_finished(), "旧代次迟到的 finished 不得影响新曲");
}

#[test]
fn shared_backend_advances_mix_only_after_callback_consumes_boundary() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let write_wav = |dir: &tempfile::TempDir, frames: usize| {
        let sr: u32 = 8_000;
        let ch: u16 = 2;
        let data_len = (frames * 4) as u32;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&ch.to_le_bytes());
        bytes.extend_from_slice(&sr.to_le_bytes());
        bytes.extend_from_slice(&(sr * 4).to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.resize(44 + data_len as usize, 0);
        let p = dir.path().join("s.wav");
        std::fs::write(&p, bytes).expect("wav");
        p
    };

    let a = write_wav(&dir_a, 8_000 * 3);
    let b = write_wav(&dir_b, 8_000 * 3);

    let format = OutputFormat::new(8_000, 2);
    let (open, holder) = fake_open(format);
    let mut backend = SharedBackend::open_with(None, open).expect("open");

    let plan = MixPlan {
        kind: crate::MixKind::Crossfade,
        out_start: Duration::from_millis(200),
        out_end: Duration::from_millis(400),
        in_start: Duration::from_secs(1),
        a_gain: crate::Automation::preset_out(crate::CurvePreset::Linear),
        b_gain: crate::Automation::preset_in(crate::CurvePreset::Linear),
        ..MixPlan::default()
    };
    backend
        .preview_mix(&a, Duration::ZERO, &b, &plan)
        .expect("preview");

    // 等待推送线程先生产足够样本到环中。
    std::thread::sleep(Duration::from_millis(80));
    backend.tick();
    assert!(
        backend.take_notice().is_none(),
        "回调尚未消费到边界，不得提前上报换段"
    );

    // 模拟 RT 回调消费 300ms（= 2400 帧 = 4800 样本），跨过 200ms 边界并处于混音中点。
    let mut out = vec![0.0f32; 4800];
    holder
        .lock()
        .expect("lock")
        .as_mut()
        .expect("render")
        .fill(&mut out);

    backend.tick();
    let notice = backend.take_notice().expect("应上报 Advanced");
    match notice {
        BackendNotice::Advanced { path, start, .. } => {
            assert_eq!(path, b);
            assert_eq!(start, Duration::from_secs(1));
        }
        other => panic!("意外通知：{other:?}"),
    }
    assert!(backend.is_mixing(), "300ms 位于 200ms..400ms 重叠窗内");
    let progress = backend.mix_progress();
    assert!(
        (progress - 0.5).abs() < 0.05,
        "混音进度应接近 0.5，实测 {progress}"
    );
}

#[test]
fn a_device_switch_that_cannot_reopen_the_track_keeps_the_old_output() {
    let dir = tempfile::tempdir().expect("dir");
    let sr: u32 = 8_000;
    let ch: u16 = 2;
    let data_len = sr * 4;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&ch.to_le_bytes());
    bytes.extend_from_slice(&sr.to_le_bytes());
    bytes.extend_from_slice(&(sr * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.resize(44 + data_len as usize, 0);
    let path = dir.path().join("s.wav");
    std::fs::write(&path, bytes).expect("wav");

    let (open, _holder) = fake_open(OutputFormat::new(8_000, 2));
    let mut backend = SharedBackend::open_with(Some("old-device"), open).expect("open");
    backend.load(&path, true).expect("load");
    assert_eq!(backend.current_device().as_deref(), Some("old-device"));

    // 曲目文件被破坏后再切设备，解码器打不开，必须留在旧设备上接着播。
    std::fs::write(&path, b"not a wav").expect("corrupt");
    let error = backend.set_device(Some("new-device"));
    assert!(error.is_err(), "重开解码器失败必须回报错误");
    assert_eq!(
        backend.current_device().as_deref(),
        Some("old-device"),
        "失败的切换不能改写实际设备"
    );
}
