//! MCP's Streamable HTTP transport as a server of tools needs it: one
//! JSON-RPC message a POST, answered as JSON (202 to a notification); a
//! session id from `initialize`, which a client then sends back and may end
//! with DELETE; no event stream, so GET is 405. Only a call of a tool that
//! works a computer waits for one of the gateway's call slots: a
//! handshake, a ping or a list is answered however busy the computers are.

use crate::routes::{Body, empty, json, read_body, refusal, turn, unauthorized};
use crate::server::{Api, Shared};
use hyper::body::Incoming;
use hyper::header::HeaderValue;
use hyper::{Request, Response, StatusCode};
use pb_mapper_computer_mcp::{
    INVALID_REQUEST, PARSE_ERROR, Scope, handle_for, is_tool, rpc_error, version_supported,
};
use serde_json::Value;
use std::sync::Arc;

const SESSION: &str = "mcp-session-id";
const VERSION: &str = "mcp-protocol-version";

/// Whether `message` calls a tool that works a computer, which waits for a
/// call slot; `list_computers` and every other method do not.
fn works_a_computer(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("tools/call")
        && message
            .pointer("/params/name")
            .and_then(Value::as_str)
            .is_some_and(|name| {
                is_tool(name) && !matches!(name, "computer_session_state" | "action_result")
            })
}

fn header<'a, B>(request: &'a Request<B>, name: &str) -> Option<&'a str> {
    request
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
}

pub(crate) async fn post(
    shared: &Shared,
    token: &Arc<str>,
    request: Request<Incoming>,
) -> Response<Body> {
    if header(&request, VERSION).is_some_and(|version| !version_supported(version)) {
        return json(
            StatusCode::BAD_REQUEST,
            &rpc_error(
                Value::Null,
                INVALID_REQUEST,
                "unsupported MCP-Protocol-Version",
            ),
        );
    }
    let session = header(&request, SESSION).map(str::to_owned);
    let body = match read_body(request, shared.max_body).await {
        Ok(body) => body,
        Err(refused) => return *refused,
    };
    let Ok(message) = serde_json::from_slice::<Value>(&body) else {
        return json(
            StatusCode::BAD_REQUEST,
            &rpc_error(Value::Null, PARSE_ERROR, "parse error"),
        );
    };
    if !message.is_object() {
        return json(
            StatusCode::BAD_REQUEST,
            &rpc_error(
                Value::Null,
                INVALID_REQUEST,
                "send one JSON-RPC message per request",
            ),
        );
    }
    let initialize = message.get("method").and_then(Value::as_str) == Some("initialize");
    let _turn = if works_a_computer(&message) {
        let Some(turn) = turn(shared, token).await else {
            return unauthorized();
        };
        Some(turn)
    } else {
        None
    };
    if !shared.holds(token) {
        return unauthorized();
    }
    let caller = if !initialize && let Some(session) = &session {
        let Some(caller) = shared.caller(Api::Mcp, session) else {
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            return json(
                StatusCode::NOT_FOUND,
                &rpc_error(id, INVALID_REQUEST, "no such session: initialize again"),
            );
        };
        caller
    } else {
        // Stateless calls never share a capture or action namespace.
        pb_mapper_computer_mcp::Caller::new()
    };
    let Some(reply) = handle_for(Scope::Fleet(shared.fleet.as_ref()), Some(caller), message).await
    else {
        return empty(StatusCode::ACCEPTED);
    };
    let mut response = json(StatusCode::OK, &reply);
    if initialize
        && reply.get("result").is_some()
        && let Ok(id) = shared.open_session(Api::Mcp)
        && let Ok(id) = HeaderValue::from_str(&id)
    {
        response.headers_mut().insert(SESSION, id);
    }
    response
}

/// Ends the session the request names.
pub(crate) fn delete<B>(shared: &Shared, request: &Request<B>) -> Response<Body> {
    match header(request, SESSION) {
        None => refusal(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "name the session to end in Mcp-Session-Id",
        ),
        Some(session) if shared.close_session(Api::Mcp, session) => empty(StatusCode::NO_CONTENT),
        Some(_) => refusal(StatusCode::NOT_FOUND, "not_found", "no such session"),
    }
}
