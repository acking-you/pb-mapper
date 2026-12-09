//! Android: agents may use this phone through the app's accessibility
//! service (`pb-mapper-computer-android`).
//!
//! A phone shares no desktop here, so its computer-use host stands alone:
//! an identity made for this process, published as
//! `computer:android-<random>` through the relay the app is set to, while
//! the setting is on. An agent therefore adds the phone again after the app
//! restarts, and has no remote-desktop fallback. The screen, touches and
//! the tree work while the accessibility service is on; until then STATUS's
//! `host.accessibility` is false, the GUI calls say how to turn it on, and
//! the shell and files still work. No gateway and no added computers: the
//! agents run elsewhere.
//!
//! `computer_use_status`, `_set_host` and `_restore` are served; every
//! other op is `UNSUPPORTED`.

use super::Request;
use crate::ctl::Origin;
use crate::error::{CtlError, ErrorCode, sdk_error};
use crate::events::{self, ChangeKind};
use crate::handle::PbMapperHandle;
use crate::state::{ComputerUseConfig, DEFAULT_GATEWAY_PORT};
use pb_mapper::desktop::HostIdentity;
use pb_mapper_client::sdk::RegisterOptions;
use pb_mapper_computer_host::{ComputerHost, ComputerOptions, StartError};
use pb_mapper_computer_proto::FailureKind;
use serde_json::{Value, json};

/// Computer use on this phone: its host, and what status shows of it.
#[derive(Default)]
pub(crate) struct ComputerUse {
    lane: tokio::sync::Mutex<Lane>,
    view: parking_lot::Mutex<View>,
}

#[derive(Default)]
struct Lane {
    /// This process's identity and the service it is published as, made
    /// at the first start.
    identity: Option<(HostIdentity, String)>,
    running: Option<Running>,
}

struct Running {
    host: ComputerHost,
    shell: bool,
    files: bool,
}

#[derive(Clone, Default, PartialEq)]
struct View {
    running: bool,
    service: Option<String>,
    invitation: Option<String>,
    error: Option<(ErrorCode, String)>,
}

pub(super) async fn call(handle: &PbMapperHandle, request: Request) -> Result<Value, CtlError> {
    match request {
        Request::Status {} => {}
        Request::SetHost {
            enabled,
            shell,
            files,
        } => set(handle, enabled, shell, files).await?,
        Request::Restore {} => {
            apply(handle, false).await;
            emit();
        }
        Request::SetGateway { .. }
        | Request::ResetToken {}
        | Request::Add { .. }
        | Request::AddSession { .. }
        | Request::Remove { .. }
        | Request::Rename { .. }
        | Request::Check { .. }
        | Request::Preview { .. } => {
            return Err(CtlError::unsupported(
                "a phone serves agents but runs none: add it in the app on a computer",
            ));
        }
    }
    Ok(status(handle).await)
}

fn emit() {
    events::emit(ChangeKind::ComputerUse, None, Origin::Ui);
}

/// `computer_use_set_host`: the settings, and the host as they say. A host
/// that fails to start leaves the settings as they were.
async fn set(
    handle: &PbMapperHandle,
    enabled: bool,
    shell: bool,
    files: bool,
) -> Result<(), CtlError> {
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
    if let Some(failure) = apply(handle, false).await {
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
        apply(handle, false).await;
        emit();
        return Err(failure);
    }
    emit();
    Ok(())
}

/// The host as the settings say: stopped, started, or started again when
/// what it serves changed or `restart` asks; why a start failed.
async fn apply(handle: &PbMapperHandle, restart: bool) -> Option<CtlError> {
    let cu = &handle.computer_use;
    let mut lane = cu.lane.lock().await;
    let (settings, lan_first, client) = {
        let state = handle.state.lock().await;
        let settings = state.computer_use();
        let client = settings.host.then(|| state.relay_client());
        (settings, state.get_config_status().lan_first, client)
    };
    let current = lane
        .running
        .as_ref()
        .is_some_and(|running| running.shell == settings.shell && running.files == settings.files);
    let mut failure = None;
    if !settings.host || !current || restart {
        if let Some(running) = lane.running.take()
            && let Err(error) = running.host.stop().await
        {
            tracing::warn!(event = "computer_use_host_stop_failed", %error);
        }
        if let Some(client) = client {
            match start(&mut lane, client, &settings, lan_first).await {
                Ok(running) => lane.running = Some(running),
                Err(error) => {
                    tracing::warn!(event = "computer_use_host_not_started", %error);
                    failure = Some(error);
                }
            }
        }
    }
    let view = match &lane.running {
        Some(running) => {
            let invitation = running.host.invitation();
            View {
                running: true,
                service: Some(invitation.service.clone()),
                invitation: Some(invitation.encode()),
                error: None,
            }
        }
        None => View {
            error: failure
                .as_ref()
                .map(|error| (error.code(), error.to_string())),
            ..View::default()
        },
    };
    *cu.view.lock() = view;
    failure
}

async fn start(
    lane: &mut Lane,
    client: Result<pb_mapper_client::sdk::Client, CtlError>,
    settings: &ComputerUseConfig,
    lan_first: bool,
) -> Result<Running, CtlError> {
    let client = client?;
    let (identity, service) = match &lane.identity {
        Some(made) => made.clone(),
        None => {
            let identity = HostIdentity::generate()
                .map_err(|error| CtlError::io(format!("cannot make the host identity: {error}")))?;
            let made = (identity, format!("computer:android-{}", suffix()?));
            lane.identity = Some(made.clone());
            made
        }
    };
    let mut options = ComputerOptions::new(service);
    options.shell = settings.shell;
    options.files = settings.files;
    options.register = RegisterOptions {
        lan_first,
        ..Default::default()
    };
    let host = ComputerHost::start(&client, &identity, options)
        .await
        .map_err(start_error)?;
    Ok(Running {
        host,
        shell: settings.shell,
        files: settings.files,
    })
}

/// Eight hex digits that tell this phone's service from another's.
fn suffix() -> Result<String, CtlError> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 4];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| CtlError::internal("no randomness for the service name"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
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

/// STATUS, in the shape every platform answers.
async fn status(handle: &PbMapperHandle) -> Value {
    let settings = handle.state.lock().await.computer_use();
    let view = handle.computer_use.view.lock().clone();
    let (error, error_code) = match &view.error {
        Some((code, message)) => (json!(message), json!(code)),
        None => (Value::Null, Value::Null),
    };
    json!({
        "supported": {"host": true, "gateway": false, "remember": false},
        "host": {
            "enabled": settings.host,
            "running": view.running,
            "service": view.service,
            "invitation": view.invitation,
            "shell": settings.shell,
            "files": settings.files,
            "blocked": null,
            "accessibility": pb_mapper_computer_android::shared().attached(),
            "error": error,
            "error_code": error_code,
        },
        "gateway": {"enabled": false, "running": false, "port": DEFAULT_GATEWAY_PORT,
            "url": null, "mcp_url": null, "token": null, "error": null, "error_code": null},
        "computers": [],
        "added": "available",
    })
}

/// No desktop host runs here for the computer-use host to follow.
pub(crate) async fn desktop_host_changed(_: &PbMapperHandle) {}

pub(crate) async fn withdrawing<T>(_: &PbMapperHandle, op: impl Future<Output = T>) -> T {
    op.await
}

pub(crate) async fn computers_changed(_: &PbMapperHandle) {}

/// After the relay settings were saved: a running host moves to the relay
/// they name.
pub(crate) async fn relay_changed(handle: &PbMapperHandle) {
    let running = handle.computer_use.lane.lock().await.running.is_some();
    if running {
        apply(handle, true).await;
        emit();
    }
}
