//! The viewer's fps cap (D8): when the native consumer cannot keep up, the
//! host is asked to send no faster than the consumer can take, 90% of it on a
//! direct path and 80% through the relay (RustDesk `io_loop.rs:1205-1212`).
//!
//! The rule is gated by backlog. Presented throughput equals the host's rate
//! whenever the consumer keeps up, so capping at a share of it unconditionally
//! would ratchet the host down by 10% each time; under backlog, throughput is
//! the consumer's capacity, which is what RustDesk's `decode_fps` measures. A
//! static desktop never lowers the cap.
//!
//! The capacity is measured rather than inferred where it can be: a tick in
//! which the consumer took units and never found the queue empty kept it
//! busy, so its pulls over such ticks are what it can take. A lowering
//! remembers the capacity, and raises then stop just below it. Above that a
//! raise is a probe of a tenth of it, watched for `PROBE_WATCH` and taken back
//! at once at the first sign that the consumer falls behind (not while it
//! decodes a fresh IDR, which may be slow at any rate), with a backoff that
//! doubles while probes fail; a pause in the watch takes it back too, as no
//! verdict. A probe that holds well above the capacity shows the consumer got
//! faster, and the capacity is forgotten, as it is when a new generation, a
//! new picture size or a preset change makes it stale. A consumer takes at
//! least one unit per its median turnaround, the time from a hand-off to that
//! unit's presentation: when that is well above the capacity, it replaces it.
//!
//! A consumer that queues inside itself (GStreamer's four units in flight,
//! MediaCodec) hides a backlog from the sink's queue, but not from the time it
//! takes from a hand-off to that unit's presentation: that lag rising well
//! above its own floor lowers the cap too.
//!
//! The display the viewer's window is on bounds it all: a frame the display
//! has no refresh for is superseded unseen, so the host is asked for none
//! (`set_display`). The host is sent the backlog cap within that rate, and
//! with no backlog cap the rate itself, not the session's maximum, which
//! would clear the host's limit. Backlog lowers beneath it and raises stop
//! at it: a consumer keeping up at the display's rate says nothing of a
//! faster one, so beneath a slower display the backlog cap is neither raised
//! past it, probed or removed, and a faster display later gets the cap,
//! from which raises and probes go on. A change of it goes to the host at
//! the next tick, whatever the hold and spacing of backlog changes. A frame
//! rate the user chose ignores it: frames that arrive fresher are what they
//! asked for.
use crate::{QualityPreset, qos::ceiling_fps};
use pb_mapper_core::timeout::RetryBackoff;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// The cap never goes below this.
const CAP_MIN: u32 = 5;
/// A raise at a ceiling of `STEP_CEILING` fps, and in proportion to higher
/// ceilings (20 at 120); at least a quarter of the cap.
const CAP_STEP: u32 = 5;
const STEP_CEILING: u32 = 30;
const STEP_DIVISOR: u32 = 4;
/// The queue must stay short this long before the cap is raised.
const CAP_UP_HOLD: Duration = Duration::from_secs(3);
/// At most one change per this, but for taking a failed probe back.
const CAP_CHANGE_MIN: Duration = Duration::from_secs(1);
/// More queued units than this on two consecutive ticks lower the cap.
const BACKLOG_HIGH: usize = 2;
/// Up to this many queued units count as keeping up.
const BACKLOG_LOW: usize = 1;
const _: () = assert!(
    BACKLOG_LOW < BACKLOG_HIGH,
    "keeping up is below falling behind"
);
/// Raises toward a known capacity stop at this share of it.
const CAPACITY_HOLD: f32 = 0.95;
/// A probe raises the cap by this share of the capacity, at least 1.
const PROBE_SHARE: f32 = 0.1;
/// A probe that held at this multiple of the capacity, or above, forgets it;
/// a median turnaround that allows this multiple replaces it.
const CAPACITY_OUTGROWN: f32 = 1.1;
/// A turnaround counts as at least this long: a bound on what it implies.
const TURNAROUND_MIN: Duration = Duration::from_millis(1);
/// How long a probe is watched.
const PROBE_WATCH: Duration = Duration::from_secs(3);
/// After a failed probe the next waits this long, doubling to the maximum; a
/// probe that holds resets it.
const PROBE_BACKOFF_MIN: Duration = Duration::from_secs(3);
const PROBE_BACKOFF_MAX: Duration = Duration::from_secs(60);
/// During a probe's watch, this many queued units with the head late fail it,
/// and so does the consumer kept busy this many ticks in a row.
const PROBE_QUEUED: usize = 2;
const PROBE_BUSY_TICKS: u32 = 4;
/// A wait or a lag is late beyond this many frame intervals at the cap, and
/// never before `LATE_MIN`.
const LATE_FRAMES: u32 = 2;
const LATE_MIN: Duration = Duration::from_millis(40);
/// The consumer's pulls are measured over this many ticks; a capacity needs
/// this many busy ones among them (1 s).
const METER_TICKS: usize = 8;
const METER_BUSY_MIN: usize = 4;
const _: () = assert!(METER_BUSY_MIN <= METER_TICKS, "a measurement is reachable");
const _: () = assert!(
    PROBE_BUSY_TICKS as usize >= METER_BUSY_MIN,
    "a probe that fails for a busy consumer leaves a measured capacity"
);
/// The newest turnarounds kept; a median is taken over `LAG_RECENT`, of at
/// least `LAG_MIN_SAMPLES`, and the floor over `LAG_FLOOR_SECONDS`.
const LAG_SAMPLES: usize = 128;
const LAG_RECENT: Duration = Duration::from_secs(1);
const LAG_MIN_SAMPLES: usize = 3;
const LAG_FLOOR_SECONDS: usize = 10;
const _: () = assert!(
    LAG_SAMPLES as u32 >= crate::video::MAX_FPS,
    "a second of presentations at the top rate is kept"
);

/// What the sink sees of its queue and its consumer at a tick.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Observed {
    /// Presentations in the last second.
    pub presented_fps: f32,
    pub queued: usize,
    /// How long the head has waited; zero when nothing is queued.
    pub head_wait: Duration,
    /// The consumer took an IDR within the sink's `IDR_GRACE`: what queued
    /// behind it may be its slow decode, not the rate.
    pub idr_recent: bool,
}

/// One tick of the meter that kept the consumer busy.
#[derive(Clone, Copy)]
struct BusyTick {
    pulls: u32,
    length: Duration,
}

/// The consumer's pulls in ticks that kept it busy.
#[derive(Default)]
struct Meter {
    /// Since the last tick: units handed out, whether the consumer found the
    /// queue empty, and whether the queue was cleared.
    pulls: u32,
    starved: bool,
    cleared: bool,
    last_tick: Option<Instant>,
    /// The last `METER_TICKS` ticks; `None` for one that did not keep the
    /// consumer busy.
    ticks: [Option<BusyTick>; METER_TICKS],
    next: usize,
}
impl Meter {
    /// Closes the tick; whether it kept the consumer busy.
    fn tick(&mut self, now: Instant) -> bool {
        let busy = self.pulls > 0 && !self.starved && !self.cleared;
        let recorded = self.last_tick.replace(now).map(|last| {
            busy.then(|| BusyTick {
                pulls: self.pulls,
                length: now.saturating_duration_since(last),
            })
        });
        if let Some(tick) = recorded {
            self.ticks[self.next] = tick;
            self.next = (self.next + 1) % METER_TICKS;
        }
        self.pulls = 0;
        self.starved = false;
        self.cleared = false;
        busy && recorded.is_some()
    }

    /// Units per second over the busy ticks, once there are enough of them.
    fn capacity(&self) -> Option<f32> {
        let busy = self.ticks.iter().flatten();
        if busy.clone().count() < METER_BUSY_MIN {
            return None;
        }
        let (pulls, length) = busy.fold((0, Duration::ZERO), |(pulls, length), tick| {
            (pulls + tick.pulls, length + tick.length)
        });
        (!length.is_zero()).then(|| pulls as f32 / length.as_secs_f32())
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// The consumer's turnaround: from handing a unit out to its accepted
/// presentation.
struct Lag {
    epoch: Instant,
    /// The newest samples, oldest first.
    recent: VecDeque<(Instant, Duration)>,
    /// The least turnaround of each of the last `LAG_FLOOR_SECONDS` seconds
    /// since `epoch`.
    floors: [Option<(u64, Duration)>; LAG_FLOOR_SECONDS],
}
impl Lag {
    fn new(epoch: Instant) -> Self {
        Self {
            epoch,
            recent: VecDeque::with_capacity(LAG_SAMPLES),
            floors: [None; LAG_FLOOR_SECONDS],
        }
    }

    fn record(&mut self, now: Instant, lag: Duration) {
        if self.recent.len() == LAG_SAMPLES {
            self.recent.pop_front();
        }
        self.recent.push_back((now, lag));
        let second = now.saturating_duration_since(self.epoch).as_secs();
        let slot = &mut self.floors[(second % LAG_FLOOR_SECONDS as u64) as usize];
        *slot = match *slot {
            Some((at, floor)) if at == second => Some((second, floor.min(lag))),
            _ => Some((second, lag)),
        };
    }

    /// The median over the last second, of at least `LAG_MIN_SAMPLES`.
    fn median(&self, now: Instant) -> Option<Duration> {
        let mut values = [Duration::ZERO; LAG_SAMPLES];
        let mut count = 0;
        for (at, lag) in self.recent.iter().rev() {
            if now.saturating_duration_since(*at) > LAG_RECENT {
                break;
            }
            values[count] = *lag;
            count += 1;
        }
        if count < LAG_MIN_SAMPLES {
            return None;
        }
        let middle = count / 2;
        Some(*values[..count].select_nth_unstable(middle).1)
    }

    /// How far the median rose above the floor of the last ten seconds.
    fn excess(&self, now: Instant) -> Option<Duration> {
        let median = self.median(now)?;
        let second = now.saturating_duration_since(self.epoch).as_secs();
        let floor = self
            .floors
            .iter()
            .flatten()
            .filter(|(at, _)| second.saturating_sub(*at) < LAG_FLOOR_SECONDS as u64)
            .map(|(_, floor)| *floor)
            .min()?;
        Some(median.saturating_sub(floor))
    }

    fn reset(&mut self) {
        self.recent.clear();
        self.floors = [None; LAG_FLOOR_SECONDS];
    }
}

/// A raise above the capacity, under watch.
#[derive(Clone, Copy, Debug)]
struct Probe {
    /// The cap it raised.
    from: u32,
    at: Instant,
    /// Ticks in a row that kept the consumer busy.
    busy_ticks: u32,
}

/// Owned by the sink. `tick` runs every viewer tick while the session
/// streams and is not paused, from `IDR_GRACE` after the consumer took its
/// first IDR; otherwise `freeze` keeps the cap as it is, but for a probe
/// under watch, which it takes back. Either sends a new display rate.
pub(crate) struct FpsCap {
    /// The session's `limits.max_fps`. The host clears its cap for any value
    /// at or above it, so this is what removing the cap sends while the
    /// display allows it: the preset's ceiling would outlive a switch to a
    /// faster preset.
    max_fps: u32,
    /// `max_fps` is the user's own choice, the host's ceiling for every
    /// preset (`fps_override`), and so the cap's.
    fps_override: bool,
    /// The refresh rate of the display the viewer's window is on, in fps,
    /// once the viewer said; ignored with `fps_override`.
    display_fps: Option<u32>,
    /// What the host was last sent: `max_fps`, no cap, until anything is.
    sent: u32,
    /// The backlog cap, which the display's rate bounds in turn.
    cap: Option<u32>,
    last_change: Option<Instant>,
    /// Consecutive ticks with more than `BACKLOG_HIGH` units queued, and with
    /// the consumer's turnaround late.
    high_ticks: u32,
    lag_ticks: u32,
    /// Since when the queue has held at most `BACKLOG_LOW` units.
    short_since: Option<Instant>,
    /// The sink had a backlog episode or dropped its queue since the last tick.
    backlog: bool,
    /// The preset of the last tick.
    quality: Option<QualityPreset>,
    meter: Meter,
    lag: Lag,
    /// What the consumer could take when the cap was last lowered, in fps.
    capacity: Option<f32>,
    probe: Option<Probe>,
    probe_backoff: RetryBackoff,
    probe_after: Option<Instant>,
}
impl FpsCap {
    pub fn new(epoch: Instant, max_fps: u32, fps_override: bool) -> Self {
        Self {
            max_fps,
            fps_override,
            display_fps: None,
            sent: max_fps,
            cap: None,
            last_change: None,
            high_ticks: 0,
            lag_ticks: 0,
            short_since: None,
            backlog: false,
            quality: None,
            meter: Meter::default(),
            lag: Lag::new(epoch),
            capacity: None,
            probe: None,
            probe_backoff: RetryBackoff::new(PROBE_BACKOFF_MIN, PROBE_BACKOFF_MAX),
            probe_after: None,
        }
    }

    /// The display the viewer's window is on now refreshes `fps` times a
    /// second (`MIN_VIEWER_FPS..=MAX_FPS`). The next tick, or freeze, sends
    /// what that changes.
    pub fn set_display(&mut self, fps: u32) {
        self.display_fps = Some(fps);
    }

    /// The sink opened a backlog episode or dropped its queue to the next IDR.
    pub fn on_backlog(&mut self) {
        self.backlog = true;
    }

    /// The consumer took a unit.
    pub fn on_pull(&mut self) {
        self.meter.pulls = self.meter.pulls.saturating_add(1);
    }

    /// The consumer asked for a unit and found the queue empty.
    pub fn on_starved(&mut self) {
        self.meter.starved = true;
    }

    /// The sink dropped what was queued.
    pub fn on_cleared(&mut self) {
        self.meter.cleared = true;
    }

    /// An accepted presentation, `lag` after its unit was handed out.
    pub fn on_presented(&mut self, now: Instant, lag: Duration) {
        self.lag.record(now, lag);
    }

    /// A new generation or picture size: what the consumer took per unit no
    /// longer applies.
    pub fn forget(&mut self) {
        self.capacity = None;
        self.probe = None;
        self.probe_backoff.reset();
        self.probe_after = None;
        self.meter.reset();
        self.lag.reset();
        self.lag_ticks = 0;
    }

    /// The session moved to another host session, which knows no cap: the
    /// cap in force, a probe under watch taken back, to send it again.
    pub fn resend(&mut self, now: Instant) -> Option<u32> {
        self.freeze(now);
        self.cap
    }

    /// Paused, or the host does not stream: nothing is judged, and the hold
    /// toward a raise starts over afterwards. A probe under watch is taken
    /// back, without a verdict, so the host never stays above what the
    /// consumer was seen to take. What to send then, if anything: that, or a
    /// new display rate, which applies at once.
    pub fn freeze(&mut self, now: Instant) -> Option<u32> {
        self.high_ticks = 0;
        self.lag_ticks = 0;
        self.short_since = None;
        self.backlog = false;
        self.meter.reset();
        if let Some(probe) = self.probe.take() {
            self.cap = Some(probe.from);
            self.last_change = Some(now);
        }
        self.send()
    }

    /// The fps to send the host, when what it was sent last no longer
    /// holds: the cap lowered under backlog to a share of what the consumer
    /// can take, at most halved per change when that is only what it
    /// presented; raised after 3 s without backlog, in steps scaled to the
    /// ceiling up to just below a known capacity and by watched probes above
    /// it; removed at the preset's ceiling, held at a slower display's
    /// rate. A new display rate goes at once.
    pub fn tick(
        &mut self,
        now: Instant,
        observed: Observed,
        direct: bool,
        quality: QualityPreset,
    ) -> Option<u32> {
        self.judge(now, observed, direct, quality);
        self.send()
    }

    /// What removing the backlog cap sends: the display's rate where that is
    /// below the session's maximum and the user chose no frame rate, else
    /// the maximum, which clears the host's cap whatever the preset.
    fn release(&self) -> u32 {
        self.display_fps
            .filter(|display| !self.fps_override && *display < self.max_fps)
            .unwrap_or(self.max_fps)
    }

    /// What the host should be capped at: the backlog cap within the
    /// display's rate.
    fn wire(&self) -> u32 {
        let release = self.release();
        self.cap.map_or(release, |cap| cap.min(release))
    }

    /// The value for the host, unless it was sent last.
    fn send(&mut self) -> Option<u32> {
        let wire = self.wire();
        (std::mem::replace(&mut self.sent, wire) != wire).then_some(wire)
    }

    /// Moves the backlog cap for this tick; `send` says what that changes.
    fn judge(&mut self, now: Instant, observed: Observed, direct: bool, quality: QualityPreset) {
        // The preset's ceiling is where the backlog cap goes; the display's
        // rate, where lower, is where the host's rate stops.
        let preset = if self.fps_override {
            self.max_fps
        } else {
            ceiling_fps(quality).min(self.max_fps)
        };
        let ceiling = preset.min(self.release());
        if self
            .quality
            .replace(quality)
            .is_some_and(|before| before != quality)
        {
            self.forget();
        }
        let backlog = std::mem::take(&mut self.backlog);
        let busy = self.meter.tick(now);
        let current = self.cap.map_or(ceiling, |cap| cap.min(ceiling));
        let late = late(current);
        let lagging = self.lag.excess(now).is_some_and(|excess| excess > late);
        self.high_ticks = if observed.queued > BACKLOG_HIGH {
            self.high_ticks.saturating_add(1)
        } else {
            0
        };
        self.lag_ticks = if lagging {
            self.lag_ticks.saturating_add(1)
        } else {
            0
        };
        if backlog || lagging || observed.queued > BACKLOG_LOW {
            self.short_since = None;
        } else {
            self.short_since.get_or_insert(now);
        }
        let settled = self
            .last_change
            .is_none_or(|at| now.saturating_duration_since(at) >= CAP_CHANGE_MIN);

        // A consumer that turns a unit around in its median time takes at
        // least one per that time: well above the remembered capacity, that
        // is the capacity now, a decoder that got faster or one only its
        // presentations had measured. Raises below it need no probe; the
        // probes above it keep their backoff, which only a probe that held
        // resets.
        if let Some(capacity) = self.capacity
            && let Some(median) = self.lag.median(now)
        {
            let turnaround = 1.0 / median.max(TURNAROUND_MIN).as_secs_f32();
            if turnaround >= capacity * CAPACITY_OUTGROWN {
                self.capacity = Some(turnaround);
            }
        }

        if let Some(probe) = &mut self.probe {
            // A slow IDR decode holds the queue and keeps the consumer busy
            // at any rate: those ticks are no verdict on the probe.
            if !observed.idr_recent {
                probe.busy_ticks = if busy { probe.busy_ticks + 1 } else { 0 };
            }
            let failed = backlog
                || lagging
                || probe.busy_ticks >= PROBE_BUSY_TICKS
                || (!observed.idr_recent
                    && observed.queued >= PROBE_QUEUED
                    && observed.head_wait > late);
            if failed {
                // Back at once, whenever the probe was.
                let from = probe.from;
                self.probe = None;
                self.probe_failed(now);
                if let Some(measured) = self.meter.capacity() {
                    self.capacity = Some(measured);
                }
                self.short_since = None;
                self.cap = Some(from);
                self.last_change = Some(now);
                return;
            }
            if now.saturating_duration_since(probe.at) >= PROBE_WATCH {
                self.probe = None;
                self.probe_backoff.reset();
                self.probe_after = None;
                if self
                    .capacity
                    .is_some_and(|capacity| current as f32 >= capacity * CAPACITY_OUTGROWN)
                {
                    self.capacity = None;
                }
            }
        }

        if backlog || self.high_ticks >= 2 || self.lag_ticks >= 2 {
            let measured = self.meter.capacity();
            let capacity = measured.unwrap_or(observed.presented_fps);
            let factor = if direct { 0.9 } else { 0.8 };
            let mut lowered = ((capacity * factor).floor() as u32).max(CAP_MIN);
            if measured.is_none() {
                // Only what it presented: at most halve at once.
                lowered = lowered.max(current / 2);
            }
            if lowered >= current || !settled {
                return;
            }
            if self.probe.take().is_some() {
                self.probe_failed(now);
            }
            self.capacity = (capacity > 0.0).then_some(capacity);
            self.cap = Some(lowered);
            self.last_change = Some(now);
            return;
        }

        let Some(cap) = self.cap else {
            return;
        };
        // A cap the display already holds the host beneath is raised no
        // further: the consumer keeping up at the display's rate says
        // nothing of a faster one, so it waits, unprobed, for a faster
        // display.
        if self.probe.is_some()
            || (cap >= ceiling && ceiling < preset)
            || !settled
            || self
                .short_since
                .is_none_or(|since| now.saturating_duration_since(since) < CAP_UP_HOLD)
        {
            return;
        }
        let raised = match self.capacity {
            Some(capacity) if cap >= hold(capacity) => {
                if self.probe_after.is_some_and(|after| now < after) {
                    return;
                }
                self.probe = Some(Probe {
                    from: cap,
                    at: now,
                    busy_ticks: 0,
                });
                cap.saturating_add(probe_step(capacity))
            }
            capacity => {
                let raised = cap.saturating_add(raise_step(ceiling, cap));
                capacity.map_or(raised, |capacity| raised.min(hold(capacity)))
            }
        };
        self.last_change = Some(now);
        // At the preset's ceiling the cap goes, which sends `release`;
        // beneath a slower display it stops at the display's rate, and a
        // faster display later raises it from there.
        let raised = raised.min(ceiling);
        self.cap = (raised < preset).then_some(raised);
    }

    fn probe_failed(&mut self, now: Instant) {
        self.probe_after = Some(now + self.probe_backoff.next_delay());
    }
}

/// A queue wait or a turnaround past two frame intervals at `cap`, and past
/// `LATE_MIN`, is late.
fn late(cap: u32) -> Duration {
    (Duration::from_secs(u64::from(LATE_FRAMES)) / cap.max(1)).max(LATE_MIN)
}

/// Raises toward a known `capacity` stop here.
fn hold(capacity: f32) -> u32 {
    (capacity * CAPACITY_HOLD).floor() as u32
}

/// A raise far from any known capacity: `CAP_STEP` at a 30 fps ceiling, in
/// proportion above it, and at least a quarter of the cap.
fn raise_step(ceiling: u32, cap: u32) -> u32 {
    let scaled = CAP_STEP * ((ceiling + STEP_CEILING / 2) / STEP_CEILING).max(1);
    scaled.max(cap.div_ceil(STEP_DIVISOR))
}

/// A probe above a known `capacity`.
fn probe_step(capacity: f32) -> u32 {
    ((capacity * PROBE_SHARE).ceil() as u32).max(1)
}

#[cfg(test)]
mod tests;
