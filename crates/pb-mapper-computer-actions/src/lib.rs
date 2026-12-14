//! Bounded, local write receipts. One ledger belongs to one running
//! driver. It retains no payloads, text, pictures or credentials.
use arraydeque::{ArrayDeque, Wrapping};
use arrayvec::ArrayString;
use parking_lot::Mutex;
use pb_mapper_computer_proto::{Failure, FailureKind};
use serde::Serialize;
use std::{
    borrow::Borrow,
    collections::HashMap,
    fmt::Write,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_RECORDS: usize = 4096;
const KEEP: Duration = Duration::from_secs(600);

/// A private namespace for one client of a shared driver. Mint one per
/// trusted session. This handle grants no access to the remote host.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub struct Caller([u8; 16]);

impl Caller {
    pub fn new() -> Self {
        Self(rand::random())
    }
}

impl Default for Caller {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// The computer service on the host: accessibility and native input.
    Native,
    /// The remote desktop session.
    Desktop,
}

impl Tier {
    /// As it is serialised.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Desktop => "desktop",
        }
    }
}

/// Evidence for a single submission. Neither acceptance nor a new frame
/// proves that the application reached the requested state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    NotSent,
    Accepted,
    Verified,
    Unknown,
    Partial,
    Revoked,
    StaleCapture,
}

impl ActionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotSent => "not_sent",
            Self::Accepted => "accepted",
            Self::Verified => "verified",
            Self::Unknown => "unknown",
            Self::Partial => "partial",
            Self::Revoked => "revoked",
            Self::StaleCapture => "stale_capture",
        }
    }

    pub fn from_failure(kind: FailureKind) -> Self {
        match kind {
            FailureKind::Stale => Self::StaleCapture,
            FailureKind::Revoked => Self::Revoked,
            FailureKind::Partial => Self::Partial,
            FailureKind::Failed
            | FailureKind::Unknown
            | FailureKind::OutcomeUnknown
            | FailureKind::Timeout => Self::Unknown,
            FailureKind::InvalidRequest
            | FailureKind::Unsupported
            | FailureKind::PermissionDenied
            | FailureKind::NotFound
            | FailureKind::SecureDesktop
            | FailureKind::Disabled
            | FailureKind::Busy
            | FailureKind::Unreachable
            | FailureKind::RoomFull
            | FailureKind::NoCommonCodec
            | FailureKind::RoomRestarting
            | FailureKind::ControlDenied
            | FailureKind::LegacyVideo => Self::NotSent,
        }
    }
}

/// One-based failed step. Completed includes explicit waits. A failed
/// input may itself have been partially applied.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct StepProgress {
    pub total: u8,
    pub completed: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_step: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<FailureKind>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActionReceipt {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<StepProgress>,
    pub action_id: String,
    pub status: ActionStatus,
    pub in_progress: bool,
    pub tier: Option<Tier>,
    pub failure_kind: Option<FailureKind>,
    pub source: &'static str,
    pub observed_at: u64,
    pub age_ms: u64,
}

fn millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// Store the bounded identifier once in the key. Progress only copies
// the fixed-size state. Materialize an owned string at the API boundary.
type ActionId = ArrayString<64>;
type Key = (Caller, ActionId);

#[derive(Clone, Copy)]
struct Record {
    progress: Option<StepProgress>,
    status: ActionStatus,
    in_progress: bool,
    tier: Option<Tier>,
    failure_kind: Option<FailureKind>,
    observed_at: u64,
    updated: Instant,
}

impl Record {
    fn read(&self, id: &str) -> ActionReceipt {
        ActionReceipt {
            progress: self.progress,
            action_id: id.to_owned(),
            status: self.status,
            in_progress: self.in_progress,
            tier: self.tier,
            failure_kind: self.failure_kind,
            source: "controller",
            observed_at: self.observed_at,
            age_ms: self.updated.elapsed().as_millis().min(u64::MAX as u128) as u64,
        }
    }

    fn retained(&self) -> bool {
        self.in_progress || self.updated.elapsed() < KEEP
    }
}

/// One running machine. A duplicate can be read, never executed again.
/// Once full, refuse a new write until a receipt expires.
#[derive(Default)]
pub struct Ledger {
    records: Mutex<HashMap<Key, Record>>,
}

pub enum Submission<'a> {
    Existing(ActionReceipt),
    New(Pending<'a>),
}

impl Ledger {
    /// Reserve an ID before any write. Generate an opaque one if omitted.
    pub fn begin(&self, caller: Caller, id: Option<&str>) -> Result<Submission<'_>, Failure> {
        let action_id = if let Some(id) = id {
            ActionId::from(id)
                .ok()
                .filter(|id| {
                    !matches!(id.as_str(), "" | "." | "..")
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                })
                .ok_or_else(|| {
                    Failure::invalid(
                        "action_id needs 1 to 64 letters, digits, periods, underscores or hyphens",
                    )
                })?
        } else {
            let mut id = ActionId::new();
            write!(id, "{:032x}", rand::random::<u128>())
                .map_err(|_| Failure::new(FailureKind::Failed, "could not format action id"))?;
            id
        };
        let key = (caller, action_id);
        let mut records = self.records.lock();
        if let Some(record) = records.get(&key).filter(|r| r.retained()) {
            return Ok(Submission::Existing(record.read(&action_id)));
        }
        if records.len() >= MAX_RECORDS {
            records.retain(|_, r| r.retained());
            if records.len() >= MAX_RECORDS {
                return Err(Failure::new(
                    FailureKind::Busy,
                    "action receipt storage is full",
                ));
            }
        }
        let record = Record {
            progress: None,
            status: ActionStatus::Unknown,
            in_progress: true,
            tier: None,
            failure_kind: None,
            observed_at: millis(),
            updated: Instant::now(),
        };
        records.insert(key, record);
        Ok(Submission::New(Pending {
            ledger: self,
            key,
            record,
        }))
    }

    /// No dial, lease renewal, or write. Missing evidence is never proof
    /// that sending the operation again would be safe.
    pub fn get(&self, caller: Caller, id: &str) -> Result<ActionReceipt, Failure> {
        let key = ActionId::from(id).ok().map(|id| (caller, id));
        key.and_then(|key| self.records.lock().get(&key).copied())
            .filter(Record::retained)
            .map(|record| record.read(id))
            .ok_or_else(|| Failure::not_found(
                "no retained receipt for this session; observe before taking any further action",
            ))
    }
}

/// A cancelled future leaves its last known status in place. Record
/// acceptance before any optional screenshot or postcondition check.
#[must_use]
pub struct Pending<'a> {
    ledger: &'a Ledger,
    key: Key,
    record: Record,
}

impl Pending<'_> {
    pub fn action_id(&self) -> &str {
        self.key.1.as_str()
    }

    pub fn progress(&mut self, progress: StepProgress) {
        self.record.progress = Some(progress);
        self.publish();
    }

    pub fn accepted(&mut self, tier: Tier) {
        self.record.tier = Some(tier);
        self.record.status = ActionStatus::Accepted;
        self.publish();
    }

    /// Call only after observing a specific requested postcondition.
    pub fn verified(&mut self) {
        if self.record.status == ActionStatus::Accepted {
            self.record.status = ActionStatus::Verified;
            self.publish();
        }
    }

    pub fn failed(mut self, kind: FailureKind) -> ActionReceipt {
        if self.record.status == ActionStatus::Unknown {
            self.record.status = ActionStatus::from_failure(kind);
            self.record.failure_kind = Some(kind);
        }
        self.finish()
    }

    pub fn finish(mut self) -> ActionReceipt {
        self.record.in_progress = false;
        self.publish();
        self.record.read(self.action_id())
    }

    fn publish(&mut self) {
        self.record.observed_at = millis();
        self.record.updated = Instant::now();
        if let Some(stored) = self.ledger.records.lock().get_mut(&self.key) {
            *stored = self.record;
        }
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.record.in_progress {
            self.record.in_progress = false;
            self.publish();
        }
    }
}

/// The local owner's workbench. Names come only from the tool catalogue.
/// Retain no arguments, screenshots, response text or caller-supplied IDs.
#[derive(Default)]
pub struct ActivityLog {
    history: Mutex<History>,
}

#[derive(Default)]
struct History {
    newest: u64,
    events: ArrayDeque<Event, 64, Wrapping>,
}

struct Event {
    caller: Caller,
    began: Instant,
    at: u64,
    name: &'static str,
    outcome: &'static str,
    completed: Option<usize>,
}

#[derive(Serialize)]
pub struct Activity {
    pub at: u64,
    pub name: &'static str,
    pub outcome: &'static str,
    pub completed: Option<usize>,
    pub mine: bool,
}

/// Ordinary tools borrow their log. A streamed response can outlive the
/// driver, so it holds a shared log. Neither pins a ring entry.
#[must_use]
pub struct InProgress<L: Borrow<ActivityLog>> {
    log: L,
    sequence: u64,
    finished: bool,
}

impl ActivityLog {
    pub fn begin(&self, caller: Caller, name: &'static str) -> InProgress<&Self> {
        InProgress::new(self, caller, name)
    }

    pub fn begin_owned(
        self: &Arc<Self>,
        caller: Caller,
        name: &'static str,
    ) -> InProgress<Arc<Self>> {
        InProgress::new(Arc::clone(self), caller, name)
    }

    fn insert(&self, caller: Caller, name: &'static str) -> u64 {
        let mut history = self.history.lock();
        history.newest = history.newest.wrapping_add(1);
        history.events.push_front(Event {
            caller,
            name,
            began: Instant::now(),
            at: millis(),
            outcome: "running",
            completed: None,
        });
        history.newest
    }

    pub fn recent(&self, caller: Caller) -> Vec<Activity> {
        let mut history = self.history.lock();
        // Entries are inserted in monotonic time order. Expiry removes
        // only the oldest end and cannot change a live handle's index.
        let now = Instant::now();
        while history
            .events
            .back()
            .is_some_and(|e| now.duration_since(e.began) > KEEP)
        {
            history.events.pop_back();
        }
        let (head, tail) = history.events.as_slices();
        head.iter()
            .chain(tail)
            .map(|event| Activity {
                at: event.at,
                name: event.name,
                outcome: event.outcome,
                completed: event.completed,
                mine: event.caller == caller,
            })
            .collect()
    }
}

impl<L: Borrow<ActivityLog>> InProgress<L> {
    fn new(log: L, caller: Caller, name: &'static str) -> Self {
        let sequence = log.borrow().insert(caller, name);
        Self {
            log,
            sequence,
            finished: false,
        }
    }

    fn update(&self, change: impl FnOnce(&mut Event)) {
        let mut history = self.log.borrow().history.lock();
        // Age is the index from the front. An evicted or expired entry
        // falls outside the ring even when its physical slot is reused.
        let age = history.newest.wrapping_sub(self.sequence);
        if let Ok(index) = usize::try_from(age)
            && let Some(event) = history.events.get_mut(index)
        {
            change(event);
        }
    }

    pub fn progress(&self, completed: usize) {
        self.update(|event| event.completed = Some(completed));
    }

    pub fn finish(mut self, failure: Option<FailureKind>, completed: Option<usize>) {
        self.update(|event| {
            event.outcome = failure.map_or("ok", FailureKind::as_str);
            event.completed = completed.or(event.completed);
        });
        self.finished = true;
    }
}

impl<L: Borrow<ActivityLog>> Drop for InProgress<L> {
    fn drop(&mut self) {
        if !self.finished {
            self.update(|event| event.outcome = "interrupted");
        }
    }
}
