//! A paired host owns its grants. The ordinary desktop invitation is a
//! spectator's. Owner and agent credentials are random, short-lived and
//! never included in saved trust. Only their digests live here. Admissions
//! on both protocols share the same cancellation and cleanup barrier.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use parking_lot::Mutex;
use pb_mapper_desktop_proto::Invitation;
pub use pb_mapper_desktop_proto::access::{
    Access, Action, Command, Outcome, Phase, Receipt, Role, TaskCounts,
};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};
use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;

const LIFETIME: Duration = Duration::from_secs(60 * 60);
const MAX_OWNERS: usize = 4;
const HISTORY: usize = 16;
const CLEANUP: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
    Viewer,
    Still,
    Standby,
    StillStandby,
    Native,
    Management,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    Denied,
    Revoked,
    Busy,
}

fn digest_of(token: &str) -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes.copy_from_slice(digest(&SHA256, token.as_bytes()).as_ref());
    bytes
}

struct Grant {
    id: u32,
    role: Role,
    digest: [u8; 32],
    until: Option<Instant>,
    cancel: CancellationToken,
    active: AtomicU32,
    viewers: AtomicU32,
    uncertain: AtomicBool,
    tasks: Mutex<TaskCounts>,
    drained: tokio::sync::Notify,
}

impl Grant {
    fn new(id: u32, role: Role, token: &str) -> Arc<Self> {
        Arc::new(Self {
            id,
            role,
            digest: digest_of(token),
            until: (role != Role::Observer).then(|| Instant::now() + LIFETIME),
            cancel: CancellationToken::new(),
            active: AtomicU32::new(0),
            viewers: AtomicU32::new(0),
            uncertain: AtomicBool::new(false),
            tasks: Mutex::default(),
            drained: tokio::sync::Notify::new(),
        })
    }

    fn live(&self) -> bool {
        !self.cancel.is_cancelled() && self.until.is_none_or(|until| Instant::now() < until)
    }

    fn leave(&self) {
        if self.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.drained.notify_waiters();
        }
    }

    fn pending(&self) -> u32 {
        self.active.load(Ordering::Acquire)
    }
}

#[derive(Clone, Copy)]
struct Transaction {
    owner: u32,
    command: Command,
    outcome: Outcome,
}

struct State {
    enabled: bool,
    revision: u64,
    next: u32,
    observers: Arc<Grant>,
    owners: Vec<Arc<Grant>>,
    owner: Option<u32>,
    agent: Option<Arc<Grant>>,
    retiring: Option<Arc<Grant>>,
    revoked: VecDeque<[u8; 32]>,
    last_tasks: Option<TaskCounts>,
    recent: VecDeque<Transaction>,
}

impl State {
    fn retire(&mut self) {
        if let Some(agent) = self.agent.take() {
            agent.cancel.cancel();
            if self.revoked.len() == HISTORY {
                self.revoked.pop_front();
            }
            self.revoked.push_back(agent.digest);
            self.retiring = Some(agent);
        }
    }

    fn refresh(&mut self) {
        if self.agent.as_ref().is_some_and(|a| !a.live()) {
            self.retire();
            self.revision += 1;
        }
        if self.retiring.is_none()
            && let Some(owner) = self
                .owners
                .iter()
                .find(|grant| Some(grant.id) == self.owner && !grant.live())
        {
            self.retiring = Some(owner.clone());
        }
        self.owners.retain(|grant| grant.live());
        if self
            .owner
            .is_some_and(|id| !self.owners.iter().any(|grant| grant.id == id))
        {
            self.owner = None;
            self.revision += 1;
        }
        if let Some(old) = &self.retiring
            && old.pending() == 0
        {
            let unconfirmed = old.uncertain.load(Ordering::Acquire);
            if old.role == Role::Agent {
                self.last_tasks = Some(*old.tasks.lock());
            }
            if !unconfirmed {
                self.retiring = None;
            }
            for item in &mut self.recent {
                if item.outcome == Outcome::Pending {
                    item.outcome = if unconfirmed {
                        Outcome::Unconfirmed
                    } else {
                        Outcome::Applied
                    };
                }
            }
        }
    }

    fn phase(&self) -> Phase {
        if let Some(old) = &self.retiring {
            return if old.pending() == 0 && old.uncertain.load(Ordering::Acquire) {
                Phase::Unconfirmed
            } else {
                Phase::Stopping
            };
        }
        if self.owner.is_some() {
            Phase::Owner
        } else if self.agent.is_some() {
            Phase::Agent
        } else {
            Phase::Watching
        }
    }

    fn view(&self, grant: &Grant) -> Access {
        Access {
            revision: self.revision,
            role: grant.role,
            participant: grant.id,
            phase: self.phase(),
            tasks: if grant.role == Role::Owner {
                self.agent
                    .as_ref()
                    .or_else(|| self.retiring.as_ref().filter(|g| g.role == Role::Agent))
                    .map(|g| *g.tasks.lock())
                    .or(self.last_tasks)
            } else {
                None
            },
            owner: self.owner,
            agent: self.agent.as_ref().map(|a| a.id),
            outstanding: self.retiring.as_ref().map_or(0, |old| old.pending()),
            expires_in_secs: grant.until.map_or(0, |until| {
                until.saturating_duration_since(Instant::now()).as_secs() as u32
            }),
        }
    }

    fn receipt(&self, grant: &Grant, command: Command, outcome: Outcome) -> Receipt {
        Receipt {
            request: command.request,
            outcome,
            access: self.view(grant),
        }
    }

    fn command(&mut self, grant: &Grant, command: Command) -> Receipt {
        self.refresh();
        if grant.role != Role::Owner || !grant.live() || !self.enabled {
            return self.receipt(grant, command, Outcome::Denied);
        }
        if command.action == Action::Status {
            return self.receipt(grant, command, Outcome::Current);
        }
        if let Some(item) = self
            .recent
            .iter()
            .find(|item| item.owner == grant.id && item.command.request == command.request)
        {
            let outcome = if item.command == command {
                item.outcome
            } else {
                Outcome::Conflict
            };
            return self.receipt(grant, command, outcome);
        }
        if command.request == 0 || command.expected != self.revision {
            return self.receipt(grant, command, Outcome::Conflict);
        }
        match command.action {
            // Explicit acknowledgement after the owner checked locally.
            // Never skip pending cleanup, grant control, or revive a token.
            Action::Release
                if self.phase() == Phase::Unconfirmed
                    && self.owner.is_none_or(|id| id == grant.id) =>
            {
                self.retiring = None;
                self.owner = None;
            }
            _ if self.retiring.is_some() => return self.receipt(grant, command, Outcome::Conflict),
            Action::TakeOver if self.owner.is_none() => {
                self.owner = Some(grant.id);
                self.retire();
            }
            Action::Release if self.owner == Some(grant.id) => {
                self.retiring = self.owners.iter().find(|g| g.id == grant.id).cloned();
                self.owner = None;
            }
            _ => return self.receipt(grant, command, Outcome::Conflict),
        }
        self.revision += 1;
        self.refresh();
        let outcome = match self.phase() {
            Phase::Stopping => Outcome::Pending,
            Phase::Unconfirmed => Outcome::Unconfirmed,
            _ => Outcome::Applied,
        };
        if self.recent.len() == HISTORY {
            self.recent.pop_front();
        }
        self.recent.push_back(Transaction {
            owner: grant.id,
            command,
            outcome,
        });
        self.receipt(grant, command, outcome)
    }
}

/// Exactly one instance per run of a paired desktop host, shared by the
/// companion computer service. A restart forgets every short-term grant.
#[derive(Clone)]
pub struct Authority(Arc<Mutex<State>>);

impl Authority {
    pub fn new(observer: &str, enabled: bool) -> Self {
        Self(Arc::new(Mutex::new(State {
            enabled,
            revision: 1,
            next: 1,
            observers: Grant::new(0, Role::Observer, observer),
            owners: Vec::new(),
            owner: None,
            agent: None,
            retiring: None,
            revoked: VecDeque::new(),
            last_tasks: None,
            recent: VecDeque::new(),
        })))
    }

    /// The host's local restriction outranks every remote credential.
    pub fn set_enabled(&self, enabled: bool) {
        let mut state = self.0.lock();
        if state.enabled == enabled {
            return;
        }
        state.enabled = enabled;
        state.revision += 1;
        if !enabled {
            state.retire();
            if state.retiring.is_none() {
                state.retiring = state
                    .owners
                    .iter()
                    .find(|g| Some(g.id) == state.owner)
                    .cloned();
            }
            state.owner = None;
            for grant in state.owners.drain(..) {
                grant.cancel.cancel();
            }
        }
    }

    /// Accessible only at the serving device. Issuing an agent invitation
    /// cannot displace a controlling owner or abandon unfinished cleanup.
    pub fn issue(&self, invitation: &Invitation, role: Role) -> io::Result<Invitation> {
        let mut state = self.0.lock();
        state.refresh();
        if !state.enabled
            || !bool::from(
                state
                    .observers
                    .digest
                    .ct_eq(&digest_of(&invitation.token_text())),
            )
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "control is disabled",
            ));
        }
        match role {
            Role::Observer => return Ok(invitation.clone()),
            Role::Owner if state.owners.len() >= MAX_OWNERS => {
                return Err(io::Error::other("owner limit reached"));
            }
            Role::Agent
                if state.owner.is_some() || state.agent.is_some() || state.retiring.is_some() =>
            {
                return Err(io::Error::other(
                    "release the current grant before issuing another",
                ));
            }
            _ => {}
        }
        let mut raw = [0; 32];
        SystemRandom::new()
            .fill(&mut raw)
            .map_err(io::Error::other)?;
        let grant = Grant::new(state.next, role, &URL_SAFE_NO_PAD.encode(raw));
        state.next = state
            .next
            .checked_add(1)
            .ok_or_else(|| io::Error::other("participant limit"))?;
        if role == Role::Owner {
            state.owners.push(grant);
        } else {
            state.agent = Some(grant);
            state.revision += 1;
        }
        Ok(invitation.with_grant(raw, role))
    }

    pub fn admit(&self, token: &str, channel: Channel) -> Result<Permit, Refusal> {
        let presented = digest_of(token);
        let mut state = self.0.lock();
        state.refresh();
        let mut matched = None;
        for grant in std::iter::once(&state.observers)
            .chain(&state.owners)
            .chain(&state.agent)
        {
            if bool::from(grant.digest.ct_eq(&presented)) {
                matched = Some(grant.clone());
            }
        }
        let Some(grant) = matched else {
            return Err(
                if state
                    .revoked
                    .iter()
                    .any(|old| bool::from(old.ct_eq(&presented)))
                {
                    Refusal::Revoked
                } else {
                    Refusal::Denied
                },
            );
        };
        let allowed = match channel {
            Channel::Management => grant.role == Role::Owner,
            Channel::Native => grant.role == Role::Agent,
            Channel::Still | Channel::StillStandby => grant.role != Role::Owner,
            Channel::Viewer | Channel::Standby => grant.role != Role::Agent,
        };
        if !allowed || !grant.live() {
            return Err(Refusal::Denied);
        }
        let primary =
            matches!(channel, Channel::Viewer | Channel::Still) && grant.role != Role::Observer;
        if primary && grant.viewers.load(Ordering::Acquire) != 0 {
            return Err(Refusal::Busy);
        }
        let viewer = primary || matches!(channel, Channel::Standby | Channel::StillStandby);
        if viewer {
            grant.viewers.fetch_add(1, Ordering::AcqRel);
        }
        if grant.role == Role::Agent {
            grant.active.fetch_add(1, Ordering::AcqRel);
        }
        Ok(Permit(Arc::new(Admission {
            authority: self.clone(),
            grant,
            channel,
            viewer,
        })))
    }
}

struct Admission {
    authority: Authority,
    grant: Arc<Grant>,
    channel: Channel,
    viewer: bool,
}

impl Drop for Admission {
    fn drop(&mut self) {
        if self.viewer {
            self.grant.viewers.fetch_sub(1, Ordering::AcqRel);
        }
        if self.grant.role == Role::Agent {
            self.grant.leave();
        }
    }
}

/// Thread C holds this from enabling input until it has released the
/// source's pressed keys and discarded the old input queue. Releasing
/// control does not have to disconnect an owner's viewing session.
pub struct Writing(Arc<Grant>);

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.leave();
    }
}

/// Every queued action holds a clone. The hosting application can only
/// report completion after the last execution and input cleanup let go.
#[derive(Clone)]
pub struct Permit(Arc<Admission>);

impl Permit {
    pub fn access(&self) -> Access {
        let mut state = self.0.authority.0.lock();
        state.refresh();
        state.view(&self.0.grant)
    }

    pub fn live(&self) -> bool {
        self.0.grant.live()
    }

    pub fn same_grant(&self, other: &Permit) -> bool {
        Arc::ptr_eq(&self.0.grant, &other.0.grant)
    }

    pub fn writing(&self) -> Option<Writing> {
        let mut state = self.0.authority.0.lock();
        state.refresh();
        let grant = &self.0.grant;
        if !grant.live() || !state.view(grant).controls() {
            return None;
        }
        grant.active.fetch_add(1, Ordering::AcqRel);
        Some(Writing(grant.clone()))
    }

    pub fn may_write(&self) -> bool {
        self.live() && self.access().controls()
    }

    /// End of an independent command or job. This happens before the
    /// last clone can release the cleanup barrier.
    pub fn task_ended(&self, cancelled: bool, confirmed: bool) {
        let mut tasks = self.0.grant.tasks.lock();
        let count = if !confirmed {
            self.uncertain();
            &mut tasks.unconfirmed
        } else if cancelled {
            &mut tasks.cancelled
        } else {
            &mut tasks.completed
        };
        *count = count.saturating_add(1);
    }

    pub fn uncertain(&self) {
        self.0.grant.uncertain.store(true, Ordering::Release);
    }

    pub async fn cancelled(&self) {
        let grant = &self.0.grant;
        match grant.until {
            Some(until) => tokio::select! {
                () = grant.cancel.cancelled() => {}
                () = tokio::time::sleep_until(until.into()) => {}
            },
            None => grant.cancel.cancelled().await,
        }
    }

    /// A duplicate command observes the same transaction. Cancellation
    /// of this wait does not roll back a submitted revocation.
    pub async fn manage(&self, command: Command) -> Receipt {
        let grant = &self.0.grant;
        let authority = &self.0.authority;
        let retiring = {
            let mut state = authority.0.lock();
            if self.0.channel != Channel::Management {
                return state.receipt(grant, command, Outcome::Denied);
            }
            let result = state.command(grant, command);
            if result.outcome != Outcome::Pending {
                return result;
            }
            state.retiring.clone()
        };
        if let Some(old) = retiring {
            let drained = old.drained.notified();
            if old.pending() > 0 {
                let _ = tokio::time::timeout(CLEANUP, drained).await;
            }
        }
        authority.0.lock().command(grant, command)
    }
}
