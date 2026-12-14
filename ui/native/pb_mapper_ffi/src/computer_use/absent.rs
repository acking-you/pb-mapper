//! Android and iOS: no computer use. Status says so; every other op is
//! `UNSUPPORTED`.

use super::Request;
use crate::error::CtlError;
use crate::handle::PbMapperHandle;
use serde_json::{Value, json};

pub(super) async fn call(_: &PbMapperHandle, request: Request) -> Result<Value, CtlError> {
    match request {
        Request::Status {} => Ok(json!({
            "supported": {"host": false, "gateway": false, "remember": false},
            "host": {"enabled": false, "running": false, "service": null, "invitation": null,
                "shell": false, "files": false, "blocked": "unsupported", "error": null,
                "error_code": null},
            "gateway": {"enabled": false, "running": false, "port": crate::state::DEFAULT_GATEWAY_PORT,
                "url": null, "mcp_url": null, "token": null, "error": null, "error_code": null},
            "computers": [],
            "added": "available",
        })),
        Request::SetHost { .. }
        | Request::SetGateway { .. }
        | Request::ResetToken {}
        | Request::Restore {}
        | Request::Add { .. }
        | Request::AddSession { .. }
        | Request::Remove { .. }
        | Request::Rename { .. }
        | Request::LegacyVideo { .. }
        | Request::Check { .. }
        | Request::Tools { .. }
        | Request::Tool { .. }
        | Request::Activity { .. }
        | Request::StopSteps { .. }
        | Request::Preview { .. } => Err(CtlError::unsupported(
            "computer use runs in the desktop app on macOS, Windows and Linux",
        )),
    }
}

pub(crate) async fn desktop_host_changed(_: &PbMapperHandle) {}

pub(crate) async fn withdrawing<T>(_: &PbMapperHandle, op: impl Future<Output = T>) -> T {
    op.await
}

pub(crate) async fn computers_changed(_: &PbMapperHandle) {}

pub(crate) async fn relay_changed(_: &PbMapperHandle) {}
