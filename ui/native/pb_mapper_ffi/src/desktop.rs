//! The desktop over FFI. Lifecycle JSON (`pb_mapper_desktop_call_json`) runs
//! on Dart worker isolates under `block_on`. The viewer's hot ops
//! (`pb_mapper_desktop_viewer_call_json`) and its per-frame view leaf
//! (`pb_mapper_desktop_view_v2`) are synchronous and safe on the UI isolate:
//! they never enter the runtime or take a tokio lock. Video reaches native
//! consumers through `desktop_video.rs`, never through Dart. Temporary
//! endpoints belong to the app runtime, never a page widget; explicitly
//! configured background hosts belong to the Windows service.
use crate::{
    desktop_video,
    error::{CtlError, ErrorCode},
    handle::PbMapperHandle,
    response::{Reply, parse_c_string, respond},
};
use pb_mapper::desktop::{self, Invitation};
use pb_mapper_core::checksum::get_process_credential;
use serde::Deserialize;
use serde_json::{Value, json};
use std::ffi::c_char;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

mod background;
mod exchange;
mod host;
mod operators;
// What only a phone's hosts need. It names no Android API, so every
// platform builds and tests it.
#[cfg(any(target_os = "android", test))]
pub(crate) mod phone;
mod power;
pub(crate) mod trust;
mod viewer;

use background::{
    BackgroundCache, BackgroundVerb, HelperVerb, background_action, enable_host, helper_action,
    revoke_background, start_background,
};
#[cfg(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    target_os = "android"
))]
pub(crate) use host::DesktopShare;
#[cfg(any(target_os = "android", all(test, any(target_os = "macos", windows))))]
pub(crate) use host::HostRelay;
// A phone's computer use reads it as a share; its tests build one.
#[cfg(any(target_os = "macos", windows))]
pub(crate) use host::LocalShare;
#[cfg(any(target_os = "macos", windows, target_os = "android"))]
pub(crate) use host::RelayIdentity;
use host::{
    HostChange, HostSlot, HostStart, Start, host_end_session, host_permission, host_restore,
    host_restore_display_mode, host_status, host_stop, restart_host, revoke_trust_with_background,
    start_local, trust_status,
};
pub(crate) use viewer::Connected;
use viewer::{ConnectRequest, Live, PendingConnect, connect_request, inspection, invitation_error};
pub use viewer::{
    PbDesktopViewV1, PbDesktopViewV2, pb_mapper_desktop_view_v1, pb_mapper_desktop_view_v2,
    pb_mapper_desktop_viewer_call_json,
};

/// The longest lifecycle request.
const MAX_REQUEST: usize = 16 * 1024;

#[derive(Default)]
pub(crate) struct DesktopState {
    pub(crate) proxies: std::sync::OnceLock<Arc<crate::ctl::server::Proxies>>,
    transfers: exchange::Transfers,
    // Outbound connection setup must never hold the local host's stop/revoke
    // lock. Each endpoint owns its lifecycle independently.
    host: tokio::sync::Mutex<HostSlot>,
    /// Hot ops read it on the UI isolate, so it is never held across an
    /// await. Where both are taken, `connecting` comes first.
    viewer: parking_lot::RwLock<Option<Live>>,
    connecting: parking_lot::Mutex<Option<PendingConnect>>,
    viewer_epoch: AtomicU64,
    background: Arc<parking_lot::Mutex<BackgroundCache>>,
    /// The settings' relay scope as last read, for a status poll that finds
    /// the settings locked: it never waits for them.
    relay: parking_lot::Mutex<Option<RelayScope>>,
    /// A phone's host is stopped when its screen share ends
    /// (`phone::follow_screen_share`): set once for this state.
    #[cfg(any(target_os = "android", test))]
    share_followed: std::sync::atomic::AtomicBool,
}
/// The relay and credential namespace the settings name: where a host
/// started now is published, and what `matches_relay` compares with.
#[derive(Clone)]
struct RelayScope {
    server: String,
    namespace: Option<u64>,
}
impl RelayScope {
    /// A host published on `server` under `namespace` is where the settings
    /// publish: the same address, compared as the service and the remembered
    /// grant compare it, and the same namespace.
    fn holds(&self, server: &str, namespace: Option<u64>) -> bool {
        self.namespace.is_some() && self.namespace == namespace && self.server == server
    }
}

impl Drop for DesktopState {
    /// Destroying the handle closes the viewer's video source, so native
    /// consumers exit even when Dart never disconnected.
    fn drop(&mut self) {
        if let Some(live) = self.viewer.get_mut().take() {
            desktop_video::remove_source(live.source);
        }
    }
}
impl DesktopState {
    /// The settings' relay scope without waiting for the settings lock: the
    /// last one read while another call holds it, none before the first.
    async fn relay_scope(
        &self,
        settings: &tokio::sync::Mutex<crate::state::PbMapperState>,
    ) -> Option<RelayScope> {
        let Ok(state) = settings.try_lock() else {
            return self.relay.lock().clone();
        };
        let scope = RelayScope {
            server: state.get_config_status().server_address,
            namespace: credential_namespace(),
        };
        *self.relay.lock() = Some(scope.clone());
        Some(scope)
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Capabilities,
    SetKeepAwake {
        enabled: bool,
    },
    HostStatus,
    TrustStatus,
    TrustRevoke,
    HostRestore,
    /// Put back the display mode a viewer changed, of whichever host this
    /// app shows: its own, or the background service's.
    HostRestoreDisplayMode,
    HostEnable {
        service: String,
        display_id: u32,
        allow_control: bool,
    },
    HelperAction {
        action: HelperVerb,
    },
    /// `move_relay`: the owner confirmed that a `start` may move the host
    /// to another relay or namespace, with a new invitation.
    BackgroundAction {
        action: BackgroundVerb,
        #[serde(default)]
        move_relay: bool,
    },
    HostStart(HostStart),
    HostPair,
    HostIssue {
        role: desktop::access::Role,
        #[serde(default)]
        manager: bool,
    },
    HostOperators,
    HostControlLimits {
        limits: desktop::access::ControlLimits,
    },
    HostRevokeAgent {
        run: String,
        participant: u32,
    },
    ManageControl {
        invitation: String,
        relay_only: bool,
        command: desktop::access::Command,
    },
    HostStop {
        #[serde(default)]
        on_exit: bool,
    },
    HostPermission {
        allow_control: bool,
    },
    HostEndSession,
    HostSetDisplay {
        display_id: u32,
    },
    /// Ask the owner for a permission hosting needs, where the operating
    /// system asks (macOS): `granted` says whether it is now.
    HostRequestPermission {
        permission: desktop::Permission,
    },
    HostRename {
        service: String,
    },
    InspectInvitation {
        invitation: String,
    },
    Connect(ConnectRequest),
    Disconnect,
}

impl Request {
    /// Whether the op may start, stop or restart this app's desktop host, or
    /// allow or withdraw control: what computer use follows.
    fn moves_host(&self) -> bool {
        match self {
            Self::HostEnable { .. }
            | Self::HelperAction { .. }
            | Self::BackgroundAction { .. }
            | Self::HostPair
            | Self::HostStart(_)
            | Self::HostStop { .. }
            | Self::HostPermission { .. }
            | Self::HostRestore
            | Self::HostSetDisplay { .. }
            | Self::HostRename { .. }
            | Self::TrustRevoke => true,
            Self::Capabilities
            | Self::SetKeepAwake { .. }
            | Self::HostStatus
            | Self::TrustStatus
            | Self::HostRestoreDisplayMode
            | Self::HostEndSession
            | Self::HostRequestPermission { .. }
            | Self::HostIssue { .. }
            | Self::HostOperators
            | Self::HostControlLimits { .. }
            | Self::HostRevokeAgent { .. }
            | Self::ManageControl { .. }
            | Self::InspectInvitation { .. }
            | Self::Connect(_)
            | Self::Disconnect => false,
        }
    }

    /// Whether the op may withdraw a viewer's control or end this app's own
    /// sharing, which computer use rides on: its host stops before the op,
    /// not after. Besides withdrawing control and stopping, that is handing
    /// the desktop to the background service (`host_enable`, a restore of a
    /// grant the service owns, a resume through setup), which stops or adopts
    /// this app's host and may wait on a Windows prompt meanwhile, and
    /// disabling or removing the helper a privileged host runs through.
    /// Installing the helper is not one: it is refused while this app
    /// shares, and with nothing shared no computer-use host runs, so
    /// stopping it would only end what agents were doing.
    fn withdraws_control(&self) -> bool {
        match self {
            Self::HostPermission { allow_control } => !allow_control,
            Self::BackgroundAction { action, .. } => match action {
                BackgroundVerb::Start => true,
                BackgroundVerb::Status => false,
            },
            Self::HelperAction { action } => match action {
                HelperVerb::Install => false,
                HelperVerb::Disable | HelperVerb::Uninstall => true,
            },
            // A display switch and a rename restart the desktop host: it
            // stops before its replacement registers, so agents go first.
            Self::HostPair
            | Self::HostStop { .. }
            | Self::TrustRevoke
            | Self::HostEnable { .. }
            | Self::HostRestore
            | Self::HostSetDisplay { .. }
            | Self::HostRename { .. } => true,
            Self::HostStart(_)
            | Self::Capabilities
            | Self::SetKeepAwake { .. }
            | Self::HostStatus
            | Self::TrustStatus
            | Self::HostRestoreDisplayMode
            | Self::HostEndSession
            | Self::HostRequestPermission { .. }
            | Self::HostIssue { .. }
            | Self::HostOperators
            | Self::HostControlLimits { .. }
            | Self::HostRevokeAgent { .. }
            | Self::ManageControl { .. }
            | Self::InspectInvitation { .. }
            | Self::Connect(_)
            | Self::Disconnect => false,
        }
    }
}

/// The namespace the process credential owns, if there is one.
fn credential_namespace() -> Option<u64> {
    get_process_credential()
        .ok()
        .map(|credential| credential.key_id())
}

fn err(e: impl std::fmt::Display) -> CtlError {
    CtlError::io(e.to_string())
}

/// A host that would not start or restart: `PERMISSION_MISSING` where the
/// operating system has not granted what it needs, else `IO`.
fn host_err(failure: std::io::Error) -> CtlError {
    if desktop::failure_kind(&failure) == Some(desktop::FailureKind::PermissionMissing) {
        CtlError::new(ErrorCode::PermissionMissing, failure.to_string())
    } else {
        err(failure)
    }
}

/// `work` run off the runtime, as file, service and OS-query work is. One
/// that panicked hit a bug, which trying again would hit again: `INTERNAL`,
/// never `IO`, which has a viewer connect again.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, CtlError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|failure| CtlError::internal(failure.to_string()))
}

/// A maximum frame rate as `connect` and a remembered computer take it: 0
/// for Auto, otherwise one the user chose, 30..=120.
pub(crate) fn valid_max_fps(max_fps: u32) -> bool {
    max_fps == 0 || (30..=120).contains(&max_fps)
}

/// The lifecycle ops and the remembered computers. They run under
/// `block_on`, so call this from a background isolate, never the UI one.
/// Anything else is `INVALID_ARGUMENT`. Free the reply with
/// `pb_mapper_free_string`.
///
/// # Safety
/// `handle` must be null or a live handle, and `request` null or a
/// NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pb_mapper_desktop_call_json(
    handle: *mut PbMapperHandle,
    request: *const c_char,
) -> *mut c_char {
    // SAFETY: null or live, as the caller guarantees.
    respond(unsafe { handle.as_ref() }, |handle| {
        // SAFETY: null or NUL-terminated, as the caller guarantees.
        let text = unsafe { parse_c_string(request, "request") }?;
        if text.len() > 2 * 1024 * 1024 {
            return Err(CtlError::invalid_argument("desktop request too large"));
        }
        let request = serde_json::from_str::<Value>(&text)
            .map_err(|_| CtlError::invalid_argument("invalid desktop request"))?;
        // The remembered computers and computer use have their own strict
        // request types.
        let op = request["op"].as_str().unwrap_or_default();
        if text.len() > MAX_REQUEST && !matches!(op, "exchange_publish" | "computer_use_tool") {
            return Err(CtlError::invalid_argument("desktop request too large"));
        }
        let reply = if op.starts_with("exchange_") {
            handle.runtime.block_on(exchange::call(handle, request))
        } else if op.starts_with("computers_") {
            let reply = handle
                .runtime
                .block_on(crate::desktop_computers::call(handle, request));
            // Computer use lists the remembered computers too.
            handle
                .runtime
                .block_on(crate::computer_use::computers_changed(handle));
            reply
        } else if op.starts_with("computer_use_") {
            handle
                .runtime
                .block_on(crate::computer_use::call(handle, request))
        } else {
            let request = serde_json::from_value::<Request>(request)
                .map_err(|_| CtlError::invalid_argument("invalid desktop request"))?;
            let moves_host = request.moves_host();
            let reply = if request.withdraws_control() {
                // Agents lose this computer before a viewer loses control.
                handle.runtime.block_on(crate::computer_use::withdrawing(
                    handle,
                    call(handle, request),
                ))
            } else {
                handle.runtime.block_on(call(handle, request))
            };
            // Computer use runs only beside this app's host, with control.
            if moves_host {
                handle
                    .runtime
                    .block_on(crate::computer_use::desktop_host_changed(handle));
            }
            reply
        };
        reply.map(Reply::Data)
    })
}

/// The `capabilities` op's `capabilities`: the keys the app has always read,
/// why this computer cannot host, when it cannot, whether it shares through
/// the background service (Windows' helper) or from the app alone, and the
/// permissions hosting needs where the operating system asks for them
/// (macOS).
fn capabilities_json(support: desktop::HostSupport) -> Value {
    json!({
        "host": support.host,
        "viewer": support.viewer,
        "secure_desktop": support.secure_desktop,
        "mode": if support.os == Some(desktop::HostOs::Windows) {
            "windows_desktop"
        } else {
            "native_viewer"
        },
        "reason": support.reason,
        "background_service": cfg!(windows),
        "permissions": support.permissions,
    })
}

/// The name a host on this device is shared under unless its owner gives
/// another. A phone's own: its host name is `localhost`, so the app could
/// tell no two phones apart by it. `None` elsewhere: the app names the
/// computer by its host name.
#[cfg(target_os = "android")]
async fn default_service(handle: &PbMapperHandle) -> Option<String> {
    let directory = handle.state.lock().await.desktop_config_dir();
    let named = blocking(move || {
        let identities = phone::identities(&directory)?;
        phone::default_name(&identities.screen)
    })
    .await;
    match named {
        Ok(Ok(name)) => Some(format!("desktop:{name}")),
        Ok(Err(failure)) | Err(failure) => {
            tracing::warn!(event = "phone_name_unavailable", %failure);
            None
        }
    }
}
#[cfg(not(target_os = "android"))]
async fn default_service(_: &PbMapperHandle) -> Option<String> {
    None
}

/// The `capabilities` op: what this computer can do, its displays, the
/// helper's state and, on a phone, the name it is shared under by default.
async fn capabilities(handle: &PbMapperHandle) -> Result<Value, CtlError> {
    let default_service = default_service(handle).await;
    blocking(move || {
        // The app's first question: once per process, put back a
        // display mode a host of this app left changed when it died.
        static RECOVERED: std::sync::Once = std::sync::Once::new();
        RECOVERED.call_once(|| {
            if let Err(failure) = desktop::recover_display_modes(None) {
                tracing::warn!(event = "display_modes_not_recovered", %failure);
            }
        });
        let displays = desktop::displays();
        #[cfg(windows)]
        let helper = serde_json::to_value(desktop::privileged::status()).ok();
        #[cfg(not(windows))]
        let helper: Option<Value> = None;
        json!({
            "capabilities": capabilities_json(desktop::host_support()),
            "helper": helper,
            "displays": displays.as_ref().ok(),
            "message": displays.err().map(|e| e.to_string()),
            "default_service": default_service,
        })
    })
    .await
}

async fn call(handle: &PbMapperHandle, request: Request) -> Result<Value, CtlError> {
    match request {
        Request::Capabilities => capabilities(handle).await,
        Request::SetKeepAwake { enabled } => power::set_keep_awake(handle, enabled).await,
        Request::HelperAction { action } => helper_action(handle, action).await,
        Request::TrustStatus => trust_status(handle).await,
        Request::TrustRevoke => revoke_trust_with_background(handle, revoke_background(handle))
            .await
            .map(|()| json!({})),
        Request::HostStatus => host_status(handle).await,
        Request::BackgroundAction { action, move_relay } => {
            background_action(handle, action, move_relay).await
        }
        Request::HostEnable {
            service,
            display_id,
            allow_control,
        } => {
            let mut slot = handle.desktop.host.lock().await;
            enable_host(handle, &mut slot, service, display_id, allow_control, true).await
        }
        Request::HostRestore => host_restore(handle).await,
        Request::HostPair => restart_host(handle, HostChange::Pair).await,
        Request::HostIssue { role, manager } => operators::issue(handle, role, manager).await,
        Request::HostOperators => operators::roster(handle, None).await,
        Request::HostControlLimits { limits } => operators::roster(handle, Some(limits)).await,
        Request::HostRevokeAgent { run, participant } => {
            operators::revoke(handle, run, participant).await
        }
        Request::ManageControl {
            invitation,
            relay_only,
            command,
        } => viewer::manage(handle, &invitation, relay_only, command).await,
        Request::HostStart(start) if start.background => start_background(handle, start).await,
        Request::HostStart(start) => start_local(handle, Start::Fresh(start)).await,
        Request::HostStop { on_exit } => host_stop(handle, on_exit).await,
        Request::HostPermission { allow_control } => host_permission(handle, allow_control).await,
        Request::HostRestoreDisplayMode => host_restore_display_mode(handle).await,
        Request::HostEndSession => host_end_session(handle).await,
        Request::HostSetDisplay { display_id } => {
            restart_host(handle, HostChange::Display(display_id)).await
        }
        Request::HostRename { service } => restart_host(handle, HostChange::Service(service)).await,
        Request::HostRequestPermission { permission } => {
            blocking(move || json!({"granted": desktop::request_permission(permission)})).await
        }
        Request::InspectInvitation { invitation } => Ok(inspection(
            &Invitation::decode_viewer(&invitation).map_err(invitation_error)?,
        )),
        Request::Connect(request) => connect_request(handle, request).await,
        Request::Disconnect => handle.desktop.disconnect_viewer().await.map(|()| json!({})),
    }
}

#[cfg(test)]
mod tests;
