//! The galaxy view's per-frame geometry: the camera's projection, every orbit,
//! planet and star of the scene, the plane's guides, the links, the background
//! stars, depth order and label placement, computed here so the Dart painter
//! only issues draw calls.
//!
//! The galaxy draws pb-mapper's topology. Each system is a star: this computer,
//! or the relay server it works through. Planets orbit them: around this
//! computer its tunnels (the services it shares and the connections it holds),
//! around the relay the services registered there. A link is a live tunnel,
//! drawn as a curve from a planet to another system's star — or, for one that
//! goes direct and so never crosses the relay, to the planet of the service it
//! reaches.
//!
//! The UI calls `pb_mapper_galaxy_frame_v1` (exported by `pb-mapper-ffi`, a
//! thin wrapper over [`compute`]) once per frame through a leaf `dart:ffi` call
//! with buffers it owns: the scene (encoded only when it changes), the frame
//! (camera, clock, selection) and the output, laid out as below. The UI keeps a
//! step-for-step Dart mirror of this arithmetic, so either draws the same
//! picture, and a parity test compares the two on the built library: change
//! them together.
//!
//! The geometry builds on POCOX's galaxy engine. Near-plane clipping is
//! mirrored in Dart, and the versioned buffer layout remains compatible.
//!
//! # Scene
//!
//! All `f64`, in order:
//!
//! - the header: [`VERSION`], then the number of systems, planets, links and
//!   star layers;
//! - per system (9 values): x, y, z, home (1 for this computer), online (0/1),
//!   first planet, planet count (its planets are that contiguous range of the
//!   planet list), label width, label height (its label is always strong);
//! - per planet (14 values): its system, ring (one orbit is drawn per ring, from
//!   the ring's first planet), orbit radius, phase (radians at time 0), period
//!   (seconds per orbit), size, tilt axis and tilt (the orbit's plane is turned
//!   by tilt around the in-plane axis at that angle), appeared (when it
//!   appeared, so it spirals out of its star, or NaN), rippled (when its status
//!   last changed, so a ripple crosses it, or NaN), label width and height, then
//!   the strong label's width and height;
//! - per link (3 values): the planet it starts from, the body it ends at
//!   (numbered as in the frame: a system's star, or a planet), and direct
//!   (0/1), whose particles travel faster;
//! - per star layer: its parallax and number of buckets, then per bucket its
//!   twinkle phase, its number of stars and their unit coordinates (x, y each,
//!   in 0..1 of the view).
//!
//! # Frame
//!
//! [`FRAME_FIELDS`] `f64`: width, height, yaw, tilt, distance, target x, y, z,
//! time (seconds), still (1 freezes every motion), then the selected, hovered
//! and focused bodies. Bodies are numbered systems first, then planets; -1 is
//! none, and -2 one this scene does not hold.
//!
//! # Output
//!
//! All `f32`, in drawing order:
//!
//! - background stars: per layer and bucket its twinkle and points (count, then
//!   x, y each);
//! - the plane's glow: drawn (0/1), left, top, right, bottom, blur sigma;
//! - guides: count, then per guide its fade and runs (count, then per run its
//!   points: count, then x, y each);
//! - systems far to near: count, then per system its index, centre x, y, star
//!   radius, depth, opacity, back runs, front runs (each: count, then runs),
//!   and its planets: count, then per planet its index in the planet list, x,
//!   y, radius, depth, opacity, ripple progress (-1 none) and behind its star
//!   (0/1);
//! - links: count, then per visible curve run its index in the scene's links,
//!   its points and its particles' points. An index can repeat when a curve
//!   crosses the near plane; particles are included on its final run;
//! - labels: count, then per label the body (numbered as in the frame), strong
//!   (0/1), x, y.
mod draw;
mod scene;
mod scratch;
mod space;
#[cfg(test)]
mod tests;

use draw::*;
use scene::*;
use scratch::Scratch;
use space::*;
use std::f64::consts::PI;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// The buffer layouts' version; both ends name it.
pub const VERSION: f64 = 2.0;

/// The most the decoding storage, and separately the frame's temporaries, keep
/// between frames; past it they start afresh, so an unusually large scene does
/// not stay that large.
const SCRATCH_LIMIT_BYTES: usize = 1 << 20;

/// The decoded frame (its layout is in the crate docs).
#[derive(Clone, Copy, Debug)]
struct Frame {
    width: f64,
    height: f64,
    yaw: f64,
    tilt: f64,
    distance: f64,
    target: V3,
    time: f64,
    /// Every motion frozen (reduced motion).
    still: bool,
    selected: i64,
    hovered: i64,
    focused: i64,
}

/// The frame layout's length.
pub const FRAME_FIELDS: usize = 13;

impl Frame {
    /// Decodes `raw`, or nothing when it is malformed.
    fn decode(raw: &[f64]) -> Option<Self> {
        let f: &[f64; FRAME_FIELDS] = raw.try_into().ok()?;
        let &[
            width,
            height,
            yaw,
            tilt,
            distance,
            x,
            y,
            z,
            time,
            still,
            selected,
            hovered,
            focused,
        ] = f;
        let frame = Self {
            width,
            height,
            yaw,
            tilt,
            distance,
            target: V3::new(x, y, z),
            time,
            still: still != 0.0,
            selected: selected as i64,
            hovered: hovered as i64,
            focused: focused as i64,
        };
        let usable =
            width > 0.0 && height > 0.0 && f[..10].iter().all(|v| v.is_finite()) && distance > 0.0;
        usable.then_some(frame)
    }

    fn orbit_time(&self) -> f64 {
        if self.still { 0.0 } else { self.time }
    }
}

/// Writes into the caller's buffer and keeps counting past its end, so a
/// short buffer learns the length it needs.
struct Out<'a> {
    buf: &'a mut [f32],
    len: usize,
}

impl<'a> Out<'a> {
    /// A writer into `buf`.
    fn new(buf: &'a mut [f32]) -> Self {
        Self { buf, len: 0 }
    }

    /// Everything written (or that would have been).
    fn len(&self) -> usize {
        self.len
    }

    /// Whether it all fit.
    fn fits(&self) -> bool {
        self.len <= self.buf.len()
    }

    fn push(&mut self, value: f64) {
        if let Some(slot) = self.buf.get_mut(self.len) {
            *slot = value as f32;
        }
        self.len += 1;
    }

    /// A slot to fill in later (a count known only afterwards).
    fn hole(&mut self) -> usize {
        self.push(0.0);
        self.len - 1
    }

    fn fill(&mut self, at: usize, value: f64) {
        if let Some(slot) = self.buf.get_mut(at) {
            *slot = value as f32;
        }
    }

    fn points(&mut self, points: &[(f64, f64)]) {
        self.push(points.len() as f64);
        for &(x, y) in points {
            self.push(x);
            self.push(y);
        }
    }
}

/// Computes one galaxy frame of `scene` for `frame` into `out` (the layouts
/// are in the crate docs).
///
/// Returns the number of values written to `out`; when `out` is too short,
/// minus the number needed (and `out` holds nothing usable); -1 for a
/// malformed scene or frame, or if the computation panics. A frame is never
/// shorter than ten values, so minus the needed length is never -1.
///
/// It allocates nothing the caller frees, takes no lock and makes no callback;
/// its temporaries live in a thread-local scratch that is reused across frames.
pub fn compute(scene: &[f64], frame: &[f64], out: &mut [f32]) -> i64 {
    catch_unwind(AssertUnwindSafe(|| {
        let Some(frame) = Frame::decode(frame) else {
            return -1;
        };
        thread_local! {
            static DECODED: std::cell::RefCell<DecodedScene> = std::cell::RefCell::new(DecodedScene::default());
        }
        DECODED.with_borrow_mut(|storage| {
            let result = if let Some(scene) = Scene::decode(scene, storage) {
                let mut writer = Out::new(out);
                self::frame(&scene, &frame, &mut writer);
                if writer.fits() { writer.len() as i64 } else { -(writer.len() as i64) }
            } else {
                -1
            };
            storage.trim();
            result
        })
    }))
    .unwrap_or(-1)
}

/// Computes one frame of `scene` into `out`, in drawing order (the output
/// layout is in the crate docs).
fn frame(scene: &Scene, frame: &Frame, out: &mut Out) {
    thread_local! {
        static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::new(Scratch::default());
    }
    SCRATCH.with_borrow_mut(|scratch| {
        let camera = Camera::new(frame);
        stars(scene, frame, out);
        plane(scene, &camera, out, &scratch.circle);
        systems(scene, frame, &camera, out, scratch);
        links(scene, frame, &camera, out);
        labels(scene, frame, out, scratch);
        scratch.trim();
    });
}
