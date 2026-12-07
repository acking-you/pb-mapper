//! The computer-use host: this computer for agents while the app shares its
//! desktop with control allowed, as `computer:<name>` beside
//! `desktop:<name>`, under the desktop host's identity, certificate and
//! token, through the desktop host's relay session. It starts and stops
//! with the desktop host and its control, stops before an op withdraws that
//! control, and starts again when what it serves changes. Its invitation
//! carries the desktop's for the agents' fallback.

use super::live::{self, HOST_SUPPORTED, HostView};
use crate::ctl::Origin;
use crate::desktop::DesktopShare;
use crate::error::CtlError;
use crate::handle::PbMapperHandle;
use crate::state::ComputerUseConfig;
use pb_mapper_computer_gateway::Computer;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Mutex, MutexGuard, Notify};

/// This computer's id in the fleet, while its host runs.
pub(super) const THIS: &str = "this";

/// Why the host cannot run now; none when it can.
pub(super) fn blocked(share: &DesktopShare) -> Option<&'static str> {
    if !HOST_SUPPORTED {
        return Some("unsupported");
    }
    match share {
        DesktopShare::Local(local) if local.control_allowed => None,
        DesktopShare::Local(_) => Some("view_only"),
        DesktopShare::Background => Some("background_service"),
        DesktopShare::Nothing => Some("no_desktop_host"),
    }
}

/// The host this app runs, if it runs one.
#[derive(Default)]
pub(crate) struct Lane {
    #[cfg(any(target_os = "macos", windows))]
    running: Option<serving::Running>,
}

/// Ops that take control away or end sharing, waiting for the host's lane.
/// A host being started holds that lane for as long as the relay takes to
/// confirm it, up to twenty seconds: one such op gives the start up, so the
/// owner's Stop sharing or View only reaches a viewer in control at once.
#[derive(Default)]
pub(crate) struct Withdrawals {
    waiting: AtomicUsize,
    arrived: Notify,
}

impl Withdrawals {
    /// The lane, for an op that withdraws: a start under way is given up.
    async fn lane<'a>(&self, lane: &'a Mutex<Lane>) -> MutexGuard<'a, Lane> {
        /// Counted as waiting until dropped, the wait given up included.
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let _waiting = Waiting(&self.waiting);
        self.arrived.notify_waiters();
        lane.lock().await
    }

    /// `start`'s outcome, or none when an op that withdraws waits for the
    /// lane or arrives meanwhile: the host is not started under it.
    #[cfg_attr(
        all(not(test), not(any(target_os = "macos", windows))),
        expect(
            dead_code,
            reason = "no host starts where none runs; only its test calls it there"
        )
    )]
    async fn unless_withdrawn<T>(&self, start: impl Future<Output = T>) -> Option<T> {
        // Made first: it sees every arrival from here on.
        let arrived = self.arrived.notified();
        if self.waiting.load(Ordering::SeqCst) > 0 {
            return None;
        }
        tokio::select! {
            biased;
            () = arrived => None,
            started = start => Some(started),
        }
    }
}

/// `computer_use_set_host`: the settings, and the host as they say. A
/// host that fails to start leaves the settings as they were.
pub(super) async fn set(
    handle: &PbMapperHandle,
    enabled: bool,
    shell: bool,
    files: bool,
) -> Result<(), CtlError> {
    if enabled && !HOST_SUPPORTED {
        return Err(CtlError::unsupported(
            "agents may use only a Mac or a Windows computer: this one cannot serve them",
        ));
    }
    // Saved on whatever shares the desktop now: while the background
    // service does, the host waits, and status says so (`blocked`).
    let previous = {
        let mut state = handle.state.lock().await;
        let previous = state.computer_use();
        state.save_computer_use(ComputerUseConfig {
            host: enabled,
            shell,
            files,
            ..previous.clone()
        })?;
        previous
    };
    let (_, failure) = apply(handle).await;
    if let Some(failure) = failure {
        {
            let mut state = handle.state.lock().await;
            let restored = ComputerUseConfig {
                host: previous.host,
                shell: previous.shell,
                files: previous.files,
                ..state.computer_use()
            };
            if let Err(error) = state.save_computer_use(restored) {
                tracing::warn!(event = "computer_use_settings_not_restored", %error);
            }
        }
        apply(handle).await;
        super::computers::refresh(handle).await;
        live::emit(Origin::Ui);
        return Err(failure);
    }
    super::computers::refresh(handle).await;
    live::emit(Origin::Ui);
    Ok(())
}

/// The host as the desktop host and the settings say now; whether status
/// reads otherwise after.
pub(super) async fn reconcile(handle: &PbMapperHandle) -> bool {
    apply(handle).await.0
}

/// [`reconcile`], and why a host it tried to start did not.
async fn apply(handle: &PbMapperHandle) -> (bool, Option<CtlError>) {
    let cu = &handle.computer_use;
    let mut lane = cu.host.lock().await;
    let share = handle.desktop.share().await;
    let settings = handle.state.lock().await.computer_use();
    let blocked = blocked(&share);
    let followed = follow(&mut lane, &cu.withdrawals, &share, blocked, &settings).await;
    // Said before this computer leaves the fleet: a list being read
    // meanwhile then sees it gone, and does not put it back.
    *cu.this.lock() = followed.this;
    if followed.stopped {
        // The host agents were connected to is gone: so is their driver of
        // this computer, with connections that lead nowhere now. The list
        // read after this gives the host that serves now a new one.
        cu.fleet.remove(THIS).await;
    }
    (
        cu.update(|shown| shown.host = followed.view),
        followed.failure,
    )
}

/// What following the desktop host came to.
struct Followed {
    /// What status shows of the host.
    view: HostView,
    /// This computer as the fleet lists it, while the host runs.
    this: Option<Computer>,
    /// Why a host it tried to start did not.
    failure: Option<CtlError>,
    /// A host that ran was stopped, whether or not another started.
    stopped: bool,
}

/// `op`, a desktop op that withdraws control or stops sharing, run with
/// this computer's host stopped first and kept from starting again until
/// `op` ends: agents lose this computer no later than a viewer loses
/// control. The [`reconcile`] after `op` starts it again where control
/// stayed.
pub(crate) async fn withdrawing<T>(handle: &PbMapperHandle, op: impl Future<Output = T>) -> T {
    let cu = &handle.computer_use;
    let mut lane = cu.withdrawals.lane(&cu.host).await;
    if stop(&mut lane).await {
        *cu.this.lock() = None;
        cu.update(|shown| {
            shown.host.running = false;
            shown.host.service = None;
            shown.host.invitation = None;
        });
        // Only this computer leaves the fleet here: reading the added and
        // the remembered ones again may wait on a Keychain prompt, and `op`
        // must not. The reconcile after `op` reads them.
        cu.fleet.remove(THIS).await;
        live::emit(Origin::Internal);
    }
    op.await
}

#[cfg(not(any(target_os = "macos", windows)))]
async fn follow(
    _: &mut Lane,
    _: &Withdrawals,
    _: &DesktopShare,
    blocked: Option<&'static str>,
    _: &ComputerUseConfig,
) -> Followed {
    Followed {
        view: HostView {
            blocked,
            ..HostView::default()
        },
        this: None,
        failure: None,
        stopped: false,
    }
}

/// No host runs here.
#[cfg(not(any(target_os = "macos", windows)))]
async fn stop(_: &mut Lane) -> bool {
    false
}

#[cfg(any(target_os = "macos", windows))]
use serving::{follow, stop};

#[cfg(any(target_os = "macos", windows))]
mod serving {
    use super::{
        Computer, ComputerUseConfig, CtlError, DesktopShare, Followed, HostView, Lane, THIS,
        Withdrawals,
    };
    use crate::desktop::{LocalShare, RelayIdentity};
    use crate::error::{ErrorCode, sdk_error};
    use pb_mapper_client::sdk::RegisterOptions;
    use pb_mapper_computer_gateway::Source;
    use pb_mapper_computer_host::{ComputerHost, ComputerOptions, StartError};
    use pb_mapper_computer_proto::{FailureKind, service_beside};

    /// What the host serves, and through which relay session: a change of
    /// any starts it again.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Desired {
        service: String,
        /// The desktop host's `pbd1.`, which the host's invitation carries.
        desktop: String,
        shell: bool,
        files: bool,
        allow_direct: bool,
        lan_first: bool,
        /// The desktop host's: a restart on another display or under
        /// another service takes the client the settings name then (a
        /// rotated key, another carrier), and this host follows it.
        relay: RelayIdentity,
    }

    pub(super) struct Running {
        host: ComputerHost,
        desired: Desired,
    }

    fn desired(local: &LocalShare, settings: &ComputerUseConfig) -> Result<Desired, CtlError> {
        let service = service_beside(&local.invitation.service).ok_or_else(|| {
            CtlError::invalid_argument(
                "the shared desktop's name is one character too long for computer use: rename it",
            )
        })?;
        Ok(Desired {
            service,
            desktop: local.invitation.encode(),
            shell: settings.shell,
            files: settings.files,
            allow_direct: local.allow_direct,
            lan_first: local.lan_first,
            relay: local.relay.identity.clone(),
        })
    }

    fn start_error(error: StartError) -> CtlError {
        let message = error.to_string();
        match error {
            StartError::Register(error) => sdk_error(error),
            StartError::NotReady => CtlError::timeout(message),
            StartError::InvalidService(_) => CtlError::invalid_argument(message),
            StartError::Identity(_) | StartError::Listen(_) => CtlError::io(message),
            StartError::Backend(failure) if failure.kind == FailureKind::PermissionDenied => {
                CtlError::new(ErrorCode::PermissionMissing, message)
            }
            StartError::Backend(_) => CtlError::io(message),
        }
    }

    /// The host for `desired`, published through the desktop host's own
    /// relay client.
    async fn start(local: &LocalShare, desired: Desired) -> Result<Running, CtlError> {
        let mut options = ComputerOptions::new(desired.service.clone());
        options.shell = desired.shell;
        options.files = desired.files;
        options.desktop_service = Some(local.invitation.service.clone());
        options.register = RegisterOptions {
            allow_direct: desired.allow_direct,
            lan_first: desired.lan_first,
            ..Default::default()
        };
        let mut host = ComputerHost::start(&local.relay.client, &local.identity, options)
            .await
            .map_err(start_error)?;
        host.with_desktop(desired.desktop.clone());
        Ok(Running { host, desired })
    }

    /// The running host as `share` and `settings` want it: stopped,
    /// started, or started again; what status shows of it, this computer as
    /// the fleet lists it, and why a start failed.
    pub(super) async fn follow(
        lane: &mut Lane,
        withdrawals: &Withdrawals,
        share: &DesktopShare,
        blocked: Option<&'static str>,
        settings: &ComputerUseConfig,
    ) -> Followed {
        let local = match share {
            DesktopShare::Local(local) if blocked.is_none() && settings.host => Some(local),
            _ => None,
        };
        let mut failure = None;
        let wanted = match local.map(|local| desired(local, settings)) {
            Some(Ok(wanted)) => Some(wanted),
            Some(Err(error)) => {
                failure = Some(error);
                None
            }
            None => None,
        };
        let mut stopped = false;
        if lane.running.as_ref().map(|running| &running.desired) != wanted.as_ref() {
            stopped = stop(lane).await;
            if let (Some(wanted), Some(local)) = (wanted, local) {
                match withdrawals.unless_withdrawn(start(local, wanted)).await {
                    Some(Ok(running)) => lane.running = Some(running),
                    Some(Err(error)) => {
                        tracing::warn!(event = "computer_use_host_not_started", %error);
                        failure = Some(error);
                    }
                    // Given up for an op that withdraws: no failure, and
                    // the reconcile after that op starts it where it may.
                    None => tracing::debug!(event = "computer_use_host_start_given_up"),
                }
            }
        }
        let (Some(running), Some(local)) = (lane.running.as_ref(), local) else {
            let view = HostView {
                blocked,
                error: failure.as_ref().map(Into::into),
                ..HostView::default()
            };
            return Followed {
                view,
                this: None,
                failure,
                stopped,
            };
        };
        let invitation = running.host.invitation();
        let view = HostView {
            running: true,
            service: Some(invitation.service.clone()),
            invitation: Some(invitation.encode()),
            blocked,
            error: None,
        };
        let name = local.invitation.service.trim_start_matches("desktop:");
        let this = Computer {
            id: THIS.into(),
            name: name.to_string(),
            source: Source::This,
            computer: Some(invitation.clone()),
            desktop: Some(local.invitation.clone()),
        };
        Followed {
            view,
            this: Some(this),
            failure: None,
            stopped,
        }
    }

    /// Stops the running host; whether one ran.
    pub(super) async fn stop(lane: &mut Lane) -> bool {
        let Some(running) = lane.running.take() else {
            return false;
        };
        if let Err(error) = running.host.stop().await {
            tracing::warn!(event = "computer_use_host_stop_failed", %error);
        }
        true
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::desktop::HostRelay;
        use pb_mapper::Client;
        use pb_mapper::desktop::HostIdentity;
        use pb_mapper_client::sdk::RelayTransport;
        use pb_mapper_core::checksum::Credential;

        fn share(identity: &HostIdentity, relay: HostRelay) -> LocalShare {
            LocalShare {
                identity: identity.clone(),
                invitation: identity.invitation("desktop:office".into()).unwrap(),
                control_allowed: true,
                allow_direct: true,
                lan_first: true,
                relay,
            }
        }

        /// The desktop host restarted onto another relay session (a moved
        /// relay, a rotated key, another carrier) wants this host there too;
        /// the same session, a clone of its client included, wants nothing.
        #[test]
        fn what_the_host_serves_follows_the_desktops_relay_session() {
            let identity = HostIdentity::generate().unwrap();
            let settings = ComputerUseConfig::default();
            let key = Credential::Admin([7; 32]);
            let client = |relay: &str, credential| {
                Client::from_credential(relay.to_string(), credential, false, None)
            };
            let tcp = client("relay:7666", key);
            let wanted = |relay| desired(&share(&identity, relay), &settings).unwrap();
            let shared = wanted(HostRelay::new(tcp.clone(), key));
            assert_eq!(wanted(HostRelay::new(tcp.clone(), key)), shared);
            let quic = tcp.with_relay_transport(RelayTransport::Quic).unwrap();
            for moved in [
                HostRelay::new(quic, key),
                HostRelay::new(
                    client("relay:7666", Credential::Admin([8; 32])),
                    Credential::Admin([8; 32]),
                ),
                HostRelay::new(client("other:7666", key), key),
            ] {
                assert_ne!(wanted(moved), shared);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host being started holds the lane; an op that takes control away
    /// arrives, and the start is given up for it. While one waits, none is
    /// begun; with none about, a start runs to its end.
    #[tokio::test]
    async fn a_start_gives_way_to_an_op_that_withdraws() {
        let withdrawals = Withdrawals::default();
        let lane = Mutex::new(Lane::default());
        assert_eq!(withdrawals.unless_withdrawn(async { 7 }).await, Some(7));

        let held = lane.lock().await;
        let starting = withdrawals.unless_withdrawn(std::future::pending::<()>());
        let withdrawing = withdrawals.lane(&lane);
        tokio::pin!(withdrawing);
        tokio::select! {
            biased;
            given_up = starting => assert_eq!(given_up, None),
            _ = &mut withdrawing => unreachable!("the lane is held"),
        }
        // The op still waits for the lane: nothing starts under it.
        assert_eq!(withdrawals.unless_withdrawn(async { 7 }).await, None);
        drop(held);
        drop(withdrawing.await);
        assert_eq!(withdrawals.unless_withdrawn(async { 7 }).await, Some(7));
    }
}
