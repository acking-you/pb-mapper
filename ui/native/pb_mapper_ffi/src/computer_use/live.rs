//! Computer use where the app has it: its state, its ops, and STATUS.

use super::{Request, added, computers, gateway, host};
use crate::ctl::Origin;
use crate::error::CtlError;
use crate::events::{self, ChangeKind};
use crate::handle::PbMapperHandle;
use crate::state::{AppConfig, DEFAULT_GATEWAY_PORT};
use pb_mapper::desktop::trust::Sealer;
use pb_mapper_computer_gateway::{Computer, Fleet, Gateway};
use serde_json::{Value, json};
use std::sync::Arc;

const _: () = assert!(
    DEFAULT_GATEWAY_PORT == pb_mapper_computer_gateway::DEFAULT_PORT,
    "the saved default is the gateway's"
);

/// Whether this platform runs the computer-use host: where the desktop host
/// runs.
pub(super) const HOST_SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

/// A sealer the added computers are kept under, where there is one.
pub(super) type BoxedSealer = Box<dyn Sealer + Send + Sync>;

/// What keeps the added computers sealed. With neither, nothing does, and
/// they last for the session.
pub(super) struct Seals {
    /// The system's own sealer: the login Keychain, DPAPI.
    system: Option<BoxedSealer>,
    /// Without one, a key in a file of the user's own beside them: Linux
    /// has no keychain to count on.
    key_file: bool,
}

impl Seals {
    /// Whether anything seals them.
    pub(super) fn any(&self) -> bool {
        self.system.is_some() || self.key_file
    }

    /// The sealer of the computers kept at `path`.
    pub(super) fn at(&self, path: &std::path::Path) -> Option<Sealing<'_>> {
        if let Some(system) = &self.system {
            return Some(Sealing::System(system.as_ref()));
        }
        self.key_file.then(|| {
            Sealing::KeyFile(pb_mapper::desktop::trust::KeyFile {
                path: path.with_extension("key"),
                purpose: "pb-mapper computer use",
            })
        })
    }
}

/// One of [`Seals`], for one file.
pub(super) enum Sealing<'a> {
    System(&'a (dyn Sealer + Send + Sync)),
    KeyFile(pb_mapper::desktop::trust::KeyFile),
}

impl Sealer for Sealing<'_> {
    fn seal(&self, plain: &[u8]) -> pb_mapper::desktop::Result<Vec<u8>> {
        match self {
            Self::System(sealer) => sealer.seal(plain),
            Self::KeyFile(key) => key.seal(plain),
        }
    }
    fn open(&self, sealed: &[u8]) -> pb_mapper::desktop::Result<Vec<u8>> {
        match self {
            Self::System(sealer) => sealer.open(sealed),
            Self::KeyFile(key) => key.open(sealed),
        }
    }
}

/// What status shows of the host and the gateway, kept current by every
/// change so that a status read never waits for one under way.
#[derive(Clone, Default, PartialEq)]
pub(super) struct View {
    pub(super) host: HostView,
    pub(super) gateway: GatewayView,
}

/// Why something did not start: the code a page words it by, in its own
/// language, and Rust's words for what it has none for.
#[derive(Clone, PartialEq)]
pub(super) struct Failed {
    code: crate::error::ErrorCode,
    message: String,
}

impl From<&CtlError> for Failed {
    fn from(error: &CtlError) -> Self {
        Self {
            code: error.code(),
            message: error.to_string(),
        }
    }
}

/// `failed` as STATUS says it: `error`, and `error_code` beside it.
fn failure(failed: Option<&Failed>) -> (Value, Value) {
    match failed {
        Some(failed) => (json!(failed.message), json!(failed.code)),
        None => (Value::Null, Value::Null),
    }
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct HostView {
    pub(super) running: bool,
    pub(super) service: Option<String>,
    pub(super) invitation: Option<String>,
    /// Why it cannot run, as last seen: when a lifecycle call holds the
    /// desktop host, status shows this.
    pub(super) blocked: Option<&'static str>,
    pub(super) error: Option<Failed>,
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct GatewayView {
    /// The port bound, while it runs.
    pub(super) port: Option<u16>,
    pub(super) url: Option<String>,
    pub(super) mcp_url: Option<String>,
    pub(super) error: Option<Failed>,
}

/// Computer use's state. Each lane is a lock of its own, so a host that
/// takes seconds to start holds up neither the gateway nor the list.
pub(crate) struct ComputerUse {
    pub(super) fleet: Arc<Fleet>,
    operator: pb_mapper_computer_mcp::Caller,
    pub(super) host: tokio::sync::Mutex<host::Lane>,
    /// Ops that take control away, which a host being started gives way to.
    pub(super) withdrawals: host::Withdrawals,
    pub(super) gateway: tokio::sync::Mutex<Option<Gateway>>,
    pub(super) computers: tokio::sync::Mutex<added::Added>,
    /// The settings the fleet's relay was made from.
    pub(super) relay: tokio::sync::Mutex<Option<AppConfig>>,
    pub(super) view: parking_lot::Mutex<View>,
    /// This computer, as the fleet lists it while its host runs.
    pub(super) this: parking_lot::Mutex<Option<Computer>>,
    /// The gateway's token, once read or made.
    pub(super) token: parking_lot::Mutex<Option<String>>,
    /// Seals the added computers; where nothing does, they last for the
    /// session.
    pub(super) seals: Seals,
}

impl Default for ComputerUse {
    fn default() -> Self {
        Self::sealed_by(platform_seals())
    }
}

/// The login Keychain's key, only this app's.
#[cfg(target_os = "macos")]
fn platform_seals() -> Seals {
    Seals {
        system: Some(Box::new(pb_mapper::desktop::trust::Keychain {
            service: "pb-mapper computer use",
            account: "v1",
        })),
        key_file: false,
    }
}

/// Current-user DPAPI under computer use's own entropy.
#[cfg(windows)]
fn platform_seals() -> Seals {
    Seals {
        system: Some(Box::new(pb_mapper::desktop::trust::CurrentUser {
            entropy: b"pb-mapper/computer-use/v1",
            description: "pb-mapper computer use",
        })),
        key_file: false,
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform_seals() -> Seals {
    Seals {
        system: None,
        key_file: cfg!(target_os = "linux"),
    }
}

impl ComputerUse {
    /// With `sealer` keeping the added computers, or none.
    #[cfg(test)]
    pub(crate) fn with_sealer(sealer: Option<BoxedSealer>) -> Self {
        Self::sealed_by(Seals {
            system: sealer,
            key_file: false,
        })
    }

    fn sealed_by(seals: Seals) -> Self {
        Self {
            fleet: Arc::new(Fleet::new()),
            operator: Default::default(),
            host: Default::default(),
            withdrawals: Default::default(),
            gateway: Default::default(),
            computers: Default::default(),
            relay: Default::default(),
            view: Default::default(),
            this: Default::default(),
            token: Default::default(),
            seals,
        }
    }

    pub(super) fn view(&self) -> View {
        self.view.lock().clone()
    }

    /// Changes the view with `change`; whether it reads otherwise now.
    pub(super) fn update(&self, change: impl FnOnce(&mut View)) -> bool {
        let mut view = self.view.lock();
        let before = view.clone();
        change(&mut view);
        *view != before
    }
}

pub(super) fn emit(origin: Origin) {
    events::emit(ChangeKind::ComputerUse, None, origin);
}

pub(super) async fn call(handle: &PbMapperHandle, request: Request) -> Result<Value, CtlError> {
    match request {
        Request::Status {} => {}
        Request::SetHost {
            enabled,
            shell,
            files,
        } => host::set(handle, enabled, shell, files).await?,
        Request::SetGateway { enabled, port } => gateway::set(handle, enabled, port).await?,
        Request::ResetToken {} => gateway::reset_token(handle).await?,
        Request::Restore {} => restore(handle).await,
        Request::Add { invitation, name } => added::add(handle, &invitation, name).await?,
        Request::AddSession { name } => added::add_session(handle, name).await?,
        Request::Remove { id } => added::remove(handle, &id).await?,
        Request::Rename { id, name } => added::rename(handle, &id, name).await?,
        Request::Check { id } => return computers::check(handle, &id).await,
        Request::LegacyVideo { id } => computers::legacy_video(handle, &id).await?,
        Request::Tools {} => {
            use pb_mapper_computer_mcp::{Catalogue, catalogue};
            return Ok(json!({"tools":catalogue(Catalogue::Shared)}));
        }
        Request::Tool {
            id,
            name,
            arguments,
        } => {
            if !arguments.is_object() {
                return Err(CtlError::invalid_argument(
                    "tool arguments must be an object",
                ));
            }
            let cu = &handle.computer_use;
            if !matches!(name.as_str(), "computer_session_state" | "action_result") {
                computers::sync_relay(handle).await;
                computers::refresh(handle).await;
            }
            return Ok(
                match pb_mapper_computer_mcp::call_from(
                    &cu.fleet,
                    &id,
                    Some(cu.operator),
                    &name,
                    arguments,
                )
                .await
                {
                    Ok(reply) => reply.envelope(),
                    Err(error) => json!({"ok":false,"error":error.failure,"receipt":error.receipt}),
                },
            );
        }
        Request::Activity { id } => {
            let cu = &handle.computer_use;
            let recent = cu
                .fleet
                .active_driver(&id)
                .map_err(|e| CtlError::not_found(e.to_string()))?
                .map(|driver| driver.for_caller(cu.operator).activity())
                .unwrap_or_default();
            return Ok(json!({"events":recent}));
        }
        Request::StopSteps { id } => {
            if let Some(driver) = handle
                .computer_use
                .fleet
                .active_driver(&id)
                .map_err(|e| CtlError::not_found(e.to_string()))?
            {
                driver.interrupt_steps();
            }
            return Ok(json!({}));
        }
        Request::Preview { id, max_size } => {
            return computers::preview(handle, &id, max_size).await;
        }
    }
    Ok(status(handle).await)
}

/// At app start: the fleet, the gateway and the host as the saved settings
/// say. What fails is shown in status, never refused.
async fn restore(handle: &PbMapperHandle) {
    computers::sync_relay(handle).await;
    computers::refresh(handle).await;
    gateway::restore(handle).await;
    host::reconcile(handle).await;
    emit(Origin::Ui);
}

/// After an op that may have started, stopped or restarted this app's
/// desktop host, or changed its control: the computer-use host follows.
pub(crate) async fn desktop_host_changed(handle: &PbMapperHandle) {
    if host::reconcile(handle).await {
        computers::refresh(handle).await;
        emit(Origin::Internal);
    }
}

/// After an op on the remembered computers, which computer use lists.
pub(crate) async fn computers_changed(handle: &PbMapperHandle) {
    if computers::refresh(handle).await {
        emit(Origin::Internal);
    }
}

/// After the relay settings were saved: computers are reached through them.
pub(crate) use computers::sync_relay as relay_changed;
pub(crate) use host::withdrawing;

/// STATUS: what is supported, the host, the gateway and the computers.
pub(super) async fn status(handle: &PbMapperHandle) -> Value {
    let cu = &handle.computer_use;
    computers::sync_relay(handle).await;
    if computers::refresh(handle).await {
        emit(Origin::Internal);
    }
    let settings = handle.state.lock().await.computer_use();
    let added = if added::refused(handle).await {
        "unavailable"
    } else {
        "available"
    };
    let view = cu.view();
    // Read now, unless a lifecycle call holds the desktop host.
    let blocked = handle
        .desktop
        .share_now()
        .map(|share| host::blocked(&share))
        .unwrap_or(view.host.blocked);
    let token = gateway::known_token(handle).await;
    let (host_error, host_error_code) = failure(view.host.error.as_ref());
    let (gateway_error, gateway_error_code) = failure(view.gateway.error.as_ref());
    json!({
        "supported": {"host": HOST_SUPPORTED, "gateway": true, "remember": cu.seals.any()},
        "host": {
            "enabled": settings.host,
            "running": view.host.running,
            "service": view.host.service,
            "invitation": view.host.invitation,
            "shell": settings.shell,
            "files": settings.files,
            "blocked": blocked,
            "error": host_error,
            "error_code": host_error_code,
        },
        "gateway": {
            "enabled": settings.gateway,
            "running": view.gateway.port.is_some(),
            "port": view.gateway.port.unwrap_or(settings.port),
            "url": view.gateway.url,
            "mcp_url": view.gateway.mcp_url,
            "token": token,
            "error": gateway_error,
            "error_code": gateway_error_code,
        },
        "computers": cu.fleet.inventory(),
        "added": added,
    })
}
