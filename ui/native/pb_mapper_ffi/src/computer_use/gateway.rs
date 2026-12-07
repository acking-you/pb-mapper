//! The gateway: agents on this machine reach the fleet over MCP and REST on
//! 127.0.0.1, with a token kept in a file only this user reads. Turned on,
//! it is saved on only once it listens; at app start it listens again as
//! saved, and says why where it cannot.

use super::live::{self, ComputerUse, GatewayView};
use crate::ctl::Origin;
use crate::error::CtlError;
use crate::handle::PbMapperHandle;
use pb_mapper_computer_gateway::{Gateway, GatewayError, GatewayOptions, generate_token};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TOKEN_FILE: &str = "computer-use-token";

async fn token_path(handle: &PbMapperHandle) -> PathBuf {
    handle
        .state
        .lock()
        .await
        .desktop_config_dir()
        .join(TOKEN_FILE)
}

/// A saved token: 16 to 256 base64url characters.
fn read_token(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let token = text.trim();
    let valid = (16..=256).contains(&token.len())
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    valid.then(|| token.to_string())
}

/// The token as saved, without making one.
pub(super) async fn known_token(handle: &PbMapperHandle) -> Option<String> {
    if let Some(token) = handle.computer_use.token.lock().clone() {
        return Some(token);
    }
    let path = token_path(handle).await;
    let read = crate::desktop::blocking(move || read_token(&path))
        .await
        .ok()
        .flatten();
    if let Some(token) = &read {
        *handle.computer_use.token.lock() = Some(token.clone());
    }
    read
}

/// The token, made and saved now when there is none.
async fn token(handle: &PbMapperHandle) -> Result<String, CtlError> {
    match known_token(handle).await {
        Some(token) => Ok(token),
        None => renew(handle).await,
    }
}

/// A new token, saved: every agent must be given it again.
async fn renew(handle: &PbMapperHandle) -> Result<String, CtlError> {
    let token = generate_token().map_err(|error| CtlError::internal(error.to_string()))?;
    let path = token_path(handle).await;
    let saved = token.clone();
    crate::desktop::blocking(move || crate::desktop::trust::write_private(&path, saved.as_bytes()))
        .await??;
    *handle.computer_use.token.lock() = Some(token.clone());
    Ok(token)
}

fn gateway_error(error: GatewayError, port: u16) -> CtlError {
    if error.port_taken() {
        return CtlError::address_in_use(format!(
            "another program listens on port {port} of this computer's loopback (127.0.0.1 or ::1): choose another port"
        ));
    }
    let message = error.to_string();
    match error {
        GatewayError::Bind(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            // Below 1024 on Unix that is the rule for every program but
            // root's; elsewhere (Windows) the system keeps the port for
            // itself, above 1024 too, and an administrator gets no further.
            CtlError::invalid_argument(if cfg!(unix) && port < 1024 {
                format!(
                    "this computer lets only an administrator's programs listen on port {port}: choose one from 1024 up"
                )
            } else {
                format!(
                    "this computer keeps port {port} for itself and lets no program listen on it: choose another port"
                )
            })
        }
        GatewayError::Bind(_) => CtlError::io(message),
        GatewayError::WeakToken | GatewayError::Random => CtlError::internal(message),
    }
}

/// Shows `gateway`, or none running and why.
fn show(cu: &ComputerUse, gateway: Option<&Gateway>, error: Option<&CtlError>) -> bool {
    cu.update(|view| {
        view.gateway = GatewayView {
            port: gateway.map(|gateway| gateway.addr().port()),
            url: gateway.map(Gateway::url),
            mcp_url: gateway.map(Gateway::mcp_url),
            error: error.map(Into::into),
        }
    })
}

/// `computer_use_set_gateway`. Turned on, it listens before it is saved
/// on: a port another program has is `ADDRESS_IN_USE` and changes
/// nothing. Port 0 is any free one. Turned off, it lets go of every
/// computer agents were working.
pub(super) async fn set(
    handle: &PbMapperHandle,
    enabled: bool,
    port: Option<u16>,
) -> Result<(), CtlError> {
    let cu = &handle.computer_use;
    let mut lane = cu.gateway.lock().await;
    let port = match port {
        Some(port) => port,
        None => handle.state.lock().await.computer_use().port,
    };
    if enabled {
        let token = token(handle).await?;
        super::computers::sync_relay(handle).await;
        super::computers::refresh(handle).await;
        let listening = lane
            .as_ref()
            .is_some_and(|gateway| port == 0 || gateway.addr().port() == port);
        let started = if listening {
            None
        } else {
            let gateway = Gateway::start(Arc::clone(&cu.fleet), GatewayOptions::new(port, token))
                .await
                .map_err(|error| gateway_error(error, port))?;
            Some(gateway)
        };
        let saved = {
            let mut state = handle.state.lock().await;
            let mut settings = state.computer_use();
            settings.gateway = true;
            settings.port = port;
            state.save_computer_use(settings)
        };
        if let Err(failure) = saved {
            if let Some(started) = started {
                started.stop().await;
            }
            return Err(failure);
        }
        if let Some(started) = started
            && let Some(old) = lane.replace(started)
        {
            old.stop().await;
        }
    } else {
        {
            let mut state = handle.state.lock().await;
            let mut settings = state.computer_use();
            settings.gateway = false;
            settings.port = port;
            state.save_computer_use(settings)?;
        }
        if let Some(gateway) = lane.take() {
            gateway.stop().await;
        }
        // No agent can reach the computers now: their remote desktop
        // sessions, the input control those hold, and their connections go
        // too, as the headless gateway's do when it stops.
        cu.fleet.close().await;
    }
    show(cu, lane.as_ref(), None);
    live::emit(Origin::Ui);
    Ok(())
}

/// `computer_use_reset_token`: a new token, refused to nobody but its
/// holders from now on.
pub(super) async fn reset_token(handle: &PbMapperHandle) -> Result<(), CtlError> {
    let lane = handle.computer_use.gateway.lock().await;
    let token = renew(handle).await?;
    if let Some(gateway) = lane.as_ref() {
        gateway
            .set_token(token)
            .map_err(|error| CtlError::internal(error.to_string()))?;
    }
    live::emit(Origin::Ui);
    Ok(())
}

/// At app start: listening again if saved on; why not, if it cannot.
pub(super) async fn restore(handle: &PbMapperHandle) {
    let cu = &handle.computer_use;
    let mut lane = cu.gateway.lock().await;
    let settings = handle.state.lock().await.computer_use();
    if !settings.gateway || lane.is_some() {
        return;
    }
    let started = match token(handle).await {
        Ok(token) => Gateway::start(
            Arc::clone(&cu.fleet),
            GatewayOptions::new(settings.port, token),
        )
        .await
        .map_err(|error| gateway_error(error, settings.port)),
        Err(failure) => Err(failure),
    };
    match started {
        Ok(gateway) => {
            *lane = Some(gateway);
            show(cu, lane.as_ref(), None);
        }
        Err(failure) => {
            tracing::warn!(event = "computer_use_gateway_not_restored", %failure);
            show(cu, None, Some(&failure));
        }
    }
}
