//! Local and remote server management FFI entrypoints.
//!
//! The remote relay's questions are not asked under the state lock: each
//! takes it only for the settings and client it asks with, so a relay that
//! is slow or silent holds up no other call. See `state::status`.

use std::ffi::{c_char, c_int};

use serde_json::json;

use crate::ctl::Origin;
use crate::events;
use crate::handle::PbMapperHandle;
use crate::response::{Reply, json_or, parse_c_string, respond};

/// Start pb-mapper server. A nonzero `quic_port` also takes QUIC on that
/// UDP port; zero offers none.
///
/// # Safety
/// `handle` must be null or come from `pb_mapper_create` and not yet be
/// destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pb_mapper_start_server(
    handle: *mut PbMapperHandle,
    port: u16,
    enable_keep_alive: c_int,
    quic_port: u16,
) -> *mut c_char {
    // SAFETY: null or live, as the caller guarantees.
    respond(unsafe { handle.as_ref() }, |handle| {
        handle.runtime.block_on(async {
            handle
                .state
                .lock()
                .await
                .start_server(
                    port,
                    enable_keep_alive != 0,
                    (quic_port != 0).then_some(quic_port),
                )
                .await
        })?;
        events::emit(events::ChangeKind::Server, None, Origin::Ui);
        Ok(Reply::Message("server started".into()))
    })
}

/// Stop pb-mapper server, and the tunnels through it; a tunnel through
/// another relay keeps running.
///
/// # Safety
/// `handle` must be null or come from `pb_mapper_create` and not yet be
/// destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pb_mapper_stop_server(handle: *mut PbMapperHandle) -> *mut c_char {
    // SAFETY: null or live, as the caller guarantees.
    respond(unsafe { handle.as_ref() }, |handle| {
        handle
            .runtime
            .block_on(async { handle.state.lock().await.stop_server().await })?;
        events::emit(events::ChangeKind::Server, None, Origin::Ui);
        Ok(Reply::Message("server stopped".into()))
    })
}

/// Get local server status (running/uptime).
///
/// # Safety
/// `handle` must be null or come from `pb_mapper_create` and not yet be
/// destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pb_mapper_get_local_server_status_json(
    handle: *mut PbMapperHandle,
) -> *mut c_char {
    // SAFETY: null or live, as the caller guarantees.
    respond(unsafe { handle.as_ref() }, |handle| {
        // Inside the runtime: a stale figure starts a read on it.
        let status = handle
            .runtime
            .block_on(async { handle.state.lock().await.get_local_server_status() });
        Ok(Reply::Data(json_or(status, json!({}))))
    })
}

/// The connections the remote server holds for one service key.
///
/// The status detail's `serverMap` is a Debug dump of the whole map and is not
/// something a UI should be parsing. This answers the same question with the
/// protocol's own structured query, one key at a time.
///
/// # Safety
/// `handle` must be null or come from `pb_mapper_create` and not yet be
/// destroyed, and each string argument null or a NUL-terminated string
/// that stays valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pb_mapper_get_service_conns_json(
    handle: *mut PbMapperHandle,
    service_key: *const c_char,
) -> *mut c_char {
    // SAFETY: null or live, as the caller guarantees.
    respond(unsafe { handle.as_ref() }, |handle| {
        // SAFETY: null or NUL-terminated, as the caller guarantees.
        let service_key = unsafe { parse_c_string(service_key, "service_key") }?;
        let conns = handle
            .runtime
            .block_on(crate::state::get_service_conns(&handle.state, service_key))?;
        Ok(Reply::Data(json_or(conns, json!([]))))
    })
}

/// Get server status detail (remote server).
///
/// # Safety
/// `handle` must be null or come from `pb_mapper_create` and not yet be
/// destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pb_mapper_get_server_status_detail_json(
    handle: *mut PbMapperHandle,
) -> *mut c_char {
    // SAFETY: null or live, as the caller guarantees.
    respond(unsafe { handle.as_ref() }, |handle| {
        let detail = handle
            .runtime
            .block_on(crate::state::get_server_status_detail(&handle.state));
        Ok(Reply::Data(json_or(detail, json!({}))))
    })
}

/// Force-refresh server status (blocks until network result is available).
///
/// # Safety
/// `handle` must be null or come from `pb_mapper_create` and not yet be
/// destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pb_mapper_force_refresh_server_status_json(
    handle: *mut PbMapperHandle,
) -> *mut c_char {
    // SAFETY: null or live, as the caller guarantees.
    respond(unsafe { handle.as_ref() }, |handle| {
        let detail = handle
            .runtime
            .block_on(crate::state::force_refresh_server_status(&handle.state));
        Ok(Reply::Data(json_or(detail, json!({}))))
    })
}
