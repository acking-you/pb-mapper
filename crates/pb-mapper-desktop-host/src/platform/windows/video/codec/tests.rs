use super::*;

#[test]
fn gop_is_trusted_only_when_read_back_unchanged() {
    // An encoder that accepts every value and holds `holds(value)`.
    let gop_with = |holds: fn(u32) -> u32| {
        let held = std::cell::Cell::new(0);
        pick_gop(
            |gop| {
                held.set(holds(gop));
                true
            },
            || Some(held.get()),
        )
    };
    assert_eq!(gop_with(|gop| gop), u32::MAX);
    assert_eq!(gop_with(|gop| gop.min(65_535)), 65_535);
    // Clamped below every candidate: report the clamp, not a candidate.
    assert_eq!(gop_with(|gop| gop.min(300)), 300);
    // Nothing reads back: unknown, never assumed endless.
    assert_eq!(pick_gop(|_| true, || None), 0);
}

/// High comes first only where nothing rules it out: Baseline asked
/// for, a High encoder of this process that reordered, or an encoder
/// that implements the B-frame count and did not take 0. One that does
/// not implement it relies on the low-latency mode and the per-output
/// check, as H.265 does. Baseline always ends the list.
#[test]
fn h264_is_high_only_where_nothing_rules_it_out() {
    use BFrames::{Off, On, Unsupported};
    use H264Profile::{Base, High};
    let cases = [
        (High, false, Off, &H264_HIGH[..]),
        (High, false, Unsupported, &H264_HIGH),
        (High, false, On, &H264_BASE),
        (High, true, Off, &H264_BASE),
        (High, true, Unsupported, &H264_BASE),
        (High, true, On, &H264_BASE),
        (Base, false, Off, &H264_BASE),
        (Base, false, Unsupported, &H264_BASE),
        (Base, true, On, &H264_BASE),
    ];
    for (requested, high_failed, b_frames, expected) in cases {
        let picked = pick_h264_profile(requested, high_failed, b_frames);
        assert_eq!(picked, expected, "{requested:?} {high_failed} {b_frames:?}");
        assert_eq!(picked.last(), Some(&eAVEncH264VProfile_Base));
    }
    assert_eq!(
        H264_HIGH.map(|profile| profile.0),
        [257, 100, 66],
        "Constrained High, High, Baseline"
    );
}

/// A High encoder's failure turns High off once, and every later pick
/// is Baseline, whatever the encoder says of B-frames; an activation
/// that failed before its High types were taken is no such failure.
#[test]
fn a_failure_in_high_leaves_every_later_h264_encoder_in_baseline() {
    let latch = AtomicBool::new(false);
    assert_eq!(
        pick_h264_profile(
            H264Profile::High,
            latch.load(Ordering::Acquire),
            BFrames::Off
        ),
        &H264_HIGH
    );
    assert!(turn_high_off(&latch, "encoder", &"would not start"));
    assert!(!turn_high_off(&latch, "encoder", &"stalled"), "only once");
    for b_frames in [BFrames::Off, BFrames::Unsupported] {
        assert_eq!(
            pick_h264_profile(H264Profile::High, latch.load(Ordering::Acquire), b_frames),
            &H264_BASE
        );
    }
    let refused = Refused::from(error("output media type"));
    assert!(!refused.in_high);
}

/// A Media Foundation event queue standing in for an encoder's event
/// generator: hardware MFTs queue their events on one.
struct Queue(IMFMediaEventQueue);
// SAFETY: as `Generator`'s: the queue is free-threaded, and the test's
// threads joined the multithreaded apartment.
unsafe impl Send for Queue {}
impl EventSource for Queue {
    fn next_event(&self) -> windows::core::Result<IMFMediaEvent> {
        // SAFETY: a COM call on an interface this thread holds; 0 waits.
        unsafe { self.0.GetEvent(0) }
    }
}

fn send(events: &IMFMediaEventQueue, kind: MF_EVENT_TYPE, status: windows::core::HRESULT) {
    // SAFETY: a COM call on an interface this thread holds; the GUID
    // outlives it.
    unsafe {
        events.QueueEventParamUnk(
            kind.0 as u32,
            &GUID::zeroed(),
            status,
            None::<&windows::core::IUnknown>,
        )
    }
    .unwrap();
}

/// One event as an encoder queues it, taken from a queue of its own.
fn event(kind: MF_EVENT_TYPE, status: windows::core::HRESULT) -> IMFMediaEvent {
    // SAFETY: COM calls on a queue this thread made and holds.
    let queue = unsafe { MFCreateEventQueue() }.unwrap();
    send(&queue, kind, status);
    let event = unsafe { queue.GetEvent(MF_EVENT_FLAG_NO_WAIT.0) }.unwrap();
    unsafe { queue.Shutdown() }.unwrap();
    event
}

/// Until `done` holds, for at most 5 s.
fn until(done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "timed out");
        std::thread::yield_now();
    }
}

/// Counting decides each wake: every output wakes thread C, and an
/// input request only while thread C waits for one, which it then no
/// longer does. A failed event, and more than the encoder may announce,
/// are its failure.
#[test]
fn each_output_and_an_awaited_input_request_wake_thread_c() {
    use windows::Win32::Foundation::{E_FAIL, S_OK};
    if !crate::platform::windows::mf::media_foundation() {
        return;
    }
    let _runtime = super::super::Runtime::new().unwrap();
    let counts = Events::new();
    let mut seq = 0;
    let need_input = || counts.need_input.load(Ordering::SeqCst);
    let have_output = || counts.have_output.load(Ordering::Acquire);

    // Nobody waits for the request: counted, and no wake.
    let observed = counts.observe(&event(METransformNeedInput, S_OK), &mut seq);
    assert!(!observed.unwrap());
    assert_eq!(need_input(), 1);
    // Thread C waits for the next one: it is woken, and waits no more.
    counts.awaiting_input.store(true, Ordering::SeqCst);
    let observed = counts.observe(&event(METransformNeedInput, S_OK), &mut seq);
    assert!(observed.unwrap());
    assert_eq!(need_input(), 2);
    assert!(!counts.awaiting_input.load(Ordering::SeqCst));
    // Every output wakes thread C, and is numbered for its time.
    let observed = counts.observe(&event(METransformHaveOutput, S_OK), &mut seq);
    assert!(observed.unwrap());
    assert_eq!((have_output(), seq), (1, 1));
    // Any other event is neither counted nor woken for.
    let observed = counts.observe(&event(METransformDrainComplete, S_OK), &mut seq);
    assert!(!observed.unwrap());
    assert_eq!((need_input(), have_output(), seq), (2, 1, 1));

    let observed = counts.observe(&event(METransformHaveOutput, E_FAIL), &mut seq);
    assert!(matches!(observed, Err(Fault::Failed(_))));
    assert_eq!(have_output(), 1, "a failed event counts for nothing");
    for _ in 1..MAX_IN_FLIGHT {
        let observed = counts.observe(&event(METransformHaveOutput, S_OK), &mut seq);
        assert!(observed.unwrap());
    }
    let observed = counts.observe(&event(METransformHaveOutput, S_OK), &mut seq);
    assert!(matches!(observed, Err(Fault::Overflow)));
    for _ in 2..MAX_INPUT_REQUESTS {
        let observed = counts.observe(&event(METransformNeedInput, S_OK), &mut seq);
        assert!(!observed.unwrap());
    }
    let observed = counts.observe(&event(METransformNeedInput, S_OK), &mut seq);
    assert!(matches!(observed, Err(Fault::Overflow)));
}

/// The watcher counts what the encoder queues and wakes thread C for
/// it, and ends, with its pending wait and without a wake, when the
/// encoder shuts down. A failed event, more outputs than may be in
/// flight and a shutdown nobody asked for each fail the encoder, wake
/// thread C and end the watcher too.
#[test]
fn the_watcher_wakes_thread_c_and_ends_when_the_encoder_shuts_down() {
    use windows::Win32::Foundation::{E_FAIL, S_OK};
    if !crate::platform::windows::mf::media_foundation() {
        return;
    }
    let _runtime = super::super::Runtime::new().unwrap();
    let soon = || Instant::now() + Duration::from_secs(5);
    let watch = |events: &IMFMediaEventQueue, wake: &super::super::EncoderWake| {
        let counts = Arc::new(Events::new());
        let source = Queue(events.clone());
        let watcher = Watcher::spawn(source, counts.clone(), wake.waker().clone()).unwrap();
        (counts, watcher)
    };

    let wake = super::super::EncoderWake::new().unwrap();
    let events = unsafe { MFCreateEventQueue() }.unwrap();
    let (counts, watcher) = watch(&events, &wake);
    // Thread C waits for a request before the encoder makes any, so the
    // request's is the only wake there can be.
    counts.awaiting_input.store(true, Ordering::SeqCst);
    send(&events, METransformNeedInput, S_OK);
    assert!(wake.wait(soon()).unwrap());
    assert_eq!(counts.need_input.load(Ordering::SeqCst), 1);
    send(&events, METransformHaveOutput, S_OK);
    assert!(wake.wait(soon()).unwrap());
    assert_eq!(counts.have_output.load(Ordering::Acquire), 1);
    // Not needed for the outcome, which is the same either way: give the
    // watcher time to be waiting again when the encoder shuts down.
    std::thread::sleep(Duration::from_millis(20));
    counts.stopping.store(true, Ordering::Release);
    unsafe { events.Shutdown() }.unwrap();
    assert!(watcher.join(), "the shutdown ended the wait");
    counts.check().unwrap();
    assert!(
        !wake.wait(Instant::now()).unwrap(),
        "a shutdown asked for wakes nothing"
    );

    let failures: [&dyn Fn(&IMFMediaEventQueue); 3] = [
        &|events: &IMFMediaEventQueue| send(events, METransformHaveOutput, E_FAIL),
        &|events: &IMFMediaEventQueue| {
            for _ in 0..=MAX_IN_FLIGHT {
                send(events, METransformHaveOutput, S_OK);
            }
        },
        &|events: &IMFMediaEventQueue| unsafe { events.Shutdown() }.unwrap(),
    ];
    for fail in failures {
        // A wake of its own, which no earlier case's wake can satisfy.
        let wake = super::super::EncoderWake::new().unwrap();
        let events = unsafe { MFCreateEventQueue() }.unwrap();
        let (counts, watcher) = watch(&events, &wake);
        fail(&events);
        assert!(wake.wait(soon()).unwrap());
        until(|| counts.check().is_err());
        assert!(watcher.join());
    }
}
