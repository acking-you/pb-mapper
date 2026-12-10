//! The host's only input authorisation ledger. Input is admitted only for
//! a frame the viewer presented, validated by its `VideoSink` and then here.
//! Transport receipts never reach this type, admitting input never renews it,
//! and cursor observation renews nothing.
use std::{collections::VecDeque, time::Instant};

pub(crate) use crate::protocol::{PRESENTED_FRESH, RECENT_FRAMES};

pub(crate) struct AuthLedger {
    /// Mirrors the engine's generation; C writes it on invalidate.
    generation: u64,
    /// `(frame_id, produced)`, newest last; C writes on every produced frame.
    recent: VecDeque<(u64, Instant)>,
    /// `(generation, frame_id)`, set only by a validated `Presented`.
    acked: Option<(u64, u64)>,
    stale_presentation: bool,
    lease_due: bool,
}
impl AuthLedger {
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            recent: VecDeque::with_capacity(RECENT_FRAMES),
            acked: None,
            stale_presentation: false,
            lease_due: false,
        }
    }

    pub fn on_produced(&mut self, frame_id: u64, at: Instant) {
        if self.recent.len() == RECENT_FRAMES {
            self.recent.pop_front();
        }
        self.recent.push_back((frame_id, at));
    }

    /// A new generation: nothing produced or presented before it admits input.
    pub fn on_invalidate(&mut self, generation: u64) {
        self.generation = generation;
        self.recent.clear();
        self.acked = None;
        self.lease_due = false;
    }

    /// B-recv. Accepts a presentation of the current generation whose frame was
    /// produced less than `PRESENTED_FRESH` ago and that advances `acked`.
    /// Anything else marks the presentation stale, so C releases held input.
    pub fn on_presented(&mut self, generation: u64, frame_id: u64, now: Instant) -> bool {
        let advances = self.acked.is_none_or(|(acked_generation, acked)| {
            acked_generation == generation && frame_id > acked
        });
        if generation != self.generation || !advances || !self.produced_fresh(frame_id, now) {
            self.stale_presentation = true;
            return false;
        }
        self.acked = Some((generation, frame_id));
        self.lease_due = true;
        true
    }

    /// C (`Engine::input`). Admits input that references a frame no newer than
    /// the presented one, of the current generation, produced less than
    /// `PRESENTED_FRESH` ago. Never mutates.
    pub fn admits(&self, generation: u64, frame_id: u64, now: Instant) -> bool {
        generation == self.generation
            && self.acked.is_some_and(|(acked_generation, acked)| {
                acked_generation == generation && frame_id <= acked
            })
            && self.produced_fresh(frame_id, now)
    }

    /// The presented frame of the current generation is still fresh.
    pub fn fresh(&self, now: Instant) -> bool {
        self.acked.is_some_and(|(generation, acked)| {
            generation == self.generation && self.produced_fresh(acked, now)
        })
    }

    pub fn take_stale(&mut self) -> bool {
        std::mem::take(&mut self.stale_presentation)
    }

    pub fn take_lease_due(&mut self) -> bool {
        std::mem::take(&mut self.lease_due)
    }

    fn produced_fresh(&self, frame_id: u64, now: Instant) -> bool {
        self.recent.iter().rev().any(|(id, produced)| {
            *id == frame_id && now.saturating_duration_since(*produced) < PRESENTED_FRESH
        })
    }
}
