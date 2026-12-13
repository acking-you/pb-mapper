//! What each path answers. Every answer is JSON; a refusal or a failure is
//! `{"ok": false, "error": {"kind", "message"}}` under a status that says
//! the same.
//!
//! ```text
//! GET  /health                                  no token needed
//! POST /mcp, DELETE /mcp                        MCP Streamable HTTP (mcp_http.rs)
//! GET  /v1/computers                            the fleet
//! GET  /v1/tools                                every tool's schema, no computer argument;
//!                                               pixels require their capture
//! POST /v1/computers/{id or name}/tools/{tool}  the tool's arguments as a JSON object
//! GET /v1/computers/{id or name}/session-state  local observations only
//! POST /v1/computers/{id or name}/check         which path works
//! ```

use crate::server::Shared;
use crate::{guard, mcp_http};
use base64::Engine;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::header::{
    ALLOW, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue, WWW_AUTHENTICATE,
};
use hyper::{Method, Request, Response, StatusCode};
use pb_mapper_computer_fleet::{Check, Tier};
use pb_mapper_computer_mcp::{Catalogue, catalogue};
use pb_mapper_computer_proto::{Failure, FailureKind};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{AcquireError, SemaphorePermit};

pub(crate) type Body = Full<Bytes>;

/// A request's body must arrive within this once its head did.
const BODY_WAIT: Duration = Duration::from_secs(60);

pub(crate) fn json(status: StatusCode, value: &Value) -> Response<Body> {
    let mut response = Response::new(Full::new(Bytes::from(value.to_string())));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A bodiless answer: 202 to a notification, 204 to a session ended.
pub(crate) fn empty(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = status;
    response
}

pub(crate) fn refusal(status: StatusCode, kind: &str, message: &str) -> Response<Body> {
    json(
        status,
        &json!({ "ok": false, "error": { "kind": kind, "message": message } }),
    )
}

/// The status a failure of `kind` answers with.
fn status_of(kind: FailureKind) -> StatusCode {
    match kind {
        FailureKind::InvalidRequest => StatusCode::BAD_REQUEST,
        FailureKind::NotFound => StatusCode::NOT_FOUND,
        FailureKind::PermissionDenied | FailureKind::Disabled => StatusCode::FORBIDDEN,
        FailureKind::Stale | FailureKind::SecureDesktop => StatusCode::CONFLICT,
        FailureKind::Busy | FailureKind::RoomRestarting => StatusCode::SERVICE_UNAVAILABLE,
        FailureKind::Revoked | FailureKind::ControlDenied => StatusCode::FORBIDDEN,
        FailureKind::RoomFull | FailureKind::NoCommonCodec | FailureKind::LegacyVideo => {
            StatusCode::CONFLICT
        }
        FailureKind::Timeout => StatusCode::GATEWAY_TIMEOUT,
        FailureKind::Unreachable => StatusCode::BAD_GATEWAY,
        FailureKind::Unsupported => StatusCode::NOT_IMPLEMENTED,
        FailureKind::OutcomeUnknown
        | FailureKind::Partial
        | FailureKind::Failed
        | FailureKind::Unknown => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn failed(failure: &Failure) -> Response<Body> {
    refusal(
        status_of(failure.kind),
        failure.kind.as_str(),
        &failure.message,
    )
}

fn error_json(failure: &Failure) -> Value {
    json!({ "kind": failure.kind.as_str(), "message": failure.message })
}

fn not_allowed(allow: &'static str) -> Response<Body> {
    let mut response = refusal(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        &format!("this path takes {allow}"),
    );
    response
        .headers_mut()
        .insert(ALLOW, HeaderValue::from_static(allow));
    response
}

pub(crate) fn unauthorized() -> Response<Body> {
    let mut response = refusal(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "send the gateway's token as Authorization: Bearer <token>",
    );
    response
        .headers_mut()
        .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

/// The body, at most `max` bytes, within `BODY_WAIT`, or the refusal to
/// answer instead.
pub(crate) async fn read_body(
    request: Request<Incoming>,
    max: usize,
) -> Result<Bytes, Box<Response<Body>>> {
    let too_large = || {
        Box::new(refusal(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            &format!("the body is larger than {max} bytes"),
        ))
    };
    let declared = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok())
        .and_then(|length| length.parse::<u64>().ok());
    if declared.is_some_and(|length| length > max as u64) {
        return Err(too_large());
    }
    let body = Limited::new(request.into_body(), max).collect();
    match tokio::time::timeout(BODY_WAIT, body).await {
        Ok(Ok(collected)) => Ok(collected.to_bytes()),
        Ok(Err(error)) if error.downcast_ref::<LengthLimitError>().is_some() => Err(too_large()),
        Ok(Err(_)) => Err(Box::new(refusal(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "the body could not be read",
        ))),
        Err(_) => Err(Box::new(refusal(
            StatusCode::REQUEST_TIMEOUT,
            "timeout",
            "the body did not arrive in time",
        ))),
    }
}

/// A path segment with its percent escapes decoded; `None` when they do not
/// make UTF-8.
fn decode(segment: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(segment.len());
    let mut rest = segment.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte == b'%' {
            let hex = std::str::from_utf8(after.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = after.get(2..)?;
        } else {
            bytes.push(byte);
            rest = after;
        }
    }
    String::from_utf8(bytes).ok()
}

pub(crate) async fn answer(shared: &Shared, request: Request<Incoming>) -> Response<Body> {
    if let Some(refused) = guard::refuse(shared.port, &request) {
        return refused;
    }
    let path = request.uri().path();
    let path = path
        .strip_suffix('/')
        .filter(|path| !path.is_empty())
        .unwrap_or(path);
    let Some(segments) = path
        .trim_start_matches('/')
        .split('/')
        .map(decode)
        .collect::<Option<Vec<String>>>()
    else {
        return refusal(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "the path does not decode",
        );
    };
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    let method = request.method().clone();
    if segments == ["health"] && method == Method::GET {
        return json(StatusCode::OK, &json!({ "ok": true }));
    }
    // Kept, so that a request that waits is refused once it is replaced.
    let token = shared.token();
    if !guard::authorized(&token, request.headers()) {
        return unauthorized();
    }
    match (segments.as_slice(), method) {
        (["mcp"], Method::POST) => mcp_http::post(shared, &token, request).await,
        (["mcp"], Method::DELETE) => mcp_http::delete(shared, &request),
        (["mcp"], _) => not_allowed("POST, DELETE"),
        (["v1", "computers"], Method::GET) => json(
            StatusCode::OK,
            &json!({ "ok": true, "computers": shared.fleet.list() }),
        ),
        (["v1", "tools"], Method::GET) => json(
            StatusCode::OK,
            &json!({ "ok": true, "tools": catalogue(Catalogue::Shared) }),
        ),
        (["v1", "computers", computer, "session-state"], Method::GET) => {
            match shared.fleet.session_state(computer) {
                Ok(state) => {
                    let mut response = json!(state);
                    response["ok"] = Value::Bool(true);
                    json(StatusCode::OK, &response)
                }
                Err(failure) => failed(&failure),
            }
        }
        (["v1", "computers"] | ["v1", "tools"] | ["v1", "computers", _, "session-state"], _) => {
            not_allowed("GET")
        }
        (["v1", "computers", computer, "tools", tool], Method::POST) => {
            let (computer, tool) = (computer.to_string(), tool.to_string());
            call(shared, &token, request, &computer, &tool).await
        }
        (["v1", "computers", computer, "check"], Method::POST) => {
            let computer = computer.to_string();
            check(shared, &token, &computer).await
        }
        (["v1", "computers", _, "tools", _] | ["v1", "computers", _, "check"], _) => {
            not_allowed("POST")
        }
        _ => refusal(StatusCode::NOT_FOUND, "not_found", "no such path"),
    }
}

/// A call slot, once one is free. None when `token`, which let the request
/// in, was replaced while it waited: it works no computer then.
pub(crate) async fn turn<'a>(
    shared: &'a Shared,
    token: &Arc<str>,
) -> Option<Result<SemaphorePermit<'a>, AcquireError>> {
    let turn = shared.calls.acquire().await;
    shared.holds(token).then_some(turn)
}

/// `tool` on `computer`, its arguments the body's JSON object.
async fn call(
    shared: &Shared,
    token: &Arc<str>,
    request: Request<Incoming>,
    computer: &str,
    tool: &str,
) -> Response<Body> {
    if !pb_mapper_computer_mcp::is_tool(tool) {
        return refusal(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("no tool {tool:?}: GET /v1/tools lists them"),
        );
    }
    let body = match read_body(request, shared.max_body).await {
        Ok(body) => body,
        Err(refused) => return *refused,
    };
    let arguments = if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(arguments @ Value::Object(_)) => arguments,
            _ => {
                return refusal(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "the body is the tool's arguments: a JSON object",
                );
            }
        }
    };
    if let Err(failure) = pb_mapper_computer_mcp::shared_capture(tool, &arguments) {
        return failed(&failure);
    }
    let Some(_turn) = turn(shared, token).await else {
        return unauthorized();
    };
    // Named once its turn has come: the computer as the fleet has it now,
    // not one removed, or reached another way, while the call waited.
    match pb_mapper_computer_mcp::call_on(&shared.fleet, computer, tool, arguments).await {
        Ok(reply) => {
            let text = reply.text();
            let images: Vec<Value> = reply
                .images()
                .map(|image| {
                    json!({
                        "mime": image.mime,
                        "data": base64::engine::general_purpose::STANDARD.encode(&image.bytes),
                    })
                })
                .collect();
            json(
                StatusCode::OK,
                &json!({ "ok": true, "result": reply.for_programs(), "text": text, "images": images }),
            )
        }
        Err(failure) => failed(&failure),
    }
}

fn check_json(check: &Check) -> Value {
    let native = match &check.native {
        Ok(info) => {
            json!({ "ok": true, "os": info.os, "hostname": info.hostname, "version": info.version })
        }
        Err(failure) => json!({ "ok": false, "error": error_json(failure) }),
    };
    let desktop = match &check.desktop {
        Ok(()) => json!({ "ok": true }),
        Err(failure) => json!({ "ok": false, "error": error_json(failure) }),
    };
    let path = check.path().map_or("none", Tier::as_str);
    json!({ "ok": true, "path": path, "native": native, "desktop": desktop })
}

async fn check(shared: &Shared, token: &Arc<str>, computer: &str) -> Response<Body> {
    let Some(_turn) = turn(shared, token).await else {
        return unauthorized();
    };
    match shared.fleet.check(computer).await {
        Ok(check) => json(StatusCode::OK, &check_json(&check)),
        Err(failure) => failed(&failure),
    }
}
