//! Local history for a single computer on a single relay. A reader holds
//! neither a driver nor a connection open and cannot start or refresh one.
use parking_lot::Mutex;
use pb_mapper_client::sdk::{Connection, PathSnapshot, TunnelStatus};
use pb_mapper_desktop_proto::{
    access::{Access, OperatorView, Role},
    activity::{Activity, Sample},
};
use pb_mapper_desktop_viewer::Viewer;
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{Arc, Weak},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Viewer,
    AgentDesktop,
    AgentNative,
}

/// A previously received agent view, never an authorization decision.
/// The countdown is the value at observation. Owner-only task details
/// are never forwarded through the agent gateway.
#[derive(Clone, Debug, Serialize)]
pub struct AgentControl {
    pub source: Source,
    pub observed_at: u64,
    pub age_ms: u64,
    #[serde(flatten)]
    pub access: Access,
}

/// The controller distinguishes missing pictures from a known protected desktop.
#[derive(Clone, Copy, Debug, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PictureState {
    Never,
    Waiting,
    Recent,
    LastPicture,
    Unavailable,
    SecureDesktop,
    Revoked,
}

#[derive(Clone, Copy, Debug, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationState {
    Available,
    Timeout,
    Unreachable,
}

#[derive(Clone, Debug, Serialize)]
pub struct Application {
    pub state: ApplicationState,
    pub source: &'static str,
    pub observed_at: u64,
    pub age_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct LastPicture {
    pub source: Source,
    pub observed_at: u64,
    pub age_ms: u64,
}

/// Local estimates at observation. Idle countdowns are only present
/// while a scheduler is running and the corresponding lane is idle.
#[derive(Clone, Debug, Serialize)]
pub struct Recovery {
    pub source: &'static str,
    pub observed_at: u64,
    pub age_ms: u64,
    pub picture: PictureState,
    pub last_picture: Option<LastPicture>,
    pub application: Option<Application>,
    pub native_retry_in_ms: Option<u64>,
    pub native_idle_in_ms: Option<u64>,
    pub desktop_idle_in_ms: Option<u64>,
    pub idle_sweep_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct OperatorSnapshot {
    pub observed_at: u64,
    pub age_ms: u64,
    pub source: Source,
    #[serde(flatten)]
    pub view: OperatorView,
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionState {
    pub operators: Option<OperatorSnapshot>,
    pub observed_at: u64,
    pub age_ms: u64,
    pub source: &'static str,
    pub recovery: Option<Recovery>,
    pub agent_control: Option<AgentControl>,
    /// Current GUI input only. Never included in the path history.
    pub agent_activity: Option<Activity>,
    /// The agent can be idle while a human is watching.
    pub state: &'static str,
    pub participants: Vec<Participant>,
    pub history: Vec<Change>,
    pub gap: bool,
    pub sample_age_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Participant {
    pub id: Arc<str>,
    pub tier: &'static str,
    pub source: Source,
    pub generation: u64,
    /// Unix milliseconds, for display. Age uses monotonic time.
    pub observed_at: u64,
    pub age_ms: u64,
    #[serde(flatten, serialize_with = "write_path")]
    pub path: Option<PathSnapshot>,
    pub standby: Option<PathSnapshot>,
    pub previous: Option<PathSnapshot>,
    pub switch_reason: Option<&'static str>,
}

// The wire shape distinguishes an observation made before the first
// carrier sample from a missing participant.
fn write_path<S: serde::Serializer>(
    path: &Option<PathSnapshot>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match path {
        Some(path) => path.serialize(serializer),
        None => serializer.collect_map([("path", None::<&str>)]),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Change {
    pub seq: u64,
    pub closed: bool,
    pub at: u64,
    #[serde(flatten)]
    pub participant: Participant,
}

enum Watch {
    Native(Weak<Connection>),
    Desktop(Weak<Viewer>),
}

struct Entry {
    watch: Watch,
    last: Participant,
    sampled: Option<Instant>,
}

pub fn ms(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}
pub fn unix_ms() -> u64 {
    ms(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default())
}

impl Entry {
    /// The viewer already samples once per second and immediately on
    /// promotion. Take the native sample on demand at most once a second.
    fn sample(&mut self, now: Instant) -> bool {
        let sampled = match &self.watch {
            Watch::Native(weak) => {
                let Some(conn) = weak.upgrade() else {
                    return false;
                };
                if matches!(
                    conn.status(),
                    TunnelStatus::Stopped | TunnelStatus::Failed(_)
                ) {
                    return false;
                }
                if self.sampled.is_some_and(|then| {
                    now.saturating_duration_since(then) < Duration::from_secs(1)
                }) {
                    self.last.age_ms = self
                        .sampled
                        .map_or(0, |at| ms(now.saturating_duration_since(at)));
                    return true;
                }
                self.last.path = conn.path_sample().1;
                Some(now)
            }
            Watch::Desktop(weak) => {
                let Some(view) = weak.upgrade().and_then(|viewer| viewer.path_state()) else {
                    return false;
                };
                self.last.path = view.active;
                self.last.previous = view.previous;
                self.last.switch_reason = view.switch_reason;
                self.last.generation = view.generation;
                self.last.standby = view.standby;
                view.sampled_at()
            }
        };
        self.last.age_ms = sampled.map_or(0, |at| ms(now.saturating_duration_since(at)));
        if self.sampled != sampled {
            self.last.observed_at = unix_ms().saturating_sub(self.last.age_ms);
            self.sampled = sampled;
        }
        true
    }
}

#[derive(Default)]
struct Book {
    native_activity: Option<Sample>,
    native_control: Option<(Access, Instant)>,
    native_operators: Option<(OperatorView, Instant)>,
    entries: Vec<Entry>,
    history: VecDeque<Change>,
    seq: u64,
    gap: bool,
}

impl Book {
    fn record(&mut self, participant: Participant, closed: bool) {
        if self.history.len() == LIMIT {
            self.history.pop_front();
            self.gap = true;
        }
        self.seq = self.seq.wrapping_add(1);
        self.history.push_back(Change {
            seq: self.seq,
            closed,
            at: unix_ms(),
            participant,
        });
    }

    fn refresh(&mut self) {
        let now = Instant::now();
        let mut i = 0;
        while i < self.entries.len() {
            let entry = &mut self.entries[i];
            let was = (
                entry.last.path.map(|p| p.attempt),
                entry.last.standby.map(|p| p.attempt),
                entry.last.generation,
            );
            if !entry.sample(now) {
                let gone = self.entries.remove(i);
                self.record(gone.last, true);
                continue;
            }
            let last = &entry.last;
            let current = (
                last.path.map(|p| p.attempt),
                last.standby.map(|p| p.attempt),
                last.generation,
            );
            if was != current {
                if last.generation > was.2.saturating_add(1) {
                    self.gap = true;
                }
                let change = last.clone();
                self.record(change, false);
            }
            i += 1;
        }
    }

    fn add(&mut self, watch: Watch, source: Source) {
        self.refresh();
        if let Watch::Desktop(view) = &watch
            && self.entries.iter().any(
                |entry| matches!(&entry.watch, Watch::Desktop(existing) if existing.ptr_eq(view)),
            )
        {
            return;
        }
        if self.entries.len() >= LIMIT {
            self.gap = true;
            return;
        }
        let mut entry = Entry {
            watch,
            sampled: None,
            last: Participant {
                id: Arc::from(format!("{:032x}", rand::random::<u128>())),
                source,
                tier: if source == Source::AgentNative {
                    "native"
                } else {
                    "desktop"
                },
                generation: 0,
                observed_at: unix_ms(),
                age_ms: 0,
                path: None,
                standby: None,
                previous: None,
                switch_reason: None,
            },
        };
        if entry.sample(Instant::now()) {
            self.record(entry.last.clone(), false);
            self.entries.push(entry);
        }
    }
}

/// Scoped to one saved invitation. Never shared with a probe or preview.
#[derive(Default, Clone)]
pub struct Sessions(Arc<Mutex<Book>>);

impl Sessions {
    pub fn native(&self, connection: &Arc<Connection>) {
        self.0.lock().add(
            Watch::Native(Arc::downgrade(connection)),
            Source::AgentNative,
        );
    }

    pub fn desktop(&self, viewer: &Arc<Viewer>, agent: bool) {
        self.0.lock().add(
            Watch::Desktop(Arc::downgrade(viewer)),
            if agent {
                Source::AgentDesktop
            } else {
                Source::Viewer
            },
        );
    }

    /// Remember only feedback returned by an active GUI write.
    pub fn native_activity(&self, activity: Option<Activity>) {
        self.0.lock().native_activity = activity.map(|a| Sample::received(a, Instant::now()));
    }

    /// Latest explicit native roster read. Never retained in history.
    pub fn native_operators(&self, view: Option<OperatorView>) {
        self.0.lock().native_operators = view.map(|r| (r, Instant::now()));
    }

    /// Only a paired agent can publish this snapshot.
    pub fn native_control(&self, access: Option<Access>) {
        self.0.lock().native_control = access
            .filter(|a| a.role == Role::Agent)
            .map(|a| (a, Instant::now()));
    }

    pub fn snapshot(&self) -> SessionState {
        let mut book = self.0.lock();
        book.refresh();
        let participants: Vec<_> = book
            .entries
            .iter()
            .map(|entry| entry.last.clone())
            .collect();
        let connected = participants.iter().any(|p| p.source != Source::Viewer);
        let now = Instant::now();
        if !participants.iter().any(|p| p.source == Source::AgentNative) {
            book.native_activity = None;
            book.native_control = None;
            book.native_operators = None;
        }
        let operators = book
            .entries
            .iter()
            .filter_map(|entry| {
                let Watch::Desktop(viewer) = &entry.watch else {
                    return None;
                };
                let (view, at) = viewer.upgrade()?.operator_snapshot()?;
                Some((view, at, entry.last.source))
            })
            .chain(book.native_operators.clone().map(|(mut view, at)| {
                view.age(at, now);
                (view, at, Source::AgentNative)
            }))
            .max_by_key(|(view, at, _)| (view.roster.seq, *at))
            .map(|(view, at, source)| {
                let age_ms = ms(now.saturating_duration_since(at));
                OperatorSnapshot {
                    observed_at: unix_ms().saturating_sub(age_ms),
                    age_ms,
                    source,
                    view,
                }
            });
        let agent_control = book
            .entries
            .iter()
            .filter_map(|entry| {
                let Watch::Desktop(viewer) = &entry.watch else {
                    return None;
                };
                let (access, at) = viewer.upgrade()?.access_snapshot()?;
                (access.role == Role::Agent).then_some((Source::AgentDesktop, access, at))
            })
            .chain(
                book.native_control
                    .map(|(access, at)| (Source::AgentNative, access, at)),
            )
            .max_by_key(|(_, access, at)| (access.revision, *at))
            .map(|(source, mut access, at)| {
                let age_ms = ms(now.saturating_duration_since(at));
                access.tasks = None;
                AgentControl {
                    source,
                    age_ms,
                    observed_at: unix_ms().saturating_sub(age_ms),
                    access,
                }
            });
        let native = book.native_activity.and_then(|s| s.current(now));
        let agent_activity = book
            .entries
            .iter()
            .filter_map(|entry| {
                let Watch::Desktop(viewer) = &entry.watch else {
                    return None;
                };
                viewer.upgrade()?.view().agent_activity
            })
            .chain(native)
            .filter(|a| {
                agent_control.as_ref().is_none_or(|control| {
                    control.access.controls()
                        && a.access_revision == Some(control.access.revision)
                        && a.participant == Some(control.access.participant)
                })
            })
            .min_by_key(|a| a.age_ms);
        SessionState {
            source: "controller",
            observed_at: unix_ms(),
            age_ms: 0,
            recovery: None,
            operators,
            agent_control,
            agent_activity,
            state: if connected { "connected" } else { "idle" },
            sample_age_ms: participants
                .iter()
                .filter(|p| p.path.is_some())
                .map(|p| p.age_ms)
                .max(),
            participants,
            history: book.history.iter().cloned().collect(),
            gap: book.gap,
        }
    }
}
