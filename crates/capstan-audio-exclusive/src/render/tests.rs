use std::sync::Mutex;

use super::*;
use crate::device::{OpenStream, RenderStream};
use crate::test_support::{FakeControl, FakeStream};

type Controls = Arc<Mutex<Vec<Arc<FakeControl>>>>;

fn opener(controls: Controls) -> OpenStream {
    Box::new(move |_, _, _| {
        let control = Arc::new(FakeControl::default());
        controls
            .lock()
            .expect("controls lock")
            .push(Arc::clone(&control));
        Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
    })
}

fn renderer(open: OpenStream) -> (Renderer, Receiver<RenderResponse>) {
    let (_ring, _writer, reader) = capstan_audio::SampleRing::new();
    let (responses, response_rx) = crossbeam_channel::bounded(8);
    let shared = RenderShared::new();
    let epoch = shared.current_epoch();
    let renderer = Renderer {
        dop: false,
        marker: 5,
        reader,
        stream: None,
        format: None,
        volume: 1.0,
        fade: Fade::idle(),
        last_gain: 0.0,
        last_frame: Vec::new(),
        pending_samples: 0,
        event_timeout_ms: EVENT_MARGIN_MS,
        last_event: Instant::now(),
        last_probe: Instant::now(),
        flushing: false,
        playing: false,
        epoch,
        drain_deadline: None,
        release_deadline: None,
        shared,
        samples: Vec::new(),
        bytes: Vec::new(),
        underrun: Underrun::new(),
        open,
        responses,
    };
    (renderer, response_rx)
}

fn configured() -> (Renderer, Receiver<RenderResponse>, Controls) {
    let controls = Arc::new(Mutex::new(Vec::new()));
    let (mut renderer, responses) = renderer(opener(Arc::clone(&controls)));
    renderer.handle(RenderCommand::Configure {
        dop: false,
        request_id: 1,
        device: None,
        preferred: None,
    });
    assert!(matches!(
        responses.recv_timeout(Duration::from_secs(1)),
        Ok(RenderResponse::Configured { .. })
    ));
    renderer.handle(RenderCommand::Start);
    assert!(renderer.playing, "Start 之后应当进入播放");
    (renderer, responses, controls)
}

fn control(controls: &Controls, index: usize) -> Arc<FakeControl> {
    Arc::clone(&controls.lock().expect("controls lock")[index])
}

#[test]
fn end_of_track_silence_is_not_counted_as_underrun() {
    let (mut renderer, _responses, _controls) = configured();
    let generation = renderer.shared.begin_producer();
    renderer
        .shared
        .done_flag()
        .store(generation, Ordering::Release);

    renderer.pump();

    assert_eq!(
        renderer.underrun.samples, 0,
        "推送线程已完工后的静音是曲尾补齐，不该记成欠载"
    );
    assert_eq!(
        renderer.shared.starved.load(Ordering::Acquire),
        0,
        "曲尾静音也不该计入 starved"
    );
}

#[test]
fn missing_samples_before_producer_done_are_counted() {
    let (mut renderer, _responses, _controls) = configured();

    renderer.pump();

    assert!(
        renderer.underrun.samples > 0,
        "推送线程还在写却读不到数据，才是真正的欠载"
    );
    assert!(renderer.shared.starved.load(Ordering::Acquire) > 0);
}

/// 单次等不到设备事件是正常轮询，不能把流打断。
#[test]
fn a_wait_timeout_is_not_treated_as_a_device_failure() {
    let (mut renderer, responses, controls) = configured();
    control(&controls, 0).timeout.store(true, Ordering::Relaxed);

    renderer.pump();

    assert!(renderer.playing, "超时只是这一拍没空间，流还好着");
    assert!(renderer.stream.is_some());
    assert!(responses.try_recv().is_err(), "超时不该上报故障");
}

#[test]
fn an_unplugged_device_is_probed_after_missing_events() {
    let (mut renderer, responses, controls) = configured();
    let control = control(&controls, 0);
    control.timeout.store(true, Ordering::Relaxed);
    control.fail_space.store(true, Ordering::Relaxed);
    renderer.last_event = Instant::now()
        .checked_sub(DEVICE_PROBE_AFTER)
        .expect("the device probe interval fits in Instant");
    renderer.last_probe = renderer.last_event;

    renderer.pump();

    assert!(!renderer.playing);
    assert!(matches!(
        responses.try_recv(),
        Ok(RenderResponse::DeviceLost { .. })
    ));
}

#[test]
fn a_full_large_packet_is_written_and_position_lags_one_packet() {
    let controls = Arc::new(Mutex::new(Vec::new()));
    let mut make_stream = opener(Arc::clone(&controls));
    let setup_controls = Arc::clone(&controls);
    let (mut renderer, _responses) = renderer(Box::new(move |device, preferred, _| {
        let stream = make_stream(device, preferred, false)?;
        control(&setup_controls, 0)
            .available_frames
            .store(10_000, Ordering::Relaxed);
        Ok(stream)
    }));
    let (ring, writer, reader) = capstan_audio::SampleRing::new();
    renderer.reader = reader;
    renderer.handle(RenderCommand::Configure {
        dop: false,
        request_id: 1,
        device: None,
        preferred: None,
    });
    renderer.handle(RenderCommand::Start);
    let packet = vec![1.0; 20_000];
    assert_eq!(writer.write(&packet), packet.len());
    renderer.pump();
    assert_eq!(ring.backlog(), 0);
    assert_eq!(control(&controls, 0).write_calls.load(Ordering::Relaxed), 1);
    assert_eq!(renderer.shared.played_samples(), 0);
    renderer.pump();
    assert_eq!(renderer.shared.played_samples(), packet.len() as u64);
}

#[test]
fn a_playing_flush_fades_old_samples_without_consuming_new_samples() {
    let (mut renderer, _, _) = configured();
    let (ring, old, reader) = capstan_audio::SampleRing::new();
    renderer.reader = reader;
    renderer.last_gain = 0.75;
    assert_eq!(old.write(&[1.0; 960]), 960);
    ring.invalidate();
    let new = capstan_audio::SampleRing::writer(&ring);
    assert_eq!(new.write(&[0.5; 960]), 960);
    let epoch = renderer.shared.begin_flush();
    renderer.handle(RenderCommand::Flush { epoch });
    renderer.handle(RenderCommand::Start);

    renderer.pump();
    assert_eq!(renderer.samples[0], 0.75);
    assert_eq!(renderer.samples[460], 0.0);
    assert_eq!(ring.backlog(), 960);
    renderer.pump();
    assert_eq!(renderer.samples[0], 0.0);
    assert!(renderer.samples[959] > 0.0);
    assert_eq!(ring.backlog(), 0);
}

#[test]
fn volume_changes_start_at_the_previous_packets_last_gain() {
    let (mut renderer, _, _) = configured();
    let (_, writer, reader) = capstan_audio::SampleRing::new();
    renderer.reader = reader;
    let packet = [1.0; 960];
    assert_eq!(writer.write(&packet), packet.len());
    renderer.pump();
    let previous = renderer.samples[959];
    assert!(previous > 0.0);

    renderer.handle(RenderCommand::SetVolume(0.0));
    assert_eq!(writer.write(&packet), packet.len());
    renderer.pump();
    assert_eq!(renderer.samples[0], previous);
    assert_eq!(renderer.samples[1], previous);
    assert_eq!(renderer.samples[959], 0.0);
}

#[test]
fn a_device_event_failure_stops_the_stream_and_reports_it() {
    let (mut renderer, responses, controls) = configured();
    let failed = control(&controls, 0);
    failed.fail_wait.store(true, Ordering::Relaxed);

    renderer.pump();

    assert!(!renderer.playing, "流断了就不能继续假装在播");
    assert!(renderer.stream.is_none());
    match responses.recv_timeout(Duration::from_secs(1)) {
        Ok(RenderResponse::DeviceLost { message }) => {
            assert!(
                message.contains("等待设备事件失败"),
                "原因不能丢：{message}"
            );
        }
        other => panic!("应当上报 DeviceLost，实际 {other:?}"),
    }
    assert_eq!(
        failed.wait_calls.load(Ordering::Relaxed),
        1,
        "失败的流不该再被轮询"
    );
}

#[test]
fn a_space_query_failure_stops_the_stream_and_reports_it() {
    let (mut renderer, responses, controls) = configured();
    control(&controls, 0)
        .fail_space
        .store(true, Ordering::Relaxed);

    renderer.pump();

    assert!(!renderer.playing);
    assert!(renderer.stream.is_none());
    match responses.recv_timeout(Duration::from_secs(1)) {
        Ok(RenderResponse::DeviceLost { message }) => {
            assert!(
                message.contains("查询设备空间失败"),
                "原因不能丢：{message}"
            );
        }
        other => panic!("应当上报 DeviceLost，实际 {other:?}"),
    }
}

#[test]
fn a_write_failure_stops_the_stream_and_reports_it() {
    let (mut renderer, responses, controls) = configured();
    control(&controls, 0)
        .fail_write
        .store(true, Ordering::Relaxed);

    renderer.pump();

    assert!(!renderer.playing);
    assert!(renderer.stream.is_none());
    match responses.recv_timeout(Duration::from_secs(1)) {
        Ok(RenderResponse::DeviceLost { message }) => {
            assert!(message.contains("写入设备失败"), "原因不能丢：{message}");
        }
        other => panic!("应当上报 DeviceLost，实际 {other:?}"),
    }
}

#[test]
fn a_fresh_stream_resumes_after_a_device_failure() {
    let (mut renderer, responses, controls) = configured();
    control(&controls, 0)
        .fail_write
        .store(true, Ordering::Relaxed);
    renderer.pump();
    assert!(!renderer.playing);
    assert!(matches!(
        responses.recv_timeout(Duration::from_secs(1)),
        Ok(RenderResponse::DeviceLost { .. })
    ));

    // 设备回来了，重新协商并起播，样本要重新往设备里写。
    renderer.handle(RenderCommand::Configure {
        dop: false,
        request_id: 2,
        device: None,
        preferred: None,
    });
    assert!(matches!(
        responses.recv_timeout(Duration::from_secs(1)),
        Ok(RenderResponse::Configured { .. })
    ));
    renderer.handle(RenderCommand::Start);
    assert!(renderer.playing);

    renderer.pump();
    // 空环补的是静音，不再推进 `written`（避免卡顿让进度漂移）；这里改为确认新流确实重新写设备。
    let new_stream_writes = controls
        .lock()
        .expect("controls lock")
        .last()
        .expect("新流应当重新打开")
        .write_calls
        .load(Ordering::Relaxed);
    assert!(new_stream_writes > 0, "新流应当重新写设备");
}

/// 设备已经死掉时，渲染循环必须停在下一次 `wait_event` 上，而不是空转刷 CPU。
#[test]
fn the_render_loop_does_not_spin_on_a_dead_device() {
    let controls = Arc::new(Mutex::new(Vec::new()));
    let (commands, command_rx) = crossbeam_channel::bounded(8);
    let (responses, response_rx) = crossbeam_channel::bounded(8);
    let (_ring, _writer, reader) = capstan_audio::SampleRing::new();

    let opener_controls = Arc::clone(&controls);
    let open: OpenStream = Box::new(move |_, _, _| {
        let control = Arc::new(FakeControl::default());
        control.fail_wait.store(true, Ordering::Relaxed);
        control.wait_delay_ms.store(1, Ordering::Relaxed);
        opener_controls
            .lock()
            .expect("controls lock")
            .push(Arc::clone(&control));
        Ok(Box::new(FakeStream { control }) as Box<dyn RenderStream>)
    });

    let render_handle = std::thread::spawn(move || {
        run(command_rx, responses, reader, RenderShared::new(), open);
    });

    commands
        .send(RenderCommand::Configure {
            dop: false,
            request_id: 3,
            device: None,
            preferred: None,
        })
        .expect("渲染线程还在");
    assert!(matches!(
        response_rx.recv_timeout(Duration::from_secs(1)),
        Ok(RenderResponse::Configured { .. })
    ));
    commands.send(RenderCommand::Start).expect("渲染线程还在");
    assert!(matches!(
        response_rx.recv_timeout(Duration::from_secs(1)),
        Ok(RenderResponse::DeviceLost { .. })
    ));

    // 设备已经死了，这一段时间里不该再有任何设备操作。
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(
        control(&controls, 0).wait_calls.load(Ordering::Relaxed),
        1,
        "死设备被反复轮询就是热循环"
    );

    commands
        .send(RenderCommand::Shutdown)
        .expect("渲染线程还在");
    render_handle.join().expect("渲染线程应当退出");
}

#[test]
fn a_fade_lands_exactly_on_its_target() {
    let mut fade = Fade::idle();
    fade.to(0.0, FadeThen::Stop);

    // 时长清零即「立刻走完」，不必在用例里真的等 30ms。
    fade.duration = Duration::ZERO;
    assert_eq!(fade.advance(), FadeThen::Stop);
    assert_eq!(fade.factor, 0.0, "落点必须严格等于目标");

    assert_eq!(fade.advance(), FadeThen::Nothing);
}

#[test]
fn a_fade_in_starts_from_where_the_gain_currently_is() {
    let mut fade = Fade::idle();
    fade.to(0.0, FadeThen::Pause);
    fade.duration = Duration::ZERO;
    fade.advance();

    fade.to(1.0, FadeThen::Nothing);
    assert_eq!(fade.from, 0.0, "应当从当前增益开始爬，而不是跳回 1.0");
    fade.duration = Duration::ZERO;
    fade.advance();
    assert_eq!(fade.factor, 1.0);
}

#[test]
fn a_jump_skips_the_ramp_entirely() {
    let mut fade = Fade::idle();
    fade.to(0.0, FadeThen::Stop);
    fade.jump(1.0);

    assert_eq!(fade.factor, 1.0);
    assert_eq!(fade.advance(), FadeThen::Nothing, "跳变之后不该还挂着动作");
}

#[test]
fn ease_stays_between_the_endpoints() {
    assert_eq!(ease(0.0, 1.0, 0.0), 0.0);
    assert_eq!(ease(0.0, 1.0, 0.5), 0.5);
    assert_eq!(ease(0.0, 1.0, 1.0), 1.0);
    // 进度越界也要夹住。
    assert_eq!(ease(0.0, 1.0, 2.0), 1.0);
    assert_eq!(ease(0.0, 1.0, -1.0), 0.0);
    assert_eq!(ease(1.0, 0.0, 0.25), 0.75);
}

#[test]
fn an_idle_fade_never_reports_an_action() {
    let mut fade = Fade::idle();
    for _ in 0..3 {
        assert_eq!(fade.advance(), FadeThen::Nothing);
    }
    assert_eq!(fade.factor, 1.0);
}

/// 完工按世代判定。换手之后上一代的「写完了」不替新一代作数，作废时不必清标志。
#[test]
fn completion_belongs_to_a_generation_not_to_a_boolean() {
    let shared = RenderShared::new();
    assert!(!shared.producer_done(), "还没起过推送线程，谈不上写完");

    let first = shared.begin_producer();
    assert!(!shared.producer_done(), "刚起的线程还没写完");
    shared.done_flag().store(first, Ordering::Release);
    assert!(shared.producer_done(), "它写完就该报完工");

    // 换手时，上一代的完工标志不能替新一代作数。
    let second = shared.begin_producer();
    assert!(!shared.producer_done(), "新一代还没写完，不能算完工");

    // 上一代晚到的「写完了」记的是旧号，也不该把新一代顶成完工。
    shared.done_flag().store(first, Ordering::Release);
    assert!(!shared.producer_done(), "上一代的完工标志不该替新一代作数");

    shared.done_flag().store(second, Ordering::Release);
    assert!(shared.producer_done());
}

/// Configure 回执必须带回请求号，超时后迟到的旧回执不能被下一次协商误收。
#[test]
fn configure_echoes_its_request_id() {
    let controls = Arc::new(Mutex::new(Vec::new()));
    let (mut renderer, responses) = renderer(opener(Arc::clone(&controls)));
    renderer.handle(RenderCommand::Configure {
        dop: false,
        request_id: 77,
        device: None,
        preferred: None,
    });

    match responses.recv_timeout(Duration::from_secs(1)) {
        Ok(RenderResponse::Configured { request_id, .. }) => {
            assert_eq!(request_id, 77, "回执必须携带本次协商的请求号");
        }
        other => panic!("应当收到带请求号的 Configured，实际 {other:?}"),
    }
}

/// 换曲与 Seek 推进代次后、`Flush` 尚未被渲染线程处理前，旧代次排空不得把新代次误标为已播完。
#[test]
fn stale_drain_before_flush_does_not_mark_new_epoch_finished() {
    let (mut renderer, _responses, _controls) = configured();
    let stale_epoch = renderer.epoch;

    // 模拟旧曲目推送线程已结束且 `DRAIN_LINGER` 倒计时已到期。
    let first_gen = renderer.shared.begin_producer();
    renderer
        .shared
        .done_flag()
        .store(first_gen, Ordering::Release);
    renderer.drain_deadline = Instant::now().checked_sub(Duration::from_secs(1));

    // 控制线程在 `Flush` 被渲染线程消费之前先调用 `begin_flush()`（如 Seek 或换曲）。
    let next_epoch = renderer.shared.begin_flush();
    assert_ne!(next_epoch, stale_epoch);

    // 此时渲染线程尚未处理 `Flush`，仍停留在 `stale_epoch` 并执行排空检查。
    renderer.check_drained();
    assert!(
        !renderer.shared.is_finished(),
        "旧代次排空不得把新代次误标为已播完"
    );
    assert!(
        renderer.release_deadline.is_none(),
        "旧代次被拦截后不应启动设备释放倒计时"
    );

    // 渲染线程消费 `Flush` 后对齐到新代次，此后新曲目真正排空才上报完工。
    renderer.handle(RenderCommand::Flush { epoch: next_epoch });
    assert_eq!(renderer.epoch, next_epoch);
    let second_gen = renderer.shared.begin_producer();
    renderer
        .shared
        .done_flag()
        .store(second_gen, Ordering::Release);
    renderer.drain_deadline = Instant::now().checked_sub(Duration::from_secs(1));

    renderer.check_drained();
    assert!(
        renderer.shared.is_finished(),
        "新代次真正排空后应当正常上报已播完"
    );
    assert!(renderer.release_deadline.is_some());
}

#[test]
fn dop_uses_same_marker_per_frame_and_keeps_phase_across_underruns() {
    let mut marker = 5;
    let mut packed = [0; 6];
    pack_dop(&mut packed, PcmFormat::I24, &[4660., 43981.], &mut marker);
    assert_eq!(packed, [0x34, 0x12, 5, 0xcd, 0xab, 5]);
    let mut wide = [0; 16];
    pack_dop(&mut wide, PcmFormat::I32, &[4660., 43981.], &mut marker);
    assert_eq!(
        wide,
        [
            0, 0x34, 0x12, 250, 0, 0xcd, 0xab, 250, 0, 105, 105, 5, 0, 105, 105, 5
        ]
    );
}
