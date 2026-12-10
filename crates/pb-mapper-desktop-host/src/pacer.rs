//! Capture pacing for thread C, its only owner. Ticks follow the QoS pace,
//! and a tick is consumed whether it fires or is skipped, so a stall never
//! ends in a catch-up burst.
//!
//! A submit whose picture says when the display presented it anchors the
//! next tick on that present, as airhand's pacer does: the next picture may
//! be taken up to a quarter period early, and the timeline moves at most
//! 1/64 period earlier per picture, so a display presenting at the pace, or
//! a little faster, is taken as each present lands instead of waiting for a
//! grid tick, which a faster display's presents drift ahead of until one is
//! dropped. Only a picture of a single present moves it earlier: one
//! covering several presents that waited, from a display faster than the
//! pace, keeps the tick a period after the last, so a display at least
//! twice as fast is taken at the pace itself. A skip, a repeat or an undated
//! picture keeps the even grid.
use std::time::{Duration, Instant};

pub(crate) struct Pacer {
    next: Instant,
    period: Duration,
    last: Option<Instant>,
    /// The last tick took a dated picture: the next may come early.
    anchored: bool,
}
impl Pacer {
    /// The first tick is due at once.
    pub fn new(fps: u32, now: Instant) -> Self {
        Self {
            next: now,
            period: period(fps),
            last: None,
            anchored: false,
        }
    }

    /// A faster pace may bring the next tick forward; a slower one never
    /// delays a tick already scheduled.
    pub fn set_pace(&mut self, fps: u32, now: Instant) {
        self.period = period(fps);
        self.next = self.next.min(self.last.unwrap_or(now) + self.period);
    }

    pub fn due(&self, now: Instant) -> bool {
        now >= self.earliest()
    }

    /// The earliest the next tick may be taken, which bounds thread C's
    /// waits and encoder polls: the tick itself on the grid; after a dated
    /// picture a quarter period before it, but never sooner than three
    /// quarters of a period after the last tick.
    pub fn earliest(&self) -> Instant {
        if !self.anchored {
            return self.next;
        }
        let early = self.next.checked_sub(self.period / 4).unwrap_or(self.next);
        self.last
            .map_or(early, |last| early.max(last + self.period * 3 / 4))
    }

    /// The tick taken at `now` fired or was skipped. `presented` is when the
    /// display presented the picture it submitted, and how many presents
    /// that picture covers (1 when none was skipped): `None` for a skip, a
    /// repeat or an undated picture. A present later than `now` counts as
    /// `now`, and one older than a period as `None`.
    ///
    /// Undated, the grid keeps its long-run rate (a 120 fps pace on a 165 Hz
    /// display is not rounded down to 82.5), and after a stall two ticks are
    /// never closer than three quarters of a period. Dated, the next tick is
    /// a period after the present, but at most 1/64 period earlier than a
    /// period after this one: a present of its own that had to wait for the
    /// early window moves the timeline that much earlier, until the presents
    /// land in it (within 48 pictures), so the long-run rate is at most
    /// 64/63 of the pace. A picture covering several presents that waited
    /// keeps the next tick a period after this one: a display at least twice
    /// as fast as the pace has several waiting at every tick, and is taken at
    /// the pace rather than 1/63 above it. The three-quarter floor still
    /// holds.
    pub fn consume(&mut self, now: Instant, presented: Option<(Instant, u32)>) {
        let presented = presented
            .map(|(at, presents)| (at.min(now), presents))
            .filter(|(at, _)| now.saturating_duration_since(*at) <= self.period);
        match presented {
            Some((at, presents)) => {
                let early = self.next.checked_sub(self.period / 4).unwrap_or(self.next);
                let base = if at >= early || presents <= 1 {
                    let creep = self.next.checked_sub(self.period / 64).unwrap_or(self.next);
                    at.max(creep)
                } else {
                    self.next
                };
                self.next = base + self.period;
                self.anchored = true;
            }
            None => {
                self.next = (self.next + self.period).max(now + self.period * 3 / 4);
                self.anchored = false;
            }
        }
        self.last = Some(now);
    }

    /// The period of the current pace.
    pub fn period(&self) -> Duration {
        self.period
    }
}

fn period(fps: u32) -> Duration {
    Duration::from_secs(1) / fps.max(1)
}
