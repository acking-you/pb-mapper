//! Measurements of VideoToolbox's rate control on this Mac, as a Mac host
//! drives it: what it drops, how soon a dropped last picture reaches the
//! viewer, what it sustains at 120 FPS, and how it answers a bitrate cut. Each
//! is an ignored test that paces a real session on IOSurface pictures, each
//! painted into a small pool of surfaces as it is handed over (`Source`), so
//! no Screen Recording grant is needed. A test's before arm is the encoder
//! without the change it measures: no QP bound, or no resubmit. Run one at
//! a time, in release mode, on a quiet machine:
//! `cargo test --release -p pb-mapper-desktop-host --lib -- --ignored --nocapture
//! --test-threads=1 <name>`.
#![cfg(target_os = "macos")]

use super::{
    encoder::{Admit, Encoder, Options},
    frame::Frame,
    tests::{quantile, report, surface},
    video::VT_IN_FLIGHT,
};
use crate::{
    VideoCodec, Waker,
    codec::{
        pipeline::{LATE_OUTPUT, LIVENESS_INTERVAL},
        resubmit::Unit,
    },
    pacer::Pacer,
    scheduler::{Waiter, Wake},
};
use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use std::time::{Duration, Instant};

/// What the pictures show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Content {
    /// Lines of text on white scrolling up, as a document or a terminal.
    Text,
    /// The text with image blocks, under fresh grain of ±6 over all of the
    /// luma, as photos scrolling: what no reference predicts.
    Busy,
    /// Fresh noise over all of the luma, from 64 to 191: nothing of one
    /// picture predicts the next, the worst a full-motion video gives.
    Noise,
}

/// Rows the content scrolls a picture.
const SCROLL: usize = 4;
/// Pictures before the document scrolls back to its top.
const SCROLLED: usize = 1000;
/// Grain fields the busy pattern cycles through.
const GRAINS: usize = 16;
/// Surfaces a source paints its pictures into in turn, as ScreenCaptureKit
/// fills its own pool: a surface is painted again only once the encoder
/// let go of its last picture, eight pictures later.
const POOL: usize = 8;
const _: () = assert!(
    VT_IN_FLIGHT + 1 < POOL,
    "a surface is painted again only once its unit is out"
);

/// Pictures of `content` at a size: picture `n` is painted into a surface
/// of the pool when it is first handed over, as a capture delivers it, so
/// that every picture is new to the encoder's surface and reference
/// alike. Painting copies rows of a document painted once (and adds a
/// grain field, or writes noise); the measurements print how long it took
/// the pacing thread (`paint_p50_us`).
#[derive(Clone)]
struct Source(std::rc::Rc<Painted>);

struct Painted {
    width: usize,
    height: usize,
    content: Content,
    document: Vec<u8>,
    /// Grain of ±6, stored as 0 to 12.
    grains: Vec<Vec<u8>>,
    pool: Vec<CFRetained<CVPixelBuffer>>,
}

/// The pictures of `content` at `width` x `height`.
fn ring(width: usize, height: usize, content: Content) -> Source {
    let document = if content == Content::Noise {
        Vec::new()
    } else {
        document(width, height + SCROLLED * SCROLL, content == Content::Busy)
    };
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let grains = if content == Content::Busy {
        (0..GRAINS)
            .map(|_| {
                (0..width * height)
                    .map(|_| (next(&mut state) % 13) as u8)
                    .collect()
            })
            .collect()
    } else {
        Vec::new()
    };
    let pool = (0..POOL)
        .map(|_| {
            let picture = surface(width, height);
            // Grey chroma, once: no picture paints it.
            with_planes(&picture, |plane, rows| {
                if plane == 1 {
                    for row in rows {
                        row.fill(128);
                    }
                }
            });
            picture
        })
        .collect();
    Source(std::rc::Rc::new(Painted {
        width,
        height,
        content,
        document,
        grains,
        pool,
    }))
}

impl Source {
    fn width(&self) -> usize {
        self.0.width
    }

    fn height(&self) -> usize {
        self.0.height
    }

    /// The surface picture `n` is painted into.
    fn picture(&self, n: usize) -> &CVPixelBuffer {
        &self.0.pool[n % POOL]
    }

    /// Paint picture `n` into its surface.
    fn paint(&self, n: usize) {
        let painted = &*self.0;
        let width = painted.width;
        let offset = n % SCROLLED * SCROLL;
        let grain = painted.grains.get(n % GRAINS.max(1));
        let mut state = (n as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        with_planes(self.picture(n), |plane, rows| {
            if plane != 0 {
                return;
            }
            for (y, row) in rows.enumerate() {
                if painted.content == Content::Noise {
                    for chunk in row.chunks_mut(8) {
                        let noise = next(&mut state).to_le_bytes();
                        for (pixel, noise) in chunk.iter_mut().zip(noise) {
                            *pixel = 64 + (noise & 127);
                        }
                    }
                    continue;
                }
                let from = (y + offset) * width;
                row.copy_from_slice(&painted.document[from..from + width]);
                if let Some(grain) = grain {
                    for (pixel, grain) in row.iter_mut().zip(&grain[y * width..][..width]) {
                        *pixel = pixel.saturating_add(*grain).saturating_sub(6);
                    }
                }
            }
        });
    }
}

/// Each plane of `picture`, locked, as its rows `width` bytes long.
fn with_planes(
    picture: &CVPixelBuffer,
    mut each: impl FnMut(usize, &mut dyn Iterator<Item = &mut [u8]>),
) {
    let width = CVPixelBufferGetWidth(picture);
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
        // NV12's chroma interleaves U and V: as many bytes a row as luma.
        each(
            plane,
            &mut bytes.chunks_exact_mut(stride).map(|row| &mut row[..width]),
        );
    }
    // SAFETY: locked above.
    unsafe { CVPixelBufferUnlockBaseAddress(picture, CVPixelBufferLockFlags(0)) };
}

/// A xorshift step.
fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// The luma of a document `width` wide and `rows` tall: lines of glyphs of
/// random length, a glyph a block of random ink, and, when `images`, a block
/// of busy pattern beside one line in nine.
fn document(width: usize, rows: usize, images: bool) -> Vec<u8> {
    let mut luma = vec![235u8; width * rows];
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let line = (width / 100).clamp(18, 40);
    let glyph = line / 2;
    let mut y = 0;
    while y + line <= rows {
        let length = (next(&mut state) % (width as u64 - 40)) as usize + 40;
        let mut x = 20;
        while x + glyph < length.min(width - 20) {
            let bits = next(&mut state);
            if bits & 7 != 0 {
                for gy in 2..line - 4 {
                    for gx in 1..glyph - 1 {
                        if (bits >> ((gy * 3 + gx) % 60)) & 1 == 1 {
                            luma[(y + gy) * width + x + gx] = 16;
                        }
                    }
                }
            }
            x += glyph;
        }
        if images && next(&mut state).is_multiple_of(9) {
            let (left, right) = (width / 2, width / 2 + width / 3);
            for row in y..(y + line * 4).min(rows) {
                for (column, pixel) in luma[row * width..][left..right].iter_mut().enumerate() {
                    *pixel =
                        ((left + column) * 3 + row * 5 + (next(&mut state) & 31) as usize) as u8;
                }
            }
        }
        y += line;
    }
    luma
}

/// Bits a frame at 1080p, scaled by the encoded pixels to the power 0.75
/// within 0.4 and 3, as a session's QoS scales them.
fn scaled(bits_1080p: f64, width: usize, height: usize) -> f64 {
    let scale = (width as f64 * height as f64 / (1920.0 * 1080.0))
        .powf(0.75)
        .clamp(0.4, 3.0);
    bits_1080p * scale
}

/// Balanced's and Smooth's starting bits per frame at 1080p.
const BALANCED_BPF: f64 = 66_667.0;
const SMOOTH_BPF: f64 = 50_000.0;

/// One unit out of the encoder.
struct Out {
    at: Instant,
    bits: u64,
    keyframe: bool,
    pts: u64,
    dwell_us: u32,
    /// Luma mean squared error, where the session measures it.
    error: Option<f64>,
}

/// One encoder paced as thread C paces it: each tick taken at its start, two
/// never closer than three quarters of a period, a tick that finds
/// `VT_IN_FLIGHT` units in flight skipped (`MacVideo::full`), one that
/// finds the submit thread busy left armed until that thread wakes this one.
struct Rig {
    encoder: Encoder,
    waiter: Waiter,
    ring: Source,
    /// The next new picture.
    next: usize,
    keyframe: bool,
    submitted: u64,
    skipped: u64,
    armed: u64,
    /// Each picture handed over: its presentation time, number and kind.
    sent: Vec<(u64, usize, Unit)>,
    out: Vec<Out>,
    /// How long each new picture took to paint, in microseconds.
    paints: Vec<u32>,
}

impl Rig {
    /// A session of `codec` over `ring` at a nominal `fps` and `bitrate`,
    /// built with `options`; `None`, reported, where VideoToolbox refuses it.
    fn new(
        codec: VideoCodec,
        ring: Source,
        fps: u32,
        bitrate: u32,
        options: Options,
        label: &str,
    ) -> Option<Self> {
        let (width, height) = (ring.width() as u32, ring.height() as u32);
        let wake = Wake::new();
        let waiter = Waiter::new(&wake).unwrap();
        match Encoder::tuned(
            codec,
            Frame::exact(width, height),
            fps,
            bitrate,
            &Waker(wake.clone()),
            options,
        ) {
            Ok(encoder) => Some(Self {
                encoder,
                waiter,
                ring,
                next: 0,
                keyframe: true,
                submitted: 0,
                skipped: 0,
                armed: 0,
                sent: Vec::new(),
                out: Vec::new(),
                paints: Vec::new(),
            }),
            Err(failure) => {
                report(format_args!("{label} refused: {failure}"));
                None
            }
        }
    }

    fn collect(&mut self) {
        while let Some(unit) = self.encoder.drain().unwrap() {
            let pts = unit.format.pts_us;
            let error = self.encoder.probe(|probe| {
                while probe.quality.front().is_some_and(|(at, _)| *at < pts) {
                    probe.quality.pop_front();
                }
                probe
                    .quality
                    .front()
                    .filter(|(at, _)| *at == pts)
                    .map(|(_, error)| *error)
            });
            self.out.push(Out {
                at: Instant::now(),
                bits: unit.bytes.len() as u64 * 8,
                keyframe: unit.format.keyframe,
                pts,
                dwell_us: unit.format.encode_us,
                error,
            });
        }
    }

    /// Hand the encoder picture `index`, painted first when new; the next
    /// tick's due time is the pacer's to say.
    fn hand(&mut self, index: usize, unit: Unit) {
        let keyframe = std::mem::take(&mut self.keyframe);
        if unit == Unit::Fresh {
            let started = Instant::now();
            self.ring.paint(index);
            self.paints
                .push(u32::try_from(started.elapsed().as_micros()).unwrap_or(u32::MAX));
        }
        self.encoder
            .encode(self.ring.picture(index), keyframe, unit)
            .unwrap();
        self.sent.push((self.encoder.last_pts(), index, unit));
        self.submitted += 1;
    }

    /// Until `until`: a new picture at each tick at `pace`.
    fn run(&mut self, pace: u32, until: Instant) {
        let mut pacer = Pacer::new(pace, Instant::now());
        loop {
            self.collect();
            let now = Instant::now();
            if now >= until {
                return;
            }
            if pacer.due(now) && !self.encoder.waiting() {
                self.keyframe |= self.encoder.keyframe_due();
                match self.encoder.admit(VT_IN_FLIGHT) {
                    Admit::Full => {
                        self.skipped += 1;
                        pacer.consume(now, None);
                    }
                    Admit::Busy => self.armed += 1,
                    Admit::Free => {
                        let index = self.next;
                        self.next += 1;
                        self.hand(index, Unit::Fresh);
                        pacer.consume(now, None);
                    }
                }
            }
            let wait = if self.encoder.waiting() {
                now + LATE_OUTPUT
            } else {
                pacer.earliest()
            };
            self.waiter.wait(wait.min(until)).unwrap();
        }
    }

    /// What came out between `from` and `to`.
    fn window(&self, from: Instant, to: Instant) -> Window {
        let units: Vec<&Out> = self
            .out
            .iter()
            .filter(|out| (from..to).contains(&out.at))
            .collect();
        let errors: Vec<f64> = units.iter().filter_map(|out| out.error).collect();
        let mut dwell: Vec<u32> = units.iter().map(|out| out.dwell_us).collect();
        Window {
            seconds: to.saturating_duration_since(from).as_secs_f64(),
            units: units.len(),
            bits: units.iter().map(|out| out.bits).sum(),
            largest_p: units
                .iter()
                .filter(|out| !out.keyframe)
                .map(|out| out.bits)
                .max()
                .unwrap_or(0),
            keyframe_bits: units
                .iter()
                .filter(|out| out.keyframe)
                .map(|out| out.bits)
                .max(),
            psnr: psnr(&errors),
            dwell_p50_ms: f64::from(quantile(&mut dwell, 0.5)) / 1000.0,
            dwell_p95_ms: f64::from(quantile(&mut dwell, 0.95)) / 1000.0,
        }
    }

    fn dropped(&self) -> u64 {
        self.encoder.dropped()
    }
}

/// What came out over a window.
struct Window {
    seconds: f64,
    units: usize,
    bits: u64,
    largest_p: u64,
    keyframe_bits: Option<u64>,
    psnr: f64,
    dwell_p50_ms: f64,
    dwell_p95_ms: f64,
}
impl Window {
    fn per_second(&self, count: f64) -> f64 {
        count / self.seconds.max(f64::EPSILON)
    }
}

/// The PSNR of the mean of 8-bit luma mean squared errors, NaN for none.
fn psnr(errors: &[f64]) -> f64 {
    if errors.is_empty() {
        return f64::NAN;
    }
    let mean = errors.iter().sum::<f64>() / errors.len() as f64;
    10.0 * (255.0 * 255.0 / mean.max(f64::MIN_POSITIVE)).log10()
}

/// The low-latency session a Mac host builds, measuring its luma error;
/// without the QP bound for a before arm.
fn host_options(max_qp: bool) -> Options {
    Options {
        low_latency: true,
        capped: true,
        quality: true,
        max_qp,
    }
}

/// A before arm and an after arm.
const ARMS: [(&str, bool); 2] = [("before", false), ("after", true)];

/// The pace and nominal rate of `video_toolbox_resubmit`.
const RESUBMIT_PACE: u32 = 60;
/// How long a trial waits for the last new picture.
const RESUBMIT_WAIT: Duration = Duration::from_millis(600);

fn kind(unit: Unit) -> &'static str {
    match unit {
        Unit::Fresh => "picture",
        Unit::Resubmit => "resubmit",
        Unit::Repeat => "repeat",
    }
}

/// `MacVideo::submit`'s policy over the rig's encoder, as a still screen
/// with `fresh` new pictures waiting meets it: a new picture each due tick
/// while there are any, else the last again for a keyframe, a resubmit or
/// after `LIVENESS_INTERVAL`.
struct Emulated {
    /// The policy resubmits (after) or leaves a drop to the liveness repeat
    /// (before).
    resubmits: bool,
    /// A resubmit taken from the encoder and not yet submitted.
    resubmit: bool,
    last_submit: Instant,
    /// The ring index of the last picture handed over.
    last: usize,
    fresh: usize,
    pacer: Pacer,
}

impl Emulated {
    fn new(rig: &Rig, resubmits: bool) -> Self {
        let now = Instant::now();
        Self {
            resubmits,
            resubmit: false,
            last_submit: now,
            last: rig.next.saturating_sub(1),
            fresh: 0,
            pacer: Pacer::new(RESUBMIT_PACE, now),
        }
    }

    /// One pass of thread C: a submit when due, then a wait for the next.
    fn step(&mut self, rig: &mut Rig, until: Instant) {
        rig.collect();
        let now = Instant::now();
        if now >= until {
            return;
        }
        if self.pacer.due(now) && !rig.encoder.waiting() {
            rig.keyframe |= rig.encoder.keyframe_due();
            self.resubmit |= rig.encoder.take_resubmit() && self.resubmits;
            match rig.encoder.admit(VT_IN_FLIGHT) {
                Admit::Full => self.pacer.consume(now, None),
                Admit::Busy => {}
                Admit::Free => {
                    let repeat = rig.keyframe
                        || self.resubmit
                        || now >= self.last_submit + LIVENESS_INTERVAL;
                    if self.fresh > 0 || repeat {
                        let fresh = self.fresh > 0;
                        if fresh {
                            self.fresh -= 1;
                            self.last = rig.next;
                            rig.next += 1;
                        }
                        rig.hand(self.last, Unit::of(fresh, self.resubmit));
                        self.resubmit = false;
                        self.last_submit = now;
                        self.pacer.consume(now, None);
                    }
                }
            }
        }
        // `MacVideo::idle_until`: nothing new is due before the liveness
        // repeat unless a keyframe or a resubmit is.
        let idle = self.fresh == 0
            && !rig.keyframe
            && !self.resubmit
            && !rig.encoder.wants_keyframe()
            && !(self.resubmits && rig.encoder.wants_resubmit());
        let wait = if rig.encoder.waiting() {
            now + LATE_OUTPUT
        } else if idle {
            (self.last_submit + LIVENESS_INTERVAL).max(self.pacer.earliest())
        } else {
            self.pacer.earliest()
        };
        rig.waiter.wait(wait.min(until)).unwrap();
    }

    /// A still screen until `until`.
    fn still(&mut self, rig: &mut Rig, until: Instant) {
        while Instant::now() < until {
            self.step(rig, until);
        }
    }

    /// `k` new pictures after the IDR the rig asks for, then a still
    /// screen: the time from the last new picture's submit to the first
    /// unit kept that carries it, and that unit's kind, if one came within
    /// `RESUBMIT_WAIT`.
    fn trial(&mut self, rig: &mut Rig, k: usize) -> Option<(Duration, Unit)> {
        // The IDR of the still picture, then the new pictures.
        let start = Instant::now();
        while rig.keyframe {
            self.step(rig, start + Duration::from_secs(5));
        }
        self.fresh = k;
        while self.fresh > 0 {
            self.step(rig, start + Duration::from_secs(5));
        }
        let submitted = self.last_submit;
        let last = self.last;
        let deadline = submitted + RESUBMIT_WAIT;
        loop {
            let carried = rig.out.iter().find_map(|out| {
                let (_, _, unit) = rig
                    .sent
                    .iter()
                    .find(|(pts, index, _)| *pts == out.pts && *index == last)?;
                (out.at >= submitted).then(|| (out.at.saturating_duration_since(submitted), *unit))
            });
            if carried.is_some() {
                return carried;
            }
            if Instant::now() >= deadline {
                return None;
            }
            self.step(rig, deadline);
        }
    }
}

mod drops;
mod rates;
