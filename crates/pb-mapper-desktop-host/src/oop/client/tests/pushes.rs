//! What the worker pushes unasked: units, failures, fresh pictures and the pointer, in order.
use super::*;

/// Protocol 12 over a pipe to a worker serving a pushing encoder: the unit
/// a capture submitted reaches thread C with no drain request, waking it,
/// and the units pending count what the worker's encoder holds and what
/// thread C has not taken, together.
#[test]
fn units_arrive_without_a_drain_request() {
    let probe = Probe::default();
    let journal = pb_mapper_core::test_support::TempPath::new("desktop-oop-push");
    let asked = Arc::new(AtomicUsize::new(0));
    let requests = asked.clone();
    let (mut backend, helper) = synthetic::<true>(
        &probe,
        journal.to_path_buf(),
        |_| None,
        move |_| {
            requests.fetch_add(1, Ordering::SeqCst);
        },
    );
    let waiter = bound(&mut backend);
    let context = backend.context().unwrap();
    backend
        .configure_video(crate::VideoLimits::for_viewer(60.0), 60)
        .unwrap();
    let rate = crate::VideoRate {
        bitrate: crate::qos::ENCODER_BITRATE_MIN,
        pace_fps: 60,
    };
    let before = asked.load(Ordering::SeqCst);
    // The encoder finishes the unit a millisecond after the submit, on a
    // thread of its own.
    let early = backend
        .capture_video(&context, VideoCodec::H264, true, rate)
        .unwrap();
    let unit = match early {
        Some(unit) => unit,
        None => {
            assert_eq!(backend.pending_video(), 1, "the worker's encoder holds it");
            woken(&waiter, || !backend.link.shared.lock().queue.is_empty());
            assert_eq!(backend.pending_video(), 1, "pushed, and not taken yet");
            backend
                .drain_video(&context, Duration::ZERO)
                .unwrap()
                .unwrap()
        }
    };
    assert!(unit.format.keyframe);
    assert_eq!(backend.pending_video(), 0);
    assert_eq!(
        asked.load(Ordering::SeqCst) - before,
        1,
        "the capture alone"
    );
    drop(backend);
    helper.join().unwrap();
}

/// A unit of a desktop thread C no longer expects is dropped as it is
/// taken; the units pending count each record as it comes.
#[test]
fn a_unit_of_another_desktop_is_dropped_and_pending_counts_each_push() {
    let (mut backend, helper) = pushing(|request| {
        let (mut script, pending) = match request {
            Request::Video { .. } => (vec![unit(7, 2, 7), unit(1, 1, 1)], 2),
            Request::Presented { .. } => (vec![unit(1, 1, 2)], 1),
            _ => (vec![], 0),
        };
        script.extend(reply(Response {
            context: Some(desktop()),
            pending,
            ..Response::default()
        }));
        script
    });
    let desktop = desktop();
    // The capture's answer says the encoder holds two, after the units
    // pushed before it: the stale one goes, and the current one is taken.
    let taken = backend
        .capture_video(&desktop, VideoCodec::H264, false, rate())
        .unwrap();
    assert_eq!(taken.unwrap().bytes, [1]);
    assert_eq!(backend.pending_video(), 2);
    // One more pushed, and one left in the encoder.
    backend.presented(&desktop).unwrap();
    assert_eq!(backend.pending_video(), 2);
    let next = backend.drain_video(&desktop, Duration::ZERO).unwrap();
    assert_eq!(next.unwrap().bytes, [2]);
    assert_eq!(backend.pending_video(), 1);
    // Taken for a desktop of another generation, the next is dropped.
    backend.presented(&desktop).unwrap();
    assert_eq!(backend.pending_video(), 2);
    let other = DesktopContext {
        generation: 2,
        ..desktop.clone()
    };
    assert!(
        backend
            .drain_video(&other, Duration::ZERO)
            .unwrap()
            .is_none()
    );
    assert_eq!(backend.pending_video(), 1);
    drop(backend);
    helper.join().unwrap();
}

/// A failure the worker's encoder met is taken in the units' order, of the
/// kind the worker gave it.
#[test]
fn a_pushed_failure_is_taken_in_order() {
    let failure = FailureKind::EncoderFailed {
        codec: VideoCodec::H264,
    };
    let (mut backend, helper) = pushing(move |request| {
        let mut script = vec![];
        if matches!(request, Request::Presented { .. }) {
            script.push(unit(1, 1, 1));
            let failed = Record::Failed {
                error: "hardware video encoder stalled".into(),
                failure: Some(failure),
                pending: 0,
            };
            script.push((failed, None));
        }
        script.extend(reply(Response {
            context: Some(desktop()),
            ..Response::default()
        }));
        script
    });
    let desktop = desktop();
    backend.presented(&desktop).unwrap();
    assert_eq!(backend.pending_video(), 2);
    let first = backend.drain_video(&desktop, Duration::ZERO).unwrap();
    assert_eq!(first.unwrap().bytes, [1]);
    let failed = backend
        .drain_video(&desktop, Duration::ZERO)
        .map(|_| ())
        .unwrap_err();
    assert_eq!(crate::failure_kind(&failed), Some(failure));
    assert_eq!(backend.pending_video(), 0);
    drop(backend);
    helper.join().unwrap();
}

/// Answers and pushes are kept in the order the worker wrote them: a unit
/// pushed before a capture's answer goes before the one the answer carries;
/// a pointer pushed before an answer that observed the pointer gives way to
/// it, and one pushed after it replaces it; a fresh picture told before a
/// capture's answer is the one that capture took, and only one told after
/// it wants the armed tick.
#[test]
fn replies_and_pushes_keep_their_order() {
    let presented = Arc::new(AtomicUsize::new(0));
    let (mut backend, helper) = pushing(move |request| {
        let fresh = || {
            let fresh = Record::Fresh {
                presented_ago_us: None,
                presented_count: None,
            };
            (fresh, None)
        };
        match request {
            Request::Video { .. } => {
                let answer = Response {
                    context: Some(desktop()),
                    video: Some(crate::VideoFormat::default()),
                    submitted: Some(false),
                    ..Response::default()
                };
                vec![
                    unit(1, 1, 1),
                    fresh(),
                    (Record::Reply(Box::new(answer)), Some(vec![2])),
                ]
            }
            Request::Context {} => {
                let answer = Response {
                    context: Some(desktop()),
                    cursor: Some(CursorPosition {
                        x: 1,
                        y: 1,
                        visible: true,
                    }),
                    ..Response::default()
                };
                let mut script = vec![pointer(5, 5)];
                script.extend(reply(answer));
                script
            }
            Request::Presented { .. } => {
                let first = presented.fetch_add(1, Ordering::SeqCst) == 0;
                let mut script = if first { vec![] } else { vec![fresh()] };
                script.extend(reply(Response {
                    context: Some(desktop()),
                    ..Response::default()
                }));
                // After the first answer: in before the second.
                if first {
                    script.push(pointer(6, 6));
                }
                script
            }
            _ => reply(Response::default()),
        }
    });
    let desktop = desktop();
    let taken = backend
        .capture_video(&desktop, VideoCodec::H264, false, rate())
        .unwrap();
    assert_eq!(taken.unwrap().bytes, [1]);
    let next = backend.drain_video(&desktop, Duration::ZERO).unwrap();
    assert_eq!(next.unwrap().bytes, [2]);
    // Armed, and the fresh picture told before the answer is spent.
    assert!(!backend.submitted_video());
    assert!(backend.capture_idle_until(None).is_some());
    backend.context().unwrap();
    let at = |backend: &mut RemoteBackend| backend.cursor(&desktop).unwrap().unwrap().x;
    assert_eq!(at(&mut backend), 1);
    backend.presented(&desktop).unwrap();
    assert!(backend.capture_idle_until(None).is_some());
    // The pointer pushed after the first answer, and the fresh picture
    // before the second, are in once the second is.
    backend.presented(&desktop).unwrap();
    assert_eq!(at(&mut backend), 6);
    assert_eq!(backend.capture_idle_until(None), None);
    drop(backend);
    helper.join().unwrap();
}

/// Protocol 12 over a pipe to a worker serving a display whose source dates
/// its pictures: a capture that found nothing new leaves the tick armed,
/// and the worker tells thread C, waking it, once a picture is presented;
/// the capture that takes it dates it by when the display presented it.
#[test]
fn a_fresh_picture_is_told_for_an_armed_tick_and_dated() {
    let probe = Probe::default();
    probe.date(60.0, Instant::now(), Arc::new(Instant::now));
    let journal = pb_mapper_core::test_support::TempPath::new("desktop-oop-fresh");
    let (mut backend, helper) = synthetic::<true>(&probe, journal.to_path_buf(), |_| None, |_| {});
    let waiter = bound(&mut backend);
    let context = backend.context().unwrap();
    backend
        .configure_video(crate::VideoLimits::for_viewer(60.0), 60)
        .unwrap();
    let rate = crate::VideoRate {
        bitrate: crate::qos::ENCODER_BITRATE_MIN,
        pace_fps: 60,
    };
    backend
        .capture_video(&context, VideoCodec::H264, true, rate)
        .unwrap();
    assert!(!backend.submitted_video(), "nothing presented yet");
    assert!(backend.capture_idle_until(None).is_some());
    probe.land(Instant::now());
    woken(&waiter, || backend.capture_idle_until(None).is_none());
    // Its unit is pushed after the answer: the capture may hand it over
    // already, or a drain once it is in.
    let mut unit = backend
        .capture_video(&context, VideoCodec::H264, true, rate)
        .unwrap();
    assert!(backend.submitted_video());
    let (present, _) = probe.takes()[0];
    let picture = backend.submitted_picture().unwrap();
    assert_eq!(picture.presents, 1);
    assert!(
        picture.at >= present && picture.at < present + Duration::from_millis(500),
        "{:?} after the present",
        picture.at.saturating_duration_since(present)
    );
    // Spent: the next tick captures.
    assert_eq!(backend.capture_idle_until(None), None);
    woken(&waiter, || {
        if unit.is_none() {
            unit = backend.drain_video(&context, Duration::ZERO).unwrap();
        }
        unit.is_some()
    });
    assert!(unit.is_some_and(|unit| unit.format.keyframe));
    drop(backend);
    helper.join().unwrap();
}

/// While thread C streams, the worker pushes the pointer as it moves, with
/// no request, and a change wakes thread C, which samples it at once;
/// binding turns the stream on, and pausing every viewer turns it off,
/// pushing nothing, and on again, once per change.
#[test]
fn pointer_pushes_arrive_while_streaming() {
    let probe = Probe::default();
    let journal = pb_mapper_core::test_support::TempPath::new("desktop-oop-pointer");
    let streams = Arc::new(Mutex::new(Vec::new()));
    let seen = streams.clone();
    let (mut backend, helper) = synthetic::<false>(
        &probe,
        journal.to_path_buf(),
        |_| None,
        move |request| {
            if let Request::Stream { on } = request {
                seen.lock().push(*on);
            }
        },
    );
    let display = Probe::display();
    probe.point(display.x + 5, 7);
    let context = backend.context().unwrap();
    let waiter = bound(&mut backend);
    let at = |backend: &mut RemoteBackend| {
        backend
            .cursor(&context)
            .unwrap()
            .map(|cursor| (cursor.x, cursor.y))
    };
    assert_eq!(at(&mut backend), Some((5, 7)));
    probe.point(display.x + 9, 3);
    woken(&waiter, || backend.cursor_changed());
    assert_eq!(at(&mut backend), Some((9, 3)));
    assert!(!backend.cursor_changed(), "read");
    probe.point(display.x + 2, 2);
    woken(&waiter, || at(&mut backend) == Some((2, 2)));
    backend.video_paused(true);
    // Paused: nothing pushed, nothing woken, however far the pointer goes.
    waiter.wait(Instant::now()).unwrap();
    probe.point(display.x + 4, 4);
    let paused = Instant::now() + 4 * crate::worker::CURSOR_INTERVAL;
    assert!(!waiter.wait(paused).unwrap());
    assert_eq!(at(&mut backend), Some((2, 2)));
    backend.video_paused(false);
    backend.video_paused(false);
    woken(&waiter, || at(&mut backend) == Some((4, 4)));
    assert_eq!(*streams.lock(), [true, false, true]);
    drop(backend);
    helper.join().unwrap();
}

/// The worker pushes a reading that differs from the pointer the host
/// holds, which an answer may have set: an input's answer reports the move
/// it applied, and a pointer the system then put back where the worker last
/// pushed it is pushed again.
#[test]
fn a_pointer_back_where_it_was_pushed_is_pushed_after_an_answer() {
    let probe = Probe::default();
    let journal = pb_mapper_core::test_support::TempPath::new("desktop-oop-pointer-back");
    let (mut backend, helper) = synthetic::<false>(&probe, journal.to_path_buf(), |_| None, |_| {});
    let display = Probe::display();
    probe.point(display.x + 5, 7);
    let context = backend.context().unwrap();
    let waiter = bound(&mut backend);
    let at = |backend: &mut RemoteBackend| {
        backend
            .cursor(&context)
            .unwrap()
            .map(|cursor| (cursor.x, cursor.y))
    };
    probe.point(display.x + 9, 3);
    woken(&waiter, || at(&mut backend) == Some((9, 3)));
    backend
        .input_in_context(&context, &Input::Move { x: 20, y: 20 })
        .unwrap();
    assert_eq!(at(&mut backend), Some((20, 20)), "as the input left it");
    // The system stops the move short, where the pointer was.
    probe.point(display.x + 9, 3);
    woken(&waiter, || at(&mut backend) == Some((9, 3)));
    drop(backend);
    helper.join().unwrap();
}

/// A resume captures at its first tick: the worker dropped the arming of
/// the capture before the pause, a keyframe's included, and tells of none.
#[test]
fn a_resume_drops_the_arming_of_the_capture_before_the_pause() {
    let (mut backend, helper) = remote(|request| Response {
        context: Some(desktop()),
        submitted: matches!(request, Request::Video { .. }).then_some(false),
        ..Response::default()
    });
    let _waiter = bound(&mut backend);
    backend
        .capture_video(&desktop(), VideoCodec::H264, true, rate())
        .unwrap();
    let now = Instant::now();
    assert!(
        backend
            .capture_idle_until(Some(now))
            .is_some_and(|until| until > now)
    );
    backend.video_paused(true);
    backend.video_paused(false);
    assert_eq!(backend.capture_idle_until(Some(now)), None);
    drop(backend);
    helper.join().unwrap();
}

/// `ConfigureVideo` keeps what the worker pushed only when its answer says
/// its encoder stayed open (`retuned: Some(true)`); whenever the worker
/// drops its encoder (unchanged limits, changed size limits, or an encoder
/// such as Windows' that does not retune), queued units go with it.
#[test]
fn a_rebuilt_encoder_drops_what_the_worker_pushed() {
    let retune = Arc::new(AtomicBool::new(false));
    let retuned = retune.clone();
    let (mut backend, helper) = pushing(move |request| {
        let mut script = vec![];
        if matches!(request, Request::Presented { .. }) {
            script.extend([unit(1, 0, 1), unit(1, 0, 2)]);
        }
        script.extend(reply(Response {
            context: Some(desktop()),
            retuned: matches!(request, Request::ConfigureVideo { .. })
                .then(|| retuned.load(Ordering::SeqCst))
                .filter(|kept| *kept),
            ..Response::default()
        }));
        script
    });
    let desktop = desktop();
    let (sixty, thirty, smaller) = (
        crate::VideoLimits::for_viewer(60.0),
        crate::VideoLimits::for_viewer(30.0),
        crate::VideoLimits {
            max_width: 32,
            max_height: 32,
            max_fps: 60,
        },
    );
    backend.configure_video(sixty, 60).unwrap();
    backend.presented(&desktop).unwrap();
    assert_eq!(backend.pending_video(), 2);
    retune.store(true, Ordering::SeqCst);
    backend.configure_video(thirty, 30).unwrap();
    assert_eq!(
        backend.pending_video(),
        2,
        "a retuned encoder keeps its units"
    );
    retune.store(false, Ordering::SeqCst);
    backend.configure_video(smaller, 60).unwrap();
    assert_eq!(
        backend.pending_video(),
        0,
        "a rebuilt encoder drops its units"
    );
    assert!(
        backend
            .drain_video(&desktop, Duration::ZERO)
            .unwrap()
            .is_none()
    );
    drop(backend);
    helper.join().unwrap();
}

/// A `Record::Pending` lowers what the worker's encoder holds when an output
/// is discarded without producing a unit, waking thread C once space opens.
#[test]
fn a_pending_push_lowers_the_reported_depth_and_wakes_thread_c() {
    let (mut backend, helper) = pushing(|request| match request {
        Request::Video { .. } => vec![
            (
                Record::Reply(Box::new(Response {
                    context: Some(desktop()),
                    submitted: Some(true),
                    pending: 4,
                    ..Response::default()
                })),
                Some(vec![]),
            ),
            (Record::Pending { pending: 1 }, None),
        ],
        _ => reply(Response {
            context: Some(desktop()),
            ..Response::default()
        }),
    });
    let waiter = bound(&mut backend);
    backend
        .capture_video(&desktop(), VideoCodec::H264, false, rate())
        .unwrap();
    woken(&waiter, || backend.pending_video() == 1);
    drop(backend);
    helper.join().unwrap();
}
