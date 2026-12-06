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
    if enabled && live::background_shares(handle).await {
        return Err(CtlError::unsupported(
            "the background service shares this desktop: agents may use it only while the app shares it itself",
        ));
    }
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
    let (view, this, failure) = follow(&mut lane, &share, blocked, &settings).await;
    *cu.this.lock() = this;
    (cu.update(|shown| shown.host = view), failure)
}

/// `op`, a desktop op that withdraws control or stops sharing, run with
/// this computer's host stopped first and kept from starting again until
/// `op` ends: agents lose this computer no later than a viewer loses
/// control. The [`reconcile`] after `op` starts it again where control
/// stayed.
pub(super) async fn withdrawing<T>(handle: &PbMapperHandle, op: impl Future<Output = T>) -> T {
    let cu = &handle.computer_use;
    let mut lane = cu.host.lock().await;
    if stop(&mut lane).await {
        *cu.this.lock() = None;
        cu.update(|shown| {
            shown.host.running = false;
            shown.host.service = None;
            shown.host.invitation = None;
        });
        super::computers::refresh(handle).await;
        live::emit(Origin::Internal);
    }
    op.await
}

#[cfg(not(any(target_os = "macos", windows)))]
async fn follow(
    _: &mut Lane,
    _: &DesktopShare,
    blocked: Option<&'static str>,
    _: &ComputerUseConfig,
) -> (HostView, Option<Computer>, Option<CtlError>) {
    let view = HostView {
        blocked,
        ..HostView::default()
    };
    (view, None, None)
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
    use super::{Computer, ComputerUseConfig, CtlError, DesktopShare, HostView, Lane};
    use crate::desktop::{LocalShare, RelayIdentity};
    use crate::error::{ErrorCode, sdk_error};
    use pb_mapper_client::sdk::RegisterOptions;
    use pb_mapper_computer_gateway::Source;
    use pb_mapper_computer_host::{ComputerHost, ComputerOptions, StartError};
    use pb_mapper_computer_proto::{FailureKind, valid_service};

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
        let service = &local.invitation.service;
        let name = service.strip_prefix("desktop:").unwrap_or(service);
        let service = format!("computer:{name}");
        if !valid_service(&service) {
            return Err(CtlError::invalid_argument(
                "the shared desktop's name is one character too long for computer use: rename it",
            ));
        }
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
        share: &DesktopShare,
        blocked: Option<&'static str>,
        settings: &ComputerUseConfig,
    ) -> (HostView, Option<Computer>, Option<CtlError>) {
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
        if lane.running.as_ref().map(|running| &running.desired) != wanted.as_ref() {
            stop(lane).await;
            if let (Some(wanted), Some(local)) = (wanted, local) {
                match start(local, wanted).await {
                    Ok(running) => lane.running = Some(running),
                    Err(error) => {
                        tracing::warn!(event = "computer_use_host_not_started", %error);
                        failure = Some(error);
                    }
                }
            }
        }
        let (Some(running), Some(local)) = (lane.running.as_ref(), local) else {
            let view = HostView {
                blocked,
                error: failure.as_ref().map(ToString::to_string),
                ..HostView::default()
            };
            return (view, None, failure);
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
            id: "this".into(),
            name: name.to_string(),
            source: Source::This,
            computer: Some(invitation.clone()),
            desktop: Some(local.invitation.clone()),
        };
        (view, Some(this), None)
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
