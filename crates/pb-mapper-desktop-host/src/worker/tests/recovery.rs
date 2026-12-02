//! Codec switches, IDRs, failing captures and rebuilt sources.
use super::*;

#[test]
fn switching_codec_discards_inflight_output_before_the_next_drain() {
    let mut h = Harness::new(false, None);
    *h.fake.latency.lock() = Duration::from_millis(5);
    h.step();
    assert_eq!(h.fake.pending_video(), 1);
    h.engine.room.set_codec(VideoCodec::Jpeg);
    *h.now.lock() += Duration::from_millis(6);
    h.step();
    assert_eq!(h.fake.pending_video(), 0);
    assert!(h.sent().is_empty());
    h.run(Duration::from_millis(40), false);
    let frames = h.sent();
    assert!(frames[0].keyframe);
    assert!(frames.iter().all(|unit| unit.codec == VideoCodec::Jpeg));
}

#[test]
fn an_idr_slower_than_a_tick_is_asked_for_once() {
    let mut h = Harness::new(true, None);
    // An IDR spends 40 ms in the encoder, over two ticks at 60 fps.
    *h.fake.latency.lock() = Duration::from_millis(40);
    let keyframes = |h: &Harness| h.captures().iter().filter(|capture| capture.1).count();
    h.run(Duration::from_millis(300), true);
    assert_eq!(keyframes(&h), 1, "the new encoder's IDR");
    // A forced IDR, and a requested one, are each asked for once.
    h.send(LaneCommand::Control { enabled: true });
    h.run(Duration::from_millis(300), true);
    assert_eq!(keyframes(&h), 2);
    h.shared
        .idr
        .lock()
        .request(IdrReason::Viewer(KeyframeReason::Gap));
    h.run(Duration::from_millis(500), true);
    assert_eq!(keyframes(&h), 3);
}

#[test]
fn a_capture_that_keeps_failing_is_retried_every_unavailable_retry() {
    let mut h = Harness::new(true, None);
    h.run(Duration::from_millis(100), true);
    let generation = h.state().record.generation;
    h.fake.fail_capture.store(true, Ordering::SeqCst);
    let before = h.captures().len();
    h.published.clear();
    h.run(Duration::from_secs(1), true);
    // One retry at once, since a failure while streaming may be a desktop
    // switch, then one every 200 ms, never at the capture pace. Only the
    // first failure starts a new generation, and no retry shows as
    // recovered.
    let attempts = h.captures().len() - before;
    assert!((5..=7).contains(&attempts), "{attempts} captures in 1 s");
    let failing = h.state().record;
    assert_eq!(failing.state, SessionState::CaptureUnavailable);
    assert_eq!(failing.generation, generation + 1);
    assert!(!h.published.contains(&SessionState::Connecting));

    h.fake.fail_capture.store(false, Ordering::SeqCst);
    h.run(Duration::from_millis(300), true);
    assert_eq!(h.state().record.state, SessionState::Streaming);
}

#[tokio::test]
async fn unavailable_backend_reports_failure_and_stops() {
    let shared = session(false);
    // A backend that cannot be built describes nothing, and says so at once
    // rather than when the host stops waiting.
    let mut prepared = prepare(|| Err::<Fake, _>(error("desktop is locked")), true);
    let asked = Instant::now();
    let described = tokio::time::timeout(Duration::from_secs(5), &mut prepared.description).await;
    assert!(matches!(described, Ok(Err(_))));
    assert!(asked.elapsed() < Duration::from_secs(2));
    let mut worker = prepared.start(shared.clone(), config(None));
    let exit = tokio::time::timeout(Duration::from_secs(2), worker.exited())
        .await
        .unwrap();
    assert!(matches!(exit, WorkerExit::CaptureFailed(message) if message.contains("locked")));
    let state = shared.state.borrow().record.clone();
    assert_eq!(state.state, SessionState::CaptureUnavailable);
    assert!(state.message.contains("locked"));
}

/// A viewer joining, pausing or resuming that changes only the frame-rate
/// limit keeps the capture source, with an IDR for each change; a smaller
/// size builds another.
#[test]
fn a_frame_rate_change_keeps_the_source_and_a_size_change_rebuilds_it() {
    let mut h = Synth::<false>::new(None);
    h.run(Duration::from_millis(100));
    assert_eq!(h.probe.opened(), 1);
    let watcher = h.join(VideoLimits {
        max_fps: 30,
        ..LIMITS
    });
    h.run(Duration::from_millis(100));
    assert_eq!(h.engine.limits.max_fps, 30);
    assert_eq!(h.probe.opened(), 1);
    // The watcher pausing gives the frame rate back, and resuming takes it
    // again, each time without a new source.
    for _ in 0..3 {
        watcher.targets.paused.store(true, Ordering::Release);
        let sent = h.run(Duration::from_millis(400));
        assert_eq!(h.engine.limits, LIMITS);
        assert_eq!(h.probe.opened(), 1);
        assert!(sent.iter().any(|unit| unit.keyframe));
        watcher.targets.paused.store(false, Ordering::Release);
        let sent = h.run(Duration::from_millis(400));
        assert_eq!(h.engine.limits.max_fps, 30);
        assert_eq!(h.probe.opened(), 1);
        assert!(sent.iter().any(|unit| unit.keyframe));
    }

    h.join(VideoLimits {
        max_width: 32,
        max_height: 24,
        ..LIMITS
    });
    h.run(Duration::from_millis(100));
    assert_eq!(h.engine.limits.max_width, 32);
    assert_eq!(h.probe.opened(), 2);
}

/// A recovery builds a fresh capture source, as the backend contract asks,
/// also when the viewers' limits changed only their frame rate while capture
/// was unavailable, which outside an outage keeps the source.
#[test]
fn a_recovery_builds_a_new_source_even_after_a_frame_rate_change_meanwhile() {
    let mut h = Synth::<false>::new(None);
    h.run(Duration::from_millis(100));
    assert_eq!(h.probe.opened(), 1);
    // The display goes away and comes back with the same limits.
    h.probe.lose(true);
    h.run(Duration::from_millis(300));
    assert!(h.engine.unavailable.is_some());
    h.probe.lose(false);
    h.run(Duration::from_millis(300));
    assert!(h.engine.unavailable.is_none());
    assert_eq!(h.probe.opened(), 2);

    // Again, with a watcher at a lower frame rate joining meanwhile.
    h.probe.lose(true);
    h.run(Duration::from_millis(300));
    assert!(h.engine.unavailable.is_some());
    h.join(VideoLimits {
        max_fps: 30,
        ..LIMITS
    });
    h.run(Duration::from_millis(300));
    assert_eq!(h.engine.limits.max_fps, 30);
    h.probe.lose(false);
    let sent = h.run(Duration::from_millis(300));
    assert!(h.engine.unavailable.is_none());
    assert_eq!(h.probe.opened(), 3);
    assert!(sent.first().is_some_and(|unit| unit.keyframe));
}
