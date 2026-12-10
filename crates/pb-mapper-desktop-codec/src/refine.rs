//! When the last picture goes to the encoder again on a desktop that stopped
//! changing: a short burst of refinement repeats, then the liveness repeat.
//!
//! An encoder that budgets each frame (Media Foundation's on NVIDIA, measured
//! `nominal`) codes a large change, a scroll or a window switch, only as
//! well as one frame's share of the bitrate allows. A repeat of the
//! unchanged picture is expected to code up to one more frame's share of
//! what that left out; the liveness repeat comes only every
//! `LIVENESS_INTERVAL`. Whether that sharpens the picture on a given
//! encoder, and how fast, is what the still-refinement device run
//! measures. So once a picture that its budget limited has stood still
//! `REFINE_AFTER`, [`Repeats`] repeats it at the capture pace, a refinement
//! burst, until a repeat shows that the encoder has little left to code,
//! or the burst's cap; then the liveness repeat takes over, unchanged. A
//! refinement repeat leaves the caller's capture tick armed, so a new
//! picture that comes during a burst goes at once.
//!
//! Neutral, with an injected clock, and tested everywhere. Only the Windows
//! encoder refines, on a GPU whose encoder earned it by a device run. An
//! encoder that budgets by the sample times gives a repeat the bits of the
//! time since the last unit, whatever the spacing: on VideoToolbox (see the
//! still-refinement benchmark record) a burst's first repeats sharpen the
//! picture sooner, its later ones come out starved, and the picture
//! converges no sooner than with the liveness repeat alone, which the Mac
//! host keeps.

use super::pipeline::LIVENESS_INTERVAL;
use std::time::{Duration, Instant};

/// A picture refines once it has stood this long after the last new picture
/// or keyframe went to the encoder: a desktop that changes more often
/// (typing, video, a drag) never waits behind a refinement repeat.
pub const REFINE_AFTER: Duration = Duration::from_millis(200);
const _: () = assert!(
    REFINE_AFTER.as_millis() < LIVENESS_INTERVAL.as_millis(),
    "a still picture refines before its liveness repeat"
);
/// A repeat smaller than this coded next to nothing: the encoder has little
/// left to add to the picture.
pub const REFINE_DONE_BYTES: usize = 512;
/// The repeat outputs of a burst before it may stop as converged: right
/// after an IDR or a large unit an encoder's rate control can starve the
/// first repeats, which then come out small, or at a QP that does not drop,
/// before the picture converged.
pub const REFINE_MIN: u8 = 3;
/// The most refinement repeats one picture gets, from a new picture's unit
/// that filled its budget to the next, however often new pictures
/// interrupt its bursts or keyframes of it start them again: a start, which
/// a device bench sets.
pub const REFINE_MAX: u8 = 15;
/// The longest one burst runs, from its first repeat: a start, which a
/// device bench sets.
pub const REFINE_MAX_TIME: Duration = Duration::from_secs(1);
/// A repeat the encoder says it coded at this QP or finer ends its burst,
/// where the encoder says (`MFSampleExtension_VideoEncodeQP` on Windows): a
/// start, which a device bench sets.
pub const REFINE_QP_FLOOR: u32 = 18;
/// A new picture's unit at least this share of one frame's budget was
/// limited by it, `(numerator, denominator)`: a typed character or a caret
/// blink codes far under it, already sharp, and starts no burst on its own
/// (it can resume one that the change before it left unfinished).
const LIMITED: (usize, usize) = (3, 4);
const _: () = assert!(
    REFINE_MIN >= 2 && REFINE_MIN <= REFINE_MAX,
    "a burst judges two outputs in a row, within its cap"
);

/// The repeat of the last picture that is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    /// A refinement burst's repeat, at the capture pace: it leaves the
    /// caller's tick armed.
    Refine,
    /// The liveness repeat, `LIVENESS_INTERVAL` after the last submit: it
    /// spends the tick, as before.
    Liveness,
}

/// When an encoder sends its last picture again on its own (a keyframe aside,
/// which the caller asks for): the refinement bursts and the liveness
/// repeat. The encoder tells it each fresh picture (a new one, or a
/// keyframe), each refinement repeat and each liveness repeat it submits,
/// and each unit it outputs; it answers when the next repeat is due and
/// which.
#[derive(Clone, Copy, Debug, Default)]
pub struct Repeats {
    /// Bursts run at all: an encoder whose vendor earned them. Otherwise
    /// only the liveness repeat, as before.
    enabled: bool,
    /// The capture pace's period: refinement repeats come at least this far
    /// apart, and none while it is not shorter than `LIVENESS_INTERVAL`,
    /// which then repeats as often.
    period: Duration,
    /// One frame's share of the bitrate at the nominal rate, in bytes.
    budget: usize,
    /// The last fresh picture submitted: when.
    fresh: Option<Instant>,
    /// A fresh unit since the picture last finished refining filled its
    /// budget: the picture is due a burst once it stands still. A burst's
    /// stop, its cap or a liveness repeat clears it.
    limited: bool,
    /// The refinement repeats spent since a new picture's unit last filled
    /// its budget, across the bursts new pictures interrupted and those
    /// keyframes of the unchanged picture started: at `REFINE_MAX`, no
    /// more until the next such unit.
    spent: u8,
    /// The burst under way, from its first repeat; a new picture or a
    /// keyframe ends it, and so do its own stops.
    burst: Option<Burst>,
}

/// A refinement burst under way.
#[derive(Clone, Copy, Debug)]
struct Burst {
    /// When its first repeat was submitted.
    started: Instant,
    /// That repeat's sample time: the outputs from it on are the burst's,
    /// and older ones (a new picture's, an earlier burst's) say nothing of
    /// it.
    from_pts: u64,
    /// Its repeats' outputs so far.
    outputs: u8,
    /// Those, in a row up to the last, under `REFINE_DONE_BYTES`.
    small: u8,
    /// The lowest QP an output said, and the outputs since one lowered it.
    qp: Option<u32>,
    flat: u8,
}

impl Repeats {
    /// Bursts when `enabled`, for an encoder at `bitrate` and a nominal
    /// `nominal_fps`, paced at `pace_fps`.
    pub fn new(enabled: bool, bitrate: u32, nominal_fps: u32, pace_fps: u32) -> Self {
        let mut repeats = Self {
            enabled,
            ..Self::default()
        };
        repeats.rate(bitrate, nominal_fps, pace_fps);
        repeats
    }

    /// The encoder's bitrate, its nominal frame rate (what one frame's
    /// budget is a share of) and the capture pace, as the caller sets them.
    pub fn rate(&mut self, bitrate: u32, nominal_fps: u32, pace_fps: u32) {
        self.budget = (bitrate / 8 / nominal_fps.max(1)) as usize;
        self.period = Duration::from_secs(1) / pace_fps.max(1);
    }

    /// A fresh picture, a new one or a keyframe, went to the encoder at
    /// `at`: a burst under way ends, and the picture refines once it has
    /// stood `REFINE_AFTER`, if a fresh unit since the picture last finished
    /// refining filled its budget. A burst a new picture interrupts did not
    /// finish its picture, which therefore still refines, within what is
    /// left of `REFINE_MAX`; so does one a keyframe of it ends.
    pub fn fresh(&mut self, at: Instant) {
        self.fresh = Some(at);
        self.burst = None;
    }

    /// A refinement repeat, of sample time `pts_us`, went to the encoder at
    /// `at`: the first starts a burst. One that spends `REFINE_MAX`, or
    /// after which no other fits in `REFINE_MAX_TIME`, ends it, and the
    /// picture with it.
    pub fn refined(&mut self, at: Instant, pts_us: u64) {
        let burst = self.burst.get_or_insert(Burst {
            started: at,
            from_pts: pts_us,
            outputs: 0,
            small: 0,
            qp: None,
            flat: 0,
        });
        let started = burst.started;
        self.spent = self.spent.saturating_add(1);
        let next = at.saturating_duration_since(started) + self.period;
        if self.spent >= REFINE_MAX || next >= REFINE_MAX_TIME {
            self.finished();
        }
    }

    /// The encoder output a unit of sample time `pts_us`, `len` bytes long,
    /// coded at `qp` where it says. A fresh one (not a `duplicate`, or a
    /// `keyframe`) that fills `LIMITED` of a frame's budget makes its
    /// picture due a burst: a new picture's with a whole `REFINE_MAX`, a
    /// keyframe of the unchanged one with what is left of it, so that the
    /// IDRs viewers ask for on a still desktop never add up to more. A
    /// repeat output of the burst under way that shows the encoder has
    /// little left to code ends it, once it has had `REFINE_MIN` outputs
    /// (bar a QP at `REFINE_QP_FLOOR`, which ends it at once): two in a row
    /// under `REFINE_DONE_BYTES`, or two that did not lower the QP. Outputs
    /// older than the burst say nothing of it.
    pub fn output(
        &mut self,
        pts_us: u64,
        duplicate: bool,
        keyframe: bool,
        len: usize,
        qp: Option<u32>,
    ) {
        if !self.enabled {
            return;
        }
        if !duplicate || keyframe {
            if len.saturating_mul(LIMITED.1) >= self.budget.saturating_mul(LIMITED.0) {
                self.limited = true;
                if !duplicate {
                    self.spent = 0;
                }
            }
            // An IDR the encoder made of a repeat on its own codes the
            // picture anew: the burst judges from it.
            if let Some(burst) = self.burst.as_mut().filter(|burst| pts_us >= burst.from_pts) {
                burst.small = 0;
                burst.qp = None;
                burst.flat = 0;
            }
            return;
        }
        let Some(burst) = self.burst.as_mut().filter(|burst| pts_us >= burst.from_pts) else {
            return;
        };
        burst.outputs = burst.outputs.saturating_add(1);
        burst.small = if len < REFINE_DONE_BYTES {
            burst.small.saturating_add(1)
        } else {
            0
        };
        if let Some(qp) = qp {
            if burst.qp.is_none_or(|best| qp < best) {
                burst.qp = Some(qp);
                burst.flat = 0;
            } else {
                burst.flat = burst.flat.saturating_add(1);
            }
        }
        let judged = burst.outputs >= REFINE_MIN;
        let fine = qp.is_some_and(|qp| qp <= REFINE_QP_FLOOR);
        if fine || judged && (burst.small >= 2 || burst.flat >= 2) {
            self.finished();
        }
    }

    /// A liveness repeat went to the encoder: the picture stood still past
    /// any burst (at a pace too slow for one, the liveness repeats refined
    /// it instead), and refines again only once a fresh unit fills its
    /// budget, not as soon as a faster pace would allow a burst.
    pub fn liveness(&mut self) {
        self.finished();
    }

    /// The picture refined as far as it will: no burst until a fresh unit
    /// fills its budget again, and then only with what is left of
    /// `REFINE_MAX` unless that unit is a new picture's.
    fn finished(&mut self) {
        self.burst = None;
        self.limited = false;
    }

    /// When the next refinement repeat is due, given the last submit at
    /// `last_submit`, while the picture is due one with repeats left:
    /// `REFINE_AFTER` after the last fresh picture, and a period after the
    /// last submit.
    fn refine_due(&self, last_submit: Instant) -> Option<Instant> {
        if !self.enabled
            || !self.limited
            || self.spent >= REFINE_MAX
            || self.period >= LIVENESS_INTERVAL
        {
            return None;
        }
        let still = self.fresh? + REFINE_AFTER;
        Some(still.max(last_submit + self.period))
    }

    /// When the last picture, last submitted at `last_submit`, is next due
    /// again on its own: the next refinement repeat, else the liveness
    /// repeat.
    pub fn next_due(&self, last_submit: Instant) -> Instant {
        let liveness = last_submit + LIVENESS_INTERVAL;
        self.refine_due(last_submit)
            .map_or(liveness, |due| due.min(liveness))
    }

    /// The repeat due at `now`, the last submit at `last_submit`, if any.
    /// While a picture is due a burst, its repeats come before liveness
    /// would: the refinement is the repeat.
    pub fn repeat_now(&self, now: Instant, last_submit: Instant) -> Option<Repeat> {
        if self.refine_due(last_submit).is_some_and(|due| now >= due) {
            Some(Repeat::Refine)
        } else if now >= last_submit + LIVENESS_INTERVAL {
            Some(Repeat::Liveness)
        } else {
            None
        }
    }
}
