//! How often ScreenCaptureKit may deliver a picture of a Mac host's display
//! (`SCStreamConfiguration.minimumFrameInterval`), and when that changes.
//!
//! The window server composes at the display's refreshes, so a picture can
//! only come at one. A minimum interval that is not a whole number of
//! refresh periods, if ScreenCaptureKit holds each picture to it strictly,
//! rounds every delivered interval up to the next whole number of them, and
//! where the refresh is not a multiple of the frame rate that passes fewer
//! pictures than the frame rate. The interval here is half a refresh short
//! of the refreshes it spans, `(n - 0.5) / refresh`, which passes every
//! n-th refresh with half a period to spare either way. `n` is the pace's
//! own multiple where the refresh is one (within 1%), so that
//! ScreenCaptureKit delivers at the pace and thread C's anchored pacing
//! takes each picture as it arrives; otherwise it is every refresh while
//! the refresh is below eight times the pace, the freshest pictures for
//! thread C to take from, and every `floor(refresh / pace / 4)`-th above.
//! With no refresh known, the interval stays `0.9 / max_fps`, as before,
//! and does not follow the pace.
//!
//! No interval is longer than that one before, the limit's [`window`]: a
//! change on screen that ScreenCaptureKit holds back for the interval must
//! still arrive at the next refresh it allows, and no change waits for its
//! picture longer than it did before. So `n` is at
//! most the largest whole number of refreshes that fits in the window, and
//! a slower pace, or every viewer pausing, slows the stream only that far.
//!
//! [`Follow`] decides the interval a stream runs at: a faster pace applies
//! at once, a slower one once it has held for [`SLOWER_HOLD`], a new
//! refresh, frame-rate limit or pause at once. [`Updates`] hands the stream
//! one change at a time. Pure: built on every platform.

use std::time::{Duration, Instant};

/// How long a slower pace must hold before the stream slows to it, so that
/// a pace that dips and comes back does not change the stream twice.
pub(crate) const SLOWER_HOLD: Duration = Duration::from_secs(1);
/// How close to a whole multiple of the pace a refresh counts as one,
/// relative to the multiple: 119.88 Hz is twice 60.
const MULTIPLE_TOLERANCE: f64 = 0.01;
/// The fastest refresh believed, in hertz.
const REFRESH_MAX: f64 = 1_000.0;

/// What a stream's interval is made of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cadence {
    /// Every how many refreshes a picture may come; `None` with no refresh.
    pub every: Option<u32>,
    pub interval: Duration,
    /// `every` is the pace's own multiple of refreshes, so that pictures
    /// come at the pace.
    pub paced: bool,
}

/// A display's refresh rate: its mode's when that reports one above 1 Hz,
/// else the nominal period of a display link on it (a built-in panel's
/// mode may report 0), else none.
pub(crate) fn refresh_hz(mode_hz: f64, link_period: Option<Duration>) -> Option<f64> {
    believed(mode_hz).or_else(|| {
        link_period
            .filter(|period| !period.is_zero())
            .and_then(|period| believed(period.as_secs_f64().recip()))
    })
}

/// A refresh rate a display can have.
fn believed(hz: f64) -> Option<f64> {
    (hz.is_finite() && hz > 1.0 && hz <= REFRESH_MAX).then_some(hz)
}

/// The longest interval a stream runs at under a frame-rate limit of
/// `max_fps`: the one it ran at before the interval followed the refresh, a
/// tenth short of the limit's period, in whole nanoseconds.
pub(crate) fn window(max_fps: u32) -> Duration {
    Duration::from_nanos(900_000_000 / u64::from(max_fps.clamp(1, 1_000)))
}

/// The most refreshes an interval may span on a display at `refresh` Hz
/// under a limit of `max_fps`: the largest `n` whose `(n - 0.5) / refresh`
/// is within the [`window`], and at least 1, half a refresh, which holds no
/// picture back from the refresh after the last.
fn most(refresh: f64, max_fps: u32) -> f64 {
    // A nanosecond's slack, so that an interval equal to the window fits.
    (window(max_fps).as_secs_f64() * refresh + 0.5 + 1e-9)
        .floor()
        .max(1.0)
}

/// A picture every `every` refreshes of a display at `refresh` Hz.
fn spanning(refresh: f64, every: f64, paced: bool) -> Cadence {
    Cadence {
        // At most `refresh`, itself at most `REFRESH_MAX`.
        every: Some(every as u32),
        interval: Duration::from_secs_f64((every - 0.5) / refresh),
        paced,
    }
}

/// With no refresh known: the window, whatever the pace.
fn unknown(max_fps: u32) -> Cadence {
    Cadence {
        every: None,
        interval: window(max_fps),
        paced: false,
    }
}

/// The interval for a session paced at `target_fps` on a display refreshing
/// at `refresh_hz`, or, with none, for one whose frame-rate limit is
/// `max_fps`; never longer than that limit's [`window`].
pub(crate) fn cadence(refresh_hz: Option<f64>, target_fps: u32, max_fps: u32) -> Cadence {
    let Some(refresh) = refresh_hz.and_then(believed) else {
        return unknown(max_fps);
    };
    let multiple = refresh / f64::from(target_fps.max(1));
    let nearest = multiple.round();
    let exact = nearest >= 1.0 && (multiple - nearest).abs() <= MULTIPLE_TOLERANCE * nearest;
    let wanted = if exact {
        nearest
    } else {
        (multiple / 4.0).floor().max(1.0)
    };
    let every = wanted.min(most(refresh, max_fps));
    spanning(refresh, every, exact && every == wanted)
}

/// The longest interval allowed under a limit of `max_fps`, which a stream
/// runs at while every viewer is paused.
pub(crate) fn slowest(refresh_hz: Option<f64>, max_fps: u32) -> Cadence {
    match refresh_hz.and_then(believed) {
        Some(refresh) => spanning(refresh, most(refresh, max_fps), false),
        None => unknown(max_fps),
    }
}

/// How much faster than thread C's grid at `target_fps` a picture every
/// `every` periods of a display link comes, in parts per million: positive
/// where such a display drifted ahead of an even grid, each picture waiting
/// longer for its tick until one was replaced. It means something only
/// where `every` is the pace's multiple ([`Cadence::paced`]).
pub(crate) fn drift_ppm(every: u32, link_period: Duration, target_fps: u32) -> Option<i64> {
    let delivered = link_period.as_secs_f64() * f64::from(every);
    (delivered > 0.0 && target_fps > 0).then(|| {
        let grid = f64::from(target_fps).recip();
        ((grid / delivered - 1.0) * 1e6).round() as i64
    })
}

/// The interval a stream runs at, as the session's pace, the display's
/// refresh, the frame-rate limit and its viewers' pauses change.
#[derive(Debug)]
pub(crate) struct Follow {
    refresh: Option<f64>,
    max_fps: u32,
    pace: u32,
    paused: bool,
    /// The interval last handed to the stream.
    applied: Duration,
    /// Since when a slower interval than `applied` has been wanted without
    /// a break.
    slower_since: Option<Instant>,
}

impl Follow {
    /// A stream opened at what `refresh`, `pace` and `max_fps` want.
    pub(crate) fn new(refresh: Option<f64>, pace: u32, max_fps: u32) -> Self {
        let mut follow = Self {
            refresh,
            max_fps,
            pace,
            paused: false,
            applied: Duration::ZERO,
            slower_since: None,
        };
        follow.applied = follow.wanted().interval;
        follow
    }

    /// What the stream should run at now: the pace's cadence, or, while
    /// every viewer is paused, the slowest allowed.
    pub(crate) fn wanted(&self) -> Cadence {
        if self.paused {
            slowest(self.refresh, self.max_fps)
        } else {
            cadence(self.refresh, self.pace.min(self.max_fps), self.max_fps)
        }
    }

    /// The interval last handed to the stream.
    pub(crate) fn applied(&self) -> Duration {
        self.applied
    }

    /// Every viewer is paused.
    pub(crate) fn is_paused(&self) -> bool {
        self.paused
    }

    /// The session's pace at `now`: the interval to hand the stream, when it
    /// changes. A faster one applies at once, a slower one once it has been
    /// wanted for `SLOWER_HOLD`.
    pub(crate) fn pace(&mut self, pace: u32, now: Instant) -> Option<Duration> {
        self.pace = pace;
        if self.paused {
            return None;
        }
        let wanted = self.wanted().interval;
        if wanted <= self.applied {
            return self.apply(wanted);
        }
        match self.slower_since {
            Some(since) if now.saturating_duration_since(since) >= SLOWER_HOLD => {
                self.apply(wanted)
            }
            Some(_) => None,
            None => {
                self.slower_since = Some(now);
                None
            }
        }
    }

    /// The display's refresh, read again: a change applies at once.
    pub(crate) fn refresh(&mut self, refresh: Option<f64>) -> Option<Duration> {
        if refresh == self.refresh {
            return None;
        }
        self.refresh = refresh;
        self.settle()
    }

    /// A new frame-rate limit the stream serves without a rebuild: applies
    /// at once.
    pub(crate) fn max_fps(&mut self, max_fps: u32) -> Option<Duration> {
        self.max_fps = max_fps;
        self.settle()
    }

    /// Every viewer paused (the slowest interval allowed), or one resumed
    /// (the pace's), at once.
    pub(crate) fn paused(&mut self, paused: bool) -> Option<Duration> {
        if paused == self.paused {
            return None;
        }
        self.paused = paused;
        self.settle()
    }

    /// What is wanted now, at once.
    fn settle(&mut self) -> Option<Duration> {
        self.apply(self.wanted().interval)
    }

    fn apply(&mut self, interval: Duration) -> Option<Duration> {
        self.slower_since = None;
        (interval != self.applied).then(|| {
            self.applied = interval;
            interval
        })
    }
}

/// A stream's interval changes, handed to ScreenCaptureKit one at a time:
/// one asked for while another is in flight waits for its completion, and
/// only the newest waits.
#[derive(Debug, Default)]
pub(crate) struct Updates {
    /// The change ScreenCaptureKit has yet to complete.
    in_flight: Option<Duration>,
    /// The newest asked for since, unless it is the one in flight.
    next: Option<Duration>,
    /// The stream is stopping: nothing more is handed over.
    stopped: bool,
}

impl Updates {
    /// Ask for `interval`: `Some` when it is to be handed over now.
    pub(crate) fn ask(&mut self, interval: Duration) -> Option<Duration> {
        if self.stopped {
            return None;
        }
        match self.in_flight {
            Some(flying) => {
                self.next = (interval != flying).then_some(interval);
                None
            }
            None => {
                self.in_flight = Some(interval);
                Some(interval)
            }
        }
    }

    /// The change in flight completed, applied or not: the next to hand
    /// over, if one waits.
    pub(crate) fn completed(&mut self) -> Option<Duration> {
        let next = self.next.take().filter(|_| !self.stopped);
        self.in_flight = next;
        next
    }

    /// The stream stops: no change waits, and none is handed over.
    pub(crate) fn stop(&mut self) {
        self.stopped = true;
        self.next = None;
    }

    pub(crate) fn stopped(&self) -> bool {
        self.stopped
    }
}
