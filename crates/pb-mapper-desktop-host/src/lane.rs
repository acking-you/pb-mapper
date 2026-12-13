//! The ordered input lane from B-recv to thread C. B-recv pushes and
//! never waits; C drains the whole lane ahead of and after every backend
//! capture call.
use crate::{InputEvent, modes::ModeCommand, protocol::UnlockSecret, scheduler::Wake};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

pub(crate) use crate::protocol::LANE_CAPACITY;

pub(crate) enum LaneCommand {
    Control {
        enabled: bool,
    },
    Release,
    Input(InputEvent),
    /// The host ends control itself (viewer pause).
    EndControl,
    /// Change or restore the display's mode, in order with input.
    DisplayMode(ModeCommand),
    /// Share another of the host's displays, by its id, in order with input.
    SelectDisplay(u32),
    /// Wake a locked host display and enter its login password.
    Unlock(UnlockSecret),
}

pub(crate) struct InputLane {
    /// Each command with the time B-recv received it (`input_wait`).
    q: parking_lot::Mutex<VecDeque<(LaneCommand, Instant, u64)>>,
    overflow: AtomicBool,
    wake: Wake,
}
impl InputLane {
    pub fn new(wake: Wake) -> Self {
        Self {
            q: parking_lot::Mutex::new(VecDeque::new()),
            overflow: AtomicBool::new(false),
            wake,
        }
    }

    /// Queue `command` and wake C. A full lane drops it and flags the overflow,
    /// which ends control: no input is silently delayed past the lane.
    pub fn push(&self, command: LaneCommand, revision: u64) -> bool {
        let queued = {
            let mut q = self.q.lock();
            if q.len() < LANE_CAPACITY {
                q.push_back((command, Instant::now(), revision));
                true
            } else {
                false
            }
        };
        if !queued {
            self.overflow.store(true, Ordering::Release);
        }
        self.wake.notify();
        queued
    }

    /// Replace `out`'s contents with every queued command, and give the lane
    /// `out`'s emptied allocation: two buffers trade places, so neither side
    /// allocates again for a lane no fuller than before.
    pub fn drain_into(&self, out: &mut VecDeque<(LaneCommand, Instant, u64)>) {
        self.drain_through(out, u64::MAX);
    }

    /// A new human event can arrive between the turn check and either
    /// drain in a capture iteration. Leave it in the bounded queue until
    /// the previous writer has finished cleanup.
    pub fn drain_through(&self, out: &mut VecDeque<(LaneCommand, Instant, u64)>, revision: u64) {
        out.clear();
        let mut queue = self.q.lock();
        if queue.back().is_none_or(|(_, _, r)| *r <= revision) {
            std::mem::swap(&mut *queue, out);
        }
    }

    pub fn pending(&self) -> bool {
        !self.q.lock().is_empty()
    }

    pub fn take_overflow(&self) -> bool {
        self.overflow.swap(false, Ordering::AcqRel)
    }
}
