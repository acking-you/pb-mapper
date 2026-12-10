use std::time::Duration;

/// A retry ladder: a delay that doubles from a minimum up to a maximum with
/// each failure, until [`Self::reset`].
///
/// Plain, it waits exactly that delay, for ladders whose sequence is a
/// contract. [`Self::with_jitter`] spreads it, for retries against a shared
/// server.
#[derive(Debug, Clone, Copy)]
pub struct RetryBackoff {
    failures: u32,
    min_delay: Duration,
    max_delay: Duration,
    jitter: bool,
}

const _: () = assert!(
    RetryBackoff::MAX_DOUBLINGS < u32::BITS,
    "the multiplier is a u32 shifted left by at most MAX_DOUBLINGS"
);

impl Default for RetryBackoff {
    fn default() -> Self {
        Self::new(Duration::from_millis(100), Duration::from_secs(1))
    }
}

impl RetryBackoff {
    /// How many times the delay doubles before it stops growing: past that it
    /// stays at the minimum times `2^MAX_DOUBLINGS` (1024), or the maximum if
    /// that is lower.
    pub const MAX_DOUBLINGS: u32 = 10;

    pub fn new(min_delay: Duration, max_delay: Duration) -> Self {
        assert!(
            !min_delay.is_zero(),
            "RetryBackoff needs a positive minimum delay"
        );
        assert!(
            max_delay >= min_delay,
            "RetryBackoff's maximum delay must not be below its minimum"
        );
        Self {
            failures: 0,
            min_delay,
            max_delay,
            jitter: false,
        }
    }

    /// This ladder, each delay drawn at random from its last quarter: from
    /// three quarters of the plain delay up to the plain delay itself.
    ///
    /// For retries that many processes make against one server, such as
    /// clients of a relay that restarted: they failed together and would
    /// otherwise come back together, at every step. A delay is never longer
    /// than the plain one, so the cap holds and no retry comes later.
    pub fn with_jitter(self) -> Self {
        Self {
            jitter: true,
            ..self
        }
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }

    pub fn reset(&mut self) {
        self.failures = 0;
    }

    pub fn next_delay(&mut self) -> Duration {
        let multiplier = 1_u32 << self.failures.min(Self::MAX_DOUBLINGS);
        self.failures = self.failures.saturating_add(1);
        let delay = self
            .min_delay
            .saturating_mul(multiplier)
            .min(self.max_delay);
        if !self.jitter {
            return delay;
        }
        // In whole nanoseconds, so the draw stays within the quarter exactly.
        let quarter = u64::try_from((delay / 4).as_nanos()).unwrap_or(u64::MAX);
        delay.saturating_sub(Duration::from_nanos(rand::random_range(0..=quarter)))
    }
}
