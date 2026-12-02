//! What the QoS controller reads of the hand-off from thread C to B-send:
//! what thread C produced, and how old the hand-off's head may grow.

use std::time::Duration;

/// A head older than this is cleared and replaced by a requested IDR. Time it
/// waits behind an IDR in flight does not count (`CreditLedger::aging_since`).
pub const OUTGOING_MAX_AGE: Duration = Duration::from_secs(1);

/// Cumulative production, diffed by the QoS controller per window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProducedSnapshot {
    pub frames: u64,
    pub unique: u64,
    pub keyframes: u64,
    pub non_idr_frames: u64,
    pub non_idr_bytes: u64,
}
