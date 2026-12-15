//! The computers agents may use: who each is, how it is reached, and a
//! driver of each, made when an agent first works it and kept for as long
//! as it is reached the same way.
//!
//! A computer is reached from either invitation ([`Reach`]): a `pbc1.`
//! names its computer service and carries its desktop's `pbd1.`; a `pbd1.`
//! alone implies the computer service of the same name, certificate and
//! token ([`computer_from_desktop`]), and where that does not answer, or is
//! not this desktop's, the agent works the remote desktop.
//!
//! `pb-mapper-computer-mcp` serves a fleet's tools to a model, and
//! `pb-mapper-computer-gateway` carries them over HTTP; the app also asks a
//! fleet directly, to test a computer or preview it.

use bytes::Bytes;
use pb_mapper_client::sdk::{Client, ConnectOptions, PathPolicy};
pub use pb_mapper_computer_agent::{AgentConnector, AgentProxy, Tier};
use pb_mapper_computer_agent::{Driver, Via};
use pb_mapper_computer_proto::{
    ComputerInvitation, Failure, FailureKind, HostInfo, ImageFormat, ScreenshotRequest,
    service_beside,
};
pub use pb_mapper_computer_sessions::SessionState;
use pb_mapper_computer_sessions::{Recovery, Sessions, unix_ms};
use pb_mapper_desktop_proto::{
    Invitation,
    access::{AdminCommand, Administration, Command, Receipt},
};
use pb_mapper_desktop_viewer::Viewer;
use serde::Serialize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long a check or a preview waits for each path.
const PROBE_WAIT: Duration = Duration::from_secs(30);
/// The longest side of the picture a check asks the remote desktop for.
const PROBE_SIZE: u32 = 320;
/// The most pixels a preview's picture may hold: an 8K screen's, and some.
const PREVIEW_PIXELS: u64 = 36_000_000;

/// The size the encoded picture `bytes` decodes to, JPEG or PNG. It is read
/// from the picture itself: a computer may say anything of what it sends,
/// and a few kilobytes can claim more pixels than memory holds.
fn picture_size(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if let Some(header) = bytes.strip_prefix(PNG) {
        // The first chunk is IHDR: length, type, then width and height.
        let side = |at: usize| Some(u32::from_be_bytes(header.get(at..at + 4)?.try_into().ok()?));
        return Some((side(8)?, side(12)?)).filter(|(width, height)| *width > 0 && *height > 0);
    }
    pb_mapper_computer_agent::jpeg_size(bytes)
}

/// Where a computer of the fleet comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// This computer, while it serves computer use itself.
    This,
    /// A computer the remote desktop remembers.
    Remembered,
    /// One added for agents, by its invitation.
    Added,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::This => "this",
            Self::Remembered => "remembered",
            Self::Added => "added",
        }
    }
}

/// A computer agents may use.
#[derive(Debug, Clone)]
pub struct Computer {
    /// What agents and the REST paths name it by; unique in the fleet.
    pub id: String,
    pub name: String,
    pub source: Source,
    /// Its computer service, when that invitation is known.
    pub computer: Option<ComputerInvitation>,
    /// Its remote desktop, when that invitation is known: the fallback, and
    /// the computer service it implies (`computer_from_desktop`).
    pub desktop: Option<Invitation>,
}

impl Computer {
    /// Whether its computer service's invitation is known.
    pub fn native(&self) -> bool {
        self.computer.is_some()
    }

    /// Whether its remote desktop's invitation is known.
    pub fn desktop_known(&self) -> bool {
        self.desktop.is_some()
            || self
                .computer
                .as_ref()
                .is_some_and(|computer| computer.desktop.is_some())
    }

    /// What reaching it takes: the same invitations make the same driver.
    fn reach(&self) -> (Option<String>, Option<String>) {
        (
            self.computer.as_ref().map(ComputerInvitation::encode),
            self.desktop.as_ref().map(Invitation::encode),
        )
    }

    /// A driver that tries its computer service, the one its desktop
    /// implies when only that is known, then its remote desktop. An implied
    /// service that refuses is not this desktop's, and the desktop serves.
    fn driver(
        &self,
        relay: &Relay,
        policy: PathPolicy,
        sessions: Sessions,
    ) -> Result<Driver, Failure> {
        let mut connect = relay.connect;
        if policy == PathPolicy::RelayOnly {
            connect.path = policy;
        }
        let implied = match (&self.computer, &self.desktop) {
            (None, Some(desktop)) => computer_from_desktop(desktop).ok(),
            _ => None,
        };
        let driver = Driver::with_sessions(
            relay.client.clone(),
            connect,
            self.computer.clone().or_else(|| implied.clone()),
            self.desktop.clone(),
            sessions,
        )?;
        Ok(if implied.is_some() {
            driver.implied()
        } else {
            driver
        })
    }
}

/// The computer service of the machine `desktop` shares: `computer:` and
/// the same name, under the same certificate and token, with `desktop` for
/// the fallback. A machine that serves no computer use answers through that
/// desktop alone.
pub fn computer_from_desktop(desktop: &Invitation) -> Result<ComputerInvitation, Failure> {
    let service = service_beside(&desktop.service).ok_or_else(|| {
        Failure::invalid(format!(
            "{} implies no computer service: its name is too long for one",
            desktop.service
        ))
    })?;
    Ok(ComputerInvitation {
        service,
        fingerprint: desktop.fingerprint,
        token: desktop.token_text(),
        desktop: Some(desktop.encode()),
    })
}

/// What a computer is added by: its computer service's invitation, or its
/// remote desktop's alone.
#[derive(Debug, Clone)]
pub enum Reach {
    Computer(ComputerInvitation),
    Desktop(Invitation),
}

impl Reach {
    /// Decode a computer (`pbc1.`), desktop (`pbd1.`) or agent (`pba1.`)
    /// invitation. Validate the desktop inside a computer invitation too.
    /// A paired owner credential cannot be added to the fleet.
    pub fn parse(text: &str) -> Result<Self, Failure> {
        let text = text.trim();
        if text.starts_with("pbc1.") {
            let computer = ComputerInvitation::decode(text)
                .map_err(|error| Failure::invalid(error.to_string()))?;
            if let Some(desktop) = computer.desktop.as_deref() {
                Invitation::decode(desktop).map_err(|error| {
                    Failure::invalid(format!("the desktop invitation inside: {error}"))
                })?;
            }
            return Ok(Self::Computer(computer));
        }
        Invitation::decode(text)
            .map(Self::Desktop)
            .map_err(|error| Failure::invalid(error.to_string()))
    }

    pub fn encode(&self) -> String {
        match self {
            Self::Computer(computer) => computer.encode(),
            Self::Desktop(desktop) => desktop.encode(),
        }
    }

    /// The machine it reaches: its name and its certificate's fingerprint.
    pub fn machine(&self) -> (&str, [u8; 32]) {
        match self {
            Self::Computer(computer) => (
                computer.service.trim_start_matches("computer:"),
                computer.fingerprint,
            ),
            Self::Desktop(desktop) => (
                desktop.service.trim_start_matches("desktop:"),
                desktop.fingerprint,
            ),
        }
    }

    /// Different host-issued agent grants have different lifetimes,
    /// sessions and participant numbers even on the same machine.
    pub fn same_controller(&self, other: &Self) -> bool {
        if self.machine() != other.machine() {
            return false;
        }
        let key = |reach: &Self| match reach {
            Self::Desktop(d) => (
                d.format() == pb_mapper_desktop_proto::invite::InvitationFormat::Agent,
                d.token_text(),
            ),
            Self::Computer(c) => (
                c.desktop
                    .as_deref()
                    .and_then(|text| Invitation::decode(text).ok())
                    .is_some_and(|d| {
                        d.format() == pb_mapper_desktop_proto::invite::InvitationFormat::Agent
                    }),
                c.token.clone(),
            ),
        };
        let (paired, token) = key(self);
        let (other_paired, other_token) = key(other);
        !(paired || other_paired) || token == other_token
    }

    /// The computer it reaches, listed as `id` and `name` from `source`.
    pub fn computer(self, id: String, name: String, source: Source) -> Computer {
        let (computer, desktop) = match self {
            Self::Computer(computer) => (Some(computer), None),
            Self::Desktop(desktop) => (None, Some(desktop)),
        };
        Computer {
            id,
            name,
            source,
            computer,
            desktop,
        }
    }
}

/// A computer as agents and the app list it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub id: String,
    pub name: String,
    pub source: Source,
    /// Its computer service's invitation is known.
    pub native: bool,
    /// Its remote desktop's invitation is known.
    pub desktop: bool,
    /// Agents hold a live connection to it now: to its computer service, or
    /// its remote desktop session.
    pub connected: bool,
}

/// A local observation. A changing age never counts as an inventory
/// change for callers comparing the underlying summaries.
#[derive(Clone, Debug, Serialize)]
pub struct Inventory {
    #[serde(flatten)]
    pub summary: Summary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Recovery>,
}

/// How a check found a computer's two paths.
#[derive(Debug, Clone)]
pub struct Check {
    pub observed_at: u64,
    /// The computer service: what it says of itself, or why it did not.
    pub native: Result<HostInfo, Failure>,
    /// The remote desktop: a picture came, or why not.
    pub desktop: Result<(), Failure>,
}

impl Check {
    /// The path an agent's next screenshot takes: the computer service,
    /// else the remote desktop; none when neither answers.
    pub fn path(&self) -> Option<Tier> {
        if self.native.is_ok() {
            Some(Tier::Native)
        } else if self.desktop.is_ok() {
            Some(Tier::Desktop)
        } else {
            None
        }
    }
}

/// A small picture of a computer's screen.
#[derive(Debug, Clone)]
pub struct Preview {
    pub observed_at: u64,
    pub age_ms: u64,
    pub format: ImageFormat,
    pub bytes: Bytes,
    pub width: u32,
    pub height: u32,
    pub tier: Tier,
}

#[derive(Clone)]
struct Relay {
    client: Client,
    connect: ConnectOptions,
}

struct Slot {
    sessions: Sessions,
    computer: Computer,
    policy: PathPolicy,
    driver: Option<Arc<Driver>>,
}

impl Slot {
    fn summary(&self) -> Summary {
        Summary {
            id: self.computer.id.clone(),
            name: self.computer.name.clone(),
            source: self.computer.source,
            native: self.computer.native(),
            desktop: self.computer.desktop_known(),
            connected: self
                .driver
                .as_ref()
                .is_some_and(|driver| driver.connected()),
        }
    }
}

const IDLE: Duration = Duration::from_secs(180);
const SWEEP: Duration = Duration::from_secs(30);

#[derive(Default)]
struct State {
    relay: Option<Relay>,
    slots: Vec<Slot>,
}

/// The computers agents may use, each with the driver an agent's calls go
/// through. A driver keeps the captures an agent points into and its
/// connections, so it lives as long as its computer is reached the same
/// way: a new relay or a new invitation makes another.
#[derive(Default)]
pub struct Fleet {
    sweepers: AtomicUsize,
    ssh_proxy: std::sync::OnceLock<Arc<AgentProxy>>,
    state: Mutex<State>,
}

fn no_relay() -> Failure {
    Failure::new(
        FailureKind::Unreachable,
        "no relay is configured: set the relay and its credential in pb-mapper first",
    )
}

/// The slot `computer` names: by id, else by its one name.
fn position(slots: &[Slot], computer: &str) -> Result<usize, Failure> {
    let computer = computer.trim();
    if let Some(at) = slots.iter().position(|slot| slot.computer.id == computer) {
        return Ok(at);
    }
    let mut named = slots
        .iter()
        .enumerate()
        .filter(|(_, slot)| slot.computer.name.trim().eq_ignore_ascii_case(computer))
        .map(|(at, _)| at);
    match (named.next(), named.next()) {
        (Some(at), None) => Ok(at),
        (Some(_), Some(_)) => Err(Failure::invalid(format!(
            "more than one computer is named {computer:?}: name it by its id from list_computers"
        ))),
        (None, _) => Err(Failure::not_found(format!(
            "no computer {computer:?}: list_computers lists them"
        ))),
    }
}

fn take_drivers(slots: &mut [Slot]) -> Vec<Arc<Driver>> {
    slots
        .iter_mut()
        .filter_map(|slot| slot.driver.take())
        .collect()
}

/// Let go of drivers no longer in the fleet: their remote desktop sessions
/// and idle connections close, and a call still running on one connects
/// nothing more.
async fn close(drivers: Vec<Arc<Driver>>) {
    for driver in drivers {
        driver.close().await;
    }
}

/// `work`, or a timeout once `PROBE_WAIT` passed.
async fn bounded<T>(work: impl Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
    tokio::time::timeout(PROBE_WAIT, work)
        .await
        .unwrap_or_else(|_| {
            Err(Failure::new(
                FailureKind::Timeout,
                format!("no answer within {} s", PROBE_WAIT.as_secs()),
            ))
        })
}

/// Only a paired owner can submit these. No MCP tool accepts them.
#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OwnerCommand {
    Control(Command),
    Admin(AdminCommand),
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum OwnerResult {
    Control(Receipt),
    Admin(Administration),
}

impl Fleet {
    /// Authenticate an owner independently, using the selected computer's
    /// service, certificate pin and path policy. Do not save the credential
    /// in the fleet, the driver's history or an agent session.
    pub async fn owner(
        &self,
        computer: &str,
        invitation: &str,
        command: OwnerCommand,
    ) -> Result<OwnerResult, Failure> {
        use pb_mapper_desktop_proto::invite::InvitationFormat;
        use pb_mapper_desktop_viewer::ConnectError;
        let refused = || {
            Failure::new(
                FailureKind::PermissionDenied,
                "a matching owner invitation is required",
            )
        };
        let owner = Invitation::decode_viewer(invitation).map_err(|_| refused())?;
        if owner.format() != InvitationFormat::Owner {
            return Err(refused());
        }
        let relay = {
            let state = self.state();
            let slot = &state.slots[position(&state.slots, computer)?];
            let mut relay = state.relay.clone().ok_or_else(no_relay)?;
            if slot.policy == PathPolicy::RelayOnly {
                relay.connect.path = slot.policy;
            }
            let matches = if let Some(desktop) = &slot.computer.desktop {
                owner.service == desktop.service && owner.fingerprint == desktop.fingerprint
            } else {
                slot.computer.computer.as_ref().is_some_and(|c| {
                    c.fingerprint == owner.fingerprint
                        && service_beside(&owner.service).as_ref() == Some(&c.service)
                })
            };
            if !matches {
                return Err(refused());
            }
            relay
        };
        let result = match command {
            OwnerCommand::Control(cmd) => Viewer::manage(&relay.client, &owner, relay.connect, cmd)
                .await
                .map(OwnerResult::Control),
            OwnerCommand::Admin(cmd) => {
                Viewer::administer(&relay.client, &owner, relay.connect, cmd)
                    .await
                    .map(OwnerResult::Admin)
            }
        };
        result.map_err(|e| match e {
            ConnectError::IdentityChanged | ConnectError::Denied => refused(),
            ConnectError::Busy | ConnectError::Room(_) => Failure::new(
                FailureKind::Busy,
                "the host did not accept the management connection",
            ),
            ConnectError::VersionMismatch | ConnectError::InvalidRequest => {
                Failure::unsupported("the host does not support this owner operation")
            }
            _ => Failure::new(
                FailureKind::OutcomeUnknown,
                "no reliable owner receipt, query the current operator list before continuing",
            ),
        })
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Called during app startup, before any computer is opened.
    pub fn attach_ssh_proxy(&self, proxy: Arc<AgentProxy>) {
        let _ = self.ssh_proxy.set(proxy);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reach computers through `client`, dialling as `connect` says, from
    /// now on. Drivers made before are closed; the next call makes them
    /// again.
    pub async fn set_relay(&self, client: Client, connect: ConnectOptions) {
        let dropped = {
            let mut state = self.state();
            state.relay = Some(Relay { client, connect });
            for slot in &mut state.slots {
                slot.sessions = Sessions::default();
            }
            take_drivers(&mut state.slots)
        };
        close(dropped).await;
    }

    /// Reach no computer: no relay is configured. Calls say so.
    pub async fn clear_relay(&self) {
        let dropped = {
            let mut state = self.state();
            state.relay = None;
            for slot in &mut state.slots {
                slot.sessions = Sessions::default();
            }
            take_drivers(&mut state.slots)
        };
        close(dropped).await;
    }

    /// The computers from now on, the first of each id. One reached as
    /// before keeps its driver, with its connections and the captures an
    /// agent points into; any other driver is closed.
    pub async fn replace(&self, computers: Vec<Computer>) {
        self.replace_with_policies(
            computers
                .into_iter()
                .map(|computer| (computer, PathPolicy::Auto)),
        )
        .await;
    }

    /// As [`Self::replace`], with each computer's own path restriction.
    /// Either the fleet or the computer can require relay-only service.
    pub async fn replace_with_policies(
        &self,
        computers: impl IntoIterator<Item = (Computer, PathPolicy)>,
    ) {
        let dropped = {
            let mut state = self.state();
            let mut old = std::mem::take(&mut state.slots);
            for (computer, policy) in computers {
                if state
                    .slots
                    .iter()
                    .any(|slot| slot.computer.id == computer.id)
                {
                    continue;
                }
                let reach = computer.reach();
                let previous = old
                    .iter_mut()
                    .find(|slot| slot.computer.id == computer.id && slot.computer.reach() == reach);
                let sessions = previous
                    .as_ref()
                    .map(|slot| slot.sessions.clone())
                    .unwrap_or_default();
                let driver = previous
                    .filter(|slot| slot.policy == policy)
                    .and_then(|slot| slot.driver.take());
                state.slots.push(Slot {
                    sessions,
                    computer,
                    policy,
                    driver,
                });
            }
            take_drivers(&mut old)
        };
        close(dropped).await;
    }

    /// Take the computer of `id` out, letting go of its driver; whether it
    /// was in. The others keep theirs.
    pub async fn remove(&self, id: &str) -> bool {
        let removed = {
            let mut state = self.state();
            let at = state.slots.iter().position(|slot| slot.computer.id == id);
            at.map(|at| state.slots.remove(at))
        };
        let Some(mut removed) = removed else {
            return false;
        };
        close(removed.driver.take().into_iter().collect()).await;
        true
    }

    /// Register an existing human viewer only for the exact same invitation
    /// on this relay. Repeated refreshes do not register it twice.
    pub fn observe_viewer(&self, namespace: u64, invitation: &Invitation, viewer: &Arc<Viewer>) {
        let target = invitation.encode();
        let state = self.state();
        if !state
            .relay
            .as_ref()
            .is_some_and(|r| r.client.credential_namespace() == namespace)
        {
            return;
        }
        for slot in &state.slots {
            let desktop = slot.computer.desktop.as_ref().map(Invitation::encode);
            let embedded = slot
                .computer
                .computer
                .as_ref()
                .and_then(|c| c.desktop.as_deref());
            if desktop.as_deref().or(embedded) == Some(&target) {
                slot.sessions.desktop(viewer, false);
            }
        }
    }

    /// No dial, probe, driver creation, control request or lease renewal.
    pub fn session_state(&self, computer: &str) -> Result<SessionState, Failure> {
        let (sessions, driver) = {
            let state = self.state();
            let slot = &state.slots[position(&state.slots, computer)?];
            (slot.sessions.clone(), slot.driver.clone())
        };
        let mut snapshot = sessions.snapshot();
        snapshot.recovery = driver.map(|driver| driver.recovery(self.idle_policy()));
        Ok(snapshot)
    }

    pub fn list(&self) -> Vec<Summary> {
        self.state().slots.iter().map(Slot::summary).collect()
    }

    /// A cheap local read. No capture, session renewal or network probe.
    pub fn inventory(&self) -> Vec<Inventory> {
        let policy = self.idle_policy();
        self.state()
            .slots
            .iter()
            .map(|slot| Inventory {
                summary: slot.summary(),
                recovery: slot.driver.as_ref().map(|d| d.recovery(policy)),
            })
            .collect()
    }

    /// Inspect an existing driver's local records without opening a
    /// connection, allocating a new driver or renewing its idle lease.
    pub fn active_driver(&self, computer: &str) -> Result<Option<Arc<Driver>>, Failure> {
        let state = self.state();
        let at = position(&state.slots, computer)?;
        Ok(state.slots[at].driver.clone())
    }

    /// The driver of the computer `computer` names, by id or by name, made
    /// now if no agent worked it yet. Making one connects nothing.
    pub fn driver(&self, computer: &str) -> Result<Arc<Driver>, Failure> {
        let mut state = self.state();
        let at = position(&state.slots, computer)?;
        let relay = state.relay.clone();
        let slot = state
            .slots
            .get_mut(at)
            .ok_or_else(|| Failure::not_found("the computer left the fleet"))?;
        if let Some(driver) = &slot.driver {
            return Ok(Arc::clone(driver));
        }
        let mut driver = slot.computer.driver(
            &relay.ok_or_else(no_relay)?,
            slot.policy,
            slot.sessions.clone(),
        )?;
        if let Some(proxy) = self.ssh_proxy.get() {
            driver = driver.with_ssh_proxy(proxy.clone());
        }
        let driver = Arc::new(driver);
        slot.driver = Some(Arc::clone(&driver));
        Ok(driver)
    }

    /// A driver of its own for one look at `computer`: it shares no
    /// capture, connection or session with the agents', and is closed after.
    fn probe(&self, computer: &str) -> Result<Driver, Failure> {
        let state = self.state();
        let at = position(&state.slots, computer)?;
        let relay = state.relay.as_ref().ok_or_else(no_relay)?;
        let slot = state
            .slots
            .get(at)
            .ok_or_else(|| Failure::not_found("the computer left the fleet"))?;
        slot.computer
            .driver(relay, slot.policy, Sessions::default())
    }

    /// Connect to `computer` both ways and say which path works: the
    /// computer service's own account of itself, and a picture from its
    /// remote desktop.
    pub async fn check(&self, computer: &str) -> Result<Check, Failure> {
        let driver = self.probe(computer)?;
        let native = bounded(driver.info());
        let desktop = async {
            if !driver.has_desktop() {
                return Err(Failure::unsupported(
                    "no remote desktop invitation is known for this computer",
                ));
            }
            let request = ScreenshotRequest {
                max_size: Some(PROBE_SIZE),
                format: ImageFormat::Jpeg,
                ..Default::default()
            };
            bounded(driver.screenshot(request, Via::Desktop))
                .await
                .map(drop)
        };
        let (native, desktop) = tokio::join!(native, desktop);
        driver.close().await;
        Ok(Check {
            observed_at: unix_ms(),
            native,
            desktop,
        })
    }

    /// A picture of `computer`'s screen, its longest side at most
    /// `max_size` where the computer service takes it; the remote desktop
    /// sends its pictures at the size its session has.
    pub async fn preview(&self, computer: &str, max_size: u32) -> Result<Preview, Failure> {
        let driver = self.probe(computer)?;
        let request = ScreenshotRequest {
            max_size: Some(max_size.max(1)),
            format: ImageFormat::Jpeg,
            quality: Some(70),
            ..Default::default()
        };
        let shot = bounded(driver.screenshot(request, Via::Auto)).await;
        driver.close().await;
        let shot = shot?;
        let (width, height) = picture_size(&shot.bytes)
            .filter(|(width, height)| u64::from(*width) * u64::from(*height) <= PREVIEW_PIXELS)
            .ok_or_else(|| Failure::failed("the computer sent no picture a preview can show"))?;
        Ok(Preview {
            observed_at: shot.observed_at,
            age_ms: unix_ms().saturating_sub(shot.observed_at),
            format: shot.format,
            bytes: shot.bytes,
            width,
            height,
            tier: shot.tier,
        })
    }

    /// Close every driver's remote desktop session and let its connections
    /// go; the computers stay, reached again when next worked.
    pub async fn close(&self) {
        let dropped = take_drivers(&mut self.state().slots);
        close(dropped).await;
    }

    fn idle_policy(&self) -> Option<(Duration, Duration)> {
        (self.sweepers.load(Ordering::Relaxed) > 0).then_some((IDLE, SWEEP))
    }

    /// Run while serving a gateway. Dropping the future also withdraws
    /// the idle estimates shown by the local inventory.
    pub async fn sweep_idle(&self) {
        struct Running<'a>(&'a AtomicUsize);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
        self.sweepers.fetch_add(1, Ordering::Relaxed);
        let _running = Running(&self.sweepers);
        let mut sweep = tokio::time::interval(SWEEP);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            sweep.tick().await;
            self.release_idle(IDLE).await;
        }
    }

    /// Let go of what no agent's call used for `idle`: a remote desktop
    /// session streams, and holds input control once a call took it, for as
    /// long as it is open, and an agent that left says nothing. The drivers
    /// stay with their action receipts. A released GUI session requires
    /// a new observation before input.
    pub async fn release_idle(&self, idle: Duration) {
        let drivers: Vec<Arc<Driver>> = self
            .state()
            .slots
            .iter()
            .filter_map(|slot| slot.driver.clone())
            .collect();
        for driver in drivers {
            driver.release_idle(idle).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop(name: &str, token: u8) -> Invitation {
        let invitation = Invitation::new(format!("desktop:{name}"), b"certificate", [token; 32]);
        invitation.unwrap()
    }

    /// A desktop's machine is reached by its computer service first: same
    /// name, certificate and token, the desktop inside for the fallback.
    #[test]
    fn a_desktop_invitation_implies_its_computer_service() {
        let office = desktop("office", 7);
        let computer = computer_from_desktop(&office).unwrap();
        assert_eq!(computer.service, "computer:office");
        assert_eq!(computer.fingerprint, office.fingerprint);
        assert_eq!(computer.token, office.token_text());
        assert_eq!(computer.desktop.as_deref(), Some(office.encode().as_str()));
        // The longest desktop name has no computer service to match.
        let long = desktop(&"a".repeat(120), 7);
        assert_eq!(
            computer_from_desktop(&long).unwrap_err().kind,
            FailureKind::InvalidRequest
        );
    }
}

#[cfg(test)]
mod sessions;
