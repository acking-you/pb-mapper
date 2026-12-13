//! A paired host owns its grants. The ordinary desktop invitation is a
//! spectator's. Owner and agent credentials are random, short-lived and
//! never included in saved trust. Only their digests live here. Admissions
//! on both protocols share the same cancellation and cleanup barrier.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use operators::{Operators, Seat};
use parking_lot::Mutex;
pub use pb_mapper_desktop_operators as operators;
use pb_mapper_desktop_proto::Invitation;
pub use pb_mapper_desktop_proto::access::{
    Access, Action, Collaboration, Command, Outcome, PauseReason, Phase, Receipt, Role, TaskCounts,
};
pub use pb_mapper_desktop_proto::access::{ControlLimits, OperatorKind, Roster};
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
    seat: Mutex<Option<Seat>>,
    id: u32,
    role: Role,
    digest: [u8; 32],
    until: Option<Instant>,
    cancel: CancellationToken,
    active: AtomicU32,
    viewers: AtomicU32,
    watching: AtomicU32,
    scoped: AtomicU32,
    native: AtomicU32,
    require_target: AtomicBool,
    uncertain: AtomicBool,
    tasks: Mutex<TaskCounts>,
    drained: tokio::sync::Notify,
}

impl Grant {
    fn new(id: u32, role: Role, token: &str) -> Arc<Self> {
        Arc::new(Self {
            seat: Mutex::default(),
            id,
            role,
            digest: digest_of(token),
            until: (role != Role::Observer).then(|| Instant::now() + LIFETIME),
            cancel: CancellationToken::new(),
            active: AtomicU32::new(0),
            viewers: AtomicU32::new(0),
            watching: AtomicU32::new(0),
            scoped: AtomicU32::new(0),
            native: AtomicU32::new(0),
            require_target: AtomicBool::new(false),
            uncertain: AtomicBool::new(false),
            tasks: Mutex::default(),
            drained: tokio::sync::Notify::new(),
        })
    }

    fn reserve(&self, operators: &Operators) -> io::Result<()> {
        let mut seat = self.seat.lock();
        if seat.is_none() {
            let kind = if self.role == Role::Agent {
                OperatorKind::Agent
            } else {
                OperatorKind::Human
            };
            *seat = Some(operators.reserve(kind, Some(self.id))?);
            self.sync_presence(operators);
        }
        Ok(())
    }

    fn sync_presence(&self, operators: &Operators) {
        operators.connected(
            self.id,
            self.native.load(Ordering::Acquire) != 0
                || self.watching.load(Ordering::Acquire) != 0
                || self.scoped.load(Ordering::Acquire) != 0,
        );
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

/// Each revision has its own short-lived input leases, independent
/// of the live connections that must survive pause and resume.
#[derive(Default)]
struct Turn {
    cancelled: CancellationToken,
    writers: AtomicU32,
}

struct Shared {
    until: Instant,
    paused: Option<PauseReason>,
}

struct State {
    operators: Operators,
    // A roster edit changes the owner's compare-and-set revision, but
    // must not invalidate an unrelated agent's input or running work.
    turn_revision: u64,
    shared: Option<Shared>,
    turn: Arc<Turn>,
    draining: Option<Arc<Turn>>,
    enabled: bool,
    revision: u64,
    next: u32,
    observers: Arc<Grant>,
    owners: Vec<Arc<Grant>>,
    owner: Option<u32>,
    agents: Vec<Arc<Grant>>,
    retiring: Vec<Arc<Grant>>,
    revoked: VecDeque<[u8; 32]>,
    last_tasks: Option<TaskCounts>,
    recent: VecDeque<Transaction>,
}

impl State {
    fn advance(&mut self) {
        self.revision += 1;
        self.turn_revision = self.revision;
        self.operators.clear(None, None);
        let turn = std::mem::take(&mut self.turn);
        turn.cancelled.cancel();
        // At most one turn can be draining. A new writer can start only
        // after all guards from the previous turn have gone away.
        if turn.writers.load(Ordering::Acquire) != 0 {
            self.draining = Some(turn);
        }
    }

    fn pause(&mut self, reason: PauseReason) {
        if let Some(shared) = &mut self.shared
            && shared.paused.is_none()
        {
            shared.paused = Some(reason);
            self.advance();
        }
    }

    fn refresh_shared(&mut self) {
        if self
            .draining
            .as_ref()
            .is_some_and(|t| t.writers.load(Ordering::Acquire) == 0)
        {
            self.draining = None;
        }
        let Some(shared) = &self.shared else { return };
        let owner = self.owners.iter().find(|g| Some(g.id) == self.owner);
        if self
            .agents
            .iter()
            .chain(owner)
            .any(|g| g.uncertain.load(Ordering::Acquire))
        {
            self.pause(PauseReason::Cleanup);
        } else if owner.is_none_or(|g| !g.live() || g.watching.load(Ordering::Acquire) == 0)
            || !self.agents.iter().any(|g| g.live())
        {
            self.pause(PauseReason::Disconnected);
        } else if Instant::now() >= shared.until {
            self.pause(PauseReason::Expired);
        }
    }

    fn retire(&mut self, index: usize) {
        let agent = self.agents.remove(index);
        agent.cancel.cancel();
        agent.seat.lock().take();
        if self.revoked.len() == HISTORY {
            self.revoked.pop_front();
        }
        self.revoked.push_back(agent.digest);
        self.retiring.push(agent);
        self.revision += 1;
    }

    fn retire_all(&mut self) {
        while !self.agents.is_empty() {
            self.retire(0);
        }
    }

    fn release_owner(&mut self) {
        if let Some(grant) = self.owners.iter().find(|g| Some(g.id) == self.owner) {
            grant.seat.lock().take();
            self.retiring.push(grant.clone());
        }
        self.owner = None;
    }

    fn tasks(&self, include_active: bool) -> Option<TaskCounts> {
        let mut counts = self.last_tasks;
        for grant in self
            .retiring
            .iter()
            .chain(self.agents.iter().filter(|_| include_active))
            .filter(|g| g.role == Role::Agent)
        {
            let task = *grant.tasks.lock();
            let total = counts.get_or_insert_default();
            total.completed = total.completed.saturating_add(task.completed);
            total.cancelled = total.cancelled.saturating_add(task.cancelled);
            total.unconfirmed = total.unconfirmed.saturating_add(task.unconfirmed);
        }
        counts
    }

    fn pending(&self) -> u32 {
        self.retiring.iter().map(|g| g.pending()).sum()
    }

    fn refresh(&mut self) {
        self.refresh_shared();
        while let Some(index) = self.agents.iter().position(|g| !g.live()) {
            self.retire(index);
        }
        if self
            .owners
            .iter()
            .any(|g| Some(g.id) == self.owner && !g.live())
        {
            self.release_owner();
            self.advance();
        }
        self.owners.retain(|grant| grant.live());
        if self.retiring.is_empty() || self.pending() != 0 {
            return;
        }
        let unconfirmed = self
            .retiring
            .iter()
            .any(|old| old.uncertain.load(Ordering::Acquire));
        if !unconfirmed {
            self.last_tasks = self.tasks(false);
            self.retiring.clear();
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

    fn phase(&self) -> Phase {
        if !self.retiring.is_empty() {
            if self.pending() == 0
                && self
                    .retiring
                    .iter()
                    .any(|g| g.uncertain.load(Ordering::Acquire))
            {
                return Phase::Unconfirmed;
            }
            if self.agents.is_empty() || self.retiring.iter().any(|g| g.role == Role::Owner) {
                return Phase::Stopping;
            }
        }
        if let Some(shared) = &self.shared {
            if shared.paused.is_none() {
                return Phase::Agent;
            }
            return if self.owner.is_some() {
                Phase::Owner
            } else {
                Phase::Watching
            };
        }
        if self.owner.is_some() {
            Phase::Owner
        } else if !self.agents.is_empty() {
            Phase::Agent
        } else {
            Phase::Watching
        }
    }

    fn view(&self, grant: &Grant) -> Access {
        Access {
            collaboration: self.shared.as_ref().map(|shared| Collaboration {
                paused: shared.paused,
                remaining_secs: shared
                    .until
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .div_ceil(1000) as u32,
                draining: self.draining.is_some(),
            }),
            revision: if grant.role == Role::Agent {
                self.turn_revision
            } else {
                self.revision
            },
            role: grant.role,
            participant: grant.id,
            phase: self.phase(),
            tasks: if grant.role == Role::Owner {
                self.tasks(true)
            } else {
                None
            },
            owner: self.owner,
            agent: if grant.role == Role::Agent {
                self.agents.iter().find(|a| a.id == grant.id).map(|a| a.id)
            } else {
                self.agents.first().map(|a| a.id)
            },
            outstanding: self.pending(),
            expires_in_secs: grant.until.map_or(0, |until| {
                until.saturating_duration_since(Instant::now()).as_secs() as u32
            }),
        }
    }

    fn uncertain(&self, owner: &Grant) -> bool {
        owner.uncertain.load(Ordering::Acquire)
            || self
                .agents
                .iter()
                .any(|g| g.uncertain.load(Ordering::Acquire))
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
        if matches!(command.action, Action::Status | Action::SharedStatus) {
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
                self.retiring.clear();
                self.release_owner();
                if self.agents.is_empty() {
                    self.shared = None;
                }
            }
            _ if !self.retiring.is_empty() => {
                return self.receipt(grant, command, Outcome::Conflict);
            }
            Action::TakeOver
                if self.owner.is_none()
                    || self.owner == Some(grant.id) && self.shared.is_some() =>
            {
                self.shared = None;
                self.retire_all();
                // Removing agent reservations always leaves one place
                // for human takeover, even in a full room.
                if grant.reserve(&self.operators).is_err() {
                    return self.receipt(grant, command, Outcome::Conflict);
                }
                self.owner = Some(grant.id);
            }
            Action::Share { seconds }
                if (1..=900).contains(&seconds)
                    && self.owner.is_none_or(|id| id == grant.id)
                    && grant.watching.load(Ordering::Acquire) > 0
                    && !self.uncertain(grant)
                    && grant.reserve(&self.operators).is_ok() =>
            {
                self.owner = Some(grant.id);
                self.shared = Some(Shared {
                    until: Instant::now() + Duration::from_secs(u64::from(seconds)),
                    paused: self.agents.is_empty().then_some(PauseReason::Owner),
                });
            }
            Action::Pause
                if self.owner == Some(grant.id)
                    && let Some(shared) = &mut self.shared
                    && shared.paused.is_none() =>
            {
                shared.paused = Some(PauseReason::Owner);
            }
            Action::Resume
                if self.owner == Some(grant.id)
                    && !self.agents.is_empty()
                    && grant.watching.load(Ordering::Acquire) > 0
                    && !self.uncertain(grant)
                    && self.draining.is_none()
                    && let Some(shared) = &mut self.shared
                    && shared.until > Instant::now()
                    && shared.paused.is_some() =>
            {
                shared.paused = None;
            }
            Action::HandOver
                if self.owner == Some(grant.id)
                    && self.shared.is_some()
                    && !self.agents.is_empty()
                    && grant.watching.load(Ordering::Acquire) > 0
                    && !self.uncertain(grant) =>
            {
                // A delayed unscoped input from the shared interval must
                // not turn into an exclusive write after hand-over.
                for agent in &self.agents {
                    agent.require_target.store(true, Ordering::Release);
                }
                grant.seat.lock().take();
                self.shared = None;
                self.owner = None;
            }
            Action::Release if self.owner == Some(grant.id) && self.shared.is_none() => {
                self.release_owner();
            }
            _ => return self.receipt(grant, command, Outcome::Conflict),
        }
        self.advance();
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
        Self::with_operators(observer, enabled, Operators::default())
    }

    pub fn with_operators(observer: &str, enabled: bool, operators: Operators) -> Self {
        Self(Arc::new(Mutex::new(State {
            operators,
            turn_revision: 1,
            enabled,
            shared: None,
            turn: Arc::default(),
            draining: None,
            revision: 1,
            next: 1,
            observers: Grant::new(0, Role::Observer, observer),
            owners: Vec::new(),
            owner: None,
            agents: Vec::new(),
            retiring: Vec::new(),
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
        state.advance();
        if !enabled {
            state.shared = None;
            state.retire_all();
            state.release_owner();
            for grant in state.owners.drain(..) {
                grant.cancel.cancel();
            }
        }
    }

    /// Accessible only at the serving device. Issuing an agent invitation
    /// cannot displace a controlling owner or abandon unfinished cleanup.
    pub fn issue(&self, invitation: &Invitation, role: Role) -> io::Result<Invitation> {
        self.issue_numbered(invitation, role)
            .map(|(_, grant)| grant)
    }

    pub fn issue_numbered(
        &self,
        invitation: &Invitation,
        role: Role,
    ) -> io::Result<(u32, Invitation)> {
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
            Role::Observer => return Ok((0, invitation.clone())),
            Role::Owner if state.owners.len() >= MAX_OWNERS => {
                return Err(io::Error::other("owner limit reached"));
            }
            Role::Agent
                if (state.owner.is_some() && state.shared.is_none())
                    || !state.retiring.is_empty() =>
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
        let participant = state.next;
        let grant = Grant::new(participant, role, &URL_SAFE_NO_PAD.encode(raw));
        state.next = state
            .next
            .checked_add(1)
            .ok_or_else(|| io::Error::other("participant limit"))?;
        if role == Role::Owner {
            state.owners.push(grant);
        } else {
            grant.reserve(&state.operators)?;
            if state.agents.is_empty() {
                state.last_tasks = None;
            } else {
                for member in state.agents.iter().chain(std::iter::once(&grant)) {
                    member.require_target.store(true, Ordering::Release);
                }
            }
            state.revision += 1;
            if state.agents.is_empty() {
                state.turn_revision = state.revision;
            }
            state.agents.push(grant);
        }
        Ok((participant, invitation.with_grant(raw, role)))
    }

    /// Management reads refresh expiring credentials even in an empty room.
    pub fn roster(&self) -> Roster {
        let mut state = self.0.lock();
        state.refresh();
        state.operators.roster()
    }

    pub fn set_limits(&self, limits: ControlLimits) -> io::Result<()> {
        let mut state = self.0.lock();
        state.refresh();
        state.operators.set_limits(limits)?;
        state.revision += 1;
        Ok(())
    }

    /// Withdraw one invitation. Its other connections cannot reconnect.
    /// Unrelated grants retain their input turn.
    pub async fn revoke_agent(&self, participant: u32) -> io::Result<Outcome> {
        let old = {
            let mut state = self.0.lock();
            state.refresh();
            let Some(idx) = state.agents.iter().position(|a| a.id == participant) else {
                return Err(io::Error::new(io::ErrorKind::NotFound, "agent not found"));
            };
            let old = state.agents[idx].clone();
            state.retire(idx);
            state.refresh_shared();
            old
        };
        wait_for_cleanup(vec![old.clone()]).await;
        self.0.lock().refresh();
        Ok(if old.pending() != 0 {
            Outcome::Pending
        } else if old.uncertain.load(Ordering::Acquire) {
            Outcome::Unconfirmed
        } else {
            Outcome::Applied
        })
    }

    pub fn admit(&self, token: &str, channel: Channel) -> Result<Permit, Refusal> {
        let presented = digest_of(token);
        let mut state = self.0.lock();
        state.refresh();
        let mut matched = None;
        for grant in std::iter::once(&state.observers)
            .chain(&state.owners)
            .chain(&state.agents)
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
        Ok(Permit(
            Arc::new(Admission {
                authority: self.clone(),
                grant,
                channel,
                viewer,
            }),
            None,
        ))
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
pub struct Writing {
    grant: Arc<Grant>,
    turn: Arc<Turn>,
    revision: u64,
}

impl Writing {
    pub fn current(&self) -> bool {
        self.grant.live() && !self.turn.cancelled.is_cancelled()
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        self.turn.writers.fetch_sub(1, Ordering::AcqRel);
        self.grant.leave();
    }
}

/// Only a primary actually installed on the GUI thread can sponsor a
/// shared session. Management connections and idle standbys never count.
pub struct Presence {
    permit: Permit,
    scoped_only: bool,
}

impl Drop for Presence {
    fn drop(&mut self) {
        let permit = &self.permit;
        let last = if self.scoped_only {
            permit.0.grant.scoped.fetch_sub(1, Ordering::AcqRel);
            false
        } else if permit.0.channel == Channel::Native {
            permit.0.grant.native.fetch_sub(1, Ordering::AcqRel) == 1
        } else {
            permit.0.grant.watching.fetch_sub(1, Ordering::AcqRel) == 1
        };
        permit.sync_presence();
        if last {
            permit.pause(PauseReason::Disconnected);
        }
    }
}

/// Every queued action holds a clone. The hosting application can only
/// report completion after the last execution and input cleanup let go.
#[derive(Clone)]
pub struct Permit(Arc<Admission>, Option<Arc<Writing>>);

impl Permit {
    pub fn participant(&self) -> u32 {
        self.0.grant.id
    }

    pub fn access(&self) -> Access {
        let mut state = self.0.authority.0.lock();
        state.refresh();
        state.view(&self.0.grant)
    }

    pub fn live(&self) -> bool {
        self.0.grant.live()
    }

    /// After collaboration the same agent must keep naming a new
    /// capture, even when it is the sole controller again.
    pub fn requires_target(&self) -> bool {
        self.0.grant.require_target.load(Ordering::Acquire)
    }

    pub fn same_grant(&self, other: &Permit) -> bool {
        Arc::ptr_eq(&self.0.grant, &other.0.grant)
    }

    pub fn presence(&self) -> Presence {
        if self.0.channel == Channel::Native {
            self.0.grant.native.fetch_add(1, Ordering::AcqRel);
        } else {
            self.0.grant.watching.fetch_add(1, Ordering::AcqRel);
        }
        self.sync_presence();
        Presence {
            permit: self.clone(),
            scoped_only: false,
        }
    }

    /// An older installed primary can move a pointer and appear online.
    /// It cannot supervise a shared turn or keep one alive on its own.
    pub fn scoped_presence(&self) -> Presence {
        self.0.grant.scoped.fetch_add(1, Ordering::AcqRel);
        self.sync_presence();
        Presence {
            permit: self.clone(),
            scoped_only: true,
        }
    }

    fn sync_presence(&self) {
        let state = self.0.authority.0.lock();
        self.0.grant.sync_presence(&state.operators);
    }

    pub fn pause(&self, reason: PauseReason) {
        let mut state = self.0.authority.0.lock();
        let grant = &self.0.grant;
        if state.owner == Some(grant.id) || state.agents.iter().any(|g| g.id == grant.id) {
            state.pause(reason);
        }
    }

    /// Human input gets a new revision at admission, ahead of the
    /// ordinary input queue. No old agent work can cross this boundary.
    pub fn human_input(&self) -> Access {
        let mut state = self.0.authority.0.lock();
        state.refresh();
        let grant = &self.0.grant;
        if state.owner == Some(grant.id) && grant.live() {
            state.pause(PauseReason::Input);
        }
        state.view(grant)
    }

    /// Bind a queued native write, including its cleanup, to this turn.
    pub fn bind(&self, revision: u64) -> Option<Self> {
        let writing = self.writing()?;
        (writing.revision == revision).then(|| Self(self.0.clone(), Some(Arc::new(writing))))
    }

    pub fn writing(&self) -> Option<Writing> {
        let mut state = self.0.authority.0.lock();
        state.refresh();
        let grant = &self.0.grant;
        if !grant.live()
            || !state.view(grant).controls()
            || state.draining.is_some()
            || self.1.as_ref().is_some_and(|w| !w.current())
            || state.shared.is_some() && state.uncertain(grant)
        {
            return None;
        }
        grant.active.fetch_add(1, Ordering::AcqRel);
        state.turn.writers.fetch_add(1, Ordering::AcqRel);
        Some(Writing {
            grant: grant.clone(),
            turn: state.turn.clone(),
            revision: if grant.role == Role::Agent {
                state.turn_revision
            } else {
                state.revision
            },
        })
    }

    pub fn may_write(&self) -> bool {
        self.live() && self.access().controls() && self.1.as_ref().is_none_or(|w| w.current())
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
        let expiry = async {
            match grant.until {
                Some(until) => tokio::time::sleep_until(until.into()).await,
                None => std::future::pending().await,
            }
        };
        let turn = async {
            match &self.1 {
                Some(w) => w.turn.cancelled.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = grant.cancel.cancelled() => {}
            () = expiry => {}
            () = turn => {}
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
        wait_for_cleanup(retiring).await;
        authority.0.lock().command(grant, command)
    }
}

async fn wait_for_cleanup(retiring: Vec<Arc<Grant>>) {
    let _ = tokio::time::timeout(CLEANUP, async {
        for old in retiring {
            let drained = old.drained.notified();
            if old.pending() > 0 {
                drained.await;
            }
        }
    })
    .await;
}
