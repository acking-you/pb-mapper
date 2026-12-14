//! A desktop host: its lifecycle, status and the display-mode restore retry.
//! Its sessions share a room (`room`), which the acceptor fills.

mod acceptor;
mod builder;
mod room;
#[cfg(test)]
mod tests;

use self::acceptor::Acceptor;
use self::builder::Launched;
pub use self::builder::{Access, Custom, DisplaySelection, HostBuilder, HostOptions, Native};
use self::room::Room;
use crate::{
    DesktopKind, Display, HostPath, HostState, HostStatus, HostViewer, Invitation, ModeList,
    Result, VideoCodec, VideoLimits, error,
    launch::{Launch, Recovery},
    platform,
    protocol::{
        MAX_VIEWERS, PeerColor, PeerSlot, RateModel, RejectReason, SessionState, StopReason,
    },
    qos::ClosingRate,
    security::HostIdentity,
    session::{Session, stop_message},
    shared::Policy,
    watch::{ChangeSignal, HostChanges},
    worker::{RoomShared, RoomSlotConfig, WorkerExit, WorkerHandle},
};
use parking_lot::Mutex;
use pb_mapper_client::sdk::{
    Client, CongestionControl, RegisterOptions, RegisterRequest, Registration, Transport,
    TunnelMetrics, TunnelMetricsStream,
};
use pb_mapper_core::timeout::RetryBackoff;
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

pub(crate) use crate::protocol::BACKEND_ANSWER_WAIT;

/// How soon a display mode a session could not put back is tried again
/// while no session is live; each try that leaves it doubles the wait, up to
/// `RESTORE_RETRY_MAX`.
const RESTORE_RETRY: Duration = Duration::from_secs(2);
const RESTORE_RETRY_MAX: Duration = Duration::from_secs(60);
const _: () = assert!(
    !RESTORE_RETRY.is_zero() && RESTORE_RETRY.as_nanos() <= RESTORE_RETRY_MAX.as_nanos(),
    "RetryBackoff::new's preconditions: the retry backs off from RESTORE_RETRY up to the cap"
);
/// What the host's end of a direct QUIC session sends its video under.
/// Still Cubic: BBR, measured on loopback with the receipts setting the rate
/// (docs/benchmarks/2026-11-24-host-direct-bbr), kept the rate and cut the
/// keyframe wait on paths with random loss, where Cubic's cut on every loss
/// held the video to a fraction of it, but lost more packets behind a
/// policer and kept the keyframe waiting longer there: its window grew to
/// megabytes, so quinn's pacing, which follows the window, no longer held a
/// burst back. A viewer's end, relayed sessions and direct TCP keep their
/// own controllers.
pub(crate) const VIDEO_CONGESTION: CongestionControl = CongestionControl::Cubic;

/// What a host's status reads, shared with its acceptor.
struct Shared {
    exchange: Arc<pb_mapper_exchange::Slot>,
    policy: Arc<Policy>,
    /// What sessions list when their backend did not describe itself.
    fallback: Vec<String>,
    /// Active multi-viewer room, while at least one viewer is connected.
    room: Mutex<Option<Arc<Room>>>,
    stopped: AtomicBool,
    registration: Registration,
    /// The display-mode journal may name a display to put back, which the
    /// host-lived retry replays while no session is live.
    restore_pending: AtomicBool,
    /// Wakes that retry at once.
    restore: tokio::sync::Notify,
    /// Bumped wherever `status` may now read otherwise: see
    /// [`Host::changes`].
    changes: ChangeSignal,
    /// Where the last session its transport ended left its rate: the next
    /// session of its preset that opens a room, within `qos::START_MEMORY`,
    /// starts no higher. Kept here rather than in a room, which ends with
    /// its last viewer.
    closing_rate: Mutex<Option<ClosingRate>>,
}

/// The SHA-256 digest of a pair's ticket: what the room keeps of it.
pub(super) type TicketDigest = [u8; 32];

/// The digest a ticket is kept and compared as, so a comparison takes as
/// long whatever was presented.
pub(super) fn ticket_digest(ticket: &str) -> TicketDigest {
    let digest = ring::digest::digest(&ring::digest::SHA256, ticket.as_bytes());
    let mut kept = [0; 32];
    kept.copy_from_slice(digest.as_ref());
    kept
}

pub struct Host {
    run: String,
    // A local policy change spans the authority, desktop policy and
    // stop token. End-session must never restore a concurrent withdrawal.
    policy_update: Mutex<()>,
    invitation: Invitation,
    identity: HostIdentity,
    options: HostOptions,
    client: Client,
    launch: Arc<dyn Launch>,
    /// The platform's own source, which a restart builds again for the
    /// options it restarts with.
    native: bool,
    admission: Option<Arc<dyn crate::ControlAdmission>>,
    shared: Arc<Shared>,
    cancel: CancellationToken,
    /// The status a finished stop left, for watches that outlive the host;
    /// dropped with the host, which ends them too.
    last: tokio::sync::watch::Sender<Option<HostStatus>>,
    join: AsyncMutex<Option<tokio::task::JoinHandle<()>>>,
    /// The display-mode restore retry, when the launcher journals; it ends
    /// on `cancel`, and dropping the host aborts it.
    restore: Option<tokio::task::JoinHandle<()>>,
    /// The loopback listener the registration forwards to, which a test
    /// dials over a path of its own.
    listening: SocketAddr,
}
impl Host {
    pub fn builder(options: HostOptions) -> HostBuilder {
        HostBuilder {
            options,
            identity: None,
            admission: None,
            source: Native,
        }
    }
    /// `Host::builder(options).start(client)`: the platform's own capture,
    /// under a new identity.
    pub async fn start(client: &Client, options: HostOptions) -> Result<Self> {
        Self::builder(options).start(client).await
    }
    async fn launch(client: &Client, builder: HostBuilder<Launched>) -> Result<Self> {
        let HostBuilder {
            options,
            identity,
            admission,
            source: Launched { launch, native },
        } = builder;
        if !crate::valid_service(&options.service) {
            return Err(error(
                "desktop service must start with desktop: and contain at most 128 ASCII letters, numbers, periods, hyphens, underscores or colons",
            ));
        }
        let mut identity = match identity {
            Some(identity) => identity,
            None => HostIdentity::generate()?,
        };
        let run = crate::security::secret()?;
        identity.begin_sharing(options.allow_control);
        identity.operators().set_limits(options.control_limits)?;
        let tls = identity.acceptor()?;
        let invitation = identity.invitation(options.service.clone())?;
        let listener = pb_mapper_core::listener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        let listening = listener.local_addr()?;
        // The video goes out on direct QUIC under VIDEO_CONGESTION.
        let congestion = options.sender_congestion();
        let registration = client
            .register_with_sender_congestion(
                RegisterRequest {
                    key: options.service.clone(),
                    local_addr: listening.to_string(),
                    transport: Transport::Tcp,
                    codec: true,
                    force_namespace: false,
                },
                RegisterOptions {
                    allow_direct: options.allow_direct,
                    lan_first: options.lan_first,
                    lan_tcp: options.lan_tcp,
                    ..Default::default()
                },
                congestion,
            )
            .await
            .map_err(io::Error::other)?;
        if let Err(failure) = registration
            .wait_ready_timeout(Duration::from_secs(15))
            .await
        {
            let diagnostic = registration.diagnostics();
            let relay = client.relay_diagnostics().await;
            return Err(error(format!(
                "Desktop registration failed: {failure}; carrier={:?}, phase={}, failure={}, attempts={}{}",
                diagnostic.relay_transport,
                diagnostic.last_attempt_phase.as_str(),
                diagnostic
                    .last_failure
                    .map_or("none", |reason| reason.as_str()),
                diagnostic.attempts,
                relay
                    .last_error
                    .map_or(String::new(), |detail| format!("; {detail}")),
            )));
        }
        let shared = Arc::new(Shared {
            exchange: Default::default(),
            policy: Arc::new(Policy::new(
                options.allow_control,
                identity.activity().clone(),
                identity.operators().clone(),
            )),
            fallback: launch.fallback_caps().values(),
            room: Mutex::new(None),
            stopped: AtomicBool::new(false),
            registration,
            // What a host of this process left changed, replayed at once:
            // a restart too starts here.
            restore_pending: AtomicBool::new(true),
            restore: tokio::sync::Notify::new(),
            changes: ChangeSignal::new(),
            closing_rate: Mutex::new(None),
        });
        let cancel = CancellationToken::new();
        let restore = launch
            .recovery()
            .map(|recovery| tokio::spawn(restore_retry(shared.clone(), recovery, cancel.clone())));
        let acceptor = Arc::new(Acceptor {
            tls,
            invitation: invitation.clone(),
            access: identity.access().cloned(),
            launch: launch.clone(),
            admission: admission.clone(),
            shared: shared.clone(),
            room: AsyncMutex::new(None),
            slot: Arc::new(Semaphore::new(MAX_VIEWERS)),
            standby: Arc::new(Semaphore::new(MAX_VIEWERS)),
            cancel: cancel.clone(),
        });
        let join = tokio::spawn(acceptor.accept(listener));
        Ok(Self {
            run,
            policy_update: Mutex::new(()),
            invitation,
            identity,
            options,
            client: client.clone(),
            launch,
            native,
            admission,
            shared,
            cancel,
            last: tokio::sync::watch::Sender::new(None),
            join: AsyncMutex::new(Some(join)),
            restore,
            listening,
        })
    }
    /// The loopback listener the registration forwards to: for the viewer's
    /// tests, which reach it over a path of their own.
    #[doc(hidden)]
    pub fn listening(&self) -> SocketAddr {
        self.listening
    }
    /// The `pbd1` invitation to this host.
    pub fn invitation(&self) -> &Invitation {
        &self.invitation
    }
    /// The identity behind the invitation, which a restart keeps. Saving it
    /// remembers the grant; it is a secret.
    pub fn identity(&self) -> &HostIdentity {
        &self.identity
    }
    /// Issue a short-lived role on this run of a paired host. A caller
    /// presenting the ordinary invitation cannot make this local call.
    pub fn issue_invitation(&self, role: pb_mapper_desktop_access::Role) -> Result<Invitation> {
        self.issue_numbered(role).map(|(_, grant)| grant)
    }

    /// Issue an owner invitation with explicit additional authority to
    /// change device limits and issue agent invitations on this run.
    pub fn issue_manager_invitation(&self) -> Result<Invitation> {
        let access = self
            .identity
            .access()
            .ok_or_else(|| error("separate invitations are disabled"))?;
        access.issue_manager(self.invitation())
    }

    /// Return the host-assigned participant number with its invitation.
    pub fn issue_numbered(
        &self,
        role: pb_mapper_desktop_access::Role,
    ) -> Result<(u32, Invitation)> {
        let access = self
            .identity
            .access()
            .ok_or_else(|| error("separate invitations are disabled"))?;
        let grant = access.issue_numbered(self.invitation(), role)?;
        self.notify_control();
        Ok(grant)
    }

    fn notify_control(&self) {
        self.shared.changes.bump();
        if let Some(room) = self.shared.room.lock().clone() {
            room.shared.wake.notify();
        }
    }

    /// Non-credential identifier for this run. A console selecting an
    /// operator checks this again before acting on a participant number,
    /// since a new host may reuse numbers even with the same certificate.
    pub fn run_id(&self) -> &str {
        &self.run
    }

    /// Active identities and grants, including any awaiting connection.
    pub fn operators(&self) -> pb_mapper_desktop_access::Roster {
        self.identity
            .access()
            .map_or_else(|| self.identity.operators().roster(), |a| a.roster())
    }

    pub fn control_limits(&self) -> pb_mapper_desktop_access::ControlLimits {
        self.identity.operators().limits()
    }

    /// Live device policy. Reducing it never evicts existing operators.
    pub fn set_control_limits(
        &self,
        limits: pb_mapper_desktop_access::ControlLimits,
    ) -> Result<()> {
        self.set_control_limits_with(limits, || Ok(()))
    }

    /// Persist a preference before opening admission under the new limits.
    /// This callback holds admission and must not call the host.
    pub fn set_control_limits_with(
        &self,
        limits: pb_mapper_desktop_access::ControlLimits,
        save: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.identity.set_control_limits_with(limits, save)?;
        self.notify_control();
        Ok(())
    }

    /// Cancel one paired agent across all of its input paths.
    pub async fn revoke_agent(
        &self,
        participant: u32,
    ) -> Result<pb_mapper_desktop_access::Outcome> {
        let access = self
            .identity
            .access()
            .ok_or_else(|| error("separate invitations are disabled"))?;
        let outcome = access.revoke_agent(participant).await?;
        self.notify_control();
        Ok(outcome)
    }

    /// The options this host started with. Its live control policy is in
    /// [`Self::status`].
    pub fn options(&self) -> &HostOptions {
        &self.options
    }
    /// Host again with changed options, under the same identity, so a saved
    /// invitation stays valid, with the same backend source, admission and
    /// live control policy. The changed options are checked before this host
    /// stops, telling its viewer `reason`, and the new one starts; a refused
    /// change (`ErrorKind::InvalidInput`) ends this host too, since it was
    /// handed over: check a new service with [`HostIdentity::invitation`]
    /// first to keep it. It registers through the client this host started
    /// with; [`Self::restart_on`] takes the one the relay settings name now.
    pub async fn restart(
        self,
        reason: StopReason,
        change: impl FnOnce(&mut HostOptions),
    ) -> Result<Host> {
        let client = self.client.clone();
        self.restart_on(&client, reason, change).await
    }
    /// [`Self::restart`] through `client`: the relay credential and carrier
    /// as they are now, after a key rotation or a carrier change.
    pub async fn restart_on(
        self,
        client: &Client,
        reason: StopReason,
        change: impl FnOnce(&mut HostOptions),
    ) -> Result<Host> {
        let mut options = self.options.clone();
        options.allow_control = self.shared.policy.allowed();
        options.control_limits = self.control_limits();
        change(&mut options);
        if !options.control_limits.valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid control limits",
            ));
        }
        let invalid = |failure: io::Error| io::Error::new(io::ErrorKind::InvalidInput, failure);
        if !crate::valid_service(&options.service) {
            return Err(invalid(error("invalid desktop service")));
        }
        self.identity
            .invitation(options.service.clone())
            .map_err(invalid)?;
        let launch = if self.native {
            platform::native_launch(&options).await?
        } else {
            self.launch.clone()
        };
        // One owner at a time: this registration goes before the new one.
        self.stop_with(reason).await?;
        let builder = HostBuilder {
            options,
            identity: Some(self.identity.clone()),
            admission: self.admission.clone(),
            source: Launched {
                launch,
                native: self.native,
            },
        };
        builder.start(client).await
    }
    /// Share another display; the viewer hears `Restarting` and reconnects.
    pub async fn switch_display(self, display: DisplaySelection) -> Result<Host> {
        self.restart(StopReason::Restarting, |options| options.display = display)
            .await
    }
    /// Publish under another service; the viewer, whose invitation names the
    /// old one, hears `HostStopped`.
    pub async fn rename(self, service: impl Into<String>) -> Result<Host> {
        let service = service.into();
        self.restart(StopReason::HostStopped, |options| options.service = service)
            .await
    }
    /// The host's state and its viewer, if one is connected: when its session
    /// started, whether it runs direct or through the relay, and whether it
    /// controls, has paused, and which quality it chose.
    pub fn status(&self) -> HostStatus {
        self.shared.status()
    }
    /// Wakes, carrying nothing, when [`Self::status`] may read otherwise: a
    /// viewer arrived or left; a session's state, control, display, pause,
    /// quality or reported path changed; control was allowed or withdrawn;
    /// or hosting stopped. Each wake comes after the change, so a status
    /// read then shows it, and a burst wakes it once. What moves on its
    /// own is not announced: a viewer's `since_ms`, and the path of one
    /// that never reported its own. A waiting host bumps nothing until one
    /// of these happens, and a bump that nothing waits for only counts. It
    /// ends, `changed` returning false, once the host and everything it ran
    /// are gone; it never keeps the host alive.
    pub fn changes(&self) -> HostChanges {
        self.shared.changes.subscribe()
    }
    /// What reads this host's status apart from the host, without keeping
    /// it, or its registration, alive.
    pub(crate) fn status_handle(&self) -> HostStatusHandle {
        HostStatusHandle {
            shared: Arc::downgrade(&self.shared),
            last: self.last.subscribe(),
        }
    }
    /// The host's tunnel figures, sampled now: its viewers' sessions on each
    /// path, the bytes they carried, the relay's health and the direct link.
    pub fn metrics(&self) -> TunnelMetrics {
        self.shared.registration.metrics()
    }
    /// [`Self::metrics`] at once, then every `every` and as the tunnel
    /// changes, until hosting stops: see [`TunnelMetricsStream`].
    pub fn subscribe_metrics(&self, every: Duration) -> TunnelMetricsStream {
        self.shared.registration.subscribe_metrics(every)
    }
    /// "Disconnect": end the connected viewer's session; it hears
    /// `Stopped{host_ended}`. Hosting continues, and the viewer may connect
    /// again with the same invitation.
    pub fn end_session(&self) {
        let _update = self.policy_update.lock();
        self.shared.exchange.replace(None);
        self.identity.activity().clear();
        if let Some(access) = self.identity.access() {
            access.set_enabled(false);
            access.set_enabled(self.shared.policy.allowed() && !self.cancel.is_cancelled());
        }
        if let Some(room) = self.shared.room.lock().clone() {
            room.end_all(StopReason::HostEnded);
        }
    }
    /// Put this computer's display back in its own mode, which a viewer
    /// changed: at once in the live session, whether or not it controls
    /// (refused only on the secure desktop or while a change settles, which
    /// the viewer hears), else by replaying the journal. False when there is
    /// nothing to ask: no session, and no journal this host replays.
    pub fn restore_display_mode(&self) -> bool {
        if let Some(room) = self.shared.room.lock().clone()
            && !room.is_empty()
        {
            room.shared.request_restore();
            return true;
        }
        if self.launch.recovery().is_none() {
            return false;
        }
        self.shared.restore_pending.store(true, Ordering::Release);
        self.shared.restore.notify_one();
        true
    }
    /// Opt in for this run. An embedding with its own input admission must
    /// also implement exchange admission before it can offer sharing.
    pub fn enable_exchange(
        &self,
        directory: &std::path::Path,
        ssh: bool,
    ) -> pb_mapper_exchange::Result<Arc<pb_mapper_exchange::Room>> {
        let _update = self.policy_update.lock();
        if self.cancel.is_cancelled() || !self.shared.policy.allowed() || self.admission.is_some() {
            return Err(pb_mapper_exchange::Refusal::Disabled.into());
        }
        if let Some(room) = self.shared.exchange.get() {
            return Ok(room);
        }
        let room = pb_mapper_exchange::Room::create(directory, ssh)?;
        self.shared.exchange.replace(Some(room.clone()));
        Ok(room)
    }

    /// A native agent service alongside this desktop can follow the same
    /// switch without keeping the desktop or its files alive.
    pub fn exchange_source(&self) -> std::sync::Weak<pb_mapper_exchange::Slot> {
        Arc::downgrade(&self.shared.exchange)
    }

    pub fn exchange(&self) -> Option<Arc<pb_mapper_exchange::Room>> {
        self.shared.exchange.get()
    }

    pub fn disable_exchange(&self) {
        let _update = self.policy_update.lock();
        self.shared.exchange.replace(None);
    }

    /// "Make view-only" and back. Revocation gates every later input at the
    /// edge, and the worker releases held input within one backend step. It
    /// also puts the display's own mode back, which a grant does not.
    pub fn set_control_allowed(&self, allowed: bool) {
        let _update = self.policy_update.lock();
        let allowed = allowed && !self.cancel.is_cancelled();
        if let Some(access) = self.identity.access() {
            access.set_enabled(allowed);
        }
        if !allowed {
            self.shared.exchange.replace(None);
        }
        self.shared.policy.set(allowed);
        if let Some(room) = self.shared.room.lock().clone() {
            room.shared.wake.notify();
        }
        self.shared.changes.bump();
    }
    /// Stop hosting; a connected viewer hears `Stopped{host_stopped}`.
    pub async fn stop(&self) -> Result<()> {
        self.stop_with(StopReason::HostStopped).await
    }
    /// Stop hosting, telling a connected viewer why: `Restarting` when sharing
    /// resumes at once with the same identity (a display switch), so it
    /// reconnects; `Revoked` when its access was withdrawn.
    pub async fn stop_with(&self, reason: StopReason) -> Result<()> {
        {
            let _update = self.policy_update.lock();
            if let Some(access) = self.identity.access() {
                access.set_enabled(false);
            }
            self.shared.exchange.replace(None);
            self.shared.policy.set(false);
            if let Some(room) = self.shared.room.lock().clone() {
                room.end_all(reason);
            }
            self.cancel.cancel();
        }
        let mut join = self.join.lock().await;
        if let Some(task) = join.as_mut() {
            let _ = task.await;
        }
        join.take();
        let stopped = self.shared.registration.stop().await;
        if stopped.is_ok() {
            self.shared.stopped.store(true, Ordering::Release);
            self.last.send_replace(Some(self.shared.status()));
        }
        // Control is withdrawn even when the relay did not take the stop.
        self.shared.changes.bump();
        stopped.map_err(io::Error::other)
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        if let Some(access) = self.identity.access() {
            access.set_enabled(false);
        }
        self.shared.exchange.replace(None);
        self.shared.policy.set(false);
        self.cancel.cancel();
        // A replay already running finishes on its own blocking thread; the
        // task that waits for it lets go of the host now.
        if let Some(restore) = &self.restore {
            restore.abort();
        }
    }
}

/// A host's status, readable from any task while the host lives, and the
/// status its stop left after.
#[derive(Clone)]
pub(crate) struct HostStatusHandle {
    shared: Weak<Shared>,
    last: tokio::sync::watch::Receiver<Option<HostStatus>>,
}
impl HostStatusHandle {
    /// `None` once the host and what it ran are gone.
    pub(crate) fn status(&self) -> Option<HostStatus> {
        Some(self.shared.upgrade()?.status())
    }
    /// The `Stopped` status, once a stop has finished; `None` once the host
    /// was dropped without one.
    pub(crate) async fn stopped(mut self) -> Option<HostStatus> {
        let _ = self.last.wait_for(Option::is_some).await;
        self.last.borrow().clone()
    }
}

impl Shared {
    pub(super) fn has_live_room(&self) -> bool {
        self.room
            .lock()
            .as_ref()
            .is_some_and(|room| !room.is_empty())
    }

    pub(super) fn clear_room(&self, target: &Arc<Room>) {
        let mut held = self.room.lock();
        if held.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, target)) {
            held.take();
        }
    }

    fn status(&self) -> HostStatus {
        let control_allowed = self.policy.allowed();
        let room = self.room.lock().clone();
        let sessions = room
            .as_ref()
            .map_or_else(Vec::new, |room| room.live_sessions());
        let (Some(room), false) = (room, sessions.is_empty()) else {
            return HostStatus {
                state: if self.stopped.load(Ordering::Acquire) {
                    HostState::Stopped
                } else {
                    HostState::Waiting
                },
                reason: None,
                message: String::new(),
                control_allowed,
                viewer: None,
                viewers: Vec::new(),
                display: None,
                desktop: DesktopKind::Ordinary,
                capabilities: self.fallback.clone(),
                display_mode: None,
            };
        };
        let fallback_path = self.path();
        let mut entries = Vec::with_capacity(sessions.len());
        for (conn_id, session) in sessions {
            let record = session.shared.state.borrow().record.clone();
            let paused = session.paused();
            let viewer = HostViewer {
                since_ms: pb_mapper_core::time::saturating_millis(session.shared.epoch.elapsed()),
                started_unix_ms: session.started_unix_ms,
                path: session.reported_path().unwrap_or(fallback_path),
                controlling: control_allowed && record.controlling,
                control_requested: control_allowed
                    && session.control_requested.load(Ordering::Acquire),
                paused,
                quality: session.quality(),
            };
            entries.push((conn_id, record, viewer));
        }
        entries.sort_by_key(|(conn_id, _, viewer)| (!viewer.controlling, viewer.paused, *conn_id));
        let display = entries
            .iter()
            .find_map(|(_, record, _)| record.display.clone())
            .or_else(|| room.display.clone());
        let display_mode = entries
            .iter()
            .find_map(|(_, record, _)| record.modes.clone().filter(ModeList::changed));
        let Some((_, primary_record, primary_viewer)) = entries.first().cloned() else {
            return HostStatus {
                state: HostState::Waiting,
                reason: None,
                message: String::new(),
                control_allowed,
                viewer: None,
                viewers: Vec::new(),
                display: None,
                desktop: DesktopKind::Ordinary,
                capabilities: self.fallback.clone(),
                display_mode: None,
            };
        };
        let viewers: Vec<HostViewer> = entries.into_iter().map(|(_, _, viewer)| viewer).collect();
        HostStatus {
            state: match primary_record.state {
                _ if primary_viewer.paused => HostState::Paused,
                SessionState::Connecting => HostState::Connecting,
                SessionState::Streaming => HostState::Streaming,
                SessionState::Paused => HostState::Paused,
                SessionState::CaptureUnavailable => HostState::CaptureUnavailable,
            },
            reason: primary_record.reason,
            message: primary_record.message,
            control_allowed,
            viewer: Some(primary_viewer),
            viewers,
            display,
            desktop: primary_record.desktop,
            capabilities: room.host_capabilities.clone(),
            display_mode,
        }
    }
    /// The one viewer's path, sampled from the registration's sessions,
    /// which it counts on the relay as well as direct.
    fn path(&self) -> HostPath {
        let sessions = self.registration.metrics().sessions;
        if sessions.active_direct > 0 {
            HostPath::Direct
        } else if sessions.active_relay > 0 {
            HostPath::Relay
        } else {
            HostPath::Unknown
        }
    }
}

/// The host-lived retry of a display mode a session could not put back (the
/// ordinary desktop was away, say): while the journal may still name one
/// and no session is live, replay it, off the runtime, backing off from
/// `RESTORE_RETRY` to `RESTORE_RETRY_MAX`, and at once when asked. A
/// failure is warned of when it changes, never at every try. A live
/// session's backend replays it itself. Ends with the host.
async fn restore_retry(shared: Arc<Shared>, recovery: Recovery, cancel: CancellationToken) {
    let mut backoff = RetryBackoff::new(RESTORE_RETRY, RESTORE_RETRY_MAX);
    let mut wait = backoff.next_delay();
    let mut warned = None;
    loop {
        if shared.restore_pending.load(Ordering::Acquire) && !shared.has_live_room() {
            let recovery = recovery.clone();
            match tokio::task::spawn_blocking(move || recovery()).await {
                Ok(Ok(pending)) => {
                    shared.restore_pending.store(pending, Ordering::Release);
                    warned = None;
                }
                Ok(Err(failure)) => {
                    let detail = failure.to_string();
                    if warned.as_ref() != Some(&detail) {
                        tracing::warn!(
                            target: "pb_mapper_desktop::session",
                            event = "display_mode_not_restored",
                            detail = %detail,
                        );
                        warned = Some(detail);
                    }
                }
                Err(failure) if failure.is_panic() => tracing::warn!(
                    target: "pb_mapper_desktop::session",
                    event = "display_mode_restore_panicked",
                    detail = %failure,
                ),
                // Cancelled: the runtime is shutting down.
                Err(_) => {}
            }
        }
        // Idle until asked once nothing is left.
        let retry = async {
            if shared.restore_pending.load(Ordering::Acquire) {
                tokio::time::sleep(wait).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            () = shared.restore.notified() => {
                backoff.reset();
                wait = backoff.next_delay();
            }
            () = retry => wait = backoff.next_delay(),
        }
    }
}
