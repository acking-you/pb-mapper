//! Measurements of ScreenCaptureKit and the desktop checks around it (ignored by default).
use super::*;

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

/// Why a measurement of live capture cannot run on this Mac now, if it
/// cannot: it needs ScreenCaptureKit, Screen Recording, and the main display
/// awake and unlocked.
fn capture_unavailable() -> Option<&'static str> {
    use objc2_core_graphics::{CGDisplayIsAsleep, CGMainDisplayID, CGPreflightScreenCaptureAccess};
    if !super::super::capture::available() {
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
    use super::super::capture::Stream;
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
    use super::super::{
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
fn complete_after(
    stream: &super::super::capture::Stream,
    seen: u64,
    within: Duration,
) -> Option<u64> {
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
    use super::super::capture::Stream;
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
    use super::super::capture::{Refresh, shareable};
    use block2::DynBlock;
    use objc2_core_graphics::{CGMainDisplayID, CGPreflightScreenCaptureAccess};
    use objc2_foundation::NSError;
    use objc2_screen_capture_kit::SCShareableContent;

    type Request = fn(&DynBlock<dyn Fn(*mut SCShareableContent, *mut NSError)>);
    if !super::super::capture::available() || !CGPreflightScreenCaptureAccess() {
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
