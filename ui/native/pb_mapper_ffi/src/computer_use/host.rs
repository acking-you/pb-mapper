//! The computer-use host: this computer for agents while the app shares its
//! desktop with control allowed, as `computer:<name>` beside
//! `desktop:<name>`, under the desktop host's identity, certificate and
//! token. It starts and stops with the desktop host and its control, and
//! starts again when what it serves changes. Its invitation carries the
//! desktop's for the agents' fallback.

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
    let (view, this, failure) = follow(&mut lane, handle, &share, blocked, &settings).await;
    *cu.this.lock() = this;
    (cu.update(|shown| shown.host = view), failure)
}

#[cfg(not(any(target_os = "macos", windows)))]
async fn follow(
    _: &mut Lane,
    _: &PbMapperHandle,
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

#[cfg(any(target_os = "macos", windows))]
use serving::follow;

#[cfg(any(target_os = "macos", windows))]
mod serving {
    use super::{Computer, ComputerUseConfig, CtlError, DesktopShare, HostView, Lane};
    use crate::desktop::LocalShare;
    use crate::error::{ErrorCode, sdk_error};
    use crate::handle::PbMapperHandle;
    use pb_mapper_client::sdk::RegisterOptions;
    use pb_mapper_computer_gateway::Source;
    use pb_mapper_computer_host::{ComputerHost, ComputerOptions, StartError};
    use pb_mapper_computer_proto::{FailureKind, valid_service};

    /// What the host serves: a change of any starts it again.
    #[derive(Clone, PartialEq, Eq)]
    struct Desired {
        service: String,
        /// The desktop host's `pbd1.`, which the host's invitation carries.
        desktop: String,
        shell: bool,
        files: bool,
        allow_direct: bool,
        lan_first: bool,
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

    /// The host for `desired`, published where the desktop host is.
    async fn start(
        handle: &PbMapperHandle,
        local: &LocalShare,
        desired: Desired,
    ) -> Result<Running, CtlError> {
        let (client, relay) = {
            let state = handle.state.lock().await;
            (
                state.relay_client()?,
                state.get_config_status().server_address,
            )
        };
        if relay != local.relay || client.credential_namespace() != local.namespace {
            return Err(CtlError::invalid_argument(
                "the relay settings changed since the desktop was shared: share it again",
            ));
        }
        let mut options = ComputerOptions::new(desired.service.clone());
        options.shell = desired.shell;
        options.files = desired.files;
        options.desktop_service = Some(local.invitation.service.clone());
        options.register = RegisterOptions {
            allow_direct: desired.allow_direct,
            lan_first: desired.lan_first,
            ..Default::default()
        };
        let mut host = ComputerHost::start(&client, &local.identity, options)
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
        handle: &PbMapperHandle,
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
            if let Some(running) = lane.running.take()
                && let Err(error) = running.host.stop().await
            {
                tracing::warn!(event = "computer_use_host_stop_failed", %error);
            }
            if let (Some(wanted), Some(local)) = (wanted, local) {
                match start(handle, local, wanted).await {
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
}
