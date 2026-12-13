//! A single control pool per serving device, shared by both GUI lanes.
//! A role reservation is separate from its connections and from the
//! short lease covering a drag, key chord or native input batch.
use parking_lot::Mutex;
use pb_mapper_desktop_proto::{
    access::{ControlLimits, Operator, OperatorKind, Roster},
    activity::{Activity, Kind, Position, Sample, Source},
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use tokio::sync::watch;

struct Entry {
    member: Operator,
    last: Option<Sample>,
    source: Option<Source>,
}

#[derive(Default)]
struct Book {
    seq: u64,
    next: u32,
    last_pointer: Option<u32>,
    limits: ControlLimits,
    entries: Vec<Entry>,
}

impl Book {
    fn fits(&self, limits: ControlLimits, add: Option<OperatorKind>) -> bool {
        let agents = self
            .entries
            .iter()
            .filter(|m| m.member.kind == OperatorKind::Agent)
            .count();
        limits.fits(
            self.entries.len() - agents + usize::from(add == Some(OperatorKind::Human)),
            agents + usize::from(add == Some(OperatorKind::Agent)),
        )
    }
}

#[derive(Default)]
struct Inner {
    book: Mutex<Book>,
    input: AtomicBool,
    native_moved: AtomicBool,
    changes: watch::Sender<u64>,
}

/// One of these is created when sharing starts. Neither a video seat
/// nor a path standby creates a second registration for the same agent.
#[derive(Default, Clone)]
pub struct Operators(Arc<Inner>);

impl Operators {
    /// True when both handles count operators in the same live room.
    pub fn same_room(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    fn changed(&self, book: &mut Book) {
        book.seq = book.seq.wrapping_add(1).max(1);
        self.0.changes.send_replace(book.seq);
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.changes.subscribe()
    }

    pub fn limits(&self) -> ControlLimits {
        self.0.book.lock().limits
    }

    /// Refuse a reduction below current reservations. The operator
    /// can release specific grants first. Nobody is evicted implicitly.
    pub fn set_limits(&self, limits: ControlLimits) -> io::Result<()> {
        self.set_limits_with(limits, || Ok(()))
    }

    /// Commit the local preference while admission is frozen. The callback
    /// must not call back into the room. Errors leave the live limits intact.
    pub fn set_limits_with(
        &self,
        limits: ControlLimits,
        save: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if !limits.valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid control limits",
            ));
        }
        let mut book = self.0.book.lock();
        if !book.fits(limits, None) {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "release existing controllers before reducing the limit",
            ));
        }
        save()?;
        if book.limits != limits {
            book.limits = limits;
            self.changed(&mut book);
        }
        Ok(())
    }

    pub fn roster(&self) -> Roster {
        let book = self.0.book.lock();
        let now = Instant::now();
        Roster {
            seq: book.seq,
            limits: book.limits,
            operators: book
                .entries
                .iter()
                .map(|e| Operator {
                    activity: e.last.and_then(|sample| sample.current(now)),
                    ..e.member
                })
                .collect(),
        }
    }

    /// A legacy session is identified by its serving-side registration.
    /// A paired session always uses the number of its host-issued grant.
    pub fn reserve(&self, kind: OperatorKind, identity: Option<u32>) -> io::Result<Seat> {
        let mut book = self.0.book.lock();
        if !book.fits(book.limits, Some(kind)) {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "device control limit reached",
            ));
        }
        let participant = match identity {
            Some(id) => id,
            None => book
                .next
                .checked_add(1)
                .ok_or_else(|| io::Error::other("participant limit reached"))?,
        };
        if participant == 0
            || book
                .entries
                .iter()
                .any(|e| e.member.participant == participant)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid participant",
            ));
        }
        book.next = book.next.max(participant);
        book.entries.push(Entry {
            member: Operator {
                participant,
                kind,
                owner: identity.is_some() && kind == OperatorKind::Human,
                connected: identity.is_none(),
                position: None,
                activity: None,
            },
            last: None,
            source: None,
        });
        self.changed(&mut book);
        Ok(Seat {
            operators: self.clone(),
            participant,
        })
    }

    pub fn connected(&self, participant: u32, active: bool) {
        let mut book = self.0.book.lock();
        if let Some(e) = book
            .entries
            .iter_mut()
            .find(|e| e.member.participant == participant)
            && e.member.connected != active
        {
            e.member.connected = active;
            e.member.position = None;
            e.last = None;
            e.source = None;
            self.changed(&mut book);
        }
    }

    /// An implicit click may use this operator's own position. Without
    /// one, only an unclaimed physical pointer is safe.
    pub fn pointer(&self, participant: u32) -> (Option<Position>, bool) {
        let book = self.0.book.lock();
        let own = book
            .entries
            .iter()
            .find(|e| e.member.participant == participant)
            .and_then(|e| e.member.position);
        (own, book.last_pointer.is_some_and(|id| id != participant))
    }

    /// Record the system position of one accepted input. Coordinates
    /// belong to this participant, even when another one moves next.
    pub fn observe(&self, participant: u32, source: Source, kind: Kind, point: Option<Position>) {
        let mut book = self.0.book.lock();
        let seq = book.seq.wrapping_add(1).max(1);
        if let Some(e) = book
            .entries
            .iter_mut()
            .find(|e| e.member.participant == participant && e.member.connected)
        {
            if point.is_some() {
                e.member.position = point;
            }
            e.source = Some(source);
            e.last = Some(Sample::received(
                Activity {
                    seq,
                    source,
                    kind,
                    position: e.member.position,
                    participant: Some(participant),
                    access_revision: None,
                    age_ms: 0,
                },
                Instant::now(),
            ));
            if point.is_some()
                && matches!(kind, Kind::Click | Kind::Drag | Kind::Move | Kind::Scroll)
            {
                book.last_pointer = Some(participant);
            }
            self.changed(&mut book);
        }
    }

    /// One pointer may have been clamped by the OS. Never move a
    /// different participant's marker, or renew the action timer.
    pub fn correct(&self, participant: u32, previous: Position, x: u32, y: u32) {
        let mut book = self.0.book.lock();
        if let Some(e) = book
            .entries
            .iter_mut()
            .find(|e| e.member.participant == participant)
            && e.source == Some(Source::Desktop)
            && e.member.position == Some(previous)
            && x < previous.width
            && y < previous.height
            && (x, y) != (previous.x, previous.y)
        {
            let now = Instant::now();
            e.member.position = Some(Position { x, y, ..previous });
            e.last = e.last.and_then(|s| s.current(now)).map(|a| {
                Sample::received(
                    Activity {
                        position: e.member.position,
                        ..a
                    },
                    now,
                )
            });
            self.changed(&mut book);
        }
    }

    pub fn clear(&self, participant: Option<u32>, source: Option<Source>) {
        let mut book = self.0.book.lock();
        if participant.is_none() && source.is_none() {
            book.last_pointer = None;
        }
        let mut changed = false;
        for e in &mut book.entries {
            if participant.is_none_or(|id| id == e.member.participant)
                && source.is_none_or(|s| Some(s) == e.source)
                && e.source.take().is_some()
            {
                e.member.position = None;
                e.last = None;
                changed = true;
            }
        }
        if changed {
            self.changed(&mut book);
        }
    }

    /// The native lane shares the physical pointer but not the desktop
    /// cursor sampler. Forget the previous OS pointer attribution even
    /// when the native call failed part way through.
    pub fn try_native_input(&self) -> Option<InputLease> {
        let lease = self.try_input()?;
        self.0.native_moved.store(true, Ordering::Release);
        Some(lease)
    }

    pub fn take_native_motion(&self) -> bool {
        self.0.native_moved.swap(false, Ordering::AcqRel)
    }

    /// Never block a capture thread. Desktop input remains in its bounded
    /// queue. Native requests can return Busy before any input is injected.
    pub fn try_input(&self) -> Option<InputLease> {
        self.0
            .input
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| InputLease(self.0.clone()))
    }
}

/// Retain until all keys and buttons of the source are released.
pub struct InputLease(Arc<Inner>);

impl Drop for InputLease {
    fn drop(&mut self) {
        self.0.input.store(false, Ordering::Release);
    }
}

pub struct Seat {
    operators: Operators,
    participant: u32,
}

impl Seat {
    pub fn participant(&self) -> u32 {
        self.participant
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut book = self.operators.0.book.lock();
        book.entries
            .retain(|e| e.member.participant != self.participant);
        self.operators.changed(&mut book);
    }
}
