//! The negotiated desktop control scope. An owner command travels over
//! its own authenticated connection without opening a video slot.
use serde::{Deserialize, Serialize};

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
