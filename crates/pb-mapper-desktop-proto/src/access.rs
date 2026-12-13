//! The negotiated desktop control scope. An owner command travels over
//! its own authenticated connection without opening a video slot.
use crate::activity::{Activity, Position};
use serde::{Deserialize, Serialize};

/// A desktop still has four video/still seats. Native agents may share
/// the same control pool without occupying a desktop seat.
pub const MAX_OPERATORS: u8 = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlLimits {
    pub total: u8,
    pub humans: u8,
    pub agents: u8,
}

impl Default for ControlLimits {
    fn default() -> Self {
        Self {
            total: 4,
            humans: 4,
            agents: 4,
        }
    }
}

impl ControlLimits {
    /// A human can always take over. Zero agents disables new agent
    /// control. Each role is additionally subject to the combined cap.
    pub fn valid(self) -> bool {
        (1..=MAX_OPERATORS).contains(&self.total)
            && (1..=crate::protocol::MAX_VIEWERS as u8).contains(&self.humans)
            && self.agents <= MAX_OPERATORS
    }

    pub fn fits(self, humans: usize, agents: usize) -> bool {
        self.valid()
            && humans <= usize::from(self.humans)
            && agents <= usize::from(self.agents)
            && humans + agents <= usize::from(self.total)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorKind {
    Human,
    Agent,
}

/// Identity numbers are unique within a sharing run. A position stays
/// visible between operations. The action tag has its own shorter clock.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operator {
    pub participant: u32,
    pub kind: OperatorKind,
    pub owner: bool,
    pub connected: bool,
    pub position: Option<Position>,
    pub activity: Option<Activity>,
}

/// Only opaque host-assigned identities, never credentials or text.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roster {
    pub seq: u64,
    pub limits: ControlLimits,
    pub operators: Vec<Operator>,
}

/// The viewer's number is omitted for a read-only or as-yet
/// unregistered connection. A spectator never receives a grant here.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorView {
    pub me: Option<u32>,
    pub roster: Roster,
}

impl OperatorView {
    /// Age the action hints against the local monotonic clock. The
    /// pointer itself remains visible between actions.
    pub fn age(&mut self, received: std::time::Instant, now: std::time::Instant) {
        for member in &mut self.roster.operators {
            member.activity = member
                .activity
                .and_then(|a| crate::activity::Sample::received(a, received).current(now));
        }
    }

    pub fn valid(&self) -> bool {
        self.roster.valid()
            && self.me.is_none_or(|id| {
                id != 0 && self.roster.operators.iter().any(|m| m.participant == id)
            })
    }
}

impl Roster {
    pub fn valid(&self) -> bool {
        if self.operators.len() > usize::from(MAX_OPERATORS) {
            return false;
        }
        let agents = self
            .operators
            .iter()
            .filter(|m| m.kind == OperatorKind::Agent)
            .count();
        self.limits.fits(self.operators.len() - agents, agents)
            && self.operators.iter().enumerate().all(|(i, m)| {
                m.participant != 0
                    && !self.operators[..i]
                        .iter()
                        .any(|prev| prev.participant == m.participant)
                    && (!m.owner || m.kind == OperatorKind::Human)
                    && (m.connected || (m.position.is_none() && m.activity.is_none()))
                    && m.position.is_none_or(|p| p.x < p.width && p.y < p.height)
                    && m.activity.is_none_or(|a| {
                        a.participant == Some(m.participant)
                            && a.seq != 0
                            && a.position == m.position
                    })
            })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Observer,
    Owner,
    Agent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Watching,
    Agent,
    Stopping,
    Owner,
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCounts {
    pub completed: u32,
    pub cancelled: u32,
    pub unconfirmed: u32,
}

/// Why the agent needs human confirmation. These are facts observed
/// at the serving computer, never guesses from an unavailable frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    Owner,
    Input,
    Expired,
    Disconnected,
    Network,
    Display,
    SecureDesktop,
    Focus,
    Confirmation,
    Cleanup,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collaboration {
    pub remaining_secs: u32,
    pub paused: Option<PauseReason>,
    /// Previous inputs are being released. The next turn cannot start yet.
    pub draining: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration: Option<Collaboration>,
    /// Only an owner receives these totals, never command text or output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<TaskCounts>,
    pub revision: u64,
    pub role: Role,
    pub participant: u32,
    pub phase: Phase,
    pub owner: Option<u32>,
    pub agent: Option<u32>,
    pub outstanding: u32,
    pub expires_in_secs: u32,
}

impl Access {
    pub fn controls(self) -> bool {
        match self.role {
            Role::Owner => {
                self.owner == Some(self.participant)
                    && (self.phase == Phase::Owner
                        || (self.phase == Phase::Agent && self.collaboration.is_some()))
            }
            Role::Agent => self.phase == Phase::Agent && self.agent == Some(self.participant),
            Role::Observer => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Status,
    /// Read status including collaboration on a negotiated connection.
    SharedStatus,
    TakeOver,
    Release,
    /// Start or renew one explicitly timed collaboration. This cancels
    /// the previous turn's commands, jobs and forwarded connections.
    Share {
        seconds: u32,
    },
    Pause,
    Resume,
    /// End collaboration and leave control with the invited agent.
    HandOver,
}

impl Action {
    pub fn needs_collaboration(self) -> bool {
        matches!(
            self,
            Self::SharedStatus | Self::Share { .. } | Self::Pause | Self::Resume | Self::HandOver
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub action: Action,
    pub expected: u64,
    pub request: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Current,
    Applied,
    Pending,
    Conflict,
    Denied,
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub request: u64,
    pub outcome: Outcome,
    pub access: Access,
}

/// Owner-only operations on the live operator pool. Changing limits or
/// inviting another agent requires a locally issued manager permission.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum AdminAction {
    Status,
    SetLimits { limits: ControlLimits },
    InviteAgent,
    RevokeAgent { participant: u32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminCommand {
    pub action: AdminAction,
    pub expected: u64,
    pub request: u64,
}

impl AdminCommand {
    pub const STATUS: Self = Self {
        action: AdminAction::Status,
        expected: 0,
        request: 0,
    };
}

/// The invitation is returned once, in the successful reply to InviteAgent.
/// A lost reply requires a new status check and selective revocation.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Administration {
    pub request: u64,
    pub outcome: Outcome,
    pub access: Access,
    pub roster: Roster,
    pub manager: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participant: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invitation: Option<String>,
}

impl std::fmt::Debug for Administration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Administration")
            .field("request", &self.request)
            .field("outcome", &self.outcome)
            .field("access", &self.access)
            .field("roster", &self.roster)
            .field("manager", &self.manager)
            .field("participant", &self.participant)
            .finish_non_exhaustive()
    }
}
