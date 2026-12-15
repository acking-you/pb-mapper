//! Computer use in the app: the `computer_use_*` ops of
//! `pb_mapper_desktop_call_json`.
//!
//! Agents may use this computer while the app shares its desktop with
//! control allowed: the computer-use host shares the desktop host's
//! identity, certificate and token, as `computer:<name>` beside
//! `desktop:<name>`, and starts and stops with it. Agents on this machine
//! reach every computer the app knows through the gateway: MCP (Streamable
//! HTTP) and REST on 127.0.0.1 behind a bearer token.
//!
//! ```text
//! computer_use_status        {}                         → STATUS
//! computer_use_set_host      {enabled, shell, files}    → STATUS
//! computer_use_set_gateway   {enabled, port?}           → STATUS
//! computer_use_reset_token   {}                         → STATUS
//! computer_use_restore       {}                         → STATUS, once at app start
//! computer_use_add           {invitation, name?}        → STATUS (pbc1 or pbd1)
//! computer_use_add_session   {name?}                    → STATUS (the live viewer's computer)
//! computer_use_remove        {id}                       → STATUS
//! computer_use_rename        {id, name}                 → STATUS
//! computer_use_check         {id}                       → {path, native, desktop}
//! computer_use_legacy_video  {id}                       → status
//! computer_use_preview       {id, max_size?}            → {format, data, width, height, tier}
//! ```
//!
//! STATUS's `added` is `unavailable` while the computers added for agents
//! cannot be read because what seals them refuses (a locked or denied
//! Keychain, DPAPI failing): they are left as they are, and the ops that
//! change them are `AGENT_COMPUTERS_UNAVAILABLE` until it answers.
//!
//! The gateway runs on macOS, Windows and Linux, the host on macOS and
//! Windows beside the desktop host. On Android the host follows a switch
//! of its own, through the app's accessibility service (`phone`), beside
//! the desktop host while the screen is shared and alone otherwise: status,
//! set_host and restore are served, and STATUS's `host.accessibility` says
//! whether the service is on. On iOS status says neither, and every other
//! op is `UNSUPPORTED`.

use crate::error::CtlError;
use crate::handle::PbMapperHandle;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
use pb_mapper::desktop::exchange::Endpoint;
use serde::Deserialize;
use serde_json::Value;

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod added;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod computers;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
pub(crate) use computers::observe_viewer;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod gateway;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod host;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod live;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
use live as imp;

// The phone's host names no Android API: where the desktop's relay session
// is built, its tests build it too.
#[cfg(any(target_os = "android", all(test, any(target_os = "macos", windows))))]
mod phone;
#[cfg(target_os = "android")]
use phone as imp;

#[cfg(not(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    target_os = "android"
)))]
mod absent;
#[cfg(not(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    target_os = "android"
)))]
use absent as imp;

#[cfg(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    target_os = "android"
))]
pub(crate) use imp::ComputerUse;
// What the rest of the library tells computer use: the desktop host
// changed, an op is about to withdraw control, the remembered computers
// changed, the relay settings were saved.
pub(crate) use imp::{computers_changed, desktop_host_changed, relay_changed, withdrawing};
// A phone's own: Android or its owner ended the screen share.
#[cfg(target_os = "android")]
pub(crate) use imp::screen_share_ended;

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
#[cfg_attr(
    not(any(target_os = "macos", windows, target_os = "linux")),
    expect(
        dead_code,
        reason = "Android serves only the host's ops and iOS none, reading no other op's fields"
    )
)]
enum Request {
    #[serde(rename = "computer_use_status")]
    Status {},
    #[serde(rename = "computer_use_set_host")]
    SetHost {
        enabled: bool,
        shell: bool,
        files: bool,
    },
    /// No port: the one saved.
    #[serde(rename = "computer_use_set_gateway")]
    SetGateway {
        enabled: bool,
        #[serde(default)]
        port: Option<u16>,
    },
    #[serde(rename = "computer_use_reset_token")]
    ResetToken {},
    #[serde(rename = "computer_use_restore")]
    Restore {},
    #[serde(rename = "computer_use_add")]
    Add {
        invitation: String,
        #[serde(default)]
        name: Option<String>,
    },
    #[serde(rename = "computer_use_add_session")]
    AddSession {
        #[serde(default)]
        name: Option<String>,
    },
    #[serde(rename = "computer_use_remove")]
    Remove { id: String },
    #[serde(rename = "computer_use_rename")]
    Rename { id: String, name: String },
    #[serde(rename = "computer_use_check")]
    Check { id: String },
    #[serde(rename = "computer_use_legacy_video")]
    LegacyVideo { id: String },
    #[serde(rename = "computer_use_tools")]
    Tools {},
    #[serde(rename = "computer_use_tool")]
    Tool {
        id: String,
        name: String,
        arguments: Value,
    },
    #[serde(rename = "computer_use_activity")]
    Activity { id: String },
    #[serde(rename = "computer_use_stop_steps")]
    StopSteps { id: String },
    #[serde(rename = "computer_use_preview")]
    Preview {
        id: String,
        #[serde(default)]
        max_size: Option<u32>,
    },
}

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
impl ComputerUse {
    pub(crate) fn attach_ssh_proxy(
        &self,
        proxy: std::sync::Arc<pb_mapper_computer_gateway::AgentProxy>,
    ) {
        self.fleet.attach_ssh_proxy(proxy);
    }
}

/// Open the same peer an agent tool uses, with the local workbench's
/// identity. Keep picker paths inside the desktop API. A standing transfer
/// never discovers a replacement driver when its device disappears.
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
pub(crate) async fn sharing_endpoint(
    handle: &PbMapperHandle,
    id: &str,
    opening: bool,
) -> Result<Endpoint<pb_mapper_computer_gateway::AgentConnector>, CtlError> {
    let fleet = &handle.computer_use.fleet;
    let driver = if opening {
        computers::sync_relay(handle).await;
        computers::refresh(handle).await;
        fleet
            .driver(id)
            .map_err(|e| CtlError::not_found(e.to_string()))?
    } else {
        fleet
            .active_driver(id)
            .map_err(|e| CtlError::not_found(e.to_string()))?
            .ok_or_else(|| CtlError::not_found("the device disconnected"))?
    };
    driver
        .exchange()
        .map_err(|e| CtlError::unsupported(e.to_string()))
}

/// The `computer_use_*` ops.
pub(crate) async fn call(handle: &PbMapperHandle, request: Value) -> Result<Value, CtlError> {
    let request: Request = serde_json::from_value(request)
        .map_err(|_| CtlError::invalid_argument("invalid computer use request"))?;
    imp::call(handle, request).await
}

#[cfg(test)]
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod tests;
