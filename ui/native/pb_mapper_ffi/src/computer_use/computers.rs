//! The fleet as the app keeps it: this computer while its computer-use
//! host runs, the remote desktop's remembered ones (the Windows vault), and
//! those added for agents (`added`), reached through the relay the
//! settings name; and the check and preview ops.

use super::added::{self, Attempt};
use crate::error::{CtlError, ErrorCode};
use crate::handle::PbMapperHandle;
use base64::Engine;
use pb_mapper_client::sdk::{ConnectOptions, PathPolicy};
use pb_mapper_computer_gateway::{Check, Computer, Source, Tier};
use pb_mapper_computer_proto::{Failure, FailureKind, ImageFormat};
use serde_json::{Value, json};

/// A preview's longest side unless asked otherwise, and its bounds.
const PREVIEW_SIZE: u32 = 640;
const PREVIEW_SIZES: std::ops::RangeInclusive<u32> = 64..=1568;

/// The fleet as it stands: this computer while it serves, the remembered
/// ones, then the added ones. Whether the list, or whether the added ones
/// could be read, reads otherwise now.
pub(super) async fn refresh(handle: &PbMapperHandle) -> bool {
    let cu = &handle.computer_use;
    let mut added = cu.computers.lock().await;
    let was = added.state();
    // Unread for now, the added ones are left out until they are.
    let _ = added::load(handle, &mut added, Attempt::WhenDue).await;
    let remembered = crate::desktop_computers::remembered(handle).await;
    let automatic = |computer: Computer| (computer, PathPolicy::Auto);
    let mut computers: Vec<_> = cu.this.lock().clone().into_iter().map(automatic).collect();
    for remembered in remembered {
        let path = if remembered.relay_only {
            PathPolicy::RelayOnly
        } else {
            PathPolicy::Auto
        };
        computers.push((
            Computer {
                id: remembered.id,
                name: remembered.name,
                source: Source::Remembered,
                computer: None,
                desktop: Some(remembered.invitation),
            },
            path,
        ));
    }
    computers.extend(added.listed().map(automatic));
    let before = cu.fleet.list();
    cu.fleet.replace_with_policies(computers).await;
    // A host stopped while this list was being read takes this computer
    // out without waiting for it (`host::withdrawing`): the list must not
    // put back what agents may no longer use.
    let withdrawn = cu.this.lock().is_none();
    if withdrawn {
        cu.fleet.remove(super::host::THIS).await;
    }
    observe_viewer(handle).await;
    cu.fleet.list() != before || added.state() != was
}

/// A viewer may predate the saved record or the gateway. Its invitation,
/// relay and namespace must all agree before sharing its path observation.
pub(crate) async fn observe_viewer(handle: &PbMapperHandle) {
    let cu = &handle.computer_use;
    let relay = cu.relay.lock().await;
    if let Some((connected, viewer)) = handle.desktop.observed_viewer()
        && relay
            .as_ref()
            .is_some_and(|r| r.server_address == connected.relay)
    {
        cu.fleet
            .observe_viewer(connected.namespace, &connected.invitation, &viewer);
    }
}

/// The fleet reaches computers through the relay the settings name, LAN
/// first as they say, made again only when they change.
pub(crate) async fn sync_relay(handle: &PbMapperHandle) {
    let cu = &handle.computer_use;
    let mut last = cu.relay.lock().await;
    let (config, client) = {
        let state = handle.state.lock().await;
        (state.get_config_status(), state.relay_client())
    };
    let same = last.as_ref().is_some_and(|last| {
        last.same_relay(&config)
            && last.lan_first == config.lan_first
            && last.lan_transport == config.lan_transport
    });
    match client {
        Ok(_) if same => {}
        Ok(client) => {
            let connect = ConnectOptions {
                path: PathPolicy::Auto,
                lan_first: config.lan_first,
                lan_transport: config.lan_transport,
                ..Default::default()
            };
            cu.fleet.set_relay(client, connect).await;
            *last = Some(config);
        }
        Err(_) => {
            if last.take().is_some() {
                cu.fleet.clear_relay().await;
            }
        }
    }
}

/// The code a failure of `kind` answers with.
fn code_for(kind: FailureKind) -> ErrorCode {
    match kind {
        FailureKind::InvalidRequest | FailureKind::Stale => ErrorCode::InvalidArgument,
        FailureKind::NotFound => ErrorCode::NotFound,
        FailureKind::Unsupported => ErrorCode::Unsupported,
        FailureKind::RoomFull => ErrorCode::RoomFull,
        FailureKind::NoCommonCodec => ErrorCode::NoCommonCodec,
        FailureKind::RoomRestarting => ErrorCode::RoomRestarting,
        FailureKind::Revoked | FailureKind::ControlDenied => ErrorCode::ControlDenied,
        FailureKind::LegacyVideo => ErrorCode::LegacyVideo,
        FailureKind::PermissionDenied | FailureKind::Disabled | FailureKind::SecureDesktop => {
            ErrorCode::AccessDenied
        }
        FailureKind::Timeout => ErrorCode::Timeout,
        FailureKind::Unreachable => ErrorCode::ServerUnreachable,
        FailureKind::Busy => ErrorCode::HostBusy,
        FailureKind::OutcomeUnknown
        | FailureKind::Partial
        | FailureKind::Failed
        | FailureKind::Unknown => ErrorCode::Internal,
    }
}

fn failure_error(failure: Failure) -> CtlError {
    CtlError::new(code_for(failure.kind), failure.message)
}

fn check_json(check: &Check) -> Value {
    let native = match &check.native {
        Ok(info) => json!({"ok": true, "code": null, "message": null,
            "os": info.os, "hostname": info.hostname}),
        Err(failure) => json!({"ok": false, "code": code_for(failure.kind),
            "message": failure.message, "os": null, "hostname": null}),
    };
    let desktop = match &check.desktop {
        Ok(()) => json!({"ok": true, "code": null, "message": null}),
        Err(failure) => json!({"ok": false, "code": code_for(failure.kind),
            "message": failure.message}),
    };
    let path = check.path().map_or("none", Tier::as_str);
    json!({"source": "active_check", "age_ms":0, "observed_at":check.observed_at, "path": path, "native": native, "desktop": desktop})
}

/// `computer_use_check`: which path to computer `id` works.
pub(super) async fn check(handle: &PbMapperHandle, id: &str) -> Result<Value, CtlError> {
    sync_relay(handle).await;
    refresh(handle).await;
    let check = handle
        .computer_use
        .fleet
        .check(id)
        .await
        .map_err(failure_error)?;
    Ok(check_json(&check))
}

/// A local operator opted into a single legacy stream. Checks, previews
/// and the agent gateway must never opt into a disruptive renegotiation.
pub(super) async fn legacy_video(handle: &PbMapperHandle, id: &str) -> Result<(), CtlError> {
    sync_relay(handle).await;
    refresh(handle).await;
    let driver = handle
        .computer_use
        .fleet
        .driver(id)
        .map_err(failure_error)?;
    driver.open_legacy_video().await.map_err(failure_error)
}

/// `computer_use_preview`: a small picture of computer `id`'s screen.
pub(super) async fn preview(
    handle: &PbMapperHandle,
    id: &str,
    max_size: Option<u32>,
) -> Result<Value, CtlError> {
    sync_relay(handle).await;
    refresh(handle).await;
    let size = max_size
        .unwrap_or(PREVIEW_SIZE)
        .clamp(*PREVIEW_SIZES.start(), *PREVIEW_SIZES.end());
    let preview = handle
        .computer_use
        .fleet
        .preview(id, size)
        .await
        .map_err(failure_error)?;
    Ok(json!({
        "source": "active_preview",
        "observed_at": preview.observed_at,
        "age_ms": preview.age_ms,
        "format": match preview.format {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpeg",
        },
        "data": base64::engine::general_purpose::STANDARD.encode(&preview.bytes),
        "width": preview.width,
        "height": preview.height,
        "tier": preview.tier.as_str(),
    }))
}
