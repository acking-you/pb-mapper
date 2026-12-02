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

/// The pictures painted in turn: one is painted again only once its unit
/// is out.
const RING: usize = 3;

/// A line past the harness's capture, so that the run's log has it.
pub(super) fn report(line: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr(), "{line}");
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

/// The `share` quantile of `samples`, sorted in place.
pub(super) fn quantile(samples: &mut [u32], share: f64) -> u32 {
    samples.sort_unstable();
    let index = ((samples.len() as f64 * share) as usize).min(samples.len().saturating_sub(1));
    samples.get(index).copied().unwrap_or(0)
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

mod capture;
mod encoder;
mod parameter_sets;
mod rate_model;
mod submit;
mod system;
