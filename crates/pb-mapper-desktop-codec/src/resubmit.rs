//! Sending a dropped picture again. A rate control may drop a picture it
//! cannot fit, as VideoToolbox's low-latency one does to about every other
//! picture while it pays an IDR back on a slow link. A later picture
//! replaces a dropped one, but when the dropped one was the last change (a
//! typed character, the end of a scroll) nothing replaces it, and the viewer
//! would keep the picture before until the liveness repeat. So the last
//! picture is submitted again at the next tick, as a new picture, when the
//! newest unit handed over was dropped and carried a picture the encoder
//! never kept: at most `MAX_RESUBMITS` times a picture, until the encoder
//! keeps one or a new picture comes.
//!
//! Which unit is a duplicate is decided as the encoder keeps it, by whether
//! a unit before it already carried its picture out: a liveness or keyframe
//! repeat of a picture the encoder dropped each time is the viewer's first
//! sight of it, and is counted as new.

/// What a unit handed to the encoder carries, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// A new picture.
    Fresh,
    /// The last picture again, for a keyframe or the liveness repeat.
    Repeat,
    /// The last picture again because the encoder dropped the newest unit,
    /// which carried a picture it never kept.
    Resubmit,
}

impl Unit {
    /// What a submit hands over: a new picture when the capture gave one,
    /// else the last again, as a resubmit when one is due.
    pub fn of(fresh: bool, resubmit: bool) -> Self {
        match (fresh, resubmit) {
            (true, _) => Self::Fresh,
            (false, true) => Self::Resubmit,
            (false, false) => Self::Repeat,
        }
    }
}

/// Resubmits of one picture at most.
pub const MAX_RESUBMITS: u8 = 2;

/// Which picture each unit carries, which of them the encoder kept, and
/// whether the last picture is due again. The encoder's output callback and
/// thread C share it under the encoder's lock.
#[derive(Debug, Default)]
pub struct Resubmit {
    due: bool,
    /// Resubmits of the newest picture made.
    made: u8,
    /// New pictures handed over: the newest's number, which every unit
    /// handed over since carries. 0 before the first.
    newest: u64,
    /// The newest picture a kept unit carried; 0 for none.
    kept: u64,
}

impl Resubmit {
    /// A unit of `unit` is handed over: the number of the picture it
    /// carries, which its output reports back. It carries the newest
    /// picture, so it replaces any unit dropped before it: a resubmit due
    /// is due no longer.
    pub fn submitted(&mut self, unit: Unit) -> u64 {
        self.due = false;
        match unit {
            Unit::Fresh => {
                self.newest += 1;
                self.made = 0;
            }
            Unit::Resubmit => self.made = self.made.saturating_add(1),
            Unit::Repeat => {}
        }
        self.newest
    }

    /// The encoder dropped a unit carrying `picture`; `last` when no unit
    /// handed over after it is in flight to replace it. Whether a resubmit
    /// became due, which thread C is woken for: none for a picture the
    /// encoder kept before, the viewer's already.
    pub fn dropped(&mut self, picture: u64, last: bool) -> bool {
        if picture <= self.kept || !last || self.made >= MAX_RESUBMITS {
            return false;
        }
        !std::mem::replace(&mut self.due, true)
    }

    /// The encoder kept a unit carrying `picture`. Whether it is a duplicate
    /// (`VideoFormat::duplicate`): a unit before it carried that picture out.
    pub fn kept(&mut self, picture: u64) -> bool {
        let duplicate = picture <= self.kept;
        self.kept = self.kept.max(picture);
        duplicate
    }

    /// Whether a resubmit is due, which the next submit takes.
    pub fn take(&mut self) -> bool {
        std::mem::take(&mut self.due)
    }

    pub fn due(&self) -> bool {
        self.due
    }
}
