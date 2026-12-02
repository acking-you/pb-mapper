//! Raises on the QoS tick while the receipts show no queue, and the recovery
//! that climbs back toward where congestion began.
use super::*;

/// A raise the QoS tick applies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lift {
    /// The expected rate to raise to, in bit/s.
    pub to: f64,
    /// A light picture: only the pace cap may rise, never bits per frame.
    pub pace_only: bool,
}

/// Where a recovery stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Climb {
    #[default]
    Idle,
    /// Due once the queue has been clear for `RECOVER_QUIET`.
    Armed,
    Climbing,
}

/// The climb back after congestion.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Recovery {
    /// `RECOVER_SHARE` × the expected rate before the congestion began,
    /// until a raise reaches it.
    pub(super) to: Option<f64>,
    pub(super) climb: Climb,
    /// A climb was cut short below `to`: none again until a raise passes
    /// `CAPACITY_CLEAR` × the capacity, which shows the link carries more.
    pub(super) cut_short: bool,
}

/// What the raises have built up since they last applied one.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Raise {
    pub(super) since: Option<Instant>,
    pub(super) share: f64,
    pub(super) added: f64,
}

impl ReceiptRate {
    /// An episode ended: climb back, unless the last climb was cut short.
    pub(super) fn arm_recovery(&mut self) {
        let recovery = &mut self.recovery;
        if recovery.to.is_some() && !recovery.cut_short {
            recovery.climb = Climb::Armed;
        }
    }

    /// The QoS tick: the expected rate to raise to, if a raise is due. Raises
    /// need fresh receipts, no hold, episode or recurring stalls, a standing
    /// queue under `QUEUE_LOW`, and a baseline that has not just risen. A
    /// light picture, which uses less than `RAISE_USED_MIN` of the expected
    /// rate, raises only the pace cap, while one is set: it costs little at
    /// the full pace, and a queue it builds is cut within a round trip. One
    /// that spends more than expected is raised as any other, and what it
    /// sends may clear the capacity. Below `restore_bps`, once the queue has
    /// been quiet for `RECOVER_QUIET`, raises climb at `RECOVER_PER_S` up to
    /// it, a light picture's bits per frame too: where the session would
    /// have started but for the closed session's rate.
    pub fn raise(&mut self, now: Instant, inputs: Inputs) -> Option<Lift> {
        let expected = inputs.expected_bps;
        let used = self.used_bps().map(|used| used as f64);
        let light = used.is_some_and(|used| used < RAISE_USED_MIN * expected);
        let quiet = self
            .quiet_since
            .is_some_and(|quiet| now.saturating_duration_since(quiet) >= RECOVER_QUIET);
        let restoring = inputs.restore_bps.filter(|to| quiet && expected < *to);
        let clear = self.fresh(now)
            && self
                .base(inputs.base)
                .and_then(|base| self.measure(base, frame_interval(inputs.pace)))
                .is_some_and(|measure| measure.standing < QUEUE_LOW)
            && self.episode.is_none()
            && !self.held(now, used)
            && self
                .last
                .is_none_or(|(at, _)| !self.stalled(at).0 || self.stall_cuts.excused)
            && self
                .rebased_at
                .is_none_or(|at| now.saturating_duration_since(at) >= RAISE_AFTER_REBASE)
            && expected > 0.0
            && used.is_some()
            && (!light || inputs.capped || restoring.is_some());
        if !clear {
            self.raise = Raise::default();
            return None;
        }
        let recovery = &mut self.recovery;
        if recovery.to.is_some_and(|to| expected >= to) {
            *recovery = Recovery::default();
        } else if recovery.climb == Climb::Armed && quiet {
            recovery.climb = Climb::Climbing;
        }
        let climbing = recovery.to.filter(|_| recovery.climb == Climb::Climbing);
        let per_s = if climbing.is_some() || restoring.is_some() {
            RECOVER_PER_S
        } else if self
            .capacity
            .is_some_and(|capacity| expected >= NEAR_CAPACITY * capacity)
        {
            RAISE_NEAR_PER_S
        } else {
            RAISE_PER_S
        };
        let since = self.raise.since.replace(now)?;
        let dt = now
            .saturating_duration_since(since)
            .min(RAISE_DT_MAX)
            .as_secs_f64();
        self.raise.share += per_s * dt;
        self.raise.added += RAISE_ADD_BPS * dt;
        if self.raise.share * expected + self.raise.added < RAISE_APPLY * expected {
            return None;
        }
        let mut next = expected * (1.0 + self.raise.share) + self.raise.added;
        self.raise.share = 0.0;
        self.raise.added = 0.0;
        if let Some(to) = climbing
            && next >= to
        {
            next = to.max(expected);
            self.recovery = Recovery::default();
        }
        if let Some(to) = restoring {
            next = next.min(to);
        }
        // Well past the last capacity with no queue: the link carries more
        // now, as when a limit lifts, and a climb cut short may climb again.
        // What it carries is the used rate when that is higher, as for an
        // encoder that spends more than it is asked for.
        let carried = next * used.map_or(1.0, |used| (used / expected).max(1.0));
        if self
            .capacity
            .is_some_and(|capacity| carried > CAPACITY_CLEAR * capacity)
        {
            self.capacity = None;
            self.recovery.cut_short = false;
            self.arm_recovery();
        }
        Some(Lift {
            to: next,
            pace_only: light && restoring.is_none(),
        })
    }
}
