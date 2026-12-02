//! Receipt-driven rate control, after airhand's `flow.rs`: every transport
//! receipt updates an estimate of the link, a receipt that shows a standing
//! queue cuts the rate the controller hands the encoder within a round trip,
//! and the QoS tick raises it again while the receipts show none.
//!
//! - A receipt's queue is its delay above the baseline, less the unit's own
//!   transfer: at the busy rate, and at most a frame interval (a frame
//!   interval without a busy rate, when the link carried each unit before
//!   the next). The baseline is the probes' base RTT or, once a rebase set
//!   one, the receipts' own when higher: the least delay, less each unit's
//!   transfer, of the receipts the rebase found the queue standing on, which
//!   every lower receipt lowers further. The probes' base is never touched.
//! - The standing queue is the least queue over the newest receipts: at least
//!   three, spanning at least two frame intervals and 50 ms. A burst a few
//!   milliseconds long never makes one on its own. The queue before it is
//!   the least over as many receipts before those.
//! - The busy rate is the median delivery rate over the newest receipt pairs
//!   across which the link stayed busy: the later unit's delay above the
//!   baseline is at least the pair's gap. Receipts less than a quarter of a
//!   frame interval apart are compression, not delivery: such a pair is no
//!   sample, and its later receipt's bytes count toward the pair before it.
//! - The used rate is what the receipts covered over their newest second.
//! - A stall is a receipt gap of at least three frame intervals whose first
//!   receipt waited through at least half of it (a still picture's idle gap
//!   waits for nothing); the receipts that come after it compressed, or each
//!   with less delay than the one before, are what it held, and decide
//!   nothing. Stalls recur when three end within 2 s, or two that cover 15%
//!   of it.
//!
//! The queue is congested above `QUEUE_HIGH`, or above `QUEUE_LOW` while a
//! clamped window refused a unit, and stalls that recur are congestion too.
//! Congested, a receipt inside a hold decides nothing; a queue that drains
//! holds; two cuts that left it where it was rebase the baseline onto it (a
//! longer route, not a rate the host sends), once the link delivers no more
//! than the last cut asked for, so a backlog draining or an encoder that did
//! not follow is never taken for a route; and otherwise the rate is cut to
//! `min(0.85 × busy, 0.9 × used)`, or `0.85 × used` when stalls recur. After
//! two cuts a queue that stays where they left it between `QUEUE_LOW` and
//! `QUEUE_HIGH` rebases too: a light picture's frame interval, longer at the
//! lower pace, hides part of a route's. Without a busy rate the probe
//! controller remains: there is no blind cut. A cut never asks below the
//! preset's floor, and one to within 5% of what the encoder sends, as the host
//! measured its frames, only holds again and counts toward no rebase. Two
//! stall cuts that left the stalls as they were excuse them until they stop.
//!
//! The probe controller yields its frame-rate cuts to the receipts for
//! `OWNED_AFTER` after a cut, a rebase or a drain; an episode of holds that
//! change nothing, as at the preset's floor, is the probes' again after that.
//!
//! Raises follow on the QoS tick (`raise`). A light picture, which uses less
//! than half the expected rate, raises only the pace cap; an encoder that
//! spends more than expected is raised, since the link carries what it
//! sends. After an episode, a recovery climbs back toward where congestion
//! began, once; a climb cut short climbs again only once a raise has passed
//! 1.2 × the capacity it was cut at. A start that a closed session's rate
//! lowered (`restore_bps`) climbs back toward the preset's start at the
//! recovery's rate, a light picture's too, until the first cut.
//!
//! With arrival times (`arrival_time`) each receipt is timed on the viewer's
//! clock, when it read its newest unit, and its delay is that unit's queue
//! toward the viewer: the way back, and whatever bunches receipts on it, are
//! in neither. A receipt whose stamp was no sample is left out.
//!
//! The history is a ring reserved once: a receipt allocates nothing.

mod measure;
mod raise;

pub use self::raise::Lift;
use self::{measure::*, raise::*};
use crate::{credit::Receipt, video::MAX_FPS};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Receipts kept at most: two seconds' worth at the highest pace, so a burst
/// never pushes out the last second's.
const RING: usize = 2 * MAX_FPS as usize;
/// How far back from the newest receipt anything is judged.
const HISTORY: Duration = Duration::from_secs(1);
/// The standing queue is judged on at least this many receipts ...
const STANDING_RECEIPTS: usize = 3;
/// ... spanning at least this many frame intervals ...
const STANDING_FRAMES: u32 = 2;
/// ... and at least this long, but never longer than `STANDING_SPAN_MAX`,
/// which the history always covers twice.
const STANDING_SPAN_MIN: Duration = Duration::from_millis(50);
const STANDING_SPAN_MAX: Duration = Duration::from_millis(500);
/// A receipt this many frame intervals after the one before follows a stall.
const STALL_FRAMES: u32 = 3;
/// Receipts closer than a frame interval divided by this are compressed.
const COMPRESSED_DIVISOR: u32 = 4;
/// The busy rate is the median of at most this many samples ...
const BUSY_SAMPLES: usize = 8;
/// ... and unknown with fewer than this many.
const BUSY_SAMPLES_MIN: usize = 3;
/// The used rate needs receipts spanning at least this.
const USED_SPAN_MIN: Duration = Duration::from_millis(100);
/// A standing queue above this is congestion ...
pub const QUEUE_HIGH: Duration = Duration::from_millis(40);
/// ... and above this while a clamped window refused a unit; below it the
/// link is clear.
pub const QUEUE_LOW: Duration = Duration::from_millis(10);
/// A standing queue this much below the one before is draining ...
const DRAIN_MARGIN: Duration = Duration::from_millis(5);
/// ... and so is one below this share of the episode's last.
const DRAINING: f64 = 0.8;
/// After this many cuts, a queue within this multiple of the episode's last
/// is not the host's: the baseline moves onto it.
const NO_EFFECT_CUTS: u32 = 2;
const NO_EFFECT: f64 = 1.1;
/// A cut: this share of the busy rate, at most this share of the used rate,
/// ...
const CUT_OF_BUSY: f64 = 0.85;
const CUT_OF_USED: f64 = 0.9;
/// ... or this share of the used rate when stalls recur.
const STALL_CUT_OF_USED: f64 = 0.85;
/// A cut holds for a round trip and the queue, within these, ...
const HOLD_MIN: Duration = Duration::from_millis(100);
const HOLD_MAX: Duration = Duration::from_secs(1);
/// ... and until the used rate is within this multiple of the cut's target,
/// for at most `HOLD_MAX`.
const HOLD_USED: f64 = 1.1;
/// A rebase holds raises this long: the queue it took for the route's is
/// read against it first.
const RAISE_AFTER_REBASE: Duration = Duration::from_secs(1);
/// Raises: this share of the expected rate a second, or this within
/// `NEAR_CAPACITY` of the last busy rate cut for, plus `RAISE_ADD_BPS` a
/// second; that capacity is forgotten above `CAPACITY_CLEAR` times it.
const RAISE_PER_S: f64 = 0.15;
const RAISE_NEAR_PER_S: f64 = 0.04;
const NEAR_CAPACITY: f64 = 0.9;
const CAPACITY_CLEAR: f64 = 1.2;
const RAISE_ADD_BPS: f64 = 100_000.0;
/// A raise is applied once it adds this share of the expected rate.
const RAISE_APPLY: f64 = 0.05;
/// The most time one tick's raise covers.
const RAISE_DT_MAX: Duration = Duration::from_millis(500);
/// A raise of bits per frame needs the used rate at least this share of the
/// expected one: below, the picture is light, or the encoder lags, and only
/// the pace cap rises. An encoder that spends more than it is asked for (a
/// content floor) is raised: the link carries what it sends.
const RAISE_USED_MIN: f64 = 0.5;
/// Once an episode has ended and the queue stayed under `QUEUE_LOW` for
/// `RECOVER_QUIET`, raises run at this share a second toward `RECOVER_SHARE`
/// of the expected rate the episode began at, once an episode.
const RECOVER_PER_S: f64 = 0.5;
const RECOVER_SHARE: f64 = 0.9;
const RECOVER_QUIET: Duration = Duration::from_millis(500);
/// Stalls recur when `STALLS_RECURRING` end within `STALL_SPAN`, or two or
/// more that cover `STALL_SHARE` of it.
const STALL_SPAN: Duration = Duration::from_secs(2);
const STALLS_RECURRING: usize = 3;
const STALL_SHARE: f64 = 0.15;
/// The stalls kept: enough to count `STALLS_RECURRING`.
const STALLS_KEPT: usize = 4;
/// The probe controller yields to the receipts for this long after a cut, a
/// rebase or a drain: an episode whose holds change nothing for longer is
/// the probes' again.
pub const OWNED_AFTER: Duration = Duration::from_secs(2);

const _: () = assert!(
    RING >= 2 && STANDING_RECEIPTS >= 1,
    "the ring holds a pair, and the standing queue a minimum"
);
const _: () = assert!(
    BUSY_SAMPLES_MIN >= 1 && BUSY_SAMPLES_MIN <= BUSY_SAMPLES,
    "busy_bps takes the median of BUSY_SAMPLES_MIN to BUSY_SAMPLES samples"
);
const _: () = assert!(
    STANDING_SPAN_MIN.as_nanos() <= STANDING_SPAN_MAX.as_nanos()
        && 2 * STANDING_SPAN_MAX.as_nanos() <= HISTORY.as_nanos(),
    "standing_window clamps its span between them, and the history holds a window before it"
);
const _: () = assert!(COMPRESSED_DIVISOR >= 1, "a frame interval is divided by it");
const _: () = assert!(
    QUEUE_LOW.as_nanos() < QUEUE_HIGH.as_nanos(),
    "a clear link is below a congested one"
);
const _: () = assert!(
    HOLD_MIN.as_nanos() <= HOLD_MAX.as_nanos(),
    "a hold is clamped between them"
);
const _: () = assert!(
    DRAINING < 1.0 && NO_EFFECT > 1.0 && NO_EFFECT_CUTS >= 1,
    "a drain lowers the queue, and no effect leaves it about where it was"
);
const _: () = assert!(
    CUT_OF_BUSY < 1.0 && CUT_OF_USED < 1.0 && STALL_CUT_OF_USED < 1.0,
    "a cut lowers the rate below what the link carried"
);
const _: () = assert!(
    RAISE_NEAR_PER_S < RAISE_PER_S && RAISE_PER_S < RECOVER_PER_S,
    "raises slow near capacity and speed up to recover"
);
const _: () = assert!(
    NEAR_CAPACITY < 1.0 && CAPACITY_CLEAR > 1.0 && RECOVER_SHARE <= 1.0,
    "the capacity band surrounds the capacity"
);
const _: () = assert!(
    RAISE_USED_MIN < 1.0,
    "an encoder that spends what it is asked for may be raised"
);
const _: () = assert!(
    STALLS_RECURRING >= 2 && STALLS_KEPT >= STALLS_RECURRING,
    "recurring stalls are counted from the ones kept"
);

/// One receipt, as the controller keeps it.
#[derive(Clone, Copy, Debug)]
struct Sample {
    /// On the clock receipts are timed by: since the controller began on the
    /// host's, or the viewer's arrival time.
    at: Duration,
    /// From the host's write to the receipt, or the queue toward the viewer.
    delay: Duration,
    bytes: u64,
    behind_idr: bool,
}

/// How the newest receipt arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    Steady,
    /// At least `STALL_FRAMES` frame intervals after the one before.
    Gap,
    /// After a gap, or after such a receipt, compressed or with less delay
    /// than the one before: what the link held, delivered.
    Burst,
}

/// What a receipt decided.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    None,
    /// The queue is draining: nothing more until the hold passes.
    Hold,
    /// Cut the expected rate to this many bit/s.
    Cut(f64),
    /// Two cuts left the queue where it was: the receipts' baseline is now
    /// this delay, on the receipts' clock (a round trip, or a queue toward
    /// the viewer with arrival times).
    Rebased(Duration),
}

/// What the controller is told with each receipt and tick.
#[derive(Clone, Copy, Debug)]
pub struct Inputs {
    /// The probes' base RTT; with arrival times, unused.
    pub base: Option<Duration>,
    /// The capture pace now, for the frame interval.
    pub pace: u32,
    /// Bits per frame × the pace: what the viewer is expected to receive.
    pub expected_bps: f64,
    /// What the encoder sends at the pace, as the host measured its frames:
    /// less than expected for a light picture, more at a content floor.
    pub sent_bps: f64,
    /// The least a cut can ask: the preset's floor at its least pace.
    pub floor_bps: f64,
    /// The last probe round trip, for the hold.
    pub rtt: Option<Duration>,
    /// A clamped window refused a unit since the last receipt.
    pub blocked: bool,
    /// The receipts' pace cap is set.
    pub capped: bool,
    /// The preset's start at the pace, while a closed session's rate lowered
    /// this one's start and nothing has cut it since: raises climb back to
    /// it at `RECOVER_PER_S` once the queue has been quiet, though the
    /// picture be light, which then raises bits per frame too.
    pub restore_bps: Option<f64>,
}

/// The controller's values for the trace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReceiptRateView {
    pub standing: Option<Duration>,
    pub busy_bps: Option<u64>,
    pub used_bps: Option<u64>,
    /// Cuts since the session began.
    pub cuts: u64,
    /// An episode is under way.
    pub episode: bool,
}

/// A cut, or a drain, holding the next decision.
#[derive(Clone, Copy, Debug)]
struct Hold {
    since: Instant,
    /// The least time it holds.
    until: Instant,
    /// After `until`, it holds while the used rate is above `HOLD_USED` ×
    /// this, up to `HOLD_MAX` after `since`.
    target: Option<f64>,
}

/// From the first cut until the queue is clear again.
#[derive(Clone, Copy, Debug)]
struct Episode {
    cuts: u32,
    /// The standing queue at the last cut or drain.
    last: Duration,
    /// The busy rate of the last cut.
    busy: f64,
    /// What the last cut asked for, in bit/s.
    target: f64,
}

/// One stall: where it began on the receipts' clock, and how much longer
/// than a frame interval it lasted.
#[derive(Clone, Copy, Debug, Default)]
struct Stall {
    began: Duration,
    length: Duration,
}

/// Cuts for recurring stalls, while they recur.
#[derive(Clone, Copy, Debug, Default)]
struct StallCuts {
    cuts: u32,
    /// The stalled share of `STALL_SPAN` at the last cut.
    share: f64,
    /// Two cuts left the stalls as they were: they are not the host's.
    excused: bool,
}

pub struct ReceiptRate {
    /// The newest receipts within `HISTORY` of the newest, oldest first.
    samples: VecDeque<Sample>,
    /// When the last receipt came, on the samples' clock, and its delay,
    /// kept when the history is trimmed.
    last: Option<(Duration, Duration)>,
    /// When the newest sample came, on the host's clock.
    newest: Option<Instant>,
    /// When a receipt last measured the standing queue, on the host's clock.
    measured: Option<Instant>,
    flow: Flow,
    /// The host's clock starts at the first receipt.
    epoch: Option<Instant>,
    /// Receipts are timed by the viewer's arrival times.
    one_way: bool,
    /// The receipts' own baseline, on their clock, once a rebase set it: the
    /// least delay, less the unit's transfer, of the receipts it found the
    /// queue standing on, lowered by every receipt below it.
    rebase: Option<Duration>,
    /// When the last rebase came.
    rebased_at: Option<Instant>,
    /// The busy rate the last receipt found.
    busy: Option<u64>,
    /// Since when the standing queue has been under `QUEUE_LOW`.
    quiet_since: Option<Instant>,
    hold: Option<Hold>,
    episode: Option<Episode>,
    /// The busy rate of the last cut, until a raise passes it.
    capacity: Option<f64>,
    raise: Raise,
    recovery: Recovery,
    /// The newest stalls, a ring.
    stalls: [Stall; STALLS_KEPT],
    next_stall: usize,
    stall_cuts: StallCuts,
    /// Cuts since the session began.
    cuts: u64,
    /// The last cut, rebase or drain: what the probe controller yields to.
    acted: Option<Instant>,
}
impl ReceiptRate {
    pub fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(RING),
            last: None,
            newest: None,
            measured: None,
            flow: Flow::Steady,
            epoch: None,
            one_way: false,
            rebase: None,
            rebased_at: None,
            busy: None,
            quiet_since: None,
            hold: None,
            episode: None,
            capacity: None,
            raise: Raise::default(),
            recovery: Recovery::default(),
            stalls: [Stall::default(); STALLS_KEPT],
            next_stall: 0,
            stall_cuts: StallCuts::default(),
            cuts: 0,
            acted: None,
        }
    }

    /// From now on, time receipts by the viewer's arrival times.
    pub fn use_one_way(&mut self) {
        self.reset();
        self.one_way = true;
    }

    /// Start again after a pause: the receipts, the episode, the hold, the
    /// raises, the stalls and the rebase, as the one-way minima start again
    /// too. The capacity is kept.
    pub fn restart(&mut self) {
        self.samples.clear();
        self.last = None;
        self.newest = None;
        self.measured = None;
        self.flow = Flow::Steady;
        self.rebase = None;
        self.rebased_at = None;
        self.busy = None;
        self.quiet_since = None;
        self.hold = None;
        self.episode = None;
        self.raise = Raise::default();
        self.recovery = Recovery::default();
        self.stalls = [Stall::default(); STALLS_KEPT];
        self.next_stall = 0;
        self.stall_cuts = StallCuts::default();
        self.acted = None;
    }

    /// Forget everything the link showed, the capacity too: a new path or a
    /// new preset. The cut count is the session's.
    pub fn reset(&mut self) {
        self.restart();
        self.capacity = None;
    }

    /// With arrival times, delays are queues already: no base to take off.
    fn base(&self, base: Option<Duration>) -> Option<Duration> {
        if self.one_way {
            Some(Duration::ZERO)
        } else {
            base
        }
    }

    /// The baseline: the probes' base, or the receipts' own when higher.
    fn baseline(&self, base: Duration) -> Duration {
        base.max(self.rebase.unwrap_or(Duration::ZERO))
    }

    /// One receipt at `received`.
    pub fn on_receipt(&mut self, receipt: Receipt, received: Instant, inputs: Inputs) -> Verdict {
        let (at, delay) = match (self.one_way, receipt.arrival) {
            (true, Some(arrival)) => (arrival.at, arrival.forward_queue),
            (true, None) => return Verdict::None,
            (false, _) => (
                received.saturating_duration_since(*self.epoch.get_or_insert(received)),
                receipt.delay,
            ),
        };
        let frame = frame_interval(inputs.pace);
        let base = self.base(inputs.base);
        let above = base.map_or(Duration::ZERO, |base| {
            delay.saturating_sub(self.baseline(base))
        });
        self.follow(at, delay, above, frame);
        self.newest = Some(received);
        // Popping first keeps the ring within the capacity reserved for it.
        while self.samples.len() >= RING
            || self
                .samples
                .front()
                .is_some_and(|oldest| at.saturating_sub(oldest.at) > HISTORY)
        {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample {
            at,
            delay,
            bytes: receipt.bytes,
            behind_idr: receipt.behind_idr,
        });
        let Some(base) = base else {
            return Verdict::None;
        };
        let Some(measure) = self.measure(base, frame) else {
            return Verdict::None;
        };
        self.measured = Some(received);
        // The receipts' own baseline only ever falls between rebases, and
        // goes once it is no higher than the probes'.
        if let Some(rebase) = self.rebase
            && measure.newest < rebase
        {
            self.rebase = (measure.newest > base).then_some(measure.newest);
        }
        self.busy = measure.busy;
        if self.flow == Flow::Burst {
            self.quiet_since = None;
            return Verdict::None;
        }
        if measure.standing < QUEUE_LOW {
            self.quiet_since.get_or_insert(received);
        } else {
            self.quiet_since = None;
        }
        if measure.behind_idr {
            return Verdict::None;
        }
        self.decide(measure, at, received, inputs)
    }

    /// Record how the receipt at `at` arrived, and a stall it ends. `above` is
    /// its delay above the receipts' least: a stall's first receipt waited
    /// through it, so at least half the gap beyond a frame interval; a unit
    /// sent after a still picture's idle gap waited for nothing.
    fn follow(&mut self, at: Duration, delay: Duration, above: Duration, frame: Duration) {
        if let Some((last_at, last_delay)) = self.last {
            let gap = at.saturating_sub(last_at);
            let held = self.flow != Flow::Steady
                && (gap < frame / COMPRESSED_DIVISOR || delay < last_delay);
            self.flow = if gap >= frame * STALL_FRAMES && above >= gap.saturating_sub(frame) / 2 {
                if let Some(slot) = self.stalls.get_mut(self.next_stall) {
                    *slot = Stall {
                        began: last_at,
                        length: gap.saturating_sub(frame),
                    };
                }
                self.next_stall = (self.next_stall + 1) % STALLS_KEPT;
                Flow::Gap
            } else if held {
                Flow::Burst
            } else {
                Flow::Steady
            };
        }
        self.last = Some((at, delay));
    }

    /// Whether stalls recur as of `at`, and the share of `STALL_SPAN` they
    /// covered.
    fn stalled(&self, at: Duration) -> (bool, f64) {
        let from = at.saturating_sub(STALL_SPAN);
        let (count, length) = self
            .stalls
            .iter()
            .filter(|stall| stall.length > Duration::ZERO && stall.began + stall.length >= from)
            .fold((0, Duration::ZERO), |(count, length), stall| {
                let began = stall.began.max(from);
                (count + 1, length + (stall.began + stall.length - began))
            });
        let share = length.as_secs_f64() / STALL_SPAN.as_secs_f64();
        (
            count >= STALLS_RECURRING || (count >= 2 && share >= STALL_SHARE),
            share,
        )
    }

    /// The decision on a receipt the stall rule and the IDR rule let through.
    fn decide(&mut self, measure: Measure, at: Duration, now: Instant, inputs: Inputs) -> Verdict {
        let standing = measure.standing;
        let (recurring, share) = self.stalled(at);
        if !recurring {
            self.stall_cuts = StallCuts::default();
        }
        let queued = standing > QUEUE_HIGH || (inputs.blocked && standing > QUEUE_LOW);
        let stalled = recurring && !self.stall_cuts.excused;
        // Below congestion but above a clear link, after the cuts that may
        // rebase: a queue that stays where they left it is the route's too,
        // as for a light picture, whose frame interval at the lower pace hides
        // part of it.
        let lingering = !queued
            && standing >= QUEUE_LOW
            && self
                .episode
                .is_some_and(|episode| episode.cuts >= NO_EFFECT_CUTS);
        if !queued {
            if standing < QUEUE_LOW && self.episode.take().is_some() {
                self.arm_recovery();
            }
            if !stalled && !lingering {
                return Verdict::None;
            }
        }
        let used = self.used_bps().map(|used| used as f64);
        if self.held(now, used) {
            return Verdict::None;
        }
        if queued || lingering {
            let draining = measure
                .before
                .is_some_and(|before| standing + DRAIN_MARGIN < before)
                || self.episode.is_some_and(|episode| {
                    standing.as_secs_f64() < DRAINING * episode.last.as_secs_f64()
                });
            if draining {
                if let Some(episode) = &mut self.episode {
                    episode.last = standing;
                }
                self.hold = Some(Hold {
                    since: now,
                    until: now + hold_time(inputs, standing),
                    target: None,
                });
                // The last cut is working: the receipts keep the queue.
                self.acted = Some(now);
                return Verdict::Hold;
            }
            // The link must deliver no more than the last cut asked for: while
            // it delivers more, the queue is the host's backlog draining, or
            // an encoder that has not followed the cuts.
            if self.episode.is_some_and(|episode| {
                episode.cuts >= NO_EFFECT_CUTS
                    && standing.as_secs_f64() <= NO_EFFECT * episode.last.as_secs_f64()
                    && used.is_some_and(|used| used <= HOLD_USED * episode.target)
            }) {
                return self.rebase(measure.least, now);
            }
        }
        if !queued {
            if !stalled {
                return Verdict::None;
            }
            if self.stall_cuts.cuts >= NO_EFFECT_CUTS && share <= NO_EFFECT * self.stall_cuts.share
            {
                self.stall_cuts.excused = true;
                return Verdict::None;
            }
        }
        let busy = measure.busy.map(|busy| busy as f64);
        let target = match (queued, stalled, busy, used) {
            (_, true, _, Some(used)) => {
                let target = STALL_CUT_OF_USED * used;
                match busy.filter(|_| queued) {
                    Some(busy) => target.min(CUT_OF_BUSY * busy),
                    None => target,
                }
            }
            (true, _, Some(busy), used) => {
                (CUT_OF_BUSY * busy).min(used.map_or(f64::INFINITY, |used| CUT_OF_USED * used))
            }
            // No busy rate: no blind cut; the probe controller remains.
            _ => return Verdict::None,
        };
        // A cut never asks below the preset's floor. One to about what the
        // encoder sends changes nothing, so it is no evidence for a rebase
        // either: the encoder has yet to follow the last one, or the host is
        // at its floor, where the probe controller takes the queue once the
        // receipts stop acting (`owns`). What the encoder sends is measured,
        // so an encoder at its content floor, which spends more than it is
        // asked for, is cut through the pace.
        let target = target.max(inputs.floor_bps);
        if target >= (1.0 - RAISE_APPLY) * inputs.sent_bps {
            self.hold = Some(Hold {
                since: now,
                until: now + hold_time(inputs, standing),
                target: Some(target),
            });
            return Verdict::Hold;
        }
        if queued {
            let episode = self.episode.get_or_insert(Episode {
                cuts: 0,
                last: standing,
                busy: busy.unwrap_or(target),
                target,
            });
            episode.cuts += 1;
            episode.last = standing;
            episode.target = target;
            if let Some(busy) = busy {
                episode.busy = busy;
                self.capacity = Some(busy);
            }
        }
        if stalled {
            self.stall_cuts.cuts += 1;
            self.stall_cuts.share = share;
        }
        // Congestion began at the rate the session ran at: a recovery climbs
        // back toward it. A climb that this cut stops is cut short.
        let recovery = &mut self.recovery;
        recovery
            .to
            .get_or_insert(RECOVER_SHARE * inputs.expected_bps);
        if recovery.climb != Climb::Idle {
            recovery.cut_short = true;
            recovery.climb = Climb::Idle;
        }
        self.raise = Raise::default();
        self.hold = Some(Hold {
            since: now,
            until: now + hold_time(inputs, standing),
            target: Some(target),
        });
        self.cuts += 1;
        self.acted = Some(now);
        Verdict::Cut(target)
    }

    /// The baseline moves onto `least`: the queue the cuts left is the route,
    /// and the rate they took is recovered.
    fn rebase(&mut self, least: Duration, now: Instant) -> Verdict {
        self.rebase = Some(least);
        self.rebased_at = Some(now);
        self.episode = None;
        self.hold = None;
        self.recovery.cut_short = false;
        self.arm_recovery();
        self.acted = Some(now);
        Verdict::Rebased(least)
    }

    /// Whether a hold still stands at `now`; one that passed is dropped.
    fn held(&mut self, now: Instant, used: Option<f64>) -> bool {
        let Some(hold) = self.hold else {
            return false;
        };
        let spending = hold
            .target
            .zip(used)
            .is_some_and(|(target, used)| used > HOLD_USED * target);
        let held = now < hold.until || (spending && now < hold.since + HOLD_MAX);
        if !held {
            self.hold = None;
        }
        held
    }

    /// A receipt came within `HISTORY` of `now`.
    fn fresh(&self, now: Instant) -> bool {
        !self.samples.is_empty()
            && self
                .newest
                .is_some_and(|newest| now.saturating_duration_since(newest) <= HISTORY)
    }

    /// Whether the probe controller yields frame rate cuts to the receipts:
    /// for `OWNED_AFTER` after a cut, a rebase or a drain, as long as
    /// receipts come. An episode whose holds change nothing, as at the
    /// preset's floor, yields to the probes after that.
    pub fn owns(&self, now: Instant) -> bool {
        self.fresh(now)
            && self
                .acted
                .is_some_and(|acted| now.saturating_duration_since(acted) <= OWNED_AFTER)
    }

    /// The rate the byte window follows while an episode lasts: the newest
    /// busy rate, or the last cut's.
    pub fn clamp_rate(&self, now: Instant) -> Option<u64> {
        let episode = self.episode.filter(|_| self.fresh(now))?;
        Some(self.busy.unwrap_or(episode.busy as u64))
    }

    /// Whether a receipt measured the standing queue at or after `since`.
    pub fn sampled_since(&self, since: Instant) -> bool {
        self.measured.is_some_and(|measured| measured >= since)
    }
}

/// How long a cut or a drain holds: a round trip and the queue, within
/// `HOLD_MIN` and `HOLD_MAX`.
fn hold_time(inputs: Inputs, standing: Duration) -> Duration {
    let rtt = inputs.rtt.or(inputs.base).unwrap_or(HOLD_MIN);
    (rtt + standing).clamp(HOLD_MIN, HOLD_MAX)
}

#[cfg(test)]
mod tests;
