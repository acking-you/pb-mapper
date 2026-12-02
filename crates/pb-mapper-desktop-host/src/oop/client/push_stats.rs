//! The `desktop_helper_push` debug event: what the I/O thread counts of the
//! worker's records, once a second, without allocating.
use super::*;

/// Where `desktop_helper_push` goes: with the feedback interval.
pub(super) const PUSH_TARGET: &str = "pb_mapper_desktop::feedback";

/// The samples of each kind `desktop_helper_push` keeps a second: more than a
/// second of units at the highest pace.
pub(super) const PUSH_SAMPLES: usize = 256;

/// What the I/O thread counts for `desktop_helper_push`, a debug event once
/// a second while records come: never published, and nothing allocated.
pub(super) struct PushStats {
    pub(super) started: Instant,
    pub(super) replies: u32,
    pub(super) units: u32,
    pub(super) fresh: u32,
    pub(super) pointers: u32,
    /// Pointers outside the display the worker reported.
    pub(super) refused: u32,
    /// From each pushed unit's collection in the worker to its receipt here,
    /// in microseconds, on the system clock both read.
    pub(super) receipts: [u32; PUSH_SAMPLES],
    pub(super) receipts_len: usize,
    /// Each fresh picture's age as the worker wrote its notice, in
    /// microseconds.
    pub(super) ages: [u32; PUSH_SAMPLES],
    pub(super) ages_len: usize,
}

impl PushStats {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            started: now,
            replies: 0,
            units: 0,
            fresh: 0,
            pointers: 0,
            refused: 0,
            receipts: [0; PUSH_SAMPLES],
            receipts_len: 0,
            ages: [0; PUSH_SAMPLES],
            ages_len: 0,
        }
    }

    /// A unit the worker collected at `collected_unix_us` arrived now.
    pub(super) fn unit(&mut self, collected_unix_us: Option<u64>) {
        self.units += 1;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_micros()).ok());
        // A clock stepped back, or one over a second: no sample.
        let receipt = now
            .zip(collected_unix_us)
            .and_then(|(now, collected)| now.checked_sub(collected))
            .filter(|us| *us <= 1_000_000)
            .and_then(|us| u32::try_from(us).ok());
        if let (Some(us), Some(slot)) = (receipt, self.receipts.get_mut(self.receipts_len)) {
            *slot = us;
            self.receipts_len += 1;
        }
    }

    /// A fresh picture's notice arrived, dating it `ago_us` old as the
    /// worker wrote it, within `PRESENT_AGE_MAX`.
    pub(super) fn fresh(&mut self, ago_us: Option<u32>) {
        self.fresh += 1;
        let age = ago_us.filter(|us| Duration::from_micros((*us).into()) <= PRESENT_AGE_MAX);
        if let (Some(us), Some(slot)) = (age, self.ages.get_mut(self.ages_len)) {
            *slot = us;
            self.ages_len += 1;
        }
    }

    /// `desktop_helper_push` once a second has passed at `now`, then a new
    /// window: per second the answers (the pipe's round trips), units, fresh
    /// pictures and pointers received and the pointers refused, and the
    /// p50, p95 and maximum of each unit's delay from the worker's
    /// collection to its receipt here and of each fresh picture's age.
    pub(super) fn roll(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed < Duration::from_secs(1) {
            return;
        }
        if tracing::enabled!(target: PUSH_TARGET, tracing::Level::DEBUG) {
            let receipts = quantiles(self.receipts.get_mut(..self.receipts_len));
            let ages = quantiles(self.ages.get_mut(..self.ages_len));
            let seconds = elapsed.as_secs_f64();
            let per_second = |count: u32| f64::from(count) / seconds;
            tracing::debug!(
                target: PUSH_TARGET,
                event = "desktop_helper_push",
                replies_per_s = per_second(self.replies),
                units_per_s = per_second(self.units),
                fresh_per_s = per_second(self.fresh),
                pointers_per_s = per_second(self.pointers),
                refused = self.refused,
                receipt_p50_us = receipts.0,
                receipt_p95_us = receipts.1,
                receipt_max_us = receipts.2,
                fresh_age_p50_us = ages.0,
                fresh_age_p95_us = ages.1,
            );
        }
        *self = Self::new(now);
    }
}

/// The p50, p95 and maximum of `samples`, which this sorts.
pub(super) fn quantiles(samples: Option<&mut [u32]>) -> (Option<u32>, Option<u32>, Option<u32>) {
    let samples = samples.unwrap_or_default();
    samples.sort_unstable();
    let at = |quantile: usize| {
        samples
            .get((samples.len() * quantile / 100).min(samples.len().saturating_sub(1)))
            .copied()
    };
    (at(50), at(95), samples.last().copied())
}
