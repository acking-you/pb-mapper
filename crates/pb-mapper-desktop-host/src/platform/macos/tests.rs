//! What runs on a Mac without a person: the encoder, and the displays and
//! modes as Core Graphics lists them. Capture and injection need the
//! owner's Screen Recording and Accessibility grants, which no CI runner
//! has; the manual checklist covers them.
#![cfg(target_os = "macos")]

use super::{
    cf, desktop,
    encoder::{Admit, Encoder, Options},
    frame::Frame,
    layout,
    modes::MacModes,
    power,
    reuse::{REUSE, Reuse},
    video::VT_IN_FLIGHT,
};
use crate::{
    Key, VideoCodec, Waker,
    codec::{
        annexb::{AccessUnit, ParameterSets},
        pipeline::LATE_OUTPUT,
        rate_fit::Fit,
        resubmit::Unit,
        sps::SpsReorder,
    },
    platform::DisplayModes,
    scheduler::{Waiter, Wake},
};
use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use std::{
    cell::Cell,
    io::Write,
    ptr::NonNull,
    time::{Duration, Instant},
};

fn picture(width: usize, height: usize) -> CFRetained<CVPixelBuffer> {
    let mut out = std::ptr::null_mut();
    // SAFETY: `out` is a local the call fills.
    let status = unsafe {
        CVPixelBufferCreate(
            None,
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            None,
            NonNull::from(&mut out),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: a Create-rule result.
    unsafe { CFRetained::from_raw(NonNull::new(out).unwrap()) }
}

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

/// Wait on `waiter` until `done` holds, failing after `within`.
fn wait_for(waiter: &Waiter, within: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + within;
    while !done() {
        assert!(Instant::now() < deadline, "not within {within:?}");
        // Not every change wakes: look again shortly.
        waiter
            .wait(deadline.min(Instant::now() + Duration::from_millis(5)))
            .unwrap();
    }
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
        if !super::encoder::encodes(codec) {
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

/// Core Media takes every rewrite of `codec::sps`'s samples with its PPS
/// as a decoder's format, at the same dimensions as the encoder's own SPS:
/// what the Mac viewer builds its decoder from. The 4:4:4 sample is left
/// out, since its PPS is VideoToolbox's 4:2:0 one.
#[test]
fn core_media_takes_every_sps_rewrite() {
    use crate::codec::sps::{
        restrict_reorder,
        samples::{BUILT, hex, samples},
    };
    use objc2_core_media::{
        CMFormatDescription, CMVideoFormatDescriptionCreateFromH264ParameterSets,
        CMVideoFormatDescriptionGetDimensions,
    };

    let format = |sps: &[u8], pps: &[u8]| {
        let pointers = [NonNull::from(&sps[0]), NonNull::from(&pps[0])];
        let sizes = [sps.len(), pps.len()];
        let mut out: *const CMFormatDescription = std::ptr::null();
        // SAFETY: two parameter sets the arrays point to and size, which
        // outlive the call, and an out pointer to a local.
        let status = unsafe {
            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                None,
                2,
                NonNull::from(&pointers[0]),
                NonNull::from(&sizes[0]),
                4,
                NonNull::from(&mut out),
            )
        };
        assert_eq!(status, 0);
        // SAFETY: a Create-rule result.
        let description = unsafe { CFRetained::from_raw(NonNull::new(out.cast_mut()).unwrap()) };
        // SAFETY: a video format description.
        let dimensions = unsafe { CMVideoFormatDescriptionGetDimensions(&description) };
        (dimensions.width, dimensions.height)
    };
    let mut rewrites = 0;
    for sample in samples().filter(|sample| sample.name != BUILT[2].name) {
        let (sps, pps) = (hex(sample.sps), hex(sample.pps));
        let (_, rewritten) = restrict_reorder(&sps);
        let Some(rewritten) = rewritten else {
            continue;
        };
        assert_eq!(
            format(&rewritten, &pps),
            format(&sps, &pps),
            "{}",
            sample.name
        );
        rewrites += 1;
    }
    assert_eq!(rewrites, 7);
}

/// A Core Media format of `codec` from `sets`, parameter sets with their
/// NAL headers (H.265's VPS, SPS and PPS), as the Mac viewer builds its
/// decoder's; the status Core Media refuses them with otherwise.
fn parameter_set_format(
    codec: VideoCodec,
    sets: &[&[u8]],
) -> std::result::Result<CFRetained<objc2_core_media::CMFormatDescription>, i32> {
    use objc2_core_media::{
        CMFormatDescription, CMVideoFormatDescriptionCreateFromH264ParameterSets,
        CMVideoFormatDescriptionCreateFromHEVCParameterSets,
    };
    let pointers: Vec<NonNull<u8>> = sets.iter().map(|set| NonNull::from(&set[0])).collect();
    let sizes: Vec<usize> = sets.iter().map(|set| set.len()).collect();
    let mut out: *const CMFormatDescription = std::ptr::null();
    // SAFETY: parameter sets the arrays point to and size, which outlive the
    // call, and an out pointer to a local.
    let status = unsafe {
        match codec {
            VideoCodec::H265 => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                None,
                sets.len(),
                NonNull::from(&pointers[0]),
                NonNull::from(&sizes[0]),
                4,
                None,
                NonNull::from(&mut out),
            ),
            VideoCodec::H264 | VideoCodec::Jpeg => {
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    sets.len(),
                    NonNull::from(&pointers[0]),
                    NonNull::from(&sizes[0]),
                    4,
                    NonNull::from(&mut out),
                )
            }
        }
    };
    if status != 0 {
        return Err(status);
    }
    // SAFETY: a Create-rule result.
    Ok(unsafe { CFRetained::from_raw(NonNull::new(out.cast_mut()).unwrap()) })
}

/// The size a format says its pictures are.
fn dimensions(format: &objc2_core_media::CMFormatDescription) -> (u32, u32) {
    // SAFETY: a video format description.
    let dimensions = unsafe { objc2_core_media::CMVideoFormatDescriptionGetDimensions(format) };
    (dimensions.width as u32, dimensions.height as u32)
}

/// The NAL units of `unit`, Annex B behind four-byte start codes as the
/// encoder writes it.
fn nal_units(unit: &[u8]) -> Vec<&[u8]> {
    const START: [u8; 4] = [0, 0, 0, 1];
    let mut rest = unit.strip_prefix(&START[..]).unwrap();
    let mut units = Vec::new();
    while let Some(at) = rest.windows(4).position(|code| code == START) {
        units.push(&rest[..at]);
        rest = &rest[at + 4..];
    }
    units.push(rest);
    units
}

/// Whether `nal`, a NAL unit of `codec`, is a parameter set a format takes:
/// H.264's SPS and PPS, H.265's VPS, SPS and PPS.
fn parameter_set(codec: VideoCodec, nal: &[u8]) -> bool {
    match codec {
        VideoCodec::H265 => matches!((nal[0] >> 1) & 0x3f, 32..=34),
        VideoCodec::H264 | VideoCodec::Jpeg => matches!(nal[0] & 0x1f, 7 | 8),
    }
}

/// The first unit `encoder` makes of `picture` as a keyframe, waited for on
/// `waiter`. A unit VideoToolbox drops or outputs too late to keep (a cold
/// software encoder on a busy runner can take that long for its first)
/// leaves nothing, and the picture is submitted again, as thread C would,
/// up to four times in all.
fn keyframe(
    encoder: &mut Encoder,
    picture: &CVPixelBuffer,
    waiter: &Waiter,
) -> crate::EncodedFrame {
    for _ in 0..4 {
        encoder.encode(picture, true, Unit::Fresh).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            // Read before the queue, as in the test above.
            let idle = encoder.pending() == 0;
            if let Some(unit) = encoder.drain().unwrap() {
                assert!(unit.format.keyframe);
                return unit;
            }
            if idle {
                break;
            }
            assert!(Instant::now() < deadline, "no output for the keyframe");
            waiter
                .wait(deadline.min(Instant::now() + Duration::from_millis(10)))
                .unwrap();
        }
    }
    panic!("no keyframe kept in four submits");
}

/// Core Media reads each of `codec::sps`'s padded samples at the size
/// VideoToolbox coded, and its sets with the SPS cropped (`crop_sets`) at
/// the content's: what the Mac viewer builds its decoder from, and what
/// every decoder shows.
#[test]
fn core_media_shows_a_cropped_sps_at_its_content_size() {
    use crate::codec::sps::{
        crop_sets,
        samples::{PADDED, padded_sets},
    };
    for sample in &PADDED {
        let sets = padded_sets(sample);
        let sets: Vec<&[u8]> = sets.iter().map(Vec::as_slice).collect();
        let cropped = crop_sets(sample.codec, &sets, sample.content).unwrap();
        let cropped: Vec<&[u8]> = cropped.iter().map(Vec::as_slice).collect();
        for (sets, size) in [(&sets, sample.coded), (&cropped, sample.content)] {
            let format = parameter_set_format(sample.codec, sets)
                .unwrap_or_else(|status| panic!("{}: status {status}", sample.name));
            assert_eq!(dimensions(&format), size, "{}", sample.name);
        }
    }
}

/// A padded frame's stream draws the display into its content, the top
/// left of a picture of the coded size; a frame of its own size is filled
/// whole, as before, with no destination set.
#[test]
fn a_padded_capture_draws_into_the_top_left() {
    if !super::capture::available() {
        return;
    }
    assert!(super::capture::places());
    let padded = super::capture::configuration(Frame::padded(3024, 1964), true);
    let exact = super::capture::configuration(Frame::exact(2560, 1440), true);
    // SAFETY: the configurations are ours, read only.
    unsafe {
        assert_eq!(
            (padded.config.width(), padded.config.height()),
            (3024, 1968)
        );
        let rect = padded.config.destinationRect();
        assert_eq!(
            (
                rect.origin.x,
                rect.origin.y,
                rect.size.width,
                rect.size.height
            ),
            (0.0, 0.0, 3024.0, 1964.0)
        );
        assert_eq!((exact.config.width(), exact.config.height()), (2560, 1440));
        let rect = exact.config.destinationRect();
        assert_eq!((rect.size.width, rect.size.height), (0.0, 0.0));
    }
}

/// `picture`, NV12 of a padded frame: mid grey content with a white last
/// row and last column, black to the right of it and below, grey chroma.
fn mark(picture: &CVPixelBuffer, content: (usize, usize)) {
    let (width, height) = content;
    // SAFETY: locked around the writes.
    assert_eq!(
        unsafe { CVPixelBufferLockBaseAddress(picture, CVPixelBufferLockFlags(0)) },
        0
    );
    for plane in 0..2 {
        let stride = CVPixelBufferGetBytesPerRowOfPlane(picture, plane);
        let rows = CVPixelBufferGetHeightOfPlane(picture, plane);
        let base = CVPixelBufferGetBaseAddressOfPlane(picture, plane).cast::<u8>();
        // SAFETY: the locked plane's rows, `stride` bytes each.
        let bytes = unsafe { std::slice::from_raw_parts_mut(base, stride * rows) };
        for (y, row) in bytes.chunks_exact_mut(stride).enumerate() {
            if plane == 1 {
                row.fill(128);
                continue;
            }
            row.fill(16);
            if y < height {
                let level = if y + 1 == height { 235 } else { 128 };
                row[..width].fill(level);
                row[width - 1] = 235;
            }
        }
    }
    // SAFETY: locked above.
    unsafe { CVPixelBufferUnlockBaseAddress(picture, CVPixelBufferLockFlags(0)) };
}

/// `unit`, an Annex B keyframe of `codec` with its parameter sets in front,
/// decoded by VideoToolbox's decoder into NV12 at the size its format says,
/// as the Mac viewer decodes, from a format built from those sets.
fn decode(codec: VideoCodec, unit: &[u8]) -> CFRetained<CVPixelBuffer> {
    use objc2_core_media::{
        CMBlockBuffer, CMSampleBuffer, CMTime, kCMBlockBufferAssureMemoryNowFlag,
    };
    use objc2_core_video::{CVImageBuffer, kCVPixelBufferPixelFormatTypeKey};
    use objc2_video_toolbox::{
        VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord,
        VTDecompressionSession,
    };
    use std::{ffi::c_void, sync::Mutex};

    type Slot = Mutex<Option<CFRetained<CVPixelBuffer>>>;
    /// The decoder's callback: the picture into the slot `refcon` is.
    unsafe extern "C-unwind" fn decoded(
        refcon: *mut c_void,
        _: *mut c_void,
        status: i32,
        _: VTDecodeInfoFlags,
        image: *mut CVImageBuffer,
        _: CMTime,
        _: CMTime,
    ) {
        // SAFETY: the slot `decode` passed, alive through the decode.
        let slot = unsafe { &*refcon.cast::<Slot>() };
        if let Some(image) = NonNull::new(image).filter(|_| status == 0) {
            // SAFETY: the decoder's picture, valid during the call.
            *slot.lock().unwrap() = Some(unsafe { CFRetained::retain(image) });
        }
    }

    let nals = nal_units(unit);
    let sets: Vec<&[u8]> = nals
        .iter()
        .copied()
        .filter(|nal| parameter_set(codec, nal))
        .collect();
    let format = parameter_set_format(codec, &sets).unwrap();
    let mut data = Vec::new();
    for nal in nals.iter().filter(|nal| !parameter_set(codec, nal)) {
        data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        data.extend_from_slice(nal);
    }
    let mut block = std::ptr::null_mut();
    // SAFETY: a block of `data.len()` bytes the call allocates now, and an
    // out pointer to a local.
    let status = unsafe {
        CMBlockBuffer::create_with_memory_block(
            None,
            std::ptr::null_mut(),
            data.len(),
            None,
            std::ptr::null(),
            0,
            data.len(),
            kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: a Create-rule result.
    let block = unsafe { CFRetained::from_raw(NonNull::new(block).unwrap()) };
    // SAFETY: `data` fills the block it was made for.
    let status = unsafe {
        CMBlockBuffer::replace_data_bytes(
            NonNull::new(data.as_mut_ptr().cast()).unwrap(),
            &block,
            0,
            data.len(),
        )
    };
    assert_eq!(status, 0);
    let mut sample = std::ptr::null_mut();
    let size = data.len();
    // SAFETY: one untimed sample of the block's bytes, in `format`.
    let status = unsafe {
        CMSampleBuffer::create_ready(
            None,
            Some(&block),
            Some(&format),
            1,
            0,
            std::ptr::null(),
            1,
            &size,
            NonNull::from(&mut sample),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: a Create-rule result.
    let sample = unsafe { CFRetained::from_raw(NonNull::new(sample).unwrap()) };
    let nv12 = cf::number(i64::from(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange));
    // SAFETY: a static key.
    let attributes = cf::dictionary(&[(unsafe { kCVPixelBufferPixelFormatTypeKey }, &nv12)]);
    let slot: Slot = Mutex::new(None);
    let record = VTDecompressionOutputCallbackRecord {
        decompressionOutputCallback: Some(decoded),
        decompressionOutputRefCon: std::ptr::from_ref(&slot).cast_mut().cast(),
    };
    let mut session = std::ptr::null_mut();
    // SAFETY: the format and attributes outlive the call, the record names
    // a callback and the slot, which outlives the session, and an out
    // pointer to a local.
    let status = unsafe {
        VTDecompressionSession::create(
            None,
            &format,
            None,
            Some(&attributes),
            &record,
            NonNull::from(&mut session),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: a Create-rule result.
    let session = unsafe { CFRetained::from_raw(NonNull::new(session).unwrap()) };
    let mut info = VTDecodeInfoFlags(0);
    // SAFETY: a synchronous decode of the sample, its flags out to a local;
    // the session is invalidated before the slot goes.
    unsafe {
        assert_eq!(
            session.decode_frame(
                &sample,
                VTDecodeFrameFlags(0),
                std::ptr::null_mut(),
                &mut info
            ),
            0
        );
        assert_eq!(session.wait_for_asynchronous_frames(), 0);
        session.invalidate();
    }
    slot.into_inner()
        .unwrap()
        .expect("the decoder output the keyframe")
}

/// A padded frame decodes to its content alone, as every viewer's decoder
/// shows it: a 13-inch MacBook Air's 2940x1912, coded at 2944x1920 with
/// black to its right and below, grey with a white last row and column,
/// encoded by a padded session and decoded by VideoToolbox from the
/// parameter sets in front of the keyframe, comes out 2940x1912 with the
/// white row and column at its edges. H.265 runs where this Mac encodes
/// it.
#[test]
fn a_padded_frame_decodes_to_its_content() {
    let frame = Frame::padded(2940, 1912);
    assert_eq!(frame.coded, (2944, 1920));
    let content = (2940usize, 1912usize);
    let picture = surface(2944, 1920);
    mark(&picture, content);
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    for codec in [VideoCodec::H264, VideoCodec::H265] {
        if !super::encoder::encodes(codec) {
            report(format_args!(
                "{}: no {codec:?} encoder on this Mac",
                module_path!()
            ));
            continue;
        }
        let mut encoder = Encoder::new(codec, frame, 30, 20_000_000, &Waker(wake.clone())).unwrap();
        let unit = keyframe(&mut encoder, &picture, &waiter);
        assert_eq!((unit.format.width, unit.format.height), frame.content);
        let decoded = decode(codec, &unit.bytes);
        assert_eq!(
            (
                CVPixelBufferGetWidth(&decoded),
                CVPixelBufferGetHeight(&decoded)
            ),
            content,
            "{codec:?}"
        );
        // SAFETY: locked around the reads.
        assert_eq!(
            unsafe { CVPixelBufferLockBaseAddress(&decoded, CVPixelBufferLockFlags::ReadOnly) },
            0
        );
        let stride = CVPixelBufferGetBytesPerRowOfPlane(&decoded, 0);
        let base = CVPixelBufferGetBaseAddressOfPlane(&decoded, 0).cast::<u8>();
        // SAFETY: the locked luma plane's `content.1` rows, `stride` bytes
        // each.
        let luma = unsafe { std::slice::from_raw_parts(base, stride * content.1) };
        let row = |y: usize| &luma[y * stride..y * stride + content.0 - 1];
        let column = |x: usize| (0..content.1 - 1).map(move |y| luma[y * stride + x]);
        let mean = |values: &mut dyn Iterator<Item = u8>| {
            let (sum, count) = values.fold((0u64, 0u64), |(sum, count), value| {
                (sum + u64::from(value), count + 1)
            });
            sum / count
        };
        let (last_row, row_above) = (
            mean(&mut row(content.1 - 1).iter().copied()),
            mean(&mut row(content.1 - 2).iter().copied()),
        );
        let (last_column, column_before) = (
            mean(&mut column(content.0 - 1)),
            mean(&mut column(content.0 - 2)),
        );
        // SAFETY: locked above.
        unsafe { CVPixelBufferUnlockBaseAddress(&decoded, CVPixelBufferLockFlags::ReadOnly) };
        assert!(
            last_row >= 200 && last_column >= 200,
            "{codec:?}: last row {last_row}, last column {last_column}"
        );
        assert!(
            (100..=160).contains(&row_above) && (100..=160).contains(&column_before),
            "{codec:?}: row above {row_above}, column before {column_before}"
        );
    }
}

/// A padded session reads its SPS's crop at its first keyframe and not for
/// the units after it, which carry no parameter sets; a later keyframe
/// reads it again only for a format VideoToolbox made anew (which this
/// test reports): never more crops than formats.
#[test]
fn a_padded_session_crops_its_parameter_sets_once_per_format() {
    use super::encoder::CropReads;
    let once = CropReads {
        crops: 1,
        formats: 1,
    };
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let frame = Frame::padded(640, 360);
    let picture = surface(640, 368);
    mark(&picture, (640, 360));
    let mut encoder =
        Encoder::new(VideoCodec::H264, frame, 30, 2_000_000, &Waker(wake.clone())).unwrap();
    keyframe(&mut encoder, &picture, &waiter);
    assert_eq!(encoder.crop_reads(), once);
    for _ in 0..3 {
        encoder.encode(&picture, false, Unit::Repeat).unwrap();
        // Out, kept or not, and drained.
        wait_for(&waiter, Duration::from_secs(3), || {
            while let Some(unit) = encoder.drain().unwrap() {
                assert!(
                    unit.format.keyframe
                        || !nal_units(&unit.bytes)
                            .into_iter()
                            .any(|nal| parameter_set(VideoCodec::H264, nal)),
                    "a P-frame carried parameter sets"
                );
            }
            encoder.pending() == 0
        });
    }
    assert_eq!(encoder.crop_reads(), once);
    keyframe(&mut encoder, &picture, &waiter);
    let reads = encoder.crop_reads();
    assert_eq!(
        reads.crops, reads.formats,
        "cropped again for a kept format"
    );
    assert!((1..=2).contains(&reads.formats), "{reads:?}");
    report(format_args!(
        "{}: a second keyframe came with {} format",
        module_path!(),
        if reads.formats == 1 {
            "the same"
        } else {
            "a new"
        }
    ));
}

/// What a padded session sends a viewer is what a session at the content's
/// own size sent before: VideoToolbox's own parameter sets at that size,
/// byte for byte, the crop at the right and at the bottom with every other
/// bit, for a size padded at the bottom (1920x1080), at the right (a
/// 14-inch MacBook Pro's 3024x1964 fitted to 1440p, 2216x1440) and at both
/// (a 13-inch MacBook Air's 2940x1912), in each configuration a session
/// takes: H.264 with low-latency rate control and without, and H.265 with
/// it, where this Mac makes them. A session that says it encodes in
/// software (a virtual Mac's H.264 may, as on a CI runner) is reported and
/// not compared: `codec::sps`'s tests pin the crop whatever wrote the SPS,
/// and these bytes are the hardware encoder's.
#[test]
fn a_padded_session_sends_the_parameter_sets_of_its_content_size() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    for (width, height) in [(1920, 1080), (2216, 1440), (2940, 1912)] {
        let content = (width as usize, height as usize);
        let (exact, padded) = (Frame::exact(width, height), Frame::padded(width, height));
        let exact_picture = surface(content.0, content.1);
        mark(&exact_picture, content);
        let padded_picture = surface(padded.coded.0 as usize, padded.coded.1 as usize);
        mark(&padded_picture, content);
        for (codec, low_latency) in [
            (VideoCodec::H264, true),
            (VideoCodec::H264, false),
            (VideoCodec::H265, true),
        ] {
            if !super::encoder::encodes(codec) {
                continue;
            }
            let label = format!("{codec:?} low latency {low_latency} at {width}x{height}");
            let built = |frame: Frame| {
                Encoder::with_low_latency(
                    codec,
                    frame,
                    30,
                    8_000_000,
                    &Waker(wake.clone()),
                    low_latency,
                )
            };
            let sets = |mut encoder: Encoder, picture: &CVPixelBuffer| {
                let unit = keyframe(&mut encoder, picture, &waiter);
                nal_units(&unit.bytes)
                    .into_iter()
                    .filter(|nal| parameter_set(codec, nal))
                    .map(<[u8]>::to_vec)
                    .collect::<Vec<_>>()
            };
            // A session `Encoder::new` would not make here, such as one
            // with low-latency rate control where it is refused.
            let own = match built(exact) {
                Ok(encoder) if encoder.software() => {
                    report(format_args!("{label}: a software encoder, not compared"));
                    continue;
                }
                Ok(encoder) => sets(encoder, &exact_picture),
                Err(failure) => {
                    report(format_args!("{label}: refused, {failure}"));
                    continue;
                }
            };
            let cropped = sets(built(padded).unwrap(), &padded_picture);
            assert!(!own.is_empty(), "{label}");
            assert_eq!(cropped, own, "{label}");
        }
    }
}

/// A padded session whose SPS will not crop to its content fails as a
/// capture, not as its codec, so that thread C retries it instead of
/// turning H.265 off, and turns padding off for the process, so that the
/// retry codes the content's own size.
#[test]
fn an_sps_that_will_not_crop_fails_the_capture_and_turns_padding_off() {
    use crate::{FailureKind, failure_kind};
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    // An odd number of rows to crop, which no 4:2:0 SPS can say.
    let frame = Frame {
        coded: (640, 368),
        content: (640, 361),
    };
    let codec = if super::encoder::encodes(VideoCodec::H265) {
        VideoCodec::H265
    } else {
        VideoCodec::H264
    };
    let picture = surface(640, 368);
    mark(&picture, (640, 361));
    let mut encoder = Encoder::new(codec, frame, 30, 2_000_000, &Waker(wake.clone())).unwrap();
    let failure = 'failed: {
        for _ in 0..4 {
            encoder.encode(&picture, true, Unit::Fresh).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let idle = encoder.pending() == 0;
                match encoder.drain() {
                    Err(failure) => break 'failed failure,
                    Ok(Some(_)) => panic!("{codec:?}: a unit went out uncropped"),
                    Ok(None) if idle => break,
                    Ok(None) => {
                        assert!(Instant::now() < deadline, "no output for the keyframe");
                        waiter
                            .wait(deadline.min(Instant::now() + Duration::from_millis(10)))
                            .unwrap();
                    }
                }
            }
        }
        panic!("{codec:?}: no keyframe in four submits");
    };
    assert_eq!(
        failure_kind(&failure),
        Some(FailureKind::CaptureFailed),
        "{codec:?}: {failure}"
    );
    assert!(!super::encoder::pads());
}

/// The parameter sets VideoToolbox writes in front of a keyframe at the
/// coded sizes a Mac host pads 1920x1080, 3024x1964 and 3340x2160 to, in
/// the three configurations a session takes: H.264 with low-latency rate
/// control (Constrained High asked for), H.264 without it (High), and H.265
/// with it (Main). `codec::sps`'s `PADDED` samples are this output, from
/// the M6 Mac of docs/benchmarks/2026-11-24-mac-vt-padded-capture:
/// `cargo test -p pb-mapper-desktop-host --lib -- --ignored --nocapture
/// video_toolbox_parameter_sets`.
#[test]
#[ignore = "a recording: prints the parameter sets codec::sps's padded samples are"]
fn video_toolbox_parameter_sets() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let hex = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    for (codec, low_latency) in [
        (VideoCodec::H264, true),
        (VideoCodec::H264, false),
        (VideoCodec::H265, true),
    ] {
        for (width, height) in [(1920, 1088), (3024, 1968), (3344, 2160)] {
            let label = format!("codec={codec:?} low_latency={low_latency} size={width}x{height}");
            let built = Encoder::with_low_latency(
                codec,
                Frame::exact(width, height),
                60,
                20_000_000,
                &Waker(wake.clone()),
                low_latency,
            );
            let mut encoder = match built {
                Ok(encoder) => encoder,
                Err(failure) => {
                    report(format_args!("{label} refused: {failure}"));
                    continue;
                }
            };
            let picture = surface(width as usize, height as usize);
            paint(&picture, 0);
            let unit = keyframe(&mut encoder, &picture, &waiter);
            let sets: Vec<String> = nal_units(&unit.bytes)
                .into_iter()
                .filter(|nal| parameter_set(codec, nal))
                .map(hex)
                .collect();
            report(format_args!("{label} sets={}", sets.join(" ")));
        }
    }
}

/// Thread C's waits end on time where the kernel coalesces the process's
/// timers: on a CI runner a 2 ms condition-variable wait ended 8 ms late,
/// while this waiter's critical timer ends within about 1 ms.
#[test]
fn a_2ms_wait_is_not_coalesced() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let mut late: Vec<Duration> = (0..21)
        .map(|_| {
            let deadline = Instant::now() + Duration::from_millis(2);
            while Instant::now() < deadline {
                waiter.wait(deadline).unwrap();
            }
            Instant::now().saturating_duration_since(deadline)
        })
        .collect();
    late.sort_unstable();
    let median = late[late.len() / 2];
    assert!(median < Duration::from_millis(2), "{late:?}");
}

/// A test process's main thread waits on the tests and runs no main queue,
/// as a command-line host's may not: the layout read asked of it waits at
/// most `FIRST_READ`, a second ask waits not at all, and named keys keep
/// their ANSI places (the runner's US layout has them there too). Never a
/// hang, never a panic.
#[test]
fn the_layout_read_never_waits_on_an_absent_main_loop() {
    let started = Instant::now();
    layout::request(layout::FIRST_READ);
    layout::request(layout::FIRST_READ);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(layout::current().code(Key::A), 0x00);
}

/// Every active display is named by its UUID and measured in its current
/// mode's pixels, and its modes list. A runner without a display skips.
#[test]
fn displays_are_named_by_uuid_and_measured_in_pixels() {
    let displays = desktop::displays().unwrap();
    if displays.is_empty() {
        // Past the harness's capture, so that the log says so.
        let _ = writeln!(
            std::io::stderr(),
            "skipped {}: this Mac has no active display",
            module_path!()
        );
        return;
    }
    for display in displays {
        let lengths: Vec<usize> = display.name.split('-').map(str::len).collect();
        assert_eq!(lengths, [8, 4, 4, 4, 12], "{}", display.name);
        let mut modes = MacModes;
        let current = modes.current(&display.name).unwrap();
        assert_eq!(
            (current.width, current.height),
            (display.width, display.height),
            "{display:?}"
        );
        assert!(current.scale >= 1);
        modes.list(&display.name).unwrap();
    }
}

/// What a session's start waits on once it woke a display: an awake one
/// draws, found by its UUID or, without one, by its id, and another UUID
/// never matches it, or the wait would run out at every start; nor is it
/// taken for one that sleeps, which capture would fail. Every active
/// display is online, and the lid reads on a Mac without one. Nothing is
/// woken.
#[test]
fn a_woken_display_is_found_by_the_name_it_is_bound_by() {
    use crate::Display;
    use objc2_core_graphics::CGDisplayIsAsleep;
    let online = power::online();
    for display in desktop::displays().unwrap() {
        assert!(online.contains(&display.id), "{display:?}");
        if CGDisplayIsAsleep(display.id) {
            continue;
        }
        assert!(power::drawing(&display), "{display:?}");
        assert!(!power::sleeping(display.id), "{display:?}");
        let unnamed = Display {
            name: String::new(),
            ..display.clone()
        };
        assert!(power::drawing(&unnamed), "{display:?}");
        let other = Display {
            name: "00000000-0000-0000-0000-000000000000".into(),
            ..display
        };
        assert!(!power::drawing(&other), "{other:?}");
    }
    let _ = power::lid_closed();
}

/// Only a ScreenCaptureKit refusal or user stop ends capture consent.
#[test]
fn screen_capture_consent_is_classified_by_domain_and_code() {
    use super::capture::failure;
    use crate::{FailureKind, Permission};
    use objc2_foundation::{NSError, NSString};
    use objc2_screen_capture_kit::{SCStreamErrorCode, SCStreamErrorDomain};

    if !super::capture::available() {
        return;
    }
    let classify = |domain: &NSString, code: SCStreamErrorCode| {
        // SAFETY: the error has no userInfo dictionary.
        let err = unsafe { NSError::errorWithDomain_code_userInfo(domain, code.0, None) };
        failure(Some(&err))
    };
    // SAFETY: ScreenCaptureKit is available above.
    let domain = unsafe { SCStreamErrorDomain };
    assert_eq!(
        classify(domain, SCStreamErrorCode::UserDeclined).permission(),
        Some(Permission::ScreenCapture)
    );
    assert_eq!(
        classify(domain, SCStreamErrorCode::UserStopped).kind(),
        FailureKind::ConsentRevoked
    );
    assert_eq!(
        classify(
            &NSString::from_str("test.error"),
            SCStreamErrorCode::UserStopped
        )
        .kind(),
        FailureKind::CaptureFailed
    );
}

/// The stream leaves the pointer to the viewer and has the display fill the
/// frame where the system can stretch it (macOS 14), else fills what the
/// display does not cover with opaque black, as NV12 has no alpha. It stays
/// sRGB, as every viewer shows it, and SDR where the system offers HDR.
#[test]
fn capture_without_a_pointer_stays_opaque() {
    use objc2::ClassType;
    use objc2_core_graphics::{CGColor, kCGColorSpaceSRGB};
    use objc2_screen_capture_kit::{SCCaptureDynamicRange, SCStreamConfiguration};

    if !super::capture::available() {
        return;
    }
    let prepared = super::capture::configuration(Frame::exact(64, 64), true);
    let black = CGColor::new_srgb(0.0, 0.0, 0.0, 1.0);
    // SAFETY: the configuration is ours and holds its background for these
    // reads; the dynamic range is read only where its selector exists.
    unsafe {
        assert!(!prepared.config.showsCursor());
        let background = prepared.config.backgroundColor();
        assert!(CGColor::equal_to_color(Some(&background), Some(&black)));
        assert_eq!(
            prepared.config.colorSpaceName().to_string(),
            kCGColorSpaceSRGB.to_string()
        );
        if SCStreamConfiguration::class().responds_to(objc2::sel!(captureDynamicRange)) {
            assert_eq!(
                prepared.config.captureDynamicRange(),
                SCCaptureDynamicRange::SDR
            );
        }
        if SCStreamConfiguration::class().responds_to(objc2::sel!(preservesAspectRatio)) {
            assert!(!prepared.config.preservesAspectRatio());
        }
    }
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

/// Each key a viewer can press keeps, on its key-down, every Fn, keypad and
/// Help flag Core Graphics makes it with: an arrow's are what Mission
/// Control's Control-arrow looks for.
#[test]
fn key_downs_keep_the_flags_core_graphics_gives_them() {
    use super::keys::{FUNCTION, HELP, NUMERIC_PAD, kept_key_flags, usage_code};
    use objc2_core_graphics::{CGEvent, CGEventSource, CGEventSourceStateID};

    // A private state: each key's own flags, whatever this Mac holds down.
    let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
    for code in (0..=u16::MAX).filter_map(usage_code) {
        let event = CGEvent::new_keyboard_event(Some(&source), code, true).unwrap();
        let made = CGEvent::flags(Some(&event)).0 & (FUNCTION | HELP | NUMERIC_PAD);
        assert_eq!(made & !kept_key_flags(code, true), 0, "key {code:#x}");
    }
}

/// VideoToolbox's rate model on this Mac, which `video_bench --pace`
/// measures for Media Foundation: does the encoder budget each frame as its
/// share of the bitrate at the nominal rate (`nominal`), or per second of
/// presentation time (`timestamp`)? Each codec runs at 1080p, 1440p and 4K,
/// with low-latency rate control and without, at a nominal 60 FPS and
/// 4 Mbit/s, paced as thread C paces at 60, 30, 15 and 5 FPS for `STEP`
/// each, on IOSurface pictures covered in fresh grain: a fine quantizer
/// spends a lot on it, a coarse one nothing, so the encoder's budget rather
/// than the content should set each step's bitrate. It prints each step's
/// pictures submitted and units out (an encoder may drop pictures to hold
/// its rate), its dwell, its bitrate once settled against both models, the
/// fit, and the largest unit after a `PAUSE` without pictures; each
/// encoder's `macos_encoder_opened` line says whether it took the data-rate
/// cap; and a summary line a case. A case that fits neither model within
/// 25% is a finding, not a failure: what it informs reads every case.
///
/// Minutes of one Mac's hardware: run it in release mode on a quiet
/// machine, one test at a time:
/// `cargo test --release -p pb-mapper-desktop-host --lib -- --ignored --nocapture
/// --test-threads=1 video_toolbox_rate_model`.
#[test]
#[ignore = "a measurement: about 2.5 minutes of H.264 encoding, in release mode"]
fn video_toolbox_rate_model_h264() {
    rate_model_sweeps(VideoCodec::H264);
}

/// `video_toolbox_rate_model_h264` for H.265, on the hardware encoder.
#[test]
#[ignore = "a measurement: about 2.5 minutes of H.265 encoding, in release mode"]
fn video_toolbox_rate_model_h265() {
    rate_model_sweeps(VideoCodec::H265);
}

/// The measurement's nominal rate and bitrate: `video_bench`'s defaults.
const NOMINAL_FPS: u32 = 60;
const BITRATE: u32 = 4_000_000;
const PACES: [u32; 4] = [60, 30, 15, 5];
/// How long each pace runs; its bitrate counts after `SETTLE`.
const STEP: Duration = Duration::from_secs(6);
const SETTLE: Duration = Duration::from_secs(2);
/// How long pictures stop after the sweep before three more come.
const PAUSE: Duration = Duration::from_secs(1);
const SIZES: [(u32, u32); 3] = [(1920, 1080), (2560, 1440), (3840, 2160)];
/// The pictures painted in turn: one is painted again only once its unit
/// is out.
const RING: usize = 3;

/// A line past the harness's capture, so that the run's log has it.
pub(super) fn report(line: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// Every size, with low-latency rate control and without, then a summary.
fn rate_model_sweeps(codec: VideoCodec) {
    if !super::encoder::encodes(codec) {
        report(format_args!(
            "skipped: this Mac does not encode {codec:?} on hardware"
        ));
        return;
    }
    let mut cases = Vec::new();
    for (width, height) in SIZES {
        for low_latency in [true, false] {
            let fit = rate_model_sweep(codec, width, height, low_latency);
            cases.push((width, height, low_latency, fit));
        }
    }
    for (width, height, low_latency, fit) in cases {
        let (model, within) = fit
            .as_ref()
            .map_or(("refused", false), |fit| (fit.model(), fit.within));
        report(format_args!(
            "summary codec={codec:?} size={width}x{height} low_latency={low_latency} rate_model={model} within_25_percent={within}"
        ));
    }
}

/// One encoder's sweep and pause, or `None` where VideoToolbox refused it.
fn rate_model_sweep(codec: VideoCodec, width: u32, height: u32, low_latency: bool) -> Option<Fit> {
    report(format_args!(
        "case codec={codec:?} size={width}x{height} low_latency={low_latency} nominal_fps={NOMINAL_FPS} bitrate={BITRATE}"
    ));
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    // The encoder's own line, with whether it took the data-rate cap.
    let opened = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .without_time()
        .finish();
    let built = tracing::subscriber::with_default(opened, || {
        Encoder::with_low_latency(
            codec,
            Frame::exact(width, height),
            NOMINAL_FPS,
            BITRATE,
            &Waker(wake.clone()),
            low_latency,
        )
    });
    let encoder = match built {
        Ok(encoder) => encoder,
        Err(failure) => {
            report(format_args!("refused: {failure}"));
            return None;
        }
    };
    let (width, height) = (width as usize, height as usize);
    let mut pacer = Pacer {
        encoder,
        waiter,
        ring: [(); RING].map(|()| surface(width, height)),
        frame: 0,
        skipped: 0,
        force: false,
    };
    let mut sweep = Vec::new();
    for pace in PACES {
        let start = Instant::now();
        pacer.run(Some(pace), start + SETTLE, |_| {});
        let (submitted, skipped) = (pacer.frame, pacer.skipped);
        let (mut bytes, mut keyframes, mut dwell) = (0u64, 0u32, Vec::new());
        pacer.run(Some(pace), start + STEP, |unit| {
            bytes += unit.bytes.len() as u64;
            keyframes += u32::from(unit.format.keyframe);
            dwell.push(unit.format.encode_us);
        });
        dwell.sort_unstable();
        let percentile = |share: f64| {
            let index = ((dwell.len() as f64 * share) as usize).min(dwell.len().saturating_sub(1));
            dwell.get(index).map_or(0.0, |us| f64::from(*us) / 1000.0)
        };
        report(format_args!(
            "pace={pace} submitted={} units={} keyframes={keyframes} skipped_ticks={} bits_per_unit={:.0} dwell_p50_ms={:.2} dwell_p95_ms={:.2}",
            pacer.frame - submitted,
            dwell.len(),
            pacer.skipped - skipped,
            bytes as f64 * 8.0 / dwell.len().max(1) as f64,
            percentile(0.5),
            percentile(0.95),
        ));
        sweep.push((pace, bytes as f64 * 8.0 / (STEP - SETTLE).as_secs_f64()));
    }
    let fit = Fit::new(BITRATE, NOMINAL_FPS, &sweep);
    for step in &fit.steps {
        report(format_args!(
            "pace={} produced_mbps={:.3} nominal_expected_mbps={:.3} nominal_ratio={:.3} timestamp_ratio={:.3}",
            step.pace,
            step.produced_bps / 1e6,
            step.nominal_bps / 1e6,
            step.nominal,
            step.timestamp,
        ));
    }
    report(format_args!(
        "rate_model={} within_25_percent={}",
        fit.model(),
        fit.within
    ));
    // A timestamp encoder may spend a pause's budget on the picture after it,
    // which DataRateLimits bounds only over its second.
    pacer.run(None, Instant::now() + PAUSE, |_| {});
    let mut largest = 0;
    let mut after_pause = |unit: &crate::EncodedFrame| {
        if !unit.format.keyframe {
            largest = largest.max(unit.bytes.len());
        }
    };
    let resumed = Instant::now();
    pacer.run(
        Some(NOMINAL_FPS),
        resumed + Duration::from_millis(40),
        &mut after_pause,
    );
    pacer.run(None, resumed + Duration::from_millis(500), &mut after_pause);
    let budget = BITRATE / NOMINAL_FPS;
    report(format_args!(
        "after_pause largest_unit_bits={} frame_budget_bits={budget} ratio={:.2}",
        largest * 8,
        (largest * 8) as f64 / f64::from(budget),
    ));
    Some(fit)
}

/// `video_toolbox_rate_model_h264` with the bitrate following the pace, as
/// a session's QoS sets it under each rate model: each codec at 1080p, 1440p
/// and 4K, with low-latency rate control and without, at a nominal 60 FPS,
/// with Balanced's starting bits per frame scaled by the size to the power
/// 0.75. After a step at 60, each model runs its sweep at 30, 15, 10 and
/// 5 FPS: `nominal` keeps the bitrate at bits per frame × 60, `timestamp`
/// sets bits per frame × the pace live. Each step prints what it produced a
/// second against bits per frame × the pace (the spend QoS intends), counting
/// the pictures VideoToolbox dropped, and per picture and per unit out.
/// After its sweep each model forces an IDR at 10 and at 5 FPS, and prints
/// its size and PSNR and the pictures dropped over the next 2 s. A summary line a case says whether the timestamp model's error
/// was the smaller at every pace and within 25% at each. Run it as
/// `video_toolbox_rate_model_h264` is.
#[test]
#[ignore = "a measurement: about 5.5 minutes of H.264 encoding, in release mode"]
fn video_toolbox_rate_model_follow_h264() {
    follow_sweeps(VideoCodec::H264);
}

/// `video_toolbox_rate_model_follow_h264` for H.265, on the hardware
/// encoder.
#[test]
#[ignore = "a measurement: about 5.5 minutes of H.265 encoding, in release mode"]
fn video_toolbox_rate_model_follow_h265() {
    follow_sweeps(VideoCodec::H265);
}

/// The paces each model sweeps after the step at the nominal rate.
const FOLLOW_PACES: [u32; 4] = [30, 15, 10, 5];
/// Balanced's starting bits per frame at 1080p.
const FOLLOW_BPF: f64 = 66_667.0;

/// One step of a follow-pace sweep.
struct Followed {
    pace: u32,
    submitted: u64,
    units: usize,
    dropped: u64,
    /// Bits a second against bits per frame × the pace.
    error: f64,
    per_picture: f64,
    per_unit: f64,
}

fn follow_sweeps(codec: VideoCodec) {
    if !super::encoder::encodes(codec) {
        report(format_args!(
            "skipped: this Mac does not encode {codec:?} on hardware"
        ));
        return;
    }
    let mut summaries = Vec::new();
    for (width, height) in SIZES {
        for low_latency in [true, false] {
            if let Some(summary) = follow_sweep(codec, width, height, low_latency) {
                summaries.push(summary);
            }
        }
    }
    for summary in summaries {
        report(format_args!("{summary}"));
    }
}

/// One encoder's follow-pace sweep under both models, and its summary line.
fn follow_sweep(codec: VideoCodec, width: u32, height: u32, low_latency: bool) -> Option<String> {
    let scale = (f64::from(width) * f64::from(height) / (1920.0 * 1080.0))
        .powf(0.75)
        .clamp(0.4, 3.0);
    let bpf = FOLLOW_BPF * scale;
    let label = format!("codec={codec:?} size={width}x{height} low_latency={low_latency}");
    report(format_args!(
        "follow {label} nominal_fps={NOMINAL_FPS} bits_per_frame={bpf:.0}"
    ));
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let options = Options {
        low_latency,
        capped: true,
        quality: true,
        max_qp: true,
    };
    let at_nominal = (bpf * f64::from(NOMINAL_FPS)) as u32;
    let encoder = match Encoder::tuned(
        codec,
        Frame::exact(width, height),
        NOMINAL_FPS,
        at_nominal,
        &Waker(wake.clone()),
        options,
    ) {
        Ok(encoder) => encoder,
        Err(failure) => {
            report(format_args!("follow {label} refused: {failure}"));
            return None;
        }
    };
    let (w, h) = (width as usize, height as usize);
    let mut pacer = Pacer {
        encoder,
        waiter,
        ring: [(); RING].map(|()| surface(w, h)),
        frame: 0,
        skipped: 0,
        force: false,
    };
    let step = |pacer: &mut Pacer, pace: u32| {
        let start = Instant::now();
        pacer.run(Some(pace), start + SETTLE, |_| {});
        let (submitted, dropped) = (pacer.frame, pacer.encoder.dropped());
        let (mut bits, mut units) = (0u64, 0usize);
        pacer.run(Some(pace), start + STEP, |unit| {
            bits += unit.bytes.len() as u64 * 8;
            units += 1;
        });
        let submitted = pacer.frame - submitted;
        let produced = bits as f64 / (STEP - SETTLE).as_secs_f64();
        Followed {
            pace,
            submitted,
            units,
            dropped: pacer.encoder.dropped() - dropped,
            error: produced / (bpf * f64::from(pace)),
            per_picture: bits as f64 / submitted.max(1) as f64 / bpf,
            per_unit: bits as f64 / units.max(1) as f64 / bpf,
        }
    };
    let print = |model: &str, step: &Followed| {
        report(format_args!(
            "follow {label} model={model} pace={} submitted={} units={} dropped={} produced_over_target={:.2} bits_per_picture_over_bpf={:.2} bits_per_unit_over_bpf={:.2}",
            step.pace,
            step.submitted,
            step.units,
            step.dropped,
            step.error,
            step.per_picture,
            step.per_unit,
        ));
    };
    let first = step(&mut pacer, NOMINAL_FPS);
    print("both", &first);
    let mut errors = Vec::new();
    for model in ["nominal", "timestamp"] {
        pacer.encoder.set_bitrate(at_nominal);
        pacer.run(Some(NOMINAL_FPS), Instant::now() + SETTLE, |_| {});
        let mut steps = Vec::new();
        for pace in FOLLOW_PACES {
            if model == "timestamp" {
                pacer.encoder.set_bitrate((bpf * f64::from(pace)) as u32);
            }
            let followed = step(&mut pacer, pace);
            print(model, &followed);
            steps.push(followed);
        }
        errors.push(steps);
        // After the sweep, so that no IDR's payback falls in a step.
        for pace in [10, 5] {
            let bitrate = if model == "timestamp" {
                bpf * f64::from(pace)
            } else {
                bpf * f64::from(NOMINAL_FPS)
            };
            pacer.encoder.set_bitrate(bitrate as u32);
            pacer.run(Some(pace), Instant::now() + SETTLE, |_| {});
            forced_idr(
                &mut pacer,
                pace,
                bpf,
                &format!("follow {label} model={model}"),
            );
        }
    }
    let (nominal, timestamp) = (&errors[0], &errors[1]);
    let smaller = nominal
        .iter()
        .zip(timestamp)
        .all(|(nominal, timestamp)| timestamp.error.ln().abs() < nominal.error.ln().abs());
    let within: Vec<String> = timestamp
        .iter()
        .map(|step| format!("{}:{}", step.pace, (0.75..=1.25).contains(&step.error)))
        .collect();
    Some(format!(
        "follow_summary {label} timestamp_error_smaller_everywhere={smaller} timestamp_within_25_percent=[{}]",
        within.join(" ")
    ))
}

/// How long after a forced IDR its payback is watched.
const AFTER_IDR: Duration = Duration::from_secs(2);

/// Force an IDR at `pace` and print its size against the bits per frame,
/// its PSNR, and the pictures handed over and dropped over `AFTER_IDR`.
fn forced_idr(pacer: &mut Pacer, pace: u32, bpf: f64, label: &str) {
    pacer.encoder.probe(|probe| probe.quality.clear());
    pacer.force = true;
    let mut idr = None;
    let (submitted, dropped) = (pacer.frame, pacer.encoder.dropped());
    pacer.run(Some(pace), Instant::now() + AFTER_IDR, |unit| {
        if unit.format.keyframe && idr.is_none() {
            idr = Some((unit.format.pts_us, unit.bytes.len() as u64 * 8));
        }
    });
    let (submitted, dropped) = (pacer.frame - submitted, pacer.encoder.dropped() - dropped);
    let Some((pts, bits)) = idr else {
        report(format_args!(
            "{label} pace={pace} forced_idr=none submitted={submitted} dropped={dropped}"
        ));
        return;
    };
    let error = pacer.encoder.probe(|probe| {
        probe
            .quality
            .iter()
            .find(|(at, _)| *at == pts)
            .map(|(_, error)| *error)
    });
    report(format_args!(
        "{label} pace={pace} forced_idr_bits={bits} idr_over_bpf={:.1} idr_psnr={:.2} submitted={submitted} dropped={dropped}",
        bits as f64 / bpf,
        error.map_or(f64::NAN, |error| 10.0 * (255.0 * 255.0 / error).log10()),
    ));
}

/// Thread C's pacing of one encoder over a ring of pictures, as
/// `video_bench` paces Media Foundation, behind a Mac host's gate: a tick
/// that finds `VT_IN_FLIGHT` units in flight skipped, as thread C skips it
/// (`MacVideo::full`), and one that finds the submit thread busy armed.
struct Pacer {
    encoder: Encoder,
    waiter: Waiter,
    ring: [CFRetained<CVPixelBuffer>; RING],
    /// Pictures submitted.
    frame: u64,
    /// Ticks spent on units in flight, which submitted nothing.
    skipped: u64,
    /// The next picture is an IDR.
    force: bool,
}
const _: () = assert!(
    VT_IN_FLIGHT < RING,
    "a picture is painted again only once its unit is out"
);
impl Pacer {
    /// Until `until`: a picture each tick at `pace`, none while `None`; each
    /// unit out goes to `unit`. A tick that finds the submit thread busy
    /// stays armed until that thread wakes this one.
    fn run(
        &mut self,
        pace: Option<u32>,
        until: Instant,
        mut unit: impl FnMut(&crate::EncodedFrame),
    ) {
        let mut next_tick = Instant::now();
        loop {
            while let Some(out) = self.encoder.drain().unwrap() {
                unit(&out);
            }
            let now = Instant::now();
            if now >= until {
                return;
            }
            let Some(pace) = pace else {
                self.waiter.wait(until).unwrap();
                continue;
            };
            let period = Duration::from_secs(1) / pace;
            if now >= next_tick && !self.encoder.waiting() {
                match self.encoder.admit(VT_IN_FLIGHT) {
                    Admit::Full => {
                        self.skipped += 1;
                        next_tick = (next_tick + period).max(now + period * 3 / 4);
                    }
                    Admit::Busy => {}
                    Admit::Free => {
                        let picture = &self.ring[self.frame as usize % RING];
                        paint(picture, self.frame);
                        let keyframe = self.frame == 0
                            || std::mem::take(&mut self.force)
                            || self.encoder.keyframe_due();
                        self.encoder.encode(picture, keyframe, Unit::Fresh).unwrap();
                        self.frame += 1;
                        next_tick = (next_tick + period).max(now + period * 3 / 4);
                    }
                }
            }
            let wait = if self.encoder.waiting() {
                now + LATE_OUTPUT
            } else {
                next_tick
            };
            self.waiter.wait(wait.min(until)).unwrap();
        }
    }
}

/// An IOSurface-backed NV12 picture, which the encoder reads in place as it
/// reads ScreenCaptureKit's.
pub(super) fn surface(width: usize, height: usize) -> CFRetained<CVPixelBuffer> {
    let none = super::cf::dictionary(&[]);
    // SAFETY: a static key.
    let attributes =
        super::cf::dictionary(&[(unsafe { kCVPixelBufferIOSurfacePropertiesKey }, &none)]);
    let mut out = std::ptr::null_mut();
    // SAFETY: `out` is a local the call fills; the attributes outlive it.
    let status = unsafe {
        CVPixelBufferCreate(
            None,
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            Some(&attributes),
            NonNull::from(&mut out),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: a Create-rule result.
    unsafe { CFRetained::from_raw(NonNull::new(out).unwrap()) }
}

/// Picture `frame` of the pattern: rows of block text scrolling up the left
/// half, a still ramp on the right, grey chroma, and fresh grain of ±16 over
/// all of the luma, which no reference predicts.
fn paint(picture: &CVPixelBuffer, frame: u64) {
    let size = (
        CVPixelBufferGetWidth(picture),
        CVPixelBufferGetHeight(picture),
    );
    paint_content(picture, frame, size);
}

/// `paint` into the top-left `content` of `picture`, a padded frame, and
/// black around it, as ScreenCaptureKit fills its background: the content
/// is the picture `paint` paints at that size.
fn paint_content(picture: &CVPixelBuffer, frame: u64, content: (usize, usize)) {
    let width = CVPixelBufferGetWidth(picture);
    let (content_width, content_height) = content;
    assert!(content_width <= width && content_height <= CVPixelBufferGetHeight(picture));
    let mut grain = frame.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    // SAFETY: locked around the writes.
    assert_eq!(
        unsafe { CVPixelBufferLockBaseAddress(picture, CVPixelBufferLockFlags(0)) },
        0
    );
    for plane in 0..2 {
        let stride = CVPixelBufferGetBytesPerRowOfPlane(picture, plane);
        let rows = CVPixelBufferGetHeightOfPlane(picture, plane);
        let base = CVPixelBufferGetBaseAddressOfPlane(picture, plane).cast::<u8>();
        assert!(!base.is_null() && stride >= width);
        // SAFETY: the locked plane's rows, `stride` bytes each.
        let bytes = unsafe { std::slice::from_raw_parts_mut(base, stride * rows) };
        for (y, row) in bytes.chunks_exact_mut(stride).enumerate() {
            // NV12's chroma interleaves U and V: as many bytes a row as luma.
            let row = &mut row[..width];
            if plane == 1 {
                row.fill(128);
                continue;
            }
            // Video range's black.
            row.fill(16);
            if y >= content_height {
                continue;
            }
            let row = &mut row[..content_width];
            text_and_ramp(row, y, frame);
            for chunk in row.chunks_mut(8) {
                grain ^= grain << 13;
                grain ^= grain >> 7;
                grain ^= grain << 17;
                for (pixel, noise) in chunk.iter_mut().zip(grain.to_le_bytes()) {
                    *pixel = pixel.saturating_add(noise & 31).saturating_sub(16);
                }
            }
        }
    }
    // SAFETY: locked above.
    unsafe { CVPixelBufferUnlockBaseAddress(picture, CVPixelBufferLockFlags(0)) };
}

/// Luma row `y` of picture `frame`: 8 × 16 glyph cells, most of them inked,
/// scrolling up 4 rows a picture on the left half; a ramp on the right.
fn text_and_ramp(row: &mut [u8], y: usize, frame: u64) {
    let half = row.len() / 2;
    let line = y as u64 + frame * 4;
    let (text_row, inner_y) = (line / 16, line % 16);
    let (text, ramp) = row.split_at_mut(half);
    for (x, pixel) in text.iter_mut().enumerate() {
        let cell = (x / 8) as u64;
        let mut hash =
            text_row.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ cell.wrapping_mul(0xC2B2_AE3D);
        hash ^= hash >> 29;
        let inked = hash & 3 != 0 && (2..14).contains(&inner_y) && (1..7).contains(&(x % 8));
        *pixel = if inked { 48 } else { 208 };
    }
    for (x, pixel) in ramp.iter_mut().enumerate() {
        *pixel = (16 + (half + x + y) / 8 % 224) as u8;
    }
}

/// What a VideoToolbox submit costs thread C on this Mac, and what an input
/// queued meanwhile waits. A session whose size is a multiple of 16 encodes
/// inside `VTCompressionSessionEncodeFrame`, which the encoder's submit
/// thread makes, so that thread C only hands the picture over. Each case
/// paces an encoder as thread C paces it, on `PAINTED` pictures painted
/// before the run, so the pacing thread does nothing else: each tick taken
/// at its start, two never closer than three quarters of a period (`Pacer`),
/// a Mac host's gate (`Encoder::admit`: a tick that finds the units in
/// flight skipped, as thread C skips it on `MacVideo::full`, and one that
/// finds the submit thread busy left armed), and, after a submit that
/// found the submit thread busy, a wait for that thread's wake rather than
/// the tick (`MacVideo::idle_until`). A reader thread queues an input every
/// millisecond and wakes the pacing thread, which takes the queued inputs
/// before and after each submit, as thread C drains its lane. Each case
/// prints, over `MEASURED` after `WARM`: pictures submitted and units out a
/// second, ticks spent on units in flight (`skipped_per_s`), due ticks that
/// found the submit thread busy and stayed armed (`armed_per_s`), the
/// encode call on the pacing thread (p50, p99, max), how long a queued
/// input waited for the pacing thread (p50, p99, max), and the units' dwell
/// (p50, p95). The bitrate is Balanced's starting bits per frame at the
/// case's pace, scaled by its size as a session's QoS scales it.
///
/// Minutes of one Mac's hardware: run it in release mode on a quiet
/// machine, one test at a time:
/// `cargo test --release -p pb-mapper-desktop-host --lib -- --ignored --nocapture
/// --test-threads=1 video_toolbox_submit_blocking`.
#[test]
#[ignore = "a measurement: about 2.5 minutes of encoding, in release mode"]
fn video_toolbox_submit_blocking() {
    let sizes = [
        (1920, 1080),
        (1920, 1200),
        (2560, 1440),
        (3328, 2160),
        (3840, 2160),
    ];
    for (width, height) in sizes {
        let ring = painted(width, height);
        for codec in [VideoCodec::H264, VideoCodec::H265] {
            for pace in [60, 120] {
                paced_case(codec, &ring, pace, SUBMIT_DEPTH);
            }
        }
    }
}

/// VideoToolbox's queue at sizes it encodes asynchronously (not multiples
/// of 16, as a MacBook's built-in display at its default resolution gives),
/// and one it encodes inside the call: `video_toolbox_submit_blocking`'s
/// cases with the submit gate at four units and at two. Run it as that one
/// is: `cargo test --release -p pb-mapper-desktop-host --lib -- --ignored
/// --nocapture --test-threads=1 video_toolbox_in_flight`.
#[test]
#[ignore = "a measurement: about 3 minutes of encoding, in release mode"]
fn video_toolbox_in_flight() {
    for (width, height) in [(3024, 1964), (3340, 2160), (1920, 1080)] {
        let ring = painted(width, height);
        for codec in [VideoCodec::H264, VideoCodec::H265] {
            for pace in [60, 120] {
                for depth in [4, 2] {
                    paced_case(codec, &ring, pace, depth);
                }
            }
        }
    }
}

/// Rounds `video_toolbox_padded` runs, each pair's order alternating.
const PADDED_ROUNDS: usize = 5;

/// What coding a frame padded to a multiple of 16 gains VideoToolbox at
/// sizes a Mac host pads: 1920x1080, a 14-inch MacBook Pro's 3024x1964
/// fitted to 1440p (2216x1440) and at Native, a 13-inch MacBook Air's
/// 2940x1912, and a 16-inch MacBook Pro's 3456x2234 fitted to 4K
/// (3340x2160). At each size, for both codecs, paced at 60 and 120 as
/// thread C paces with `VT_IN_FLIGHT` units, three arms: a session at the
/// content's own size on pictures of that size (unpadded), the content in
/// the top left of a padded frame, black around it, whose SPS crops it
/// (padded), and a session at the content's own size on pictures of that
/// size whose buffers say they extend to the padded size (extended, their
/// extension filled from their edges): what a host already had where
/// ScreenCaptureKit's own pictures extend so, which `macos_capture_layout`
/// says. Over `PADDED_ROUNDS` rounds, each starting the arms one further
/// along. Each case prints `video_toolbox_submit_blocking`'s line; at the
/// end each size, codec and pace prints the medians of its rounds: units
/// out a second, their dwell's p50 and the VideoToolbox call's p50 on the
/// submit thread, for each arm. Run it as that one is:
/// `cargo test --release -p pb-mapper-desktop-host --lib -- --ignored
/// --nocapture --test-threads=1 video_toolbox_padded`.
#[test]
#[ignore = "a measurement: about 30 minutes of encoding, in release mode"]
fn video_toolbox_padded() {
    const ARMS: [&str; 3] = ["unpadded", "padded", "extended"];
    let sizes = [
        (1920, 1080),
        (2216, 1440),
        (2940, 1912),
        (3024, 1964),
        (3340, 2160),
    ];
    let codecs = [VideoCodec::H264, VideoCodec::H265];
    let paces = [60, 120];
    // Each case's rounds, by arm, in the order of the loops.
    let mut cases: Vec<(String, [Vec<PacedSummary>; 3])> = Vec::new();
    for round in 0..PADDED_ROUNDS {
        let mut case = 0;
        for (width, height) in sizes {
            let (exact, padded) = (Frame::exact(width, height), Frame::padded(width, height));
            let rings = [
                (exact, painted_frame(exact)),
                (padded, painted_frame(padded)),
                (exact, painted_extended(padded)),
            ];
            for codec in codecs {
                for pace in paces {
                    if cases.len() == case {
                        let label = format!(
                            "codec={codec:?} size={width}x{height} coded={}x{} pace={pace}",
                            padded.coded.0, padded.coded.1
                        );
                        cases.push((label, Default::default()));
                    }
                    let runs: Vec<_> = (0..ARMS.len())
                        .map(|step| (round + step) % ARMS.len())
                        .map(|arm| {
                            let (frame, ring) = &rings[arm];
                            (arm, paced_frame(codec, ring, *frame, pace, VT_IN_FLIGHT))
                        })
                        .collect();
                    // A case runs all three arms or none.
                    if runs.iter().all(|(_, summary)| summary.is_some()) {
                        for (arm, summary) in runs {
                            cases[case].1[arm].extend(summary);
                        }
                    }
                    case += 1;
                }
            }
        }
    }
    let median = |runs: &[PacedSummary], read: fn(&PacedSummary) -> f64| {
        let mut values: Vec<f64> = runs.iter().map(read).collect();
        values.sort_by(f64::total_cmp);
        values.get(values.len() / 2).copied().unwrap_or(f64::NAN)
    };
    for (label, arms) in &cases {
        let mut line = format!("summary {label} rounds={}", arms[0].len());
        for (name, runs) in ARMS.iter().zip(arms) {
            line += &format!(
                " {name}_units_per_s={:.1} {name}_dwell_p50_ms={:.2} {name}_vt_call_p50_us={:.0}",
                median(runs, |run| run.units_per_s),
                median(runs, |run| run.dwell_p50_ms),
                median(runs, |run| f64::from(run.vt_call_p50_us)),
            );
        }
        report(format_args!("{line}"));
    }
}

/// The pictures each paced case encodes in turn.
const PAINTED: usize = 8;
/// How long a paced case runs before, and while, it is measured.
const WARM: Duration = Duration::from_secs(1);
const MEASURED: Duration = Duration::from_secs(5);
/// How often the emulated reader queues an input.
const INPUT_INTERVAL: Duration = Duration::from_millis(1);
/// The submit gate `video_toolbox_submit_blocking` runs at: a Mac host's.
const SUBMIT_DEPTH: usize = VT_IN_FLIGHT;

/// `PAINTED` IOSurface pictures of the pattern, painted once.
fn painted(width: usize, height: usize) -> Vec<CFRetained<CVPixelBuffer>> {
    painted_frame(Frame::exact(width as u32, height as u32))
}

/// `PAINTED` IOSurface pictures of `frame`'s coded size, the pattern at its
/// content's size in their top left, painted once.
fn painted_frame(frame: Frame) -> Vec<CFRetained<CVPixelBuffer>> {
    let size = |(width, height): (u32, u32)| (width as usize, height as usize);
    let (coded, content) = (size(frame.coded), size(frame.content));
    (0..PAINTED)
        .map(|index| {
            let picture = surface(coded.0, coded.1);
            paint_content(&picture, index as u64, content);
            picture
        })
        .collect()
}

/// `PAINTED` IOSurface pictures of `frame`'s content size, the pattern
/// painted once, each saying it extends to `frame`'s coded size at its
/// right and bottom (`kCVPixelBufferExtendedPixelsRightKey` and
/// `...BottomKey`), its extension filled from its edges.
fn painted_extended(frame: Frame) -> Vec<CFRetained<CVPixelBuffer>> {
    use objc2_core_video::{
        CVPixelBufferFillExtendedPixels, kCVPixelBufferExtendedPixelsBottomKey,
        kCVPixelBufferExtendedPixelsRightKey,
    };
    let (width, height) = (frame.content.0 as usize, frame.content.1 as usize);
    let extension = (
        frame.coded.0 - frame.content.0,
        frame.coded.1 - frame.content.1,
    );
    let right = cf::number(i64::from(extension.0));
    let bottom = cf::number(i64::from(extension.1));
    let none = cf::dictionary(&[]);
    // SAFETY: static keys.
    let attributes = unsafe {
        cf::dictionary(&[
            (kCVPixelBufferIOSurfacePropertiesKey, &none),
            (kCVPixelBufferExtendedPixelsRightKey, &right),
            (kCVPixelBufferExtendedPixelsBottomKey, &bottom),
        ])
    };
    (0..PAINTED)
        .map(|index| {
            let mut out = std::ptr::null_mut();
            // SAFETY: `out` is a local the call fills; the attributes
            // outlive it.
            let status = unsafe {
                CVPixelBufferCreate(
                    None,
                    width,
                    height,
                    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                    Some(&attributes),
                    NonNull::from(&mut out),
                )
            };
            assert_eq!(status, 0);
            // SAFETY: a Create-rule result.
            let picture = unsafe { CFRetained::from_raw(NonNull::new(out).unwrap()) };
            assert_eq!(extended(&picture), extension);
            paint_content(&picture, index as u64, (width, height));
            assert_eq!(CVPixelBufferFillExtendedPixels(&picture), 0);
            picture
        })
        .collect()
}

/// The pixels `picture` says it extends by at its right and its bottom.
fn extended(picture: &CVPixelBuffer) -> (u32, u32) {
    let (mut left, mut right, mut top, mut bottom) = (0usize, 0usize, 0usize, 0usize);
    // SAFETY: out pointers to locals.
    unsafe {
        objc2_core_video::CVPixelBufferGetExtendedPixels(
            picture,
            &mut left,
            &mut right,
            &mut top,
            &mut bottom,
        )
    };
    (right as u32, bottom as u32)
}

/// One paced case's samples, in microseconds, and counts.
#[derive(Default)]
struct Paced {
    submitted: u32,
    units: u32,
    skipped: u32,
    /// Due ticks that found the submit thread busy and stayed armed.
    armed: u32,
    calls: Vec<u32>,
    waits: Vec<u32>,
    dwell: Vec<u32>,
}
impl Paced {
    /// Take the queued inputs at `now`, as thread C drains its lane.
    fn lane(&mut self, inputs: &std::sync::mpsc::Receiver<Instant>, measuring: bool) {
        let now = Instant::now();
        while let Ok(queued) = inputs.try_recv() {
            if measuring {
                self.waits
                    .push(micros(now.saturating_duration_since(queued)));
            }
        }
    }
}

fn micros(duration: Duration) -> u32 {
    u32::try_from(duration.as_micros()).unwrap_or(u32::MAX)
}

/// The `share` quantile of `samples`, sorted in place.
pub(super) fn quantile(samples: &mut [u32], share: f64) -> u32 {
    samples.sort_unstable();
    let index = ((samples.len() as f64 * share) as usize).min(samples.len().saturating_sub(1));
    samples.get(index).copied().unwrap_or(0)
}

/// One case of `codec` at `pace` over `ring`, its gate at `depth`, the
/// session at the ring's own size.
fn paced_case(codec: VideoCodec, ring: &[CFRetained<CVPixelBuffer>], pace: u32, depth: usize) {
    let width = CVPixelBufferGetWidth(&ring[0]) as u32;
    let height = CVPixelBufferGetHeight(&ring[0]) as u32;
    paced_frame(codec, ring, Frame::exact(width, height), pace, depth);
}

/// What a paced case measured: units out a second, their dwell's p50 in
/// milliseconds, and the p50 of the VideoToolbox encode calls the submit
/// thread made, in microseconds: milliseconds where VideoToolbox encodes
/// inside the call, tens of microseconds where it encodes in the
/// background.
#[derive(Clone, Copy, Debug)]
struct PacedSummary {
    units_per_s: f64,
    dwell_p50_ms: f64,
    vt_call_p50_us: u32,
}

/// One case of `codec` at `pace` over `ring`, pictures of `frame`'s coded
/// size, the session coding `frame`, its gate at `depth`; `None` where this
/// Mac makes no such session. The bitrate is scaled by the content's size,
/// as a session's QoS scales it by the size its units say.
fn paced_frame(
    codec: VideoCodec,
    ring: &[CFRetained<CVPixelBuffer>],
    frame: Frame,
    pace: u32,
    depth: usize,
) -> Option<PacedSummary> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let (width, height) = frame.content;
    let coded = if frame.cropped() {
        format!(" coded={}x{}", frame.coded.0, frame.coded.1)
    } else {
        match extended(&ring[0]) {
            (0, 0) => String::new(),
            (right, bottom) => format!(" extended={right}x{bottom}"),
        }
    };
    let label = format!("codec={codec:?} size={width}x{height}{coded} pace={pace} depth={depth}");
    if !super::encoder::encodes(codec) {
        report(format_args!("{label} skipped: no hardware encoder"));
        return None;
    }
    let scale = (f64::from(width) * f64::from(height) / (1920.0 * 1080.0))
        .powf(0.75)
        .clamp(0.4, 3.0);
    let bitrate = (66_667.0 * scale * f64::from(pace)) as u32;
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let mut encoder = match Encoder::new(codec, frame, pace, bitrate, &Waker(wake.clone())) {
        Ok(encoder) => encoder,
        Err(failure) => {
            report(format_args!("{label} refused: {failure}"));
            return None;
        }
    };
    // The reader: an input every millisecond, queued, and thread C woken.
    let (lane, inputs) = std::sync::mpsc::channel::<Instant>();
    let stop = Arc::new(AtomicBool::new(false));
    let reader = std::thread::spawn({
        let (wake, stop) = (wake.clone(), Arc::clone(&stop));
        move || {
            let own = Wake::new();
            let timer = Waiter::new(&own).unwrap();
            let mut next = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                next += INPUT_INTERVAL;
                while Instant::now() < next {
                    timer.wait(next).unwrap();
                }
                if lane.send(Instant::now()).is_err() {
                    return;
                }
                wake.notify();
            }
        }
    });
    let start = Instant::now();
    let (from, until) = (start + WARM, start + WARM + MEASURED);
    let mut pacer = crate::pacer::Pacer::new(pace, start);
    let mut paced = Paced::default();
    let (mut frame, mut keyframe) = (0, true);
    let mut probed = false;
    loop {
        let now = Instant::now();
        let measuring = now >= from;
        if measuring && !probed {
            encoder.probe(|probe| probe.calls.clear());
            probed = true;
        }
        paced.lane(&inputs, measuring);
        while let Some(unit) = encoder.drain().unwrap() {
            if measuring {
                paced.units += 1;
                paced.dwell.push(unit.format.encode_us);
            }
        }
        if now >= until {
            break;
        }
        // `MacVideo::idle_until`: a submit that found the submit thread busy
        // waits for its wake, not the tick.
        if pacer.due(now) && !encoder.waiting() {
            keyframe |= encoder.keyframe_due();
            match encoder.admit(depth) {
                Admit::Full => {
                    paced.skipped += u32::from(measuring);
                    pacer.consume(now, None);
                }
                Admit::Busy => paced.armed += u32::from(measuring),
                Admit::Free => {
                    let called = Instant::now();
                    encoder
                        .encode(&ring[frame % ring.len()], keyframe, Unit::Fresh)
                        .unwrap();
                    let call = called.elapsed();
                    if measuring {
                        paced.calls.push(micros(call));
                        paced.submitted += 1;
                    }
                    (frame, keyframe) = (frame + 1, false);
                    pacer.consume(now, None);
                }
            }
            paced.lane(&inputs, measuring);
        }
        let wait = if encoder.waiting() {
            now + LATE_OUTPUT
        } else {
            pacer.earliest()
        };
        waiter.wait(wait.min(until)).unwrap();
    }
    stop.store(true, Ordering::Relaxed);
    reader.join().unwrap();
    let mut vt_calls = encoder.probe(|probe| std::mem::take(&mut probe.calls));
    let seconds = MEASURED.as_secs_f64();
    let Paced {
        submitted,
        units,
        skipped,
        armed,
        mut calls,
        mut waits,
        mut dwell,
    } = paced;
    let summary = PacedSummary {
        units_per_s: f64::from(units) / seconds,
        dwell_p50_ms: f64::from(quantile(&mut dwell, 0.5)) / 1000.0,
        vt_call_p50_us: quantile(&mut vt_calls, 0.5),
    };
    report(format_args!(
        "{label} bitrate={bitrate} submitted_per_s={:.1} units_per_s={:.1} skipped_per_s={:.1} armed_per_s={:.1} call_p50_us={} call_p99_us={} call_max_us={} input_wait_p50_us={} input_wait_p99_us={} input_wait_max_us={} vt_call_p50_us={} dwell_p50_ms={:.2} dwell_p95_ms={:.2}",
        f64::from(submitted) / seconds,
        f64::from(units) / seconds,
        f64::from(skipped) / seconds,
        f64::from(armed) / seconds,
        quantile(&mut calls, 0.5),
        quantile(&mut calls, 0.99),
        quantile(&mut calls, 1.0),
        quantile(&mut waits, 0.5),
        quantile(&mut waits, 0.99),
        quantile(&mut waits, 1.0),
        summary.vt_call_p50_us,
        f64::from(quantile(&mut dwell, 0.5)) / 1000.0,
        f64::from(quantile(&mut dwell, 0.95)) / 1000.0,
    ));
    Some(summary)
}

/// `MacDesktop` reads WindowServer for every check the injection boundary,
/// a display mode change and the context check make (`prepare`, `display`,
/// `display_matches`), and lets the checks around a capture or a pointer
/// read (`prepare_recent`, `display_matches_recent`) take one that passed
/// within `REUSE`; after a forget, as its own mode change makes, they read.
/// Needs no grant. A runner without a display skips; where the session
/// check fails (a locked screen), only its failure is checked, which is
/// read every time and never reused.
#[test]
fn only_capture_and_the_pointer_reuse_a_mac_desktop_check() {
    use crate::{DisplaySelection, platform::Desktop};

    let Ok(display) = desktop::resolve(&DisplaySelection::Primary) else {
        // Past the harness's capture, so that the log says so.
        let _ = writeln!(
            std::io::stderr(),
            "skipped {}: this Mac has no active display",
            module_path!()
        );
        return;
    };
    let mut mac = desktop::MacDesktop::open(&display).unwrap();
    let expected = mac.display().unwrap();
    let matches = |mac: &mut desktop::MacDesktop, recent: bool| {
        let matched = if recent {
            mac.display_matches_recent(&expected)
        } else {
            mac.display_matches(&expected)
        };
        assert!(matched.unwrap(), "the display changed during the test");
    };

    // The geometry: a fresh check reads every time, and renews what the
    // recent ones take.
    let fresh = reads_in(&mut mac, |mac| {
        matches(mac, false);
        matches(mac, false);
        mac.display().unwrap();
    });
    assert_eq!(fresh, (0, 3));
    let recent = reads_in(&mut mac, |mac| {
        mac.forget_recent();
        mac.display().unwrap();
        matches(mac, true);
        matches(mac, true);
    });
    assert_eq!(recent, (0, 1));
    let forgot = reads_in(&mut mac, |mac| {
        matches(mac, false);
        mac.forget_recent();
        matches(mac, true);
        matches(mac, true);
    });
    assert_eq!(forgot, (0, 2));

    // The session: the same, while it passes.
    if let Err(failure) = mac.prepare(|| {}) {
        let failing = reads_in(&mut mac, |mac| {
            for _ in 0..2 {
                let switched = Cell::new(false);
                assert!(mac.prepare_recent(|| switched.set(true)).is_err());
                assert!(switched.get(), "a failed check releases what is held");
            }
        });
        assert_eq!(failing, (2, 0));
        let _ = writeln!(
            std::io::stderr(),
            "{}: the session check fails here ({failure}): only its failure was checked",
            module_path!()
        );
        return;
    }
    let fresh = reads_in(&mut mac, |mac| {
        mac.prepare(|| {}).unwrap();
        mac.prepare(|| {}).unwrap();
    });
    assert_eq!(fresh, (2, 0));
    let recent = reads_in(&mut mac, |mac| {
        mac.forget_recent();
        mac.prepare(|| {}).unwrap();
        mac.prepare_recent(|| {}).unwrap();
        mac.prepare_recent(|| {}).unwrap();
    });
    assert_eq!(recent, (1, 0));
    let forgot = reads_in(&mut mac, |mac| {
        mac.prepare(|| {}).unwrap();
        mac.forget_recent();
        mac.prepare_recent(|| {}).unwrap();
        mac.prepare_recent(|| {}).unwrap();
    });
    assert_eq!(forgot, (2, 0));
}

/// The WindowServer reads, of the session and of the geometry, that `round`
/// makes of `mac` in a run that takes under `REUSE`: a run a stalled runner
/// stretches past it proves nothing, and runs again.
fn reads_in(mac: &mut desktop::MacDesktop, round: impl Fn(&mut desktop::MacDesktop)) -> (u32, u32) {
    for _ in 0..5 {
        let (before, started) = (mac.reads(), Instant::now());
        round(mac);
        let after = mac.reads();
        if started.elapsed() < REUSE {
            return (after.0 - before.0, after.1 - before.1);
        }
    }
    panic!("five runs each took {REUSE:?} or more");
}

/// What the desktop check around each capture and pointer read costs thread
/// C and WindowServer on this Mac. `PlatformBackend::verify` makes two
/// around each capture and two around each pointer read. Each reads the
/// login's session (`CGSessionCopyCurrentDictionary` and two lookups) and
/// the display's geometry (`CGDisplayBounds`, `CGDisplayCopyDisplayMode`)
/// from WindowServer, unless one that passed within `REUSE` answers
/// (`recent`, as capture and the pointer ask). It prints, for verifies that
/// read each time (`recent=false`) and that may reuse (`recent=true`):
/// - back to back, 10,000 rounds of a capture's two verifies: microseconds
///   per verify on the wall, of this thread's CPU and of WindowServer's
///   (`ps`, to 10 ms), and reads per verify where it counts them;
/// - paced for 10 s as thread C paces a 60 FPS session, two verifies every
///   1/60 s and two every 16 ms for the pointer, after an idle arm that
///   shows WindowServer's own CPU: verifies, verifies over 10 µs and
///   WindowServer reads a second, and milliseconds a second spent in
///   verifies and of this thread's and WindowServer's CPU.
///
/// While the session check passes, the verifies are `MacDesktop`'s. While
/// it fails (a locked screen, or a login away from the console), a failure
/// is never reused, so the verifies are the same reads through the same
/// `Reuse` policy with the session's answer taken as a pass, and
/// `MacDesktop`'s own recent verifies are timed as well, each of which
/// reads. Needs no Screen Recording: `cargo test --release -p
/// pb-mapper-desktop --lib -- --ignored --nocapture session_check`.
#[test]
#[ignore = "a measurement: about 35 seconds of desktop checks, in release mode"]
fn session_check_cost() {
    use crate::{DisplaySelection, platform::Desktop};

    let Ok(display) = desktop::resolve(&DisplaySelection::Primary) else {
        report(format_args!("skipped: this Mac has no active display"));
        return;
    };
    let mut mac = desktop::MacDesktop::open(&display).unwrap();
    let expected = mac.display().unwrap();
    let passing = match mac.prepare(|| {}) {
        Ok(()) => true,
        Err(failure) => {
            report(format_args!("the session check fails here: {failure}"));
            false
        }
    };
    report(format_args!(
        "display {}x{} at ({}, {}) verifies={}",
        expected.width,
        expected.height,
        expected.x,
        expected.y,
        if passing {
            "mac_desktop"
        } else {
            "reads_as_passing"
        },
    ));
    let mut bench = Bench {
        mac,
        expected,
        passing,
        reuse: Reuse::default(),
        reads: 0,
    };
    for recent in [false, true] {
        let label = format!("recent={recent}");
        back_to_back(&mut bench, &label, !passing, |bench| bench.verify(recent));
    }
    if !passing {
        let label = "mac_desktop_failing recent=true";
        back_to_back(&mut bench, label, false, |bench| {
            assert!(!bench.mac_verify(true));
        });
    }
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    for arm in [None, Some(false), Some(true)] {
        paced(&mut bench, &waiter, arm);
    }
}

/// Rounds of a capture's two verifies, back to back.
const ROUNDS: u32 = 10_000;
/// How long each paced arm runs.
const PACED: Duration = Duration::from_secs(10);
/// A verify slower than this read WindowServer: on the M6 that measured it,
/// a read took tens of microseconds, and a reused answer well under one.
const READ: Duration = Duration::from_micros(10);

/// The verifies `session_check_cost` times.
struct Bench {
    mac: desktop::MacDesktop,
    expected: crate::Display,
    /// Whether the session check passes here.
    passing: bool,
    /// The policy over the reads, for a session check that fails here.
    reuse: Reuse<(u32, super::geometry::Geometry)>,
    /// The WindowServer reads it made through `reuse`, which it counts
    /// while the session check fails here.
    reads: u32,
}
impl Bench {
    /// One verify: `MacDesktop`'s, or its reads through `reuse`.
    fn verify(&mut self, recent: bool) {
        if self.passing {
            assert!(
                self.mac_verify(recent),
                "the desktop changed during the measurement"
            );
            return;
        }
        let (reads, expected) = (&mut self.reads, &self.expected);
        self.reuse
            .session(Instant::now(), recent, || {
                *reads += 1;
                // The read, whatever it answers.
                let _ = desktop::on_console();
                Ok(())
            })
            .unwrap();
        let fits = self
            .reuse
            .matches(
                Instant::now(),
                recent,
                || {
                    *reads += 1;
                    desktop::geometry(expected.id)
                        .map(|geometry| (expected.id, geometry))
                        .ok_or_else(|| std::io::Error::other("the display is gone"))
                },
                |(id, geometry)| geometry.matches(*id, &expected.name, expected),
            )
            .unwrap();
        assert!(fits, "the display changed during the measurement");
    }

    /// `MacDesktop`'s verify, as `PlatformBackend::verify` makes it: whether
    /// it passed.
    fn mac_verify(&mut self, recent: bool) -> bool {
        use crate::platform::Desktop;
        let (mac, expected) = (&mut self.mac, &self.expected);
        if recent {
            mac.prepare_recent(|| {}).is_ok() && mac.display_matches_recent(expected).unwrap()
        } else {
            mac.prepare(|| {}).is_ok() && mac.display_matches(expected).unwrap()
        }
    }
}

/// `ROUNDS` of two of `verify`, back to back; `counts`: whether `bench`
/// counts their reads.
fn back_to_back(bench: &mut Bench, label: &str, counts: bool, verify: impl Fn(&mut Bench)) {
    let (reads, window_server) = (bench.reads, window_server_cpu());
    let (wall, cpu) = (Instant::now(), thread_cpu());
    for _ in 0..ROUNDS {
        verify(bench);
        verify(bench);
    }
    let (wall, cpu) = (wall.elapsed(), thread_cpu() - cpu);
    let verifies = f64::from(ROUNDS * 2);
    report(format_args!(
        "back_to_back {label} verifies={verifies} wall_us_per_verify={:.3} thread_cpu_us_per_verify={:.3} window_server_cpu_us_per_verify={} reads_per_verify={}",
        wall.as_secs_f64() * 1e6 / verifies,
        cpu.as_secs_f64() * 1e6 / verifies,
        per(window_server, window_server_cpu(), verifies * 1e-6),
        counted(counts.then(|| bench.reads - reads), verifies),
    ));
}

/// One paced arm: `bench.verify(recent)` for `Some(recent)`, else nothing.
fn paced(bench: &mut Bench, waiter: &Waiter, arm: Option<bool>) {
    let capture = Duration::from_secs(1) / 60;
    let pointer = Duration::from_millis(16);
    let (reads, window_server) = (bench.reads, window_server_cpu());
    let (start, cpu) = (Instant::now(), thread_cpu());
    let (mut next_capture, mut next_pointer) = (start, start);
    let (mut verifies, mut slow, mut in_verify) = (0u32, 0u32, Duration::ZERO);
    loop {
        let now = Instant::now();
        if now >= start + PACED {
            break;
        }
        let mut rounds = 0;
        if now >= next_capture {
            next_capture = (next_capture + capture).max(now);
            rounds += 1;
        }
        if now >= next_pointer {
            next_pointer = (next_pointer + pointer).max(now);
            rounds += 1;
        }
        if let Some(recent) = arm {
            for _ in 0..rounds * 2 {
                let at = Instant::now();
                bench.verify(recent);
                let took = at.elapsed();
                in_verify += took;
                verifies += 1;
                slow += u32::from(took > READ);
            }
        }
        waiter.wait(next_capture.min(next_pointer)).unwrap();
    }
    let (wall, cpu) = (start.elapsed().as_secs_f64(), thread_cpu() - cpu);
    let label = arm.map_or_else(|| "idle".to_owned(), |recent| format!("recent={recent}"));
    report(format_args!(
        "paced {label} seconds={wall:.2} verifies_per_s={:.1} over_10us_per_s={:.1} reads_per_s={} verify_wall_ms_per_s={:.3} thread_cpu_ms_per_s={:.3} window_server_cpu_ms_per_s={}",
        f64::from(verifies) / wall,
        f64::from(slow) / wall,
        counted((!bench.passing).then(|| bench.reads - reads), wall),
        in_verify.as_secs_f64() * 1e3 / wall,
        cpu.as_secs_f64() * 1e3 / wall,
        per(window_server, window_server_cpu(), wall * 1e-3),
    ));
}

/// `reads` per `count`, where they were counted.
fn counted(reads: Option<u32>, count: f64) -> String {
    reads.map_or_else(
        || "uncounted".into(),
        |reads| format!("{:.3}", f64::from(reads) / count),
    )
}

/// This thread's CPU time.
fn thread_cpu() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a local the call fills.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) },
        0
    );
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

/// WindowServer's CPU time, as `ps` reads it (to 10 ms), where it can.
fn window_server_cpu() -> Option<Duration> {
    let pid = std::process::Command::new("pgrep")
        .args(["-x", "WindowServer"])
        .output()
        .ok()?;
    let pid = String::from_utf8(pid.stdout).ok()?;
    let time = std::process::Command::new("ps")
        .args(["-o", "time=", "-p", pid.trim()])
        .output()
        .ok()?;
    let time = String::from_utf8(time.stdout).ok()?;
    let seconds = time.trim().split(':').try_fold(0.0, |total: f64, part| {
        Some(total * 60.0 + part.parse::<f64>().ok()?)
    })?;
    Some(Duration::from_secs_f64(seconds))
}

/// `after - before`, in seconds per `count`, or `unread`.
fn per(before: Option<Duration>, after: Option<Duration>, count: f64) -> String {
    match (before, after) {
        (Some(before), Some(after)) => {
            format!("{:.3}", after.saturating_sub(before).as_secs_f64() / count)
        }
        _ => "unread".into(),
    }
}

/// Why a measurement of live capture cannot run on this Mac now, if it
/// cannot: it needs ScreenCaptureKit, Screen Recording, and the main display
/// awake and unlocked.
fn capture_unavailable() -> Option<&'static str> {
    use objc2_core_graphics::{CGDisplayIsAsleep, CGMainDisplayID, CGPreflightScreenCaptureAccess};
    if !super::capture::available() {
        Some("ScreenCaptureKit needs macOS 12.3")
    } else if !CGPreflightScreenCaptureAccess() {
        Some("Screen Recording is not granted to this process")
    } else if CGDisplayIsAsleep(CGMainDisplayID()) {
        Some("the main display sleeps")
    } else if desktop::on_console().is_err() || desktop::is_locked() {
        Some("the screen is locked, or another login owns it")
    } else {
        None
    }
}

/// Encode calls `encode_call_p50` times.
const CALLS: usize = 30;

/// The p50 of `CALLS` VideoToolbox encode calls on `encoder`'s submit
/// thread, in microseconds, `picture` encoded each time after a keyframe
/// of it, one unit at a time: milliseconds where VideoToolbox encodes
/// inside its call, tens of microseconds where it encodes it in the
/// background.
fn encode_call_p50(encoder: &mut Encoder, picture: &CVPixelBuffer, waiter: &Waiter) -> u32 {
    keyframe(encoder, picture, waiter);
    encoder.probe(|probe| probe.calls.clear());
    for _ in 0..CALLS {
        encoder.encode(picture, false, Unit::Repeat).unwrap();
        wait_for(waiter, Duration::from_secs(3), || {
            while encoder.drain().unwrap().is_some() {}
            encoder.pending() == 0
        });
    }
    let mut calls = encoder.probe(|probe| std::mem::take(&mut probe.calls));
    quantile(&mut calls, 0.5)
}

/// What padding gains a host, which only ScreenCaptureKit's own pictures
/// say: a stream of the main display at sizes a Mac host pads (a 14-inch
/// MacBook Pro's 3024x1964 and a 13-inch MacBook Air's 2940x1912 at Native,
/// and 1920x1080), at the size itself and padded to 16. For each, the first
/// picture's layout as `macos_capture_layout` traces it (its size, the
/// pixels it says it extends by at its right and bottom, each plane's rows
/// and bytes per row) and the p50 of an H.264 session's encode calls on it
/// (`encode_call_p50`), beside a picture of the same size made here, which
/// VideoToolbox encodes in the background. Where the stream's own picture
/// is encoded inside the call, VideoToolbox already had its fast path at
/// that size and padding gains nothing. The padded picture must hold the
/// display in its top left alone (`destinationRect`): its padding stays
/// black, and the means of the content's last row and column are printed.
///
/// The main display must be awake and unlocked; the test says why when it
/// cannot run: `cargo test --release -p pb-mapper-desktop-host --lib --
/// --ignored --nocapture --test-threads=1 sck_padded_capture`.
#[test]
#[ignore = "a device check: a few seconds of capture, with Screen Recording"]
fn sck_padded_capture() {
    use super::capture::Stream;
    use objc2_core_graphics::CGMainDisplayID;

    if let Some(why) = capture_unavailable() {
        let _ = writeln!(std::io::stderr(), "skipped sck_padded_capture: {why}");
        return;
    }
    let id = CGMainDisplayID();
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    for (width, height) in [(3024, 1964), (2940, 1912), (1920, 1080)] {
        for frame in [Frame::exact(width, height), Frame::padded(width, height)] {
            let stream =
                Stream::start(id, frame, Duration::from_millis(16), &Waker(wake.clone())).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            let picture = loop {
                if let Some(taken) = stream.take(false).unwrap() {
                    break taken.picture;
                }
                assert!(Instant::now() < deadline, "no picture from the stream");
                std::thread::sleep(Duration::from_millis(5));
            };
            drop(stream);
            let (coded, content) = (frame.coded, frame.content);
            assert_eq!(
                (
                    CVPixelBufferGetWidth(&picture) as u32,
                    CVPixelBufferGetHeight(&picture) as u32
                ),
                coded
            );
            let (right, bottom) = extended(&picture);
            let layout = format!(
                "{}x{} extended_right={right} extended_bottom={bottom} luma_rows={} luma_bytes_per_row={} chroma_rows={} chroma_bytes_per_row={}",
                coded.0,
                coded.1,
                CVPixelBufferGetHeightOfPlane(&picture, 0),
                CVPixelBufferGetBytesPerRowOfPlane(&picture, 0),
                CVPixelBufferGetHeightOfPlane(&picture, 1),
                CVPixelBufferGetBytesPerRowOfPlane(&picture, 1),
            );
            let edges = frame.cropped().then(|| padded_edges(&picture, frame));
            let mut encoder = Encoder::new(
                VideoCodec::H264,
                frame,
                60,
                20_000_000,
                &Waker(wake.clone()),
            )
            .unwrap();
            let captured = encode_call_p50(&mut encoder, &picture, &waiter);
            let line = if frame.cropped() {
                format!("padded {layout} call_p50_us={captured} edges {edges:?}")
            } else {
                let made = surface(coded.0 as usize, coded.1 as usize);
                paint(&made, 0);
                let made = encode_call_p50(&mut encoder, &made, &waiter);
                format!("unpadded {layout} call_p50_us={captured} made_here_call_p50_us={made}")
            };
            report(format_args!(
                "sck_padded_capture size={}x{} {line}",
                content.0, content.1
            ));
        }
    }
}

/// The luma means of `picture`'s content's last row and last column; its
/// padding must be video-range black.
fn padded_edges(picture: &CVPixelBuffer, frame: Frame) -> (u64, u64) {
    let (width, height) = (frame.content.0 as usize, frame.content.1 as usize);
    let (coded_width, coded_height) = (frame.coded.0 as usize, frame.coded.1 as usize);
    // SAFETY: locked around the reads.
    assert_eq!(
        unsafe { CVPixelBufferLockBaseAddress(picture, CVPixelBufferLockFlags::ReadOnly) },
        0
    );
    let stride = CVPixelBufferGetBytesPerRowOfPlane(picture, 0);
    let base = CVPixelBufferGetBaseAddressOfPlane(picture, 0).cast::<u8>();
    // SAFETY: the locked luma plane's rows, `stride` bytes each.
    let luma = unsafe { std::slice::from_raw_parts(base, stride * coded_height) };
    let at = |x: usize, y: usize| u64::from(luma[y * stride + x]);
    let mean = |values: Vec<u64>| values.iter().sum::<u64>() / values.len().max(1) as u64;
    let last_row = mean((0..width).map(|x| at(x, height - 1)).collect());
    let last_column = mean((0..height).map(|y| at(width - 1, y)).collect());
    let padding = (0..coded_height)
        .flat_map(|y| (0..coded_width).map(move |x| (x, y)))
        .filter(|&(x, y)| x >= width || y >= height)
        .map(|(x, y)| at(x, y))
        .max()
        .unwrap_or(16);
    // SAFETY: locked above.
    unsafe { CVPixelBufferUnlockBaseAddress(picture, CVPixelBufferLockFlags::ReadOnly) };
    assert!(
        padding <= 20,
        "the padding is not black: luma up to {padding}"
    );
    (last_row, last_column)
}

/// How long each arm of `sck_cadence` counts, after `CADENCE_SETTLE`.
const CADENCE_RUN: Duration = Duration::from_secs(5);
const CADENCE_SETTLE: Duration = Duration::from_secs(1);

/// How ScreenCaptureKit gates its pictures by the minimum interval, which
/// decides what `cadence.rs` gains: a stream of the main display at
/// 1920x1080 or less, at each interval for `CADENCE_RUN`, in the order
/// given and then back. The arms: 0.9/60 and 0.9/120 (the interval before
/// the cadence, for a 60 and a 120 FPS viewer), the floor rule
/// (`floor(refresh × 1.01 / 60) - 0.5` refreshes), the cadence at 60, and
/// zero. Each prints its complete and idle pictures a second, WindowServer's
/// CPU a second, and how many refresh periods apart consecutive pictures'
/// display times were (`SCStreamFrameInfoDisplayTime`). A gate that holds
/// each picture to the interval strictly puts consecutive pictures a whole
/// number of periods apart, the interval rounded up, so on a display whose
/// refresh is not a multiple of 60 the arms before the cadence pass fewer
/// pictures than the frame rate; a gate that only keeps the long-run rate
/// to the interval passes about one picture an interval at each.
///
/// The main display must be awake and unlocked, and show an animation that
/// changes the whole screen every refresh, such as a browser's frame-rate
/// test full screen; the test says why when it cannot run. Run it in
/// release mode, one test at a time:
/// `cargo test --release -p pb-mapper-desktop-host --lib -- --ignored --nocapture
/// --test-threads=1 sck_cadence`.
#[test]
#[ignore = "a measurement: a minute of capture, with Screen Recording and a moving screen"]
fn sck_cadence() {
    use super::{
        cadence,
        capture::{Refresh, Stream, mach_duration},
    };
    use crate::qos::scaled_size;
    use objc2_core_graphics::CGMainDisplayID;

    if let Some(why) = capture_unavailable() {
        let _ = writeln!(std::io::stderr(), "skipped sck_cadence: {why}");
        return;
    }
    let id = CGMainDisplayID();
    let refresh = Refresh::new(id);
    let Some(hz) = refresh.hz() else {
        let _ = writeln!(std::io::stderr(), "skipped sck_cadence: no refresh");
        return;
    };
    let display = desktop::displays()
        .unwrap()
        .into_iter()
        .find(|display| display.id == id)
        .unwrap();
    let (width, height) = scaled_size(display.width, display.height, 1920, 1080);
    let period = refresh
        .link_period()
        .unwrap_or_else(|| Duration::from_secs_f64(hz.recip()));
    let floor_rule = (hz * 1.01 / 60.0).floor().max(1.0);
    let arms = [
        ("0.9/60", Duration::from_micros(15_000)),
        (
            "floor rule",
            Duration::from_secs_f64((floor_rule - 0.5) / hz),
        ),
        ("cadence 60", cadence::cadence(Some(hz), 60, 60).interval),
        ("0.9/120", Duration::from_micros(7_500)),
        ("zero", Duration::ZERO),
    ];
    let _ = writeln!(
        std::io::stderr(),
        "sck_cadence: display {id} {}x{} captured at {width}x{height}, mode {:.4} Hz, link period {period:?}",
        display.width,
        display.height,
        refresh.mode_hz()
    );
    let wake = Wake::new();
    let waker = Waker(wake.clone());
    for (label, interval) in arms.iter().chain(arms.iter().rev()) {
        let stream = Stream::start(id, Frame::exact(width, height), *interval, &waker).unwrap();
        std::thread::sleep(CADENCE_SETTLE);
        let _ = stream.display_times();
        let (before, server) = (stream.counts(), window_server_cpu());
        let started = Instant::now();
        std::thread::sleep(CADENCE_RUN);
        let seconds = started.elapsed().as_secs_f64();
        let (after, server_after) = (stream.counts(), window_server_cpu());
        let times = stream.display_times();
        drop(stream);
        // Pictures 1, 2, 3, 4, 5 and 6 or more refresh periods apart.
        let mut apart = [0u32; 6];
        for pair in times.windows(2) {
            let Some(delta) = mach_duration(pair[1].saturating_sub(pair[0])) else {
                continue;
            };
            let periods = (delta.as_secs_f64() / period.as_secs_f64()).round() as usize;
            apart[periods.clamp(1, 6) - 1] += 1;
        }
        let _ = writeln!(
            std::io::stderr(),
            "{label:>10} {:>7.3} ms: complete {:6.1}/s idle {:6.1}/s window_server_cpu {} s/s periods apart 1..6+ {apart:?}",
            interval.as_secs_f64() * 1e3,
            (after.complete - before.complete) as f64 / seconds,
            (after.idle - before.idle) as f64 / seconds,
            per(server, server_after, seconds),
        );
    }
}

/// Trials of `sck_held_back_change` per interval.
const HELD_TRIALS: u32 = 10;

/// The stream's complete pictures once there are more than `seen`, waited
/// for up to `within`.
fn complete_after(stream: &super::capture::Stream, seen: u64, within: Duration) -> Option<u64> {
    let until = Instant::now() + within;
    loop {
        let complete = stream.counts().complete;
        if complete > seen {
            return Some(complete);
        }
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Whether ScreenCaptureKit delivers a change it held back for the minimum
/// interval once the interval allows, or drops it, which decides whether a
/// stream may run at an interval longer than the frame-rate limit's
/// `cadence::window`: a slower pace's, or a pause's. A stream of the main
/// display with the pointer drawn in, at each interval: the pointer moves,
/// and a quarter of an interval after that picture arrives it moves again,
/// inside the interval, and then stays still. A gate that defers the
/// change delivers the second position about an interval after the first
/// picture; one that drops it delivers nothing more while the screen stays
/// still. Each interval prints how many of `HELD_TRIALS` second moves
/// arrived, and the longest any took. The pointer goes back where it was.
///
/// The main display must be awake and unlocked, with nothing else on it
/// moving and nobody using the pointer; the test says why when it cannot
/// run:
/// `cargo test --release -p pb-mapper-desktop-host --lib -- --ignored --nocapture
/// --test-threads=1 sck_held_back_change`.
#[test]
#[ignore = "a measurement: moves the pointer, with Screen Recording and a still screen"]
fn sck_held_back_change() {
    use super::capture::Stream;
    use crate::qos::scaled_size;
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::{
        CGDisplayBounds, CGEvent, CGMainDisplayID, CGWarpMouseCursorPosition,
    };

    if let Some(why) = capture_unavailable() {
        let _ = writeln!(std::io::stderr(), "skipped sck_held_back_change: {why}");
        return;
    }
    let id = CGMainDisplayID();
    let display = desktop::displays()
        .unwrap()
        .into_iter()
        .find(|display| display.id == id)
        .unwrap();
    let (width, height) = scaled_size(display.width, display.height, 1920, 1080);
    let bounds = CGDisplayBounds(id);
    let point = |dx: f64| CGPoint {
        x: bounds.origin.x + bounds.size.width / 2.0 + dx,
        y: bounds.origin.y + bounds.size.height / 2.0,
    };
    let home = CGEvent::location(CGEvent::new(None).as_deref());
    let wake = Wake::new();
    let waker = Waker(wake.clone());
    for interval in [15, 25, 100, 500].map(Duration::from_millis) {
        let stream =
            Stream::start_with_pointer(id, Frame::exact(width, height), interval, &waker).unwrap();
        std::thread::sleep(CADENCE_SETTLE);
        let (mut arrived, mut longest, mut unseen) = (0, Duration::ZERO, 0);
        for trial in 0..HELD_TRIALS {
            let step = f64::from(trial) * 4.0;
            let seen = stream.counts().complete;
            let _ = CGWarpMouseCursorPosition(point(-100.0 - step));
            if complete_after(&stream, seen, Duration::from_secs(1)).is_none() {
                unseen += 1;
                continue;
            }
            std::thread::sleep(interval / 4);
            let seen = stream.counts().complete;
            let moved = Instant::now();
            let _ = CGWarpMouseCursorPosition(point(100.0 + step));
            let within = interval * 2 + Duration::from_millis(250);
            if complete_after(&stream, seen, within).is_some() {
                arrived += 1;
                longest = longest.max(moved.elapsed());
            }
            // Still, so that the next first move starts a new interval.
            std::thread::sleep(interval + Duration::from_millis(50));
        }
        drop(stream);
        let _ = writeln!(
            std::io::stderr(),
            "{:>4} ms: held-back move arrived in {arrived} of {} trials, the longest after {longest:?}; first move unseen in {unseen}",
            interval.as_millis(),
            HELD_TRIALS - unseen,
        );
    }
    let _ = CGWarpMouseCursorPosition(home);
}

/// Lookups of `sck_display_lookup` per arm.
const LOOKUPS: usize = 20;
/// Refresh reads of `sck_display_lookup` per source.
const REFRESH_READS: u32 = 1_000;

/// What finding a display costs before and after asking ScreenCaptureKit
/// for its displays with the on-screen windows only, without the desktop's:
/// `LOOKUPS` of each, alternating which goes first, after one of each to
/// warm up. Each arm prints its lookups' p50 and maximum and the windows and
/// displays the last one listed; then what reading the main display's
/// refresh costs, from its mode and from a display link, `REFRESH_READS`
/// times each. Needs Screen Recording, not an awake display:
/// `cargo test --release -p pb-mapper-desktop-host --lib -- --ignored --nocapture
/// --test-threads=1 sck_display_lookup`.
#[test]
#[ignore = "a measurement: a few seconds of lookups, with Screen Recording"]
fn sck_display_lookup() {
    use super::capture::{Refresh, shareable};
    use block2::DynBlock;
    use objc2_core_graphics::{CGMainDisplayID, CGPreflightScreenCaptureAccess};
    use objc2_foundation::NSError;
    use objc2_screen_capture_kit::SCShareableContent;

    type Request = fn(&DynBlock<dyn Fn(*mut SCShareableContent, *mut NSError)>);
    if !super::capture::available() || !CGPreflightScreenCaptureAccess() {
        let _ = writeln!(
            std::io::stderr(),
            "skipped sck_display_lookup: Screen Recording is not granted to this process"
        );
        return;
    }
    let every: Request = |handler| {
        // SAFETY: the handler outlives the call; ScreenCaptureKit copies it.
        unsafe { SCShareableContent::getShareableContentWithCompletionHandler(handler) }
    };
    let on_screen: Request = |handler| {
        // SAFETY: as above.
        unsafe {
            SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
                true, true, handler,
            )
        }
    };
    let arms = [("every window", every), ("on screen", on_screen)];
    let mut took = [Vec::new(), Vec::new()];
    let mut listed = [(0, 0); 2];
    for round in 0..=LOOKUPS {
        for step in 0..2 {
            let arm = (round + step) % 2;
            let started = Instant::now();
            let content = objc2::rc::autoreleasepool(|_| shareable(arms[arm].1)).unwrap();
            let elapsed = started.elapsed();
            // SAFETY: the content's lists, read on this thread.
            listed[arm] = unsafe { (content.windows().count(), content.displays().count()) };
            if round > 0 {
                took[arm].push(elapsed);
            }
        }
    }
    for (arm, (label, _)) in arms.iter().enumerate() {
        let lookups = &mut took[arm];
        lookups.sort_unstable();
        let _ = writeln!(
            std::io::stderr(),
            "{label:>12}: p50 {:.2} ms max {:.2} ms over {} lookups; {} windows, {} displays",
            lookups[lookups.len() / 2].as_secs_f64() * 1e3,
            lookups[lookups.len() - 1].as_secs_f64() * 1e3,
            lookups.len(),
            listed[arm].0,
            listed[arm].1,
        );
    }
    let id = CGMainDisplayID();
    // The first display link a process makes, then another.
    let mut made = Vec::new();
    let mut refresh = None;
    for _ in 0..2 {
        let started = Instant::now();
        refresh = Some(Refresh::new(id));
        made.push(started.elapsed());
    }
    let refresh = refresh.unwrap();
    for round in 0..3 {
        let started = Instant::now();
        let mut hz = 0.0;
        for _ in 0..REFRESH_READS {
            hz += refresh.mode_hz();
        }
        let mode = started.elapsed() / REFRESH_READS;
        let _ = writeln!(
            std::io::stderr(),
            "refresh of display {id}, round {round}: mode {:.4} Hz in {mode:?} a read",
            hz / f64::from(REFRESH_READS),
        );
    }
    let started = Instant::now();
    let mut periods = Duration::ZERO;
    for _ in 0..REFRESH_READS {
        periods += refresh.link_period().unwrap_or_default();
    }
    let link = started.elapsed() / REFRESH_READS;
    let _ = writeln!(
        std::io::stderr(),
        "display link of display {id}: made in {made:?}, period {:?} in {link:?} a read",
        periods / REFRESH_READS,
    );
}
