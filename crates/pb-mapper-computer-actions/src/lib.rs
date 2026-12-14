//! Bounded, local write receipts. One ledger belongs to one running
//! driver. It retains no payloads, text, pictures or credentials.
use parking_lot::Mutex;
use pb_mapper_computer_proto::{Failure, FailureKind};
use serde::Serialize;
use std::{
    collections::HashMap,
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

struct Record {
    receipt: ActionReceipt,
    updated: Instant,
}

impl Record {
    fn read(&self) -> ActionReceipt {
        ActionReceipt {
            age_ms: self.updated.elapsed().as_millis() as u64,
            ..self.receipt.clone()
        }
    }

    fn retained(&self) -> bool {
        self.receipt.in_progress || self.updated.elapsed() < KEEP
    }
}

type Key = (Caller, String);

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
        let action_id = match id {
            None => format!("{:032x}", rand::random::<u128>()),
            Some(id)
                if !matches!(id, "." | "..")
                    && (1..=64).contains(&id.len())
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) =>
            {
                id.to_owned()
            }
            Some(_) => {
                return Err(Failure::invalid(
                    "action_id needs 1 to 64 letters, digits, periods, underscores or hyphens",
                ));
            }
        };
        let key = (caller, action_id.clone());
        let mut records = self.records.lock();
        if let Some(record) = records.get(&key).filter(|r| r.retained()) {
            return Ok(Submission::Existing(record.read()));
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
        let receipt = ActionReceipt {
            progress: None,
            action_id,
            status: ActionStatus::Unknown,
            in_progress: true,
            tier: None,
            failure_kind: None,
            source: "controller",
            observed_at: millis(),
            age_ms: 0,
        };
        records.insert(
            key.clone(),
            Record {
                receipt: receipt.clone(),
                updated: Instant::now(),
            },
        );
        Ok(Submission::New(Pending {
            ledger: self,
            key,
            receipt,
        }))
    }

    /// No dial, lease renewal, or write. Missing evidence is never proof
    /// that sending the operation again would be safe.
    pub fn get(&self, caller: Caller, id: &str) -> Result<ActionReceipt, Failure> {
        self.records.lock().get(&(caller, id.to_owned()))
            .filter(|r| r.retained()).map(Record::read)
            .ok_or_else(|| Failure::not_found("no retained receipt for this session; observe before taking any further action"))
    }
}

/// A cancelled future leaves its last known status in place. Record
/// acceptance before any optional screenshot or postcondition check.
#[must_use]
pub struct Pending<'a> {
    ledger: &'a Ledger,
    key: Key,
    receipt: ActionReceipt,
}

impl Pending<'_> {
    pub fn action_id(&self) -> &str {
        &self.receipt.action_id
    }

    pub fn progress(&mut self, progress: StepProgress) {
        self.receipt.progress = Some(progress);
        self.publish();
    }

    pub fn accepted(&mut self, tier: Tier) {
        self.receipt.tier = Some(tier);
        self.receipt.status = ActionStatus::Accepted;
        self.publish();
    }

    /// Call only after observing a specific requested postcondition.
    pub fn verified(&mut self) {
        if self.receipt.status == ActionStatus::Accepted {
            self.receipt.status = ActionStatus::Verified;
            self.publish();
        }
    }

    pub fn failed(mut self, kind: FailureKind) -> ActionReceipt {
        if self.receipt.status == ActionStatus::Unknown {
            self.receipt.status = ActionStatus::from_failure(kind);
            self.receipt.failure_kind = Some(kind);
        }
        self.finish()
    }

    pub fn finish(mut self) -> ActionReceipt {
        self.receipt.in_progress = false;
        self.publish();
        self.receipt.clone()
    }

    fn publish(&mut self) {
        self.receipt.observed_at = millis();
        if let Some(stored) = self.ledger.records.lock().get_mut(&self.key) {
            stored.updated = Instant::now();
            stored.receipt = self.receipt.clone();
        }
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.receipt.in_progress {
            self.receipt.in_progress = false;
            self.publish();
        }
    }
}

/// The local owner's workbench. Names come only from the tool catalogue.
/// Retain no arguments, screenshots, response text or caller-supplied IDs.
#[derive(Default)]
pub struct ActivityLog(Mutex<std::collections::VecDeque<std::sync::Arc<Mutex<Event>>>>);

struct Event {
    caller: Caller,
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

pub struct InProgress(std::sync::Arc<Mutex<Event>>);

impl ActivityLog {
    pub fn begin(&self, caller: Caller, name: &'static str) -> InProgress {
        let event = std::sync::Arc::new(Mutex::new(Event {
            caller,
            name,
            at: millis(),
            outcome: "running",
            completed: None,
        }));
        let mut log = self.0.lock();
        log.truncate(63);
        log.push_front(event.clone());
        InProgress(event)
    }

    pub fn recent(&self, caller: Caller) -> Vec<Activity> {
        let now = millis();
        let mut log = self.0.lock();
        log.retain(|event| now.saturating_sub(event.lock().at) <= KEEP.as_millis() as u64);
        log.iter()
            .map(|event| {
                let event = event.lock();
                Activity {
                    at: event.at,
                    name: event.name,
                    outcome: event.outcome,
                    completed: event.completed,
                    mine: event.caller == caller,
                }
            })
            .collect()
    }
}

impl InProgress {
    pub fn progress(&self, completed: usize) {
        self.0.lock().completed = Some(completed);
    }

    pub fn finish(self, failure: Option<FailureKind>, completed: Option<usize>) {
        let mut event = self.0.lock();
        event.outcome = failure.map_or("ok", FailureKind::as_str);
        event.completed = completed.or(event.completed);
    }
}

impl Drop for InProgress {
    fn drop(&mut self) {
        let mut event = self.0.lock();
        if event.outcome == "running" {
            event.outcome = "interrupted";
        }
    }
}
