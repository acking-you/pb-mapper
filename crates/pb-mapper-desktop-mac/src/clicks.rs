//! Click counts. macOS reads a double click from the click state an event
//! carries, which it never works out for posted events: the injector counts
//! presses of one button, close in time and place, as the system does for
//! a mouse.

use pb_mapper_desktop_proto::Button;
use std::time::{Duration, Instant};

/// How far, in points, the pointer may move between the clicks of one
/// double click.
pub(crate) const SLOP: f64 = 4.0;

/// The last press, and how many clicks it made.
#[derive(Default)]
pub(crate) struct Clicks {
    last: Option<(Button, Instant, (f64, f64), i64)>,
}

impl Clicks {
    /// The click state of a press of `button` at `point` (global points),
    /// `at`, when the owner's double-click interval is `interval`: one more
    /// than the press before it when that was the same button, within the
    /// interval and the slop; else 1.
    pub(crate) fn press(
        &mut self,
        button: Button,
        at: Instant,
        point: (f64, f64),
        interval: Duration,
    ) -> i64 {
        let count = match self.last {
            Some((previous, when, (x, y), count))
                if previous == button
                    && at.saturating_duration_since(when) <= interval
                    && (point.0 - x).abs() <= SLOP
                    && (point.1 - y).abs() <= SLOP =>
            {
                count + 1
            }
            _ => 1,
        };
        self.last = Some((button, at, point, count));
        count
    }

    /// The click state of the release of `button`: its press's.
    pub(crate) fn release(&self, button: Button) -> i64 {
        match self.last {
            Some((pressed, _, _, count)) if pressed == button => count,
            _ => 1,
        }
    }
}
