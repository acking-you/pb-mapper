//! The VideoToolbox session as thread C drives it: keyframes, the submit thread, drops, refusals and live settings.
use super::*;

/// The session encodes NV12 as Annex B: a keyframe exactly where one is
/// asked for, each carrying its SPS and PPS, and nothing but P-frames
/// between them (an unbounded GOP); the output wakes thread C. A unit the
/// encoder drops, or outputs later than `LATE_OUTPUT` and so discards (a
/// cold software encoder on a busy runner can take that long for its
/// first), leaves no output and a keyframe due: it is submitted again as
/// thread C would, as a keyframe. The first picture is new, and each repeat
/// of it after it came out is a duplicate.
#[test]
fn keyframes_come_only_when_asked_and_carry_their_parameter_sets() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let mut encoder = Encoder::new(
        VideoCodec::H264,
        Frame::exact(640, 360),
        30,
        2_000_000,
        &Waker(wake.clone()),
    )
    .expect("VideoToolbox makes an H.264 session on every Mac, in software if need be");
    let picture = picture(640, 360);
    let asked = [true, false, false, false, true, false];
    let unit = |frame| if frame > 0 { Unit::Repeat } else { Unit::Fresh };
    for (frame, asked) in asked.into_iter().enumerate() {
        let mut keyframe = asked;
        let mut submitted = Instant::now();
        encoder.encode(&picture, keyframe, unit(frame)).unwrap();
        let deadline = submitted + Duration::from_secs(3);
        let mut retries = 0;
        let unit = loop {
            // Read before the queue: an output leaves `pending` and joins the
            // queue under one lock, so nothing pending and nothing queued is
            // a unit that came to nothing.
            let idle = encoder.pending() == 0;
            if let Some(unit) = encoder.drain().unwrap() {
                break unit;
            }
            if idle {
                assert!(encoder.keyframe_due() || !keyframe, "frame {frame}");
                retries += 1;
                assert!(retries <= 3, "frame {frame} discarded {retries} times");
                // Past the harness's capture, so that the log says so.
                let _ = writeln!(
                    std::io::stderr(),
                    "{}: frame {frame} discarded {:?} after its submit; submitted again as a keyframe",
                    module_path!(),
                    submitted.elapsed()
                );
                keyframe = true;
                submitted = Instant::now();
                encoder.encode(&picture, keyframe, unit(frame)).unwrap();
                continue;
            }
            assert!(Instant::now() < deadline, "no output for frame {frame}");
            // A discard wakes nothing: look again shortly.
            waiter
                .wait(deadline.min(Instant::now() + Duration::from_millis(10)))
                .unwrap();
        };
        let mut ranges = Vec::new();
        let parsed = AccessUnit::parse(&unit.bytes, &mut ranges).unwrap();
        assert_eq!(parsed.keyframe(VideoCodec::H264), keyframe, "frame {frame}");
        assert_eq!(unit.format.keyframe, keyframe, "frame {frame}");
        assert_eq!(unit.format.duplicate, frame > 0, "frame {frame}");
        assert_eq!((unit.format.width, unit.format.height), (640, 360));
        if keyframe {
            let mut sets = ParameterSets::new(VideoCodec::H264);
            sets.observe(&parsed).unwrap();
            assert!(sets.complete() && sets.carried(&parsed), "frame {frame}");
            // The SPS rewriter reads this session's SPS whole, whatever it
            // says of reordering.
            assert!(
                !matches!(sets.sps_reorder(), None | Some(SpsReorder::Unread)),
                "frame {frame}: {:?}",
                sets.sps_reorder()
            );
        }
    }
    assert_eq!(encoder.pending(), 0);
}

/// A picture handed over waits in the mailbox until the submit thread
/// takes it, and counts as in flight from then: a gate of one unit is full,
/// which thread C skips and a submit spends (`Full`), checked before the
/// thread's business. Under a higher gate a submit finds the thread busy,
/// leaves its tick armed (`Busy`) and waits; a second picture is refused
/// rather than queued. A unit out and not yet drained is no longer in
/// flight.
#[test]
fn a_busy_submit_thread_leaves_the_tick_armed() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let mut encoder = Encoder::new(
        VideoCodec::H264,
        Frame::exact(640, 360),
        30,
        2_000_000,
        &Waker(wake.clone()),
    )
    .expect("VideoToolbox makes an H.264 session on every Mac, in software if need be");
    let picture = picture(640, 360);
    encoder.hold(true);
    encoder.encode(&picture, true, Unit::Fresh).unwrap();
    assert!(encoder.full(1));
    assert_eq!(encoder.admit(1), Admit::Full);
    assert!(!encoder.waiting());
    const _: () = assert!(VT_IN_FLIGHT > 1, "a Mac host's gate admits a second unit");
    assert!(!encoder.full(VT_IN_FLIGHT));
    assert_eq!(encoder.admit(VT_IN_FLIGHT), Admit::Busy);
    assert!(encoder.waiting());
    assert!(encoder.encode(&picture, false, Unit::Fresh).is_err());
    assert_eq!(encoder.pending(), 1);
    encoder.hold(false);
    // The wake that ends the wait is the next test's.
    wait_for(&waiter, Duration::from_secs(3), || !encoder.waiting());
    // Out, the unit is no longer in flight; a discarded one leaves a
    // keyframe due instead (see the test above).
    wait_for(&waiter, Duration::from_secs(3), || {
        encoder.admit(1) == Admit::Free
    });
    if encoder.pending() == 1 {
        assert_eq!(encoder.admit(1), Admit::Free);
        assert!(
            encoder
                .drain()
                .unwrap()
                .is_some_and(|unit| unit.format.keyframe)
        );
    } else {
        assert!(encoder.keyframe_due());
    }
    assert_eq!(encoder.pending(), 0);
    assert_eq!(encoder.admit(1), Admit::Free);
}

/// A submit that found the submit thread busy is woken by that thread once
/// its call ends, and by nothing before. Here the call sets a bitrate,
/// which has no output whose callback could wake thread C instead, and the
/// thread stays in it, VideoToolbox done, until the test lets it go.
#[test]
fn the_submit_thread_wakes_thread_c_once_the_call_it_refused_ends() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let mut encoder = Encoder::new(
        VideoCodec::H264,
        Frame::exact(640, 360),
        30,
        2_000_000,
        &Waker(wake.clone()),
    )
    .expect("VideoToolbox makes an H.264 session on every Mac, in software if need be");
    encoder.park(true);
    encoder.set_bitrate(3_000_000);
    wait_for(&waiter, Duration::from_secs(3), || encoder.parked());
    assert!(encoder.in_call());
    assert!(!encoder.full(VT_IN_FLIGHT));
    assert_eq!(encoder.admit(VT_IN_FLIGHT), Admit::Busy);
    assert!(encoder.waiting());
    let _ = waiter.wait(Instant::now());
    assert!(
        !waiter
            .wait(Instant::now() + Duration::from_millis(50))
            .unwrap(),
        "a wake while the call lasts"
    );
    encoder.park(false);
    assert!(
        waiter
            .wait(Instant::now() + Duration::from_secs(3))
            .unwrap(),
        "no wake once the call ended"
    );
    assert!(!encoder.waiting());
    assert_eq!(encoder.admit(VT_IN_FLIGHT), Admit::Free);
    wait_for(&waiter, Duration::from_secs(3), || encoder.idle());
    assert_eq!(encoder.average_bitrate(), Some(3_000_000));
}

/// An encoder dropped with a picture in its mailbox, or while its submit
/// thread is inside an encode, returns within `LATE_OUTPUT` (the mailbox's
/// picture let go of), and nothing it handed VideoToolbox calls back after:
/// the thread ended, so nothing holds what the callback reads, and nothing
/// wakes thread C.
#[test]
fn an_encoder_dropped_mid_encode_neither_hangs_nor_calls_back() {
    for held in [true, false] {
        let wake = Wake::new();
        let waiter = Waiter::new(&wake).unwrap();
        // A multiple of 16: VideoToolbox encodes inside the call.
        let mut encoder = Encoder::new(
            VideoCodec::H264,
            Frame::exact(1920, 1088),
            60,
            8_000_000,
            &Waker(wake.clone()),
        )
        .expect("VideoToolbox makes an H.264 session on every Mac, in software if need be");
        let (warm, picture) = (surface(1920, 1088), surface(1920, 1088));
        paint(&warm, 0);
        paint(&picture, 1);
        // Warm: a cold software encoder, on a runner without a hardware
        // one, may take longer than `LATE_OUTPUT` over its first picture.
        // VideoToolbox may hold on to that picture until the session goes.
        encoder.encode(&warm, true, Unit::Fresh).unwrap();
        // Out, or discarded as late.
        wait_for(&waiter, Duration::from_secs(10), || {
            encoder.drain().unwrap().is_some() || (encoder.idle() && encoder.pending() == 0)
        });
        while encoder.drain().unwrap().is_some() {}
        let alone = picture.retain_count();
        encoder.hold(held);
        encoder.encode(&picture, false, Unit::Fresh).unwrap();
        if held {
            assert!(picture.retain_count() > alone);
        } else {
            let started = Instant::now();
            while !encoder.in_call() && started.elapsed() < Duration::from_secs(1) {
                std::thread::yield_now();
            }
            if !encoder.in_call() {
                // Past the harness's capture, so that the log says so.
                let _ = writeln!(
                    std::io::stderr(),
                    "{}: the encode ended before the drop",
                    module_path!()
                );
            }
        }
        let alive = encoder.alive();
        let dropping = Instant::now();
        drop(encoder);
        let took = dropping.elapsed();
        assert!(
            took < LATE_OUTPUT + Duration::from_millis(50),
            "held={held}: the drop took {took:?}"
        );
        assert!(!alive(), "held={held}: the submit thread is still running");
        if held {
            // The mailbox let go of it; one VideoToolbox read is its own.
            assert_eq!(picture.retain_count(), alone);
        }
        let _ = waiter.wait(Instant::now());
        assert!(
            !waiter
                .wait(Instant::now() + Duration::from_millis(100))
                .unwrap(),
            "held={held}: a wake after the drop"
        );
    }
}

/// An encode VideoToolbox refuses on the submit thread reaches thread C:
/// the thread forgets the unit and wakes it, and `drain` returns the
/// codec's failure, `EncoderFailed` for H.265 as when the call was thread
/// C's. A spent session encodes nothing more.
#[test]
fn an_encode_refused_on_the_submit_thread_surfaces_from_drain() {
    use crate::{FailureKind, failure_kind};
    for codec in [VideoCodec::H264, VideoCodec::H265] {
        if !super::super::encoder::encodes(codec) {
            // Past the harness's capture, so that the log says so.
            let _ = writeln!(
                std::io::stderr(),
                "{}: this Mac does not encode {codec:?}",
                module_path!()
            );
            continue;
        }
        let wake = Wake::new();
        let waiter = Waiter::new(&wake).unwrap();
        let mut encoder = Encoder::new(
            codec,
            Frame::exact(640, 360),
            30,
            2_000_000,
            &Waker(wake.clone()),
        )
        .unwrap();
        let picture = picture(640, 360);
        encoder.tear_down();
        encoder.encode(&picture, true, Unit::Fresh).unwrap();
        assert!(
            waiter
                .wait(Instant::now() + Duration::from_secs(3))
                .unwrap(),
            "{codec:?}: no wake for the failure"
        );
        wait_for(&waiter, Duration::from_secs(3), || encoder.idle());
        let Err(failure) = encoder.drain() else {
            panic!("{codec:?}: the failure did not reach drain");
        };
        let failed = Some(FailureKind::EncoderFailed { codec });
        assert_eq!(
            failure_kind(&failure) == failed,
            codec == VideoCodec::H265,
            "{codec:?}: {failure}"
        );
        // The failure alone: the unit is forgotten.
        assert_eq!(encoder.pending(), 1, "{codec:?}");
        encoder.encode(&picture, false, Unit::Fresh).unwrap();
        wait_for(&waiter, Duration::from_secs(3), || encoder.idle());
        assert_eq!(encoder.pending(), 1, "{codec:?}");
        assert!(encoder.drain().is_err());
    }
}

/// A new bitrate never waits for VideoToolbox: thread C hands it to the
/// submit thread, which sets it once its call returns, the latest of those
/// asked for meanwhile. At 4K, a multiple of 16, the call is the encode
/// itself, and each set returns within 1 ms while it lasts. The caller
/// makes no call on the session: a bitrate set while the submit thread
/// takes nothing reaches the session only once it takes it.
#[test]
fn a_bitrate_set_during_an_encode_returns_at_once_and_reaches_the_session() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let mut encoder = Encoder::new(
        VideoCodec::H264,
        Frame::exact(3840, 2160),
        60,
        10_000_000,
        &Waker(wake.clone()),
    )
    .expect("VideoToolbox makes an H.264 session on every Mac, in software if need be");
    let picture = surface(3840, 2160);
    paint(&picture, 0);
    encoder.encode(&picture, true, Unit::Fresh).unwrap();
    let started = Instant::now();
    while !encoder.in_call() && started.elapsed() < Duration::from_secs(1) {
        std::thread::yield_now();
    }
    let inside = encoder.in_call();
    let mut took = Vec::new();
    for bitrate in [12_000_000, 14_000_000, 16_000_000] {
        let setting = Instant::now();
        encoder.set_bitrate(bitrate);
        took.push(setting.elapsed());
    }
    let still = encoder.in_call();
    // Each one, the first above all, which the encode was under way for.
    assert!(
        took.iter().all(|took| *took < Duration::from_millis(1)),
        "{took:?}"
    );
    if !(inside && still) {
        // Past the harness's capture, so that the log says so.
        let _ = writeln!(
            std::io::stderr(),
            "{}: the encode was not in progress throughout ({inside}, {still})",
            module_path!()
        );
    }
    wait_for(&waiter, Duration::from_secs(10), || encoder.idle());
    assert_eq!(encoder.average_bitrate(), Some(16_000_000));
    while encoder.drain().unwrap().is_some() {}
    encoder.hold(true);
    encoder.set_bitrate(20_000_000);
    assert_eq!(encoder.average_bitrate(), Some(16_000_000));
    encoder.hold(false);
    wait_for(&waiter, Duration::from_secs(3), || encoder.idle());
    assert_eq!(encoder.average_bitrate(), Some(20_000_000));
}

/// A low-latency session lets rate control give a picture a QP up to 51,
/// so that it codes a picture it would otherwise drop. Without the bound an
/// M6's low-latency session reads back -1 (VideoToolbox keeps its own,
/// lower). A Mac that refuses low latency, one older than macOS 12, which
/// has no such bound, and one whose encoder refuses it, which the host
/// tolerates, are reported.
#[test]
fn a_low_latency_session_lets_rate_control_reach_qp_51() {
    let wake = Wake::new();
    let waker = Waker(wake.clone());
    let low_latency = |max_qp| {
        let options = Options {
            low_latency: true,
            capped: true,
            quality: false,
            max_qp,
        };
        Encoder::tuned(
            VideoCodec::H264,
            Frame::exact(640, 360),
            30,
            2_000_000,
            &waker,
            options,
        )
    };
    let (bound, unbound) = match (low_latency(true), low_latency(false)) {
        (Ok(bound), Ok(unbound)) => (bound, unbound),
        (Err(failure), _) | (_, Err(failure)) => {
            // Past the harness's capture, so that the log says so.
            let _ = writeln!(
                std::io::stderr(),
                "{}: this Mac refuses low latency: {failure}",
                module_path!()
            );
            return;
        }
    };
    // Spelled here as well, so that a misspelt key in the encoder fails.
    let known = cf::symbol(c"kVTCompressionPropertyKey_MaxAllowedFrameQP").is_some();
    if !known || bound.qp_refused() {
        let _ = writeln!(
            std::io::stderr(),
            "{}: this Mac has no QP bound, or its encoder refuses it",
            module_path!()
        );
        return;
    }
    assert_eq!(bound.max_qp(), Some(51));
    assert_ne!(unbound.max_qp(), Some(51));
}

/// A new frame-rate limit reaches the session as its expected frame rate,
/// set by the submit thread at once while it idles; one set while the
/// thread takes nothing reaches it only once it does.
#[test]
fn an_expected_frame_rate_set_live_reaches_the_session() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let mut encoder = Encoder::new(
        VideoCodec::H264,
        Frame::exact(1280, 720),
        120,
        4_000_000,
        &Waker(wake.clone()),
    )
    .expect("VideoToolbox makes an H.264 session on every Mac, in software if need be");
    let Some(opened) = encoder.expected_fps() else {
        // Past the harness's capture, so that the log says so.
        let _ = writeln!(
            std::io::stderr(),
            "skipped {}: this session reads back no expected frame rate",
            module_path!()
        );
        return;
    };
    assert_eq!(opened, 120.0);
    encoder.set_expected_fps(60);
    wait_for(&waiter, Duration::from_secs(3), || encoder.idle());
    assert_eq!(encoder.expected_fps(), Some(60.0));
    encoder.hold(true);
    encoder.set_expected_fps(30);
    assert_eq!(encoder.expected_fps(), Some(60.0));
    encoder.hold(false);
    wait_for(&waiter, Duration::from_secs(3), || encoder.idle());
    assert_eq!(encoder.expected_fps(), Some(30.0));
}
