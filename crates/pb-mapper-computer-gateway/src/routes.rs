//! All answers except a successful file download are JSON. Any failure before the body is
//! `{"ok": false, "error": {"kind", "message"}}` under a status that says
//! the same.
//!
//! ```text
//! GET  /health                                  no token needed
//! POST /mcp, DELETE /mcp                        MCP Streamable HTTP (mcp_http.rs)
//! POST /v1/sessions                             open a private REST session
//! DELETE /v1/sessions                           end the named REST session
//! GET  /v1/computers                            the fleet
//! GET  /v1/tools                                every tool's schema, no computer argument;
//!                                               pixels require their capture
//! POST /v1/computers/{id or name}/steps         run_steps, including optional final screenshot
//! POST /v1/computers/{id or name}/tools/{tool}  the tool's arguments as a JSON object
//! PUT /v1/computers/{id or name}/files/{name}    stream one file to the exchange
//! GET /v1/computers/{id or name}/files/{id}      stream one published file
//! GET /v1/computers/{id or name}/actions/{action_id}   local receipt
//! POST /v1/computers/{id or name}/owner         one authenticated owner command
//! GET /v1/computers/{id or name}/session-state  local observations only
//! POST /v1/computers/{id or name}/check         which path works
//! ```

mod files;

use crate::server::{Api, Shared};
use crate::{guard, mcp_http};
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

pub(crate) type Body = http_body_util::Either<
    Full<Bytes>,
    http_body_util::combinators::UnsyncBoxBody<Bytes, std::io::Error>,
>;

/// A request's body must arrive within this once its head did.
const BODY_WAIT: Duration = Duration::from_secs(60);

pub(crate) fn json(status: StatusCode, value: &Value) -> Response<Body> {
    let mut response = Response::new(Body::Left(Full::new(Bytes::from(value.to_string()))));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A bodiless answer: 202 to a notification, 204 to a session ended.
pub(crate) fn empty(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Body::Left(Full::new(Bytes::new())));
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

pub(crate) async fn answer(shared: &Arc<Shared>, request: Request<Incoming>) -> Response<Body> {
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
    let session = || request.headers().get(SESSION).and_then(|s| s.to_str().ok());
    match (segments.as_slice(), method) {
        (["v1", "sessions"], Method::POST) => match shared.open_session(Api::Rest) {
            Ok(id) => session_response(&id, json(StatusCode::OK, &json!({"ok":true}))),
            Err(_) => refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "could not open a session",
            ),
        },
        (["v1", "sessions"], Method::DELETE) => {
            if session().is_some_and(|id| shared.close_session(Api::Rest, id)) {
                empty(StatusCode::NO_CONTENT)
            } else {
                no_session()
            }
        }
        (["v1", "sessions"], _) => not_allowed("POST, DELETE"),
        (["v1", "computers", computer, "owner"], Method::POST) => {
            let computer = computer.to_string();
            owner(shared, &token, request, &computer).await
        }
        (["v1", "computers", _, "owner"], _) => not_allowed("POST"),
        (["v1", "computers", computer, "actions", action_id], Method::GET) => {
            let Some(caller) = session().and_then(|id| shared.caller(Api::Rest, id)) else {
                return no_session();
            };
            respond(
                shared,
                computer,
                caller,
                "action_result",
                json!({"action_id":action_id}),
            )
            .await
        }
        (["v1", "computers", _, "actions", _], _) => not_allowed("GET"),
        (["mcp"], Method::POST) => mcp_http::post(shared, &token, request).await,
        (["mcp"], Method::DELETE) => mcp_http::delete(shared, &request),
        (["mcp"], _) => not_allowed("POST, DELETE"),
        (["v1", "computers"], Method::GET) => json(
            StatusCode::OK,
            &json!({ "ok": true, "computers": shared.fleet.inventory() }),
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
        (["v1", "computers", computer, "files", name], Method::GET | Method::PUT) => {
            let (computer, name) = (computer.to_string(), name.to_string());
            files::transfer(shared, token, request, &computer, &name).await
        }
        (["v1", "computers", _, "files", _], _) => not_allowed("GET, PUT"),
        (["v1", "computers", computer, "steps"], Method::POST) => {
            let computer = computer.to_string();
            call(shared, &token, request, &computer, "run_steps").await
        }
        (["v1", "computers", computer, tool], Method::POST)
            if matches!(*tool, "tap" | "nav" | "swipe" | "shortcut") =>
        {
            let (computer, tool) = (computer.to_string(), tool.to_string());
            call(shared, &token, request, &computer, &tool).await
        }
        (["v1", "computers", computer, "tools", tool], Method::POST) => {
            let (computer, tool) = (computer.to_string(), tool.to_string());
            call(shared, &token, request, &computer, &tool).await
        }
        (["v1", "computers", computer, "check"], Method::POST) => {
            let computer = computer.to_string();
            check(shared, &token, &computer).await
        }
        (
            ["v1", "computers", _, "tools", _]
            | [
                "v1",
                "computers",
                _,
                "check" | "steps" | "tap" | "nav" | "swipe" | "shortcut",
            ],
            _,
        ) => not_allowed("POST"),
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

const SESSION: &str = "pb-mapper-session-id";

fn no_session() -> Response<Body> {
    refusal(
        StatusCode::NOT_FOUND,
        "no_session",
        "open a session with POST /v1/sessions and return Pb-Mapper-Session-Id",
    )
}

fn session_response(id: &str, mut response: Response<Body>) -> Response<Body> {
    if let Ok(header) = HeaderValue::from_str(id) {
        response.headers_mut().insert(SESSION, header);
    }
    response
}

/// This path requires its own short-lived invitation in the body.
async fn owner(
    shared: &Shared,
    token: &Arc<str>,
    request: Request<Incoming>,
    computer: &str,
) -> Response<Body> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OwnerRequest {
        invitation: String,
        command: pb_mapper_computer_fleet::OwnerCommand,
    }
    let body = match read_body(request, shared.max_body.min(8192)).await {
        Ok(body) => body,
        Err(refused) => return *refused,
    };
    let Ok(OwnerRequest {
        invitation,
        command,
    }) = serde_json::from_slice(&body)
    else {
        return refusal(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "provide an owner invitation and a command",
        );
    };
    let Ok(_turn) = shared.owner_calls.try_acquire() else {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            "owner operations are busy",
        );
    };
    if !shared.holds(token) {
        return unauthorized();
    }
    match shared.fleet.owner(computer, &invitation, command).await {
        Ok(result) => json(StatusCode::OK, &json!({"ok":true, "result":result})),
        Err(error) => failed(&error),
    }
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
    let session = match request.headers().get(SESSION) {
        Some(value) => match value.to_str() {
            Ok(id) => Some(id.to_owned()),
            Err(_) => return no_session(),
        },
        None => None,
    };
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
    let passive = matches!(tool, "computer_session_state" | "action_result");
    let _turn = if passive {
        None
    } else {
        let Some(turn) = turn(shared, token).await else {
            return unauthorized();
        };
        Some(turn)
    };
    if !shared.holds(token) {
        return unauthorized();
    }
    let id = match session {
        Some(id) => id,
        None if tool == "computer_session_state" => {
            return respond(shared, computer, Default::default(), tool, arguments).await;
        }
        None if tool == "action_result" => return no_session(),
        None => match shared.open_session(Api::Rest) {
            Ok(id) => id,
            Err(_) => {
                return refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "busy",
                    "could not open a session",
                );
            }
        },
    };
    let Some(caller) = shared.caller(Api::Rest, &id) else {
        return no_session();
    };
    session_response(
        &id,
        respond(shared, computer, caller, tool, arguments).await,
    )
}

async fn respond(
    shared: &Shared,
    computer: &str,
    caller: pb_mapper_computer_mcp::Caller,
    tool: &str,
    arguments: Value,
) -> Response<Body> {
    tool_response(
        pb_mapper_computer_mcp::call_from(&shared.fleet, computer, Some(caller), tool, arguments)
            .await,
    )
}

fn tool_response(
    result: Result<pb_mapper_computer_mcp::Reply, pb_mapper_computer_mcp::ToolFailure>,
) -> Response<Body> {
    match result {
        Ok(reply) => json(StatusCode::OK, &reply.envelope()),
        Err(error) => json(
            status_of(error.failure.kind),
            &json!({
                "ok": false, "error": error_json(&error.failure), "receipt": error.receipt,
            }),
        ),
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
    json!({ "ok": true, "source":"active_check", "age_ms":0, "observed_at":check.observed_at, "path": path, "native": native, "desktop": desktop })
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
