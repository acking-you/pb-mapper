//! The local management calls. Neither short-lived grants nor the
//! operator list enter the cached desktop status.
use super::{CtlError, PbMapperHandle, Value, desktop, err, json};
use desktop::access::{ControlLimits, Role, Roster};

pub(super) async fn issue(
    handle: &PbMapperHandle,
    role: Role,
    manager: bool,
) -> Result<Value, CtlError> {
    if manager && role != Role::Owner {
        return Err(CtlError::invalid_argument(
            "manager authority requires an owner",
        ));
    }
    let slot = handle.desktop.host.lock().await;
    let (participant, invitation) = if let Some(host) = &slot.host {
        if manager {
            (None, host.issue_manager_invitation().map_err(err)?.encode())
        } else {
            let (id, grant) = host.issue_numbered(role).map_err(err)?;
            ((role == Role::Agent).then_some(id), grant.encode())
        }
    } else {
        #[cfg(windows)]
        {
            desktop::privileged::background::issue_numbered(role, manager)
                .await
                .map_err(err)?
        }
        #[cfg(not(windows))]
        return Err(err("desktop is not shared"));
    };
    Ok(json!({"invitation": invitation, "participant": participant}))
}

pub(super) async fn roster(
    handle: &PbMapperHandle,
    limits: Option<ControlLimits>,
) -> Result<Value, CtlError> {
    if limits.is_some_and(|l| !l.valid()) {
        return Err(CtlError::invalid_argument("invalid control limits"));
    }
    #[cfg(target_os = "android")]
    if let Some(roster) = handle.computer_use.operators(handle, limits).await? {
        return Ok(json!({"roster": roster}));
    }
    let slot = handle.desktop.host.lock().await;
    if let Some(host) = &slot.host {
        if let Some(limits) = limits {
            let mut state = handle.state.lock().await;
            host.set_control_limits_with(limits, || {
                state
                    .save_control_limits(limits)
                    .map_err(|e| std::io::Error::other(e.to_string()))
            })
            .map_err(err)?;
        }
        return Ok(json!({"run": host.run_id(), "roster": host.operators()}));
    }
    #[cfg(windows)]
    if handle.desktop.background_owns() {
        let (run, roster) = desktop::privileged::background::operators(limits)
            .await
            .map_err(err)?;
        if let Some(limits) = limits {
            // The service has already committed its own grant. Keep the
            // same local preference when switching back to foreground.
            handle.state.lock().await.save_control_limits(limits)?;
        }
        return Ok(json!({"run": run, "roster": roster}));
    }
    let mut state = handle.state.lock().await;
    if let Some(limits) = limits {
        state.save_control_limits(limits)?;
    }
    let roster = Roster {
        limits: state.get_config_status().control_limits,
        ..Default::default()
    };
    Ok(json!({"roster": roster}))
}

pub(super) async fn revoke(
    handle: &PbMapperHandle,
    run: String,
    participant: u32,
) -> Result<Value, CtlError> {
    let slot = handle.desktop.host.lock().await;
    let outcome = if let Some(host) = &slot.host {
        if host.run_id() != run || participant == 0 {
            return Err(CtlError::invalid_argument("operator list out of date"));
        }
        host.revoke_agent(participant).await.map_err(err)?
    } else {
        #[cfg(windows)]
        {
            desktop::privileged::background::revoke_agent(run, participant)
                .await
                .map_err(err)?
        }
        #[cfg(not(windows))]
        return Err(err("desktop is not shared"));
    };
    Ok(json!({"outcome": outcome}))
}
