//! Explicitly authorized hosting owned by the installed Windows service.
//! The UI is a management client; closing it does not own or stop this host.
use super::{Configuration, ipc, os, pipe};
use crate::{HostStatus, Result, error};
use pb_mapper_client::sdk::RelayTransport;
use pb_mapper_desktop_access::{ControlLimits, Outcome, Role, Roster};
use serde::{Deserialize, Serialize};

const PIPE: &str = r"\\.\pipe\pb-mapper.desktop-background.v17";
const _: () = assert!(
    super::names_protocol(PIPE, super::HELPER_PROTOCOL),
    "the background pipe's name ends in .v and HELPER_PROTOCOL"
);
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
const FILE_NAME: &str = "background-host.dpapi";
const REVOKED_MARKER: &str = "background-host.revoked";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub service: String,
    pub display_id: u32,
    /// The display's device name (`\\.\DISPLAY1`), which finds it again
    /// when its id went stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_device: Option<String>,
    pub allow_control: bool,
    #[serde(default, skip_serializing_if = "default_limits")]
    pub control_limits: ControlLimits,
    /// On when a saved grant does not say, as every path defaults: LAN
    /// first, then direct, then the relay.
    #[serde(default = "allow_direct_by_default")]
    pub allow_direct: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_awake: bool,
    pub auto_start: bool,
}
fn default_limits(value: &ControlLimits) -> bool {
    *value == ControlLimits::default()
}
fn allow_direct_by_default() -> bool {
    true
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub server: String,
    pub credential: String,
    pub relay_transport: RelayTransport,
    pub settings: Settings,
    /// The host's `HostOptions::lan_first`, as the application's setting
    /// was when sharing started. Written only when off, so a grant saved
    /// with the default stays readable by a helper from before it.
    #[serde(default = "lan_first_by_default", skip_serializing_if = "is_true")]
    pub lan_first: bool,
}
fn lan_first_by_default() -> bool {
    true
}
fn is_true(value: &bool) -> bool {
    *value
}
impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            server,
            credential: _,
            relay_transport,
            settings,
            lan_first,
        } = self;
        f.debug_struct("Options")
            .field("server", server)
            .field("credential", &"[redacted]")
            .field("relay_transport", relay_transport)
            .field("settings", settings)
            .field("lan_first", lan_first)
            .finish()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub configured: bool,
    pub paired: bool,
    /// Direct local replies are discarded before caching any status.
    pub control: Option<ControlReply>,
    pub enabled: bool,
    pub host: Option<HostStatus>,
    /// Returned only to the approved local application, never written to logs.
    pub invitation: Option<String>,
    pub settings: Option<Settings>,
    pub server: Option<String>,
    pub namespace: Option<u64>,
    pub message: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlReply {
    Issued {
        invitation: String,
        participant: Option<u32>,
    },
    Operators {
        run: String,
        roster: Roster,
    },
    Revoked {
        outcome: Outcome,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Configure {
        options: Options,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity: Option<crate::HostIdentity>,
    },
    // Struct variants throughout: serde ignores extra fields on an internally
    // tagged unit variant, which would undo `deny_unknown_fields`.
    Status {},
    Pair {},
    Issue {
        role: Role,
        manager: bool,
    },
    Operators {},
    SetLimits {
        limits: ControlLimits,
    },
    RevokeAgent {
        run: String,
        participant: u32,
    },
    /// The saved grant started again with the relay it was saved with. The
    /// application no longer sends it, since a resume configures from its
    /// current settings, but it stays part of `HELPER_PROTOCOL`'s pipe.
    Start {},
    Stop {},
    /// End the connected viewer's session; hosting continues.
    EndSession {},
    RevokeScope {
        server: String,
        namespace: Option<u64>,
    },
    SetKeepAwake {
        enabled: bool,
    },
    Permission {
        allow_control: bool,
    },
    /// Put back the display mode a viewer changed.
    RestoreDisplayMode {},
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    snapshot: Option<Snapshot>,
    error: Option<String>,
}

/// The installation a readiness check read and verified when it found the
/// helper ready: what [`status_of`] asks the service with, so that one
/// refresh checks the installation once. One call spends it; a later call
/// checks again.
pub struct Ready(Configuration);

/// The helper's [`Status`](super::Status), without the update check, which
/// readiness never reads, and, when it is ready, what [`status_of`] needs:
/// a refresh that reads both checks the installation and the service once.
/// It blocks on the file system and the service control manager.
pub fn readiness() -> (super::Status, Option<Ready>) {
    let (status, config) = super::readiness::assess(false);
    let ready = config.filter(|_| status.not_ready().is_none()).map(Ready);
    (status, ready)
}

/// [`status`], asked with what [`readiness`] found just before. The pipe's
/// server is still verified as the running service's protected image.
pub async fn status_of(ready: Ready) -> Result<Snapshot> {
    call_with(ready, Command::Status {}).await
}

async fn call(command: Command) -> Result<Snapshot> {
    let (status, ready) = readiness();
    status.ensure_ready()?;
    let ready =
        ready.ok_or_else(|| error("Windows desktop service installation could not be read"))?;
    call_with(ready, command).await
}

async fn call_with(ready: Ready, command: Command) -> Result<Snapshot> {
    let Ready(config) = ready;
    let mut pipe = pipe::connect(PIPE)?;
    os::verify_server(&pipe, &config.helper_executable, None)?;
    tokio::time::timeout(CALL_TIMEOUT, async {
        ipc::write_json(&mut pipe, &command).await?;
        let response: Response = ipc::read_json(&mut pipe).await?;
        match (response.snapshot, response.error) {
            (_, Some(message)) => Err(error(message)),
            (Some(snapshot), None) if valid_reply(&command, &snapshot) => Ok(snapshot),
            _ => Err(error("Invalid background service response")),
        }
    })
    .await
    .map_err(error)?
}

/// Save explicit machine-service authorization and begin connecting. Network
/// readiness is asynchronous and visible through [`status`]. Validation or
/// storage failure leaves the previous configuration and host untouched.
pub async fn configure(options: Options) -> Result<Snapshot> {
    call(Command::Configure {
        options,
        identity: None,
    })
    .await
}
/// Transfer a local host into service ownership without changing its invitation.
/// An existing service identity for the same scope always wins: stale application
/// storage must never replace an established service-owned grant.
pub async fn configure_with_identity(
    options: Options,
    identity: crate::HostIdentity,
) -> Result<Snapshot> {
    call(Command::Configure {
        options,
        identity: Some(identity),
    })
    .await
}
/// Replace the existing grant with an observer invitation. This explicit
/// local operation retires all legacy access before any new roles exist.
pub async fn pair() -> Result<Snapshot> {
    call(Command::Pair {}).await
}

fn valid_reply(command: &Command, snapshot: &Snapshot) -> bool {
    if snapshot
        .settings
        .as_ref()
        .is_some_and(|s| !s.control_limits.valid())
    {
        return false;
    }
    match (command, &snapshot.control) {
        (
            Command::Issue { role, manager },
            Some(ControlReply::Issued {
                invitation,
                participant,
            }),
        ) => {
            (!manager || *role == Role::Owner)
                && participant.is_some_and(|id| id > 0) == (*role == Role::Agent)
                && *participant != Some(0)
                && crate::Invitation::decode_viewer(invitation).is_ok_and(|parsed| {
                    parsed.format()
                        == match role {
                            Role::Owner => crate::InvitationFormat::Owner,
                            Role::Agent => crate::InvitationFormat::Agent,
                            Role::Observer => crate::InvitationFormat::Pbd1,
                        }
                })
        }
        (
            Command::Operators {} | Command::SetLimits { .. },
            Some(ControlReply::Operators { run, roster }),
        ) => valid_run(run) && roster.valid(),
        (Command::RevokeAgent { .. }, Some(ControlReply::Revoked { outcome })) => {
            matches!(
                outcome,
                Outcome::Applied | Outcome::Pending | Outcome::Unconfirmed
            )
        }
        (
            Command::Issue { .. }
            | Command::Operators {}
            | Command::SetLimits { .. }
            | Command::RevokeAgent { .. },
            _,
        ) => false,
        (_, reply) => reply.is_none(),
    }
}

fn valid_run(run: &str) -> bool {
    run.len() == 43
        && run
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub async fn issue(role: Role) -> Result<String> {
    Ok(issue_numbered(role, false).await?.1)
}

pub async fn issue_numbered(role: Role, manager: bool) -> Result<(Option<u32>, String)> {
    if manager && role != Role::Owner {
        return Err(error("manager authority requires an owner"));
    }
    let Some(ControlReply::Issued {
        invitation,
        participant,
    }) = call(Command::Issue { role, manager }).await?.control
    else {
        return Err(error("no invitation issued"));
    };
    Ok((participant, invitation))
}

pub async fn operators(limits: Option<ControlLimits>) -> Result<(String, Roster)> {
    let command = match limits {
        Some(limits) if limits.valid() => Command::SetLimits { limits },
        Some(_) => return Err(error("invalid control limits")),
        None => Command::Operators {},
    };
    let Some(ControlReply::Operators { run, roster }) = call(command).await?.control else {
        return Err(error("no operator information"));
    };
    Ok((run, roster))
}

pub async fn revoke_agent(run: String, participant: u32) -> Result<Outcome> {
    if !valid_run(&run) || participant == 0 {
        return Err(error("invalid operator"));
    }
    let Some(ControlReply::Revoked { outcome }) = call(Command::RevokeAgent { run, participant })
        .await?
        .control
    else {
        return Err(error("no revocation result"));
    };
    Ok(outcome)
}

pub async fn status() -> Result<Snapshot> {
    call(Command::Status {}).await
}
/// Whether the service under `root` keeps a background grant: its file
/// exists, with no revocation pending. What the grant holds is private to
/// SYSTEM and administrators, but that it exists is not, so the app can tell
/// without asking a service it cannot ask: another build's, on another
/// protocol's pipes, or one serving another copy of the app.
pub(super) fn saved_in(root: &std::path::Path) -> std::io::Result<bool> {
    Ok(root.join(FILE_NAME).try_exists()? && !root.join(REVOKED_MARKER).try_exists()?)
}
/// Disconnect the viewer; the background host keeps sharing.
pub async fn end_session() -> Result<Snapshot> {
    call(Command::EndSession {}).await
}
/// Stop active hosting and disable automatic startup, retaining the invitation.
pub async fn stop() -> Result<Snapshot> {
    call(Command::Stop {}).await
}
/// Revoke the current application's relay scope, including a just-completed
/// handoff that its UI has not observed. The service checks the scope atomically.
/// Older helpers reject this operation; never fall back to unscoped revocation.
pub async fn revoke_scope(server: String, namespace: Option<u64>) -> Result<Snapshot> {
    let helper = super::readiness::status_with(false);
    if !helper.installed || helper.startup_disabled {
        let root = os::install_root()?;
        // An absent/stopped helper with no durable grant has nothing to revoke.
        // A leftover authorization or failed-revocation marker requires the
        // service, even when this application has never observed it running.
        if !root.join(FILE_NAME).try_exists()? && !root.join(REVOKED_MARKER).try_exists()? {
            return Ok(Snapshot::default());
        }
    }
    call(Command::RevokeScope { server, namespace }).await
}
/// Update the power preference of an existing grant without restarting its host.
pub async fn set_keep_awake(ready: Ready, enabled: bool) -> Result<Snapshot> {
    call_with(ready, Command::SetKeepAwake { enabled }).await
}

pub async fn set_control_allowed(allow_control: bool) -> Result<Snapshot> {
    call(Command::Permission { allow_control }).await
}
/// Put back the display mode a viewer of the background host changed.
pub async fn restore_display_mode() -> Result<Snapshot> {
    call(Command::RestoreDisplayMode {}).await
}

#[cfg(feature = "windows-helper")]
mod service;
#[cfg(feature = "windows-helper")]
mod storage;
#[cfg(feature = "windows-helper")]
pub(super) use {service::run, storage::revoke_installation};
