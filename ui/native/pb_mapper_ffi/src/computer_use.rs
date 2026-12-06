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
//! computer_use_preview       {id, max_size?}            → {format, data, width, height, tier}
//! ```
//!
//! STATUS's `added` is `unavailable` while the computers added for agents
//! cannot be read because what seals them refuses (a locked or denied
//! Keychain, DPAPI failing): they are left as they are, and the ops that
//! change them are `AGENT_COMPUTERS_UNAVAILABLE` until it answers.
//!
//! The gateway runs on macOS, Windows and Linux, the host on macOS and
//! Windows; on Android and iOS status says neither, and every other op is
//! `UNSUPPORTED`.

use crate::error::CtlError;
use crate::handle::PbMapperHandle;
use serde::Deserialize;
use serde_json::Value;

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod computers;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod gateway;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod host;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod live;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
use live as imp;

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
mod absent;
#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
use absent as imp;

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
pub(crate) use imp::ComputerUse;

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
#[cfg_attr(
    not(any(target_os = "macos", windows, target_os = "linux")),
    expect(
        dead_code,
        reason = "Android and iOS answer every op but status UNSUPPORTED, reading none of it"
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
    #[serde(rename = "computer_use_preview")]
    Preview {
        id: String,
        #[serde(default)]
        max_size: Option<u32>,
    },
}

/// The `computer_use_*` ops.
pub(crate) async fn call(handle: &PbMapperHandle, request: Value) -> Result<Value, CtlError> {
    let request: Request = serde_json::from_value(request)
        .map_err(|_| CtlError::invalid_argument("invalid computer use request"))?;
    imp::call(handle, request).await
}

/// After an op that may have started, stopped or restarted this app's
/// desktop host, or changed its control: the computer-use host follows.
pub(crate) async fn desktop_host_changed(handle: &PbMapperHandle) {
    imp::desktop_host_changed(handle).await;
}

/// `op`, a desktop op that withdraws control or stops sharing, run with the
/// computer-use host stopped first: agents lose this computer no later than
/// a viewer loses control. [`desktop_host_changed`] after it starts the
/// host again where control stayed.
pub(crate) async fn withdrawing<T>(handle: &PbMapperHandle, op: impl Future<Output = T>) -> T {
    imp::withdrawing(handle, op).await
}

/// After an op on the remembered computers, which computer use lists.
pub(crate) async fn computers_changed(handle: &PbMapperHandle) {
    imp::computers_changed(handle).await;
}

/// After the relay settings were saved: computers are reached through them.
pub(crate) async fn relay_changed(handle: &PbMapperHandle) {
    imp::relay_changed(handle).await;
}

#[cfg(test)]
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod tests;
