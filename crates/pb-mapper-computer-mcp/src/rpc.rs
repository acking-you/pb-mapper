//! JSON-RPC 2.0 as MCP speaks it, apart from what carries it: stdio serves
//! one computer, the gateway's Streamable HTTP a fleet, through [`handle`].

use crate::call::call;
use crate::reply::{Reply, mcp_result};
use crate::tools::{COMPUTER, Catalogue, LIST_COMPUTERS, catalogue, is_tool, shared_capture};
use pb_mapper_computer_agent::Driver;
use pb_mapper_computer_fleet::Fleet;
use pb_mapper_computer_proto::Failure;
use serde_json::{Value, json};

/// The protocol versions this server speaks, newest first; a later dated
/// one a client asks for is answered as it is ([`version_supported`]).
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// The JSON-RPC codes a transport answers with itself.
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;

const HOW: &str = "\
- Look first: `screenshot` returns a picture with a capture id; x/y in other tools are pixels of the latest capture (or of `capture`).
- Prefer exact targets: `ui_tree` lists accessibility elements with ids like s3:17; `click` with `element`, `ui_action` and `type_text` with `element` act on them without pixels. `find_text` locates text in a capture; `click` with `text` clicks it.
- Batch observation: pass `screenshot: true` to an action to get the result in the same call.
- Shell: `run_command` runs to completion (builds, tests, git); `start_job` + `job` keep long-running programs such as the app under test, and their output.
- Paths: the computer service (accessibility, native input, shell, files) serves first; when it is unreachable, on UAC or a lock screen, or without a permission, pictures and input come through the remote desktop session instead, and the result says so. After such a fallback take a new screenshot before clicking.
- Keys: chords like \"cmd+s\", \"ctrl+shift+t\", \"enter\"; \"primary\" is Cmd on macOS and Ctrl on Windows.";

/// What a server serves.
#[derive(Clone, Copy)]
pub enum Scope<'a> {
    /// One computer, as `pb-mapper-computer mcp` serves it.
    Computer(&'a Driver),
    /// Several, every tool taking the one it works.
    Fleet(&'a Fleet),
}

impl Scope<'_> {
    fn instructions(self) -> String {
        match self {
            Self::Computer(_) => format!(
                "Drives a remote computer (macOS or Windows) through pb-mapper: GUI, shell and files.\n{HOW}"
            ),
            Self::Fleet(_) => format!(
                "Drives the computers this pb-mapper gateway lists (macOS or Windows): GUI, shell and files.\n- Every tool but `list_computers` takes `computer`: an id or name that `list_computers` shows.\n- Other agents may work the same computer, and its captures are shared: with x/y always pass the `capture` they belong to (a pixel click, move, drag or scroll without it is refused).\n{HOW}"
            ),
        }
    }
}

/// Whether `version`, as a client names it after `initialize`, is one
/// this server speaks: a known one, or a later date, which `initialize`
/// answers as asked.
pub fn version_supported(version: &str) -> bool {
    let dated = version.len() == 10
        && version.bytes().enumerate().all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    VERSIONS.contains(&version) || (dated && version > VERSIONS[0])
}

/// A JSON-RPC error answer.
pub fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// The answer to one JSON-RPC message; none to a notification or a
/// response, which ask nothing.
pub async fn handle(scope: Scope<'_>, message: Value) -> Option<Value> {
    // A batch, or anything else that is no message, is told so: a client
    // that sent one would otherwise wait for answers that never come.
    let Some(fields) = message.as_object() else {
        return Some(rpc_error(
            Value::Null,
            INVALID_REQUEST,
            "send one JSON-RPC message at a time",
        ));
    };
    let method = fields
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = fields.get("params").cloned().unwrap_or(Value::Null);
    let id = match fields.get("id") {
        // A notification: no answer.
        None => return None,
        // A request must be told apart from one: a null id cannot.
        Some(Value::Null) => {
            return fields.contains_key("method").then(|| {
                rpc_error(
                    Value::Null,
                    INVALID_REQUEST,
                    "a request's id is a string or a number",
                )
            });
        }
        Some(id) => id.clone(),
    };
    Some(match method {
        "initialize" => {
            let asked = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // The rule a transport checks the version by afterwards.
            let version = if version_supported(asked) {
                asked
            } else {
                VERSIONS[0]
            };
            rpc_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "pb-mapper-computer", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": scope.instructions(),
                }),
            )
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => {
            let whose = match scope {
                Scope::Fleet(_) => Catalogue::Fleet,
                Scope::Computer(_) => Catalogue::Own,
            };
            rpc_result(id, json!({ "tools": catalogue(whose) }))
        }
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let outcome = match scope {
                Scope::Computer(driver) => call(driver, name, arguments).await,
                Scope::Fleet(fleet) => call_in(fleet, name, arguments).await,
            };
            rpc_result(id, mcp_result(&outcome))
        }
        _ => rpc_error(id, METHOD_NOT_FOUND, "method not found"),
    })
}

/// Tool `name` on the fleet's computer its arguments name. A call that
/// names no tool, no computer, or pixels of no capture, is refused before
/// any computer's driver is made.
async fn call_in(fleet: &Fleet, name: &str, mut arguments: Value) -> Result<Reply, Failure> {
    if name == LIST_COMPUTERS {
        return Ok(crate::format::computers(&fleet.list()));
    }
    if !is_tool(name) {
        return Err(Failure::invalid(format!(
            "no tool {name:?}: tools/list lists them"
        )));
    }
    let named = arguments
        .as_object_mut()
        .and_then(|arguments| arguments.remove(COMPUTER));
    let computer = match &named {
        Some(Value::String(computer)) if !computer.trim().is_empty() => computer.trim(),
        _ => {
            return Err(Failure::invalid(
                "name the computer to work: computer is an id or name from list_computers",
            ));
        }
    };
    shared_capture(name, &arguments)?;
    let driver = fleet.driver(computer)?;
    call(&driver, name, arguments).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_mapper_computer_proto::FailureKind;

    /// What `call_in` answers on a fleet of no computer: refused before the
    /// fleet is asked (`InvalidRequest`), or asked of it (`NotFound`).
    async fn kind(name: &str, arguments: Value) -> Option<FailureKind> {
        call_in(&Fleet::new(), name, arguments)
            .await
            .err()
            .map(|failure| failure.kind)
    }

    /// A call naming no tool, or no computer, is refused before the fleet
    /// is asked for any; one naming both asks it, and the list needs none.
    #[tokio::test]
    async fn a_call_is_checked_before_any_computer_is_asked() {
        for (name, arguments) in [
            ("nope", json!({ "computer": "office" })),
            ("screenshot", json!({})),
            ("screenshot", json!({ "computer": "  " })),
        ] {
            assert_eq!(
                kind(name, arguments).await,
                Some(FailureKind::InvalidRequest),
                "{name}"
            );
        }
        assert_eq!(kind(LIST_COMPUTERS, json!({})).await, None);
        assert_eq!(
            kind("screenshot", json!({ "computer": "office" })).await,
            Some(FailureKind::NotFound)
        );
    }

    /// A fleet's computer keeps one set of captures for every agent, so its
    /// latest may be another agent's: pixels that name no capture are
    /// refused before the computer is asked, and what names one, or needs
    /// none, goes on to it.
    #[tokio::test]
    async fn in_a_fleet_pixels_name_the_capture_they_belong_to() {
        for (name, arguments) in [
            ("click", json!({ "computer": "office", "x": 1, "y": 2 })),
            (
                "move_pointer",
                json!({ "computer": "office", "x": 1, "y": 2 }),
            ),
            (
                "drag",
                json!({ "computer": "office", "from_x": 0, "from_y": 0, "to_x": 1, "to_y": 1 }),
            ),
            (
                "scroll",
                json!({ "computer": "office", "x": 1, "y": 2, "dy": 3 }),
            ),
        ] {
            assert_eq!(
                kind(name, arguments).await,
                Some(FailureKind::InvalidRequest),
                "{name}"
            );
        }
        for (name, arguments) in [
            (
                "click",
                json!({ "computer": "office", "x": 1, "y": 2, "capture": 3 }),
            ),
            ("click", json!({ "computer": "office", "text": "OK" })),
            ("scroll", json!({ "computer": "office", "dy": 3 })),
        ] {
            assert_eq!(
                kind(name, arguments).await,
                Some(FailureKind::NotFound),
                "{name}"
            );
        }
    }

    /// `initialize` agrees only to a version a transport then takes in
    /// `MCP-Protocol-Version`: a known one or a later date, else its newest.
    /// A batch, or a request whose id is null, is told it is no request.
    #[tokio::test]
    async fn a_version_or_a_message_this_server_does_not_speak_is_told_so() {
        assert!(version_supported("2025-03-26"));
        assert!(version_supported("2026-01-15"));
        assert!(!version_supported("2024-01-01"));
        assert!(!version_supported("latest"));
        assert!(!version_supported("9999-99-99x"));
        let fleet = Fleet::new();
        let agreed = |asked: &'static str| {
            let fleet = &fleet;
            async move {
                let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": { "protocolVersion": asked } });
                let reply = handle(Scope::Fleet(fleet), message).await.unwrap();
                reply["result"]["protocolVersion"].clone()
            }
        };
        assert_eq!(agreed("2026-01-15").await, "2026-01-15");
        assert_eq!(agreed("2024-11-05").await, "2024-11-05");
        assert_eq!(agreed("DRAFT-2026-v1").await, VERSIONS[0]);

        let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
        for message in [
            json!([ping]),
            json!("ping"),
            json!({ "jsonrpc": "2.0", "id": null, "method": "ping" }),
        ] {
            let reply = handle(Scope::Fleet(&fleet), message).await.unwrap();
            assert_eq!(reply["error"]["code"], INVALID_REQUEST);
            assert_eq!(reply["id"], Value::Null);
        }
        let notification = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(handle(Scope::Fleet(&fleet), notification).await.is_none());
    }
}
