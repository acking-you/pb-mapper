//! What every fused capture-and-encode pipeline shares: when its output is
//! late or stalled, how often a static desktop is sent again, and which
//! failures are the codec's own. Neutral: Windows' Media Foundation encoder
//! and macOS' VideoToolbox session follow the same rules.

use std::time::{Duration, Instant};

/// Units in the encoder, or in the helper, at which a tick is skipped. A unit
/// stays there for the encoder's latency, so this many cover a latency of
/// nearly four periods without lowering the rate; a fast encoder never holds
/// more than one, so it adds no latency. Fixed rather than derived from the
/// measured dwell: a queueing encoder's dwell grows with its depth, and a
/// bound that followed it would deepen its own queue. An encoder too slow
/// for the pace that fills to it caps the pace at its throughput instead
/// (`throughput`), out of the ticks it skips here.
pub const ENCODER_DEPTH: usize = 4;

/// An output that took longer than this is discarded, and output resumes at
/// the next IDR. A unit's time counts from when the encoder could start it:
/// see [`late`].
pub const LATE_OUTPUT: Duration = Duration::from_millis(250);
/// A pipeline that has submitted nothing this long after it was built is
/// stuck.
pub const FIRST_SUBMIT_WAIT: Duration = Duration::from_secs(3);
/// An encoder that has held a unit this long is stuck.
pub const OUTPUT_WAIT: Duration = Duration::from_secs(2);
const _: () = assert!(
    LATE_OUTPUT.as_millis() < OUTPUT_WAIT.as_millis(),
    "a late unit is discarded before the encoder counts as stalled"
);
/// A static desktop still submits a verified repeat this often, which keeps a
/// presented frame fresh enough to authorise input; an encoder that refines
/// a picture that just stopped changing (`refine.rs`) repeats it sooner
/// first. A last picture the encoder dropped is not left to it: where an
/// encoder says it dropped one, it is submitted again at the next tick
/// (`resubmit`).
pub const LIVENESS_INTERVAL: Duration = Duration::from_millis(250);

/// Whether an output collected at `now`, of a unit submitted at `submitted`,
/// is later than `LATE_OUTPUT`. The encoder serves units in order, so one
/// queued behind others starts no earlier than the output before it, at
/// `previous`. The wait behind them, which thread C's `ENCODER_DEPTH` sets, is
/// not lateness: measured from the submit, a throughput-limited encoder at
/// that depth would be late on every unit, its IDRs included, and its picture
/// would freeze.
pub fn late(submitted: Instant, previous: Option<Instant>, now: Instant) -> bool {
    let started = previous.map_or(submitted, |previous| previous.max(submitted));
    now.saturating_duration_since(started) > LATE_OUTPUT
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn a_unit_queued_behind_a_slow_encoder_is_not_late() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        // A serial encoder takes 70 ms a unit. Thread C fills it at 60 fps,
        // then submits one as each comes out: from its submit, every unit
        // after the first four takes 280 ms.
        let mut queued: VecDeque<u64> = [0, 17, 33, 50].into();
        assert_eq!(queued.len(), ENCODER_DEPTH);
        let mut previous = None;
        for unit in 1..=20 {
            let out = 70 * unit;
            let submitted = queued.pop_front().unwrap();
            assert!(!late(at(submitted), previous, at(out)), "unit {unit}");
            previous = Some(at(out));
            queued.push_back(out);
        }
        // A stuck encoder is still late, behind another unit or not.
        let submitted = queued.pop_front().unwrap();
        assert!(late(at(submitted), previous, at(70 * 20 + 251)));
        assert!(late(at(5_000), previous, at(5_251)));
    }
}
