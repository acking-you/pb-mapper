//! The service side of background hosting: the supervisor that owns the
//! host and its pending start, and the management pipe the approved
//! application calls.
use super::{
    super::configuration,
    storage::{Saved, clear_marker, client, load, mark_revoked, namespace, remove, save},
    *,
};
use crate::{
    Host, HostOptions, HostState, StopReason,
    platform::login::{self, Attest},
};
use pb_mapper_core::power::SystemAwake;
use pb_mapper_core::timeout::RetryBackoff;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

type Operation = (Command, oneshot::Sender<Result<Snapshot>>);

/// How long the host waits before it starts again after a failed start or a
/// lost capture: 1 s, doubling up to 60 s, and 1 s again once it streams or
/// is configured anew.
fn retry() -> RetryBackoff {
    RetryBackoff::new(Duration::from_secs(1), Duration::from_secs(60))
}

/// A single actor owns the host and its pending start. Management requests and
/// SCM stop can cancel network startup without waiting for relay readiness.
pub(crate) async fn run(stop: CancellationToken) -> Result<()> {
    let config = Arc::new(configuration()?);
    let root = os::install_root()?;
    let loaded = load(&root, &config.owner_sid);
    let (saved, message) = match loaded {
        Ok(saved) => (saved, String::new()),
        Err(_) => (
            None,
            "Stored background authorization could not be loaded; authorize it again".into(),
        ),
    };
    let mut state = Supervisor {
        enabled: saved
            .as_ref()
            .is_some_and(|saved| saved.options.settings.auto_start),
        saved,
        host: None,
        awake: None,
        pending: None,
        session: None,
        login: None,
        message,
        retry_at: Instant::now(),
        retry: retry(),
        persistence_failed: false,
    };
    if let Err(failure) = state.restore_power_request().await {
        os::record_service_event("keep_awake_failed", &failure.to_string());
    }
    let (sender, mut commands) = mpsc::channel::<Operation>(8);
    let mut management = tokio::spawn(manage(config.clone(), sender, stop.clone()));
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let outcome = loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => break Ok(()),
            result = &mut management => break result.map_err(error).and_then(|result| result),
            Some((command, reply)) = commands.recv() => {
                let result = state.command(command, &root, &config.owner_sid).await;
                let _ = reply.send(result);
            },
            result = async { match state.pending.as_mut() { Some(pending) => pending.await, None => std::future::pending().await } }, if state.pending.is_some() => {
                state.pending.take();
                match result.map_err(error).and_then(|result| result) {
                    Ok(host) => {
                        state.host = Some(host);
                        // Which relay: the settings may name another by now.
                        let relay = state.saved.as_ref().map(|saved| saved.options.server.as_str()).unwrap_or_default();
                        state.message = format!("Desktop registration is ready on {relay}");
                        os::record_service_event("background_registered", &state.message);
                    },
                    Err(failure) => {
                        let delay = state.retry.next_delay();
                        state.message = format!("Background hosting will retry in {} s: {failure}", delay.as_secs());
                        os::record_service_event("background_start_failed", &state.message);
                        state.retry_at = Instant::now() + delay;
                    },
                }
            },
            _ = tick.tick() => state.reconcile(&config.owner_sid).await,
        }
    };
    // Cancellation is process-local and never depends on the relay being up.
    state.deactivate().await;
    if !management.is_finished() {
        management.abort();
        let _ = management.await;
    }
    outcome
}

/// The owner's login as the supervisor last attested it in full, and when it
/// was attested or last rechecked.
struct Login {
    identity: os::SessionIdentity,
    checked: Instant,
}

struct Supervisor {
    saved: Option<Saved>,
    enabled: bool,
    awake: Option<SystemAwake>,
    host: Option<Host>,
    pending: Option<JoinHandle<Result<Host>>>,
    session: Option<u32>,
    /// What `owner_session` attested, while the service follows the login.
    login: Option<Login>,
    message: String,
    retry_at: Instant,
    retry: RetryBackoff,
    persistence_failed: bool,
}
impl Supervisor {
    async fn restore_power_request(&mut self) -> Result<()> {
        if self.enabled
            && self
                .saved
                .as_ref()
                .is_some_and(|saved| saved.options.settings.keep_awake)
        {
            self.awake = Some(SystemAwake::acquire().await?);
        }
        Ok(())
    }

    fn snapshot(&self) -> Snapshot {
        let saved = self.saved.as_ref();
        Snapshot {
            configured: saved.is_some(),
            paired: saved.is_some_and(|s| s.identity.is_paired()),
            control: None,
            enabled: self.enabled,
            host: self.host.as_ref().map(Host::status),
            invitation: saved.and_then(|saved| {
                saved
                    .identity
                    .invitation(saved.options.settings.service.clone())
                    .ok()
                    .map(|invitation| invitation.encode())
            }),
            settings: saved.map(|saved| saved.options.settings.clone()),
            server: saved.map(|saved| saved.options.server.clone()),
            namespace: saved.and_then(|saved| namespace(&saved.options).ok()),
            message: self.message.clone(),
        }
    }
    /// Stop hosting; a connected viewer hears `Stopped{host_stopped}`.
    async fn deactivate(&mut self) {
        self.deactivate_with(StopReason::HostStopped).await;
    }
    /// Stop hosting, telling a connected viewer why, as `Host::stop_with`.
    async fn deactivate_with(&mut self, reason: StopReason) {
        if let Some(pending) = self.pending.take() {
            pending.abort();
            // A completed task may already own a Host. Stopping that result
            // avoids detaching it when stop races relay readiness.
            if let Ok(Ok(host)) = pending.await {
                let _ = host.stop_with(reason).await;
            }
        }
        if let Some(host) = self.host.take() {
            let _ = host.stop_with(reason).await;
        }
        self.session = None;
    }
    async fn command(
        &mut self,
        command: Command,
        root: &Path,
        owner_sid: &str,
    ) -> Result<Snapshot> {
        if let Command::RevokeScope {
            server,
            namespace: expected,
        } = &command
            && let Some(saved) = &self.saved
            && (saved.options.server != *server || Some(namespace(&saved.options)?) != *expected)
        {
            return Err(error(
                "Background authorization belongs to another relay or namespace",
            ));
        }
        // Reserve the request before persisting a new preference. On any
        // error the temporary request drops and the old one remains valid.
        let wants_awake = match &command {
            Command::Configure { options, .. } => options.settings.keep_awake,
            Command::Start {} => self
                .saved
                .as_ref()
                .is_some_and(|s| s.options.settings.keep_awake),
            Command::SetKeepAwake { enabled } => self.enabled && *enabled,
            Command::Stop {} | Command::RevokeScope { .. } => false,
            Command::Status {}
            | Command::Pair {}
            | Command::Issue { .. }
            | Command::Operators {}
            | Command::SetLimits { .. }
            | Command::RevokeAgent { .. }
            | Command::EndSession {}
            | Command::Permission { .. }
            | Command::RestoreDisplayMode {} => self.awake.is_some(),
        };
        let acquired = if wants_awake && self.awake.is_none() {
            Some(SystemAwake::acquire().await?)
        } else {
            None
        };
        match command {
            Command::Status {} => {}
            Command::Pair {} => {
                let mut saved = self
                    .saved
                    .clone()
                    .ok_or_else(|| error("background sharing is not configured"))?;
                if self.host.is_none() || !self.enabled {
                    return Err(error("start sharing before separating invitations"));
                }
                if !saved.identity.is_paired() {
                    saved.identity = crate::HostIdentity::generate_paired()?;
                    save(root, &saved)?;
                    self.deactivate_with(StopReason::Revoked).await;
                    self.saved = Some(saved);
                    self.retry_at = Instant::now();
                    self.retry.reset();
                }
            }
            Command::Issue { role, manager } => {
                let host = self
                    .host
                    .as_ref()
                    .ok_or_else(|| error("the background host is not ready"))?;
                let (participant, invitation) = if manager {
                    if role != Role::Owner {
                        return Err(error("manager authority requires an owner"));
                    }
                    (None, host.issue_manager_invitation()?)
                } else {
                    let (id, grant) = host.issue_numbered(role)?;
                    ((role == Role::Agent).then_some(id), grant)
                };
                return Ok(Snapshot {
                    control: Some(ControlReply::Issued {
                        invitation: invitation.encode(),
                        participant,
                    }),
                    ..self.snapshot()
                });
            }
            Command::Operators {} | Command::SetLimits { .. } => {
                let host = self
                    .host
                    .as_ref()
                    .ok_or_else(|| error("the background host is not ready"))?;
                if let Command::SetLimits { limits } = command {
                    let mut saved = self
                        .saved
                        .clone()
                        .ok_or_else(|| error("background sharing is not configured"))?;
                    saved.options.settings.control_limits = limits;
                    host.set_control_limits_with(limits, || save(root, &saved))?;
                    self.saved = Some(saved);
                }
                return Ok(Snapshot {
                    control: Some(ControlReply::Operators {
                        run: host.run_id().into(),
                        roster: host.operators(),
                    }),
                    ..self.snapshot()
                });
            }
            Command::RevokeAgent { run, participant } => {
                let host = self
                    .host
                    .as_ref()
                    .filter(|host| host.run_id() == run && participant > 0)
                    .ok_or_else(|| error("operator list out of date"))?;
                let outcome = host.revoke_agent(participant).await?;
                return Ok(Snapshot {
                    control: Some(ControlReply::Revoked { outcome }),
                    ..self.snapshot()
                });
            }
            Command::EndSession {} => {
                if let Some(host) = &self.host {
                    host.end_session();
                }
            }
            Command::Configure { options, identity } => {
                let saved = Saved::prepare(options, owner_sid, self.saved.as_ref(), identity)?;
                // Persist before replacing either live state or the identity.
                save(root, &saved)?;
                clear_marker(root)?;
                if self.saved.as_ref().is_none_or(|old| {
                    old.owner_sid != saved.owner_sid || old.options != saved.options
                }) {
                    self.deactivate().await;
                }
                self.saved = Some(saved);
                self.enabled = true;
                self.retry_at = Instant::now();
                self.retry.reset();
                if self.host.is_none() {
                    self.message = "Connecting background host".into();
                }
                self.persistence_failed = false;
            }
            Command::Start {} => {
                if self.persistence_failed {
                    return Err(error(
                        "Background authorization could not be persisted; configure it again before starting",
                    ));
                }
                let mut saved = self
                    .saved
                    .clone()
                    .ok_or_else(|| error("No saved background authorization"))?;
                saved.options.settings.auto_start = true;
                save(root, &saved)?;
                self.saved = Some(saved);
                self.enabled = true;
                self.retry_at = Instant::now();
            }
            Command::Stop {} => {
                self.enabled = false;
                self.deactivate().await;
                if let Some(saved) = self.saved.as_mut() {
                    saved.options.settings.auto_start = false;
                }
                self.persist_restriction(root).await?;
                self.message.clear();
            }
            Command::RevokeScope { .. } => {
                self.enabled = false;
                // Its viewer's access is withdrawn, so it does not reconnect.
                self.deactivate_with(StopReason::Revoked).await;
                self.saved = None;
                self.persist_restriction(root).await?;
                self.message.clear();
            }
            Command::SetKeepAwake { enabled } => {
                if let Some(saved) = &self.saved
                    && saved.options.settings.keep_awake != enabled
                {
                    let mut saved = saved.clone();
                    saved.options.settings.keep_awake = enabled;
                    save(root, &saved)?;
                    self.saved = Some(saved);
                }
            }
            Command::Permission { allow_control } => {
                if allow_control && self.persistence_failed {
                    return Err(error(
                        "Configure background authorization again before granting input",
                    ));
                }
                let mut saved = self
                    .saved
                    .clone()
                    .ok_or_else(|| error("No saved background authorization"))?;
                if !allow_control && let Some(host) = &self.host {
                    host.set_control_allowed(false);
                }
                saved.options.settings.allow_control = allow_control;
                if allow_control {
                    save(root, &saved)?;
                    self.saved = Some(saved);
                    if self.pending.is_some() {
                        self.deactivate().await;
                    }
                    if let Some(host) = &self.host {
                        host.set_control_allowed(true);
                    }
                } else {
                    self.saved = Some(saved);
                    if self.pending.is_some() {
                        self.deactivate().await;
                    }
                    self.persist_restriction(root).await?;
                }
            }
            Command::RestoreDisplayMode {} => {
                if let Some(host) = &self.host {
                    host.restore_display_mode();
                }
            }
        }
        if !wants_awake {
            self.awake = None;
        } else if acquired.is_some() {
            self.awake = acquired;
        }
        Ok(self.snapshot())
    }
    async fn persist_restriction(&mut self, root: &Path) -> Result<()> {
        // A separate record makes a failed grant replacement/deletion fail
        // closed across service restarts. It is removed only after the new
        // restrictive state is durable. If even the marker cannot be written,
        // retain a sticky in-process denial and report that durability failed.
        self.persistence_failed = true;
        let result = mark_revoked(root)
            .and_then(|()| match &self.saved {
                Some(saved) => save(root, saved),
                None => remove(root),
            })
            .and_then(|()| clear_marker(root));
        if result.is_err() {
            self.enabled = false;
            self.awake = None;
            self.deactivate().await;
            self.message = "Background hosting stopped, but the authorization change could not be saved; configure it again before starting".into();
            return Err(error(self.message.clone()));
        }
        self.persistence_failed = false;
        Ok(())
    }
    async fn reconcile(&mut self, owner_sid: &str) {
        if !self.enabled || self.saved.is_none() {
            self.login = None;
            return;
        }
        let observed = self.owner_session(
            os::active_session(),
            // The same session, logon time, user and domain: the login
            // whose SID was attested.
            |identity| identity.check().is_ok(),
            || os::background_session(owner_sid),
        );
        self.reconcile_session(observed).await;
    }
    /// The owner's console session, with `active` the console's session id
    /// now, asking Windows only what `login::attest` says this tick needs:
    /// while the console's session is the one attested, `recheck` every
    /// `login::RECHECK`, a session query, instead of `attest_login`, its
    /// token and SID, every tick.
    fn owner_session(
        &mut self,
        active: u32,
        recheck: impl FnOnce(&os::SessionIdentity) -> bool,
        attest_login: impl FnOnce() -> Result<Option<os::SessionIdentity>>,
    ) -> Result<Option<u32>> {
        let now = Instant::now();
        // Any tick with nothing hosting or starting may start, even one whose
        // retry is not due yet: `reconcile_session` reads the clock again,
        // and a start must never follow a tick that trusted the login.
        let starting = self.host.is_none() && self.pending.is_none();
        let attested = self.login.as_ref().map(|last| {
            (
                last.identity.session,
                now.saturating_duration_since(last.checked),
            )
        });
        if let Some(last) = self.login.as_mut() {
            match login::attest(attested, active, starting) {
                Attest::Trust => return Ok(Some(last.identity.session)),
                Attest::Recheck => {
                    if recheck(&last.identity) {
                        last.checked = now;
                        return Ok(Some(last.identity.session));
                    }
                }
                Attest::Full => {}
            }
        }
        match attest_login() {
            Ok(identity) => {
                let session = identity.as_ref().map(|identity| identity.session);
                self.login = identity.map(|identity| Login {
                    identity,
                    checked: now,
                });
                Ok(session)
            }
            Err(failure) => {
                self.login = None;
                Err(failure)
            }
        }
    }
    async fn reconcile_session(&mut self, observed: Result<Option<u32>>) {
        let session = match observed {
            Ok(session) => session,
            Err(failure) => {
                // Remain fail-closed, but report the failed prerequisite rather
                // than silently calling a signed-in owner "not logged in".
                self.deactivate().await;
                self.retry_at = Instant::now();
                self.message = format!(
                    "Windows session verification failed; background hosting will retry: {failure}"
                );
                return;
            }
        };
        if session != self.session && (self.host.is_some() || self.pending.is_some()) {
            self.deactivate().await;
            self.retry_at = Instant::now();
        }
        let Some(session) = session else {
            self.message = "waiting_for_owner_session".into();
            return;
        };
        if let Some(host) = &self.host {
            match host.status().state {
                HostState::Stopped => {
                    self.deactivate_with(StopReason::Restarting).await;
                    self.message = "Desktop host stopped; background hosting will reconnect".into();
                    self.retry_at = Instant::now() + self.retry.next_delay();
                }
                HostState::Streaming | HostState::Waiting => {
                    self.retry.reset();
                }
                // `CaptureUnavailable` is retried on thread C (for instance
                // while a sleeping DisplayPort monitor takes several seconds
                // to wake); tearing the host down would send a terminal
                // `HostStopped` to connected viewers.
                HostState::CaptureUnavailable | HostState::Connecting | HostState::Paused => {}
            }
        }
        if self.host.is_some() || self.pending.is_some() || Instant::now() < self.retry_at {
            return;
        }
        let Some(saved) = self.saved.clone() else {
            return;
        };
        self.session = Some(session);
        self.message = "Connecting background host".into();
        self.pending = Some(tokio::spawn(async move {
            let client = client(&saved.options)?;
            let settings = saved.options.settings;
            let (display_id, device) = (settings.display_id, settings.display_device);
            let mut options = HostOptions::new(settings.service);
            // The worker finds a display whose id went stale by its name.
            options.display = match &device {
                Some(device) => crate::DisplaySelection::Device(device.clone()),
                None => crate::DisplaySelection::Id(display_id),
            };
            options.access = crate::Access::Privileged;
            options.allow_control = settings.allow_control;
            options.control_limits = settings.control_limits;
            options.allow_direct = settings.allow_direct;
            options.lan_first = saved.options.lan_first;
            let launch = Arc::new(crate::launch::Launcher::new(
                move || super::super::service_backend(display_id, device.clone()),
                super::super::fallback_caps(),
            ));
            Host::builder(options)
                .identity(saved.identity)
                .launch(launch)
                .start(&client)
                .await
        }));
    }
}

async fn manage(
    config: Arc<super::super::Configuration>,
    sender: mpsc::Sender<Operation>,
    stop: CancellationToken,
) -> Result<()> {
    let mut listener = pipe::bind(PIPE, Some(&config.owner_sid), true)?;
    let mut requests = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => break,
            Some(_) = requests.join_next(), if !requests.is_empty() => {},
            connected = listener.connect(), if requests.len() < 8 => {
                connected?;
                let next = pipe::bind(PIPE, Some(&config.owner_sid), false)?;
                let mut caller = std::mem::replace(&mut listener, next);
                let config = config.clone();
                let sender = sender.clone();
                requests.spawn(async move {
                    let _owner = os::verify_management_client(&caller, &config)?;
                    let command = tokio::time::timeout(crate::oop::proto::TIMEOUT, ipc::read_json(&mut caller)).await.map_err(error)??;
                    let (reply, result) = oneshot::channel();
                    sender.try_send((command, reply)).map_err(|_| error("Background management is busy"))?;
                    let result = result.await.map_err(error)?;
                    let response = match result {
                        Ok(snapshot) => Response { snapshot: Some(snapshot), error: None },
                        Err(e) => Response { snapshot: None, error: Some(e.to_string()) },
                    };
                    tokio::time::timeout(crate::oop::proto::TIMEOUT, ipc::write_json(&mut caller, &response)).await.map_err(error)??;
                    Ok::<_, std::io::Error>(())
                });
            },
        }
    }
    requests.abort_all();
    while requests.join_next().await.is_some() {}
    Ok(())
}

#[cfg(test)]
mod tests;
