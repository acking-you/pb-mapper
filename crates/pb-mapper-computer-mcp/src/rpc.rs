//! JSON-RPC 2.0 as MCP speaks it, apart from what carries it: stdio serves
//! one computer, the gateway's Streamable HTTP a fleet, through [`handle`].

use crate::call::call;
use crate::reply::{Reply, mcp_result};
use crate::tools::{COMPUTER, LIST_COMPUTERS, catalogue, is_tool};
use pb_mapper_computer_agent::Driver;
use pb_mapper_computer_proto::Failure;
use serde_json::{Value, json};
use std::sync::Arc;

/// The protocol versions this server speaks, newest first; a newer one a
/// client asks for is answered as it is.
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

/// The computers a server serves when it serves more than one: the
/// gateway's fleet.
pub trait Roster: Send + Sync {
    /// What `list_computers` answers.
    fn listing(&self) -> Reply;
    /// The driver of the computer `computer` names: an id, or a name.
    fn driver(&self, computer: &str) -> Result<Arc<Driver>, Failure>;
}

/// What a server serves.
#[derive(Clone, Copy)]
pub enum Scope<'a> {
    /// One computer, as `pb-mapper-computer mcp` serves it.
    Computer(&'a Driver),
    /// Several, every tool taking the one it works.
    Fleet(&'a dyn Roster),
}

impl Scope<'_> {
    fn instructions(self) -> String {
        match self {
            Self::Computer(_) => format!(
                "Drives a remote computer (macOS or Windows) through pb-mapper: GUI, shell and files.\n{HOW}"
            ),
            Self::Fleet(_) => format!(
                "Drives the computers this pb-mapper gateway lists (macOS or Windows): GUI, shell and files.\n- Every tool but `list_computers` takes `computer`: an id or name that `list_computers` shows.\n{HOW}"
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
    let id = message.get("id").cloned();
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let id = match id {
        // A notification, or a response to nothing we asked: no answer.
        None | Some(Value::Null) => return None,
        Some(id) => id,
    };
    Some(match method {
        "initialize" => {
            let asked = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let version = if VERSIONS.contains(&asked) || asked > VERSIONS[0] {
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
            let fleet = matches!(scope, Scope::Fleet(_));
            rpc_result(id, json!({ "tools": catalogue(fleet) }))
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
                Scope::Fleet(roster) => call_in(roster, name, arguments).await,
            };
            rpc_result(id, mcp_result(&outcome))
        }
        _ => rpc_error(id, METHOD_NOT_FOUND, "method not found"),
    })
}

/// Tool `name` on the fleet's computer its arguments name. A call that
/// names no tool, or no computer, is refused before any computer's driver
/// is made.
async fn call_in(roster: &dyn Roster, name: &str, mut arguments: Value) -> Result<Reply, Failure> {
    if name == LIST_COMPUTERS {
        return Ok(roster.listing());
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
    let driver = roster.driver(computer)?;
    call(&driver, name, arguments).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_mapper_computer_proto::FailureKind;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A fleet of none, counting the drivers asked of it.
    #[derive(Default)]
    struct Asked(AtomicUsize);

    impl Roster for Asked {
        fn listing(&self) -> Reply {
            Reply::new(json!({ "computers": [] }), String::new())
        }
        fn driver(&self, computer: &str) -> Result<Arc<Driver>, Failure> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(Failure::not_found(format!("no computer {computer:?}")))
        }
    }

    /// A call naming no tool, or no computer, reaches no computer's driver;
    /// one naming both asks the fleet for it.
    #[tokio::test]
    async fn a_call_is_checked_before_any_computer_is_asked() {
        let fleet = Asked::default();
        let call = |name: &str, arguments: Value| {
            let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": arguments } });
            handle(Scope::Fleet(&fleet), message)
        };
        for (name, arguments) in [
            ("nope", json!({ "computer": "office" })),
            (LIST_COMPUTERS, json!({})),
            ("screenshot", json!({})),
            ("screenshot", json!({ "computer": "  " })),
        ] {
            call(name, arguments).await;
        }
        assert_eq!(fleet.0.load(Ordering::Relaxed), 0);
        let reply = call("screenshot", json!({ "computer": "office" }))
            .await
            .unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(fleet.0.load(Ordering::Relaxed), 1);
        let refused = call_in(&fleet, "nope", json!({ "computer": "office" })).await;
        assert_eq!(
            refused.err().map(|failure| failure.kind),
            Some(FailureKind::InvalidRequest)
        );
    }

    #[test]
    fn a_later_dated_version_is_spoken_and_anything_else_is_not() {
        assert!(version_supported("2025-03-26"));
        assert!(version_supported("2026-01-15"));
        assert!(!version_supported("2024-01-01"));
        assert!(!version_supported("latest"));
        assert!(!version_supported("9999-99-99x"));
    }
}
