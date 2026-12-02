//! Measurements of submitting to VideoToolbox: blocking, frames in flight, padded and painted frames (ignored by default).
use super::*;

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
    if !super::super::encoder::encodes(codec) {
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
