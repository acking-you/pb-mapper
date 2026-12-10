//! Server-side administrator request execution.
//!
//! ```text
//! authenticated AdminRequest -> revalidated AuthContext -> auth actor / manager
//!                                                        -> AdminResponse
//! ```
//!
//! Credential lifecycle operations go to `AuthRuntime`; service and connection
//! requests go to the routing manager. Every audited operation keeps its primary
//! response when only audit emission fails.
//!
//! Reads and mutations differ in where the authorization point sits: see
//! [`query_inventory`] and [`apply_mutation`].

use std::time::Duration;

use pb_mapper_protocol::transport::RelayStream;
use snafu::ResultExt;
use tokio_util::sync::CancellationToken;

use super::error::AdminOperationSnafu;
use super::{ManagerTask, ManagerTaskSender, Result, compose_service_key, validate_service_name};
use pb_mapper_auth::{AuthContext, AuthFailure, AuthRuntime, KeyId, codes};
use pb_mapper_core::checksum::{Credential, parse_credential};
use pb_mapper_core::conn_id::RemoteConnId;
use pb_mapper_protocol::MessageWriter;
use pb_mapper_protocol::command::{
    ACTION_ADMINISTRATOR_KEY_ROTATED, ACTION_AUTH_STATE_RESET, ACTION_LEGACY_PROTOCOL_UPDATED,
    AdminRequest, AdminResponse, MessageSerializer, PbConnResponse,
};
use pb_mapper_protocol::secure::ServerHeaderSession;

pub async fn handle_admin_request(
    request: AdminRequest,
    authorization: AuthContext,
    auth: AuthRuntime,
    manager: ManagerTaskSender,
    conn_id: RemoteConnId,
    mut conn: RelayStream,
    session: ServerHeaderSession,
) -> Result<()> {
    let result = execute(request, &authorization, auth, manager).await;
    let response = match result {
        Ok(response) => PbConnResponse::Admin(response),
        Err(failure) => {
            tracing::warn!(
                event = "admin_operation_failed",
                auth_stage = "permission_or_state",
                conn_id = %conn_id,
                reason = %failure.code,
                retryable = failure.retryable,
                error = %failure.message,
                "administrator operation failed"
            );
            PbConnResponse::error(failure.code, failure.message, failure.retryable)
        }
    };
    let message = response.encode().context(AdminOperationSnafu {
        what: "failed to encode response",
    })?;
    let mut writer = session
        .response_writer(&mut conn)
        .context(AdminOperationSnafu {
            what: "failed to create response writer",
        })?;
    writer
        .write_msg(&message)
        .await
        .context(AdminOperationSnafu {
            what: "failed to write response",
        })
}

async fn execute(
    request: AdminRequest,
    authorization: &AuthContext,
    auth: AuthRuntime,
    manager: ManagerTaskSender,
) -> std::result::Result<AdminResponse, AuthFailure> {
    match request {
        AdminRequest::KeyIssue { ttl_seconds, label } => auth
            .issue(authorization, Duration::from_secs(ttl_seconds), label)
            .await
            .map(AdminResponse::KeyIssued),
        AdminRequest::NamespaceAllocate => auth
            .allocate_namespace(authorization)
            .await
            .map(|namespace| AdminResponse::NamespaceAllocated { namespace }),
        AdminRequest::KeyIssueScoped {
            namespace,
            ttl_seconds,
            label,
        } => auth
            .issue_in_namespace(
                authorization,
                namespace,
                Duration::from_secs(ttl_seconds),
                label,
            )
            .await
            .map(AdminResponse::KeyIssued),
        AdminRequest::KeyList { page, page_size } => {
            audit_action(
                &auth,
                authorization,
                "temporary_key_list",
                None,
                Some(format!("page={page},page_size={page_size}")),
            )
            .await;
            auth.list(authorization, page, page_size)
                .await
                .map(AdminResponse::KeyList)
        }
        AdminRequest::KeyShow { key_id } => auth
            .show(authorization, KeyId::from_u64(key_id), false)
            .await
            .map(AdminResponse::KeyShown),
        AdminRequest::KeyReveal { key_id } => auth
            .show(authorization, KeyId::from_u64(key_id), true)
            .await
            .map(AdminResponse::KeyShown),
        AdminRequest::KeyRenew {
            key_id,
            ttl_seconds,
        } => auth
            .renew(
                authorization,
                KeyId::from_u64(key_id),
                Duration::from_secs(ttl_seconds),
            )
            .await
            .map(AdminResponse::KeyRenewed),
        AdminRequest::KeyRevoke { key_id } => auth
            .revoke(authorization, KeyId::from_u64(key_id))
            .await
            .map(AdminResponse::KeyRevoked),
        AdminRequest::KeyGc => auth
            .gc(authorization)
            .await
            .map(|removed| AdminResponse::KeyGc { removed }),
        AdminRequest::AuthStatus => {
            audit_action(&auth, authorization, "auth_status", None, None).await;
            auth.status(authorization)
                .await
                .map(AdminResponse::AuthStatus)
        }
        AdminRequest::AuthStateReset { confirm } => {
            if !confirm {
                return Err(AuthFailure::new(
                    "confirmation_required",
                    "auth-state reset requires explicit confirmation",
                    false,
                ));
            }
            auth.reset(authorization).await?;
            Ok(AdminResponse::Ok {
                action: ACTION_AUTH_STATE_RESET.to_string(),
            })
        }
        AdminRequest::RootKeyRotate { new_admin_key } => {
            let Credential::Admin(new_key) =
                parse_credential(new_admin_key.trim()).map_err(|error| {
                    AuthFailure::new(codes::ADMINISTRATOR_KEY_INVALID, error, false)
                })?
            else {
                return Err(AuthFailure::new(
                    codes::ADMINISTRATOR_KEY_INVALID,
                    "root rotation requires a 32-byte administrator key",
                    false,
                ));
            };
            auth.rotate_root(authorization, new_key).await?;
            Ok(AdminResponse::Ok {
                action: ACTION_ADMINISTRATOR_KEY_ROTATED.to_string(),
            })
        }
        AdminRequest::LegacyProtocolSet { policy } => {
            auth.set_legacy_protocol(authorization, policy).await?;
            Ok(AdminResponse::Ok {
                action: ACTION_LEGACY_PROTOCOL_UPDATED.to_string(),
            })
        }
        AdminRequest::ServiceList {
            key_id,
            page,
            page_size,
        } => {
            audit_action(
                &auth,
                authorization,
                "service_list",
                key_id.map(KeyId::from_u64),
                Some(format!("page={page},page_size={page_size}")),
            )
            .await;
            let (response_sender, receiver) = tokio::sync::oneshot::channel();
            let response = query_inventory(
                authorization,
                &manager,
                ManagerTask::AdminServiceList {
                    key_id,
                    page,
                    page_size,
                    response_sender,
                },
                receiver,
                "service",
            )
            .await?;
            Ok(AdminResponse::Services(response))
        }
        AdminRequest::ConnectionList {
            key_id,
            page,
            page_size,
        } => {
            audit_action(
                &auth,
                authorization,
                "connection_list",
                key_id.map(KeyId::from_u64),
                Some(format!("page={page},page_size={page_size}")),
            )
            .await;
            let (response_sender, receiver) = tokio::sync::oneshot::channel();
            let response = query_inventory(
                authorization,
                &manager,
                ManagerTask::AdminConnectionList {
                    key_id,
                    page,
                    page_size,
                    response_sender,
                },
                receiver,
                "connection",
            )
            .await?;
            Ok(AdminResponse::Connections(response))
        }
        AdminRequest::ConnectionRetire {
            key_id,
            service_name,
            conn_id,
        } => {
            // The name arrives from the wire, so it gets the same check a
            // registration's does. Without it a name carrying the NUL separator
            // would compose another namespace's routing key, retiring a service
            // the audit record does not name.
            validate_service_name(&service_name)?;
            let namespace = key_id.unwrap_or_default();
            let key = compose_service_key(namespace, &service_name);
            let (response_sender, receiver) = tokio::sync::oneshot::channel();
            let retired = apply_mutation(
                authorization,
                &manager,
                ManagerTask::AdminConnectionRetire {
                    key,
                    conn_id: conn_id.map(RemoteConnId::from),
                    response_sender,
                },
                receiver,
                "connection retirement",
            )
            .await?;
            // Audited after the fact, not before: the interesting record is what
            // was actually dropped. A `retired=0` entry says the operator named
            // something the relay no longer had. Reached unconditionally, since
            // `apply_mutation` does not re-check the lease — a change that
            // happened gets recorded even if the credential rotated meanwhile.
            audit_action(
                &auth,
                authorization,
                "connection_retire",
                key_id.map(KeyId::from_u64),
                Some(format!(
                    "service={service_name},conn_id={},retired={retired}",
                    conn_id.map_or_else(|| "all".to_string(), |id| id.to_string())
                )),
            )
            .await;
            Ok(AdminResponse::ConnectionsRetired { retired })
        }
    }
}

/// Dispatch an inventory read only while the administrator lease remains current.
///
/// Root rotation cancels the old lease. Racing both channel operations against that
/// cancellation prevents a request authenticated under the old root from waiting for or
/// returning relay inventory after the rotation has taken effect. The final revalidation
/// establishes the successful read's authorization point after the manager produced its page.
async fn query_inventory<T>(
    authorization: &AuthContext,
    manager: &ManagerTaskSender,
    task: ManagerTask,
    receiver: tokio::sync::oneshot::Receiver<T>,
    inventory: &'static str,
) -> std::result::Result<T, AuthFailure> {
    let cancellation = send_manager_task(authorization, manager, task).await?;
    let response = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Err(cancelled_authorization(authorization)),
        result = receiver => result.map_err(|_| manager_dropped(inventory))?,
    };
    authorization.ensure_active()?;
    Ok(response)
}

/// Run a manager task that changes relay state, and report what it did.
///
/// Differs from [`query_inventory`] in where the authorization point sits. A read
/// re-checks the lease afterwards, because a snapshot taken under a credential
/// that has since rotated should not be handed back. A mutation cannot: by the
/// time the manager answers, the change is already applied, so racing the
/// cancellation or re-checking the lease would report failure for a mutation that
/// happened — and skip auditing it. The authorization is therefore established
/// before the task is sent, and the outcome reported unconditionally after.
async fn apply_mutation<T>(
    authorization: &AuthContext,
    manager: &ManagerTaskSender,
    task: ManagerTask,
    receiver: tokio::sync::oneshot::Receiver<T>,
    mutation: &'static str,
) -> std::result::Result<T, AuthFailure> {
    let _cancellation = send_manager_task(authorization, manager, task).await?;
    receiver.await.map_err(|_| manager_dropped(mutation))
}

/// Authorize the caller, then hand the task to the manager.
///
/// Returns the administrator lease's cancellation token, since a caller that
/// still has waiting left to do needs it. The bounded Tokio mailbox guarantees
/// that a Pending send has not delivered anything. Once send completes, mutation
/// callers await the manager's outcome without racing credential cancellation.
async fn send_manager_task(
    authorization: &AuthContext,
    manager: &ManagerTaskSender,
    task: ManagerTask,
) -> std::result::Result<CancellationToken, AuthFailure> {
    let cancellation = authorization.admin_cancellation_token()?;
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Err(cancelled_authorization(authorization)),
        result = manager.send(task) => result.map_err(|_| {
            AuthFailure::new(
                "server_state_unavailable",
                "relay connection manager is unavailable",
                true,
            )
        })?,
    }
    Ok(cancellation)
}

fn manager_dropped(what: &'static str) -> AuthFailure {
    AuthFailure::new(
        "server_state_unavailable",
        format!("relay connection manager dropped the {what} query"),
        true,
    )
}

fn cancelled_authorization(authorization: &AuthContext) -> AuthFailure {
    match authorization.ensure_active() {
        Err(error) => error,
        Ok(_) => AuthFailure::new(
            codes::ADMINISTRATOR_KEY_ROTATED,
            "administrator credential lease was cancelled during the inventory query",
            false,
        ),
    }
}

/// Record an administrator action, and never fail the action if recording fails.
///
/// The audit itself needs a live administrator lease, so a root rotation between
/// the action and this call loses the record. For a mutation that record is the
/// only trace the change leaves, which is why the failure is logged rather than
/// swallowed: the log line is what an operator reconstructs the gap from.
async fn audit_action(
    auth: &AuthRuntime,
    authorization: &AuthContext,
    action: &str,
    key_id: Option<KeyId>,
    detail: Option<String>,
) {
    if let Err(error) = auth
        .audit_admin(authorization, action, key_id, detail)
        .await
    {
        tracing::warn!(
            event = "admin_audit_failed",
            auth_stage = "audit",
            action,
            reason = %error.code,
            error = %error.message,
            "administrator operation could not be audited"
        );
    }
}
