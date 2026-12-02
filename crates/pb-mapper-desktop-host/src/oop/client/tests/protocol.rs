//! What crosses the helper pipe, version by version, and what an answer means.
use super::*;

/// The desktop kind crosses the pipe as it always did.
#[test]
fn the_desktop_kind_crosses_the_pipe_as_its_string() {
    let secure = DesktopContext {
        desktop: crate::DesktopKind::Secure,
        ..desktop()
    };
    assert_eq!(
        serde_json::to_string(&secure).unwrap(),
        r#"{"display":{"id":1,"name":"helper","x":0,"y":0,"width":64,"height":64},"generation":1,"desktop":"secure"}"#
    );
    let ordinary: DesktopContext = serde_json::from_str(
        r#"{"display":{"id":1,"name":"helper","x":0,"y":0,"width":64,"height":64},"generation":1,"desktop":"ordinary"}"#,
    )
    .unwrap();
    assert_eq!(ordinary, desktop());
}

/// Protocol 8 over a pipe to a worker serving a synthetic display: its
/// `Start` answer says what it can do, H.265 is asked only for a viewer
/// that decodes it, the pointer's shape crosses once per new shape, its
/// modes cross, a change and its restore apply there, and a failure reads
/// back as the kind the worker gave it.
#[test]
fn protocol_8_carries_caps_shapes_modes_and_failure_kinds() {
    let _modes = crate::platform::synthetic::DISPLAY_MODES.blocking_lock();
    let (probe, modes) = Probe::with_modes();
    let journal = pb_mapper_core::test_support::TempPath::new("desktop-oop");
    let asked_h265 = Arc::new(AtomicUsize::new(0));
    let asked_shape = Arc::new(AtomicUsize::new(0));
    let (asked, asked_for_shape) = (asked_h265.clone(), asked_shape.clone());
    let (mut backend, helper) = synthetic::<false>(
        &probe,
        journal.to_path_buf(),
        |_| None,
        move |request| {
            if matches!(request, Request::H265 {}) {
                asked.fetch_add(1, Ordering::SeqCst);
            }
            if matches!(request, Request::CursorShape {}) {
                asked_for_shape.fetch_add(1, Ordering::SeqCst);
            }
        },
    );
    let described = backend.describe(false).unwrap();
    assert!(described.caps.display_modes && !described.caps.h265);
    assert_eq!(described.caps.os, Some(crate::HostOs::Linux));
    assert_eq!(asked_h265.load(Ordering::SeqCst), 0);
    backend.describe(true).unwrap();
    assert_eq!(asked_h265.load(Ordering::SeqCst), 1);
    assert!(described.caps.cursor_shapes);

    // The first ask turns the worker's shape reads on; after it, only a
    // newer shape crosses again. A pointer on another display is not read:
    // its shape crosses once it is back on the shared one.
    let display = Probe::display();
    probe.point(display.x - 1, 1);
    let shape = |kind| crate::CursorShape::new(kind, 2, 2, (1, 1), vec![3; 16]).unwrap();
    probe.set_shape(shape(crate::CursorKind::Ibeam));
    let context = backend.context().unwrap();
    assert_eq!(backend.cursor_shape(&context).unwrap(), None);
    probe.point(display.x + 1, 1);
    backend.context().unwrap();
    assert_eq!(
        backend.cursor_shape(&context).unwrap(),
        Some(shape(crate::CursorKind::Ibeam))
    );
    backend.context().unwrap();
    assert_eq!(backend.cursor_shape(&context).unwrap(), None);
    probe.set_shape(shape(crate::CursorKind::Custom));
    backend.context().unwrap();
    assert_eq!(
        backend.cursor_shape(&context).unwrap(),
        Some(shape(crate::CursorKind::Custom))
    );
    assert_eq!(asked_shape.load(Ordering::SeqCst), 3);

    let context = backend.context().unwrap();
    let listed = backend.display_modes(&context).unwrap().unwrap();
    assert_eq!(listed.supported, modes);
    backend.set_display_mode(&context, modes[1]).unwrap();
    assert_eq!(backend.display().unwrap().width, modes[1].width);
    assert!(backend.restore_display_mode().unwrap());
    assert_eq!(backend.display().unwrap().width, Probe::display().width);

    probe.lose(true);
    let lost = backend.context().unwrap_err();
    assert_eq!(
        crate::failure_kind(&lost),
        Some(crate::FailureKind::DisplayLost)
    );
    drop(backend);
    helper.join().unwrap();
}

/// Protocol 10 over a pipe to a worker serving a synthetic display: a
/// capture that found nothing new says so, and leaves thread C's tick
/// armed, while what the encoder finished still reaches thread C.
#[test]
fn protocol_10_says_when_a_capture_found_nothing_new() {
    let probe = Probe::default();
    let journal = pb_mapper_core::test_support::TempPath::new("desktop-oop-still");
    let (mut backend, helper) = synthetic::<false>(&probe, journal.to_path_buf(), |_| None, |_| {});
    let context = backend.context().unwrap();
    backend
        .configure_video(crate::VideoLimits::for_viewer(60.0), 60)
        .unwrap();
    let rate = crate::VideoRate {
        bitrate: crate::qos::ENCODER_BITRATE_MIN,
        pace_fps: 60,
    };
    let capture = |backend: &mut RemoteBackend| {
        let unit = backend
            .capture_video(&context, crate::VideoCodec::H264, false, rate)
            .unwrap();
        (usize::from(unit.is_some()), backend.submitted_video())
    };
    let (first, submitted) = capture(&mut backend);
    assert!(submitted);
    probe.still(true);
    let (second, submitted) = capture(&mut backend);
    assert!(!submitted);
    // The first capture's unit, which the worker pushed before the second
    // capture's answer: handed over by a capture, or waiting to be drained.
    let mut units = first + second;
    while backend.pending_video() > 0 {
        let drained = backend.drain_video(&context, Duration::ZERO).unwrap();
        units += usize::from(drained.is_some());
    }
    assert_eq!(units, 1);
    // A drain says nothing of a tick.
    assert!(!backend.submitted_video());
    probe.still(false);
    let (_, submitted) = capture(&mut backend);
    assert!(submitted);
    drop(backend);
    helper.join().unwrap();
}

/// `submitted` crosses only when false: a capture whose answer has none
/// spent the tick.
#[test]
fn an_absent_submitted_means_the_tick_was_spent() {
    assert!(
        !serde_json::to_string(&Response::default())
            .unwrap()
            .contains("submitted")
    );
    let still = Arc::new(AtomicBool::new(true));
    let worker_still = still.clone();
    let reported = desktop();
    let (mut backend, helper) = remote(move |request| {
        let capture = matches!(request, Request::Video { .. });
        let still = worker_still.load(Ordering::SeqCst);
        Response {
            context: Some(reported.clone()),
            submitted: (capture && still).then_some(false),
            ..Response::default()
        }
    });
    let codec = crate::VideoCodec::H264;
    backend
        .capture_video(&desktop(), codec, false, rate())
        .unwrap();
    assert!(!backend.submitted_video());
    still.store(false, Ordering::SeqCst);
    backend
        .capture_video(&desktop(), codec, false, rate())
        .unwrap();
    assert!(backend.submitted_video());
    drop(backend);
    helper.join().unwrap();
}

/// An armed tick waits for the worker, at most the liveness interval: a
/// keyframe thread C wants sooner is asked for once, and a capture that
/// asked for one and found nothing new waits for the worker's encoder,
/// which keeps it, rather than asking again at once.
#[test]
fn an_armed_tick_asks_for_a_keyframe_once() {
    let (mut backend, helper) = remote(|request| Response {
        context: Some(desktop()),
        submitted: matches!(request, Request::Video { .. }).then_some(false),
        ..Response::default()
    });
    let codec = crate::VideoCodec::H264;
    let before = Instant::now();
    backend
        .capture_video(&desktop(), codec, false, rate())
        .unwrap();
    let after = Instant::now();
    let until = backend.capture_idle_until(None).unwrap();
    assert!(until >= before + LIVENESS_INTERVAL && until <= after + LIVENESS_INTERVAL);
    let due = after + Duration::from_millis(5);
    assert_eq!(backend.capture_idle_until(Some(due)), Some(due));
    backend
        .capture_video(&desktop(), codec, true, rate())
        .unwrap();
    let until = backend.capture_idle_until(None).unwrap();
    assert_eq!(backend.capture_idle_until(Some(due)), Some(until));
    drop(backend);
    helper.join().unwrap();
}

#[test]
fn a_helper_hosted_unit_carries_the_encoder_gop() {
    // The worker's encoder read back an endless GOP; thread C reports the GOP
    // of the units it takes from this backend.
    let (mut backend, helper) = remote(|request| Response {
        video: matches!(request, Request::Video { .. }).then(|| crate::VideoFormat {
            codec: crate::VideoCodec::H264,
            width: 64,
            height: 64,
            keyframe: true,
            gop: u32::MAX,
            ..crate::VideoFormat::default()
        }),
        ..Response::default()
    });
    let unit = backend
        .capture_video(&desktop(), crate::VideoCodec::H264, true, rate())
        .unwrap()
        .unwrap();
    assert_eq!(unit.format.gop, u32::MAX);
    drop(backend);
    helper.join().unwrap();
}

/// Protocol 12 over a pipe to a worker serving a synthetic display: its
/// `Start` answer says it scrolls in 1/120 of a notch, which the host
/// lists as `wheel_hires`, and a scroll reaches its injector as sent.
#[test]
fn protocol_12_carries_scrolls_and_the_hires_wheel() {
    let probe = Probe::default();
    let journal = pb_mapper_core::test_support::TempPath::new("desktop-oop-scroll");
    let (mut backend, helper) = synthetic::<true>(&probe, journal.to_path_buf(), |_| None, |_| {});
    let caps = backend.describe(false).unwrap().caps;
    assert!(caps.hires_wheel);
    assert!(caps.values().iter().any(|listed| listed == "wheel_hires"));
    let context = backend.context().unwrap();
    for (vertical, continuous) in [(-7, true), (120, false)] {
        let scroll = Input::Scroll {
            horizontal: 3,
            vertical,
            continuous,
        };
        backend.input_in_context(&context, &scroll).unwrap();
    }
    assert_eq!(probe.scrolls(), [(3, -7, true), (3, 120, false)]);
    // Both ends hold a scroll to its bound.
    let too_far = Input::Scroll {
        horizontal: 0,
        vertical: 12_001,
        continuous: true,
    };
    assert!(backend.input_in_context(&context, &too_far).is_err());
    assert_eq!(probe.scrolls().len(), 2);
    drop(backend);
    helper.join().unwrap();
}
