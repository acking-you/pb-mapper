//! The driver as an MCP server over stdio: one JSON-RPC message a line in,
//! one a line out, requests served concurrently. Only JSON-RPC goes to
//! stdout; logs go to stderr.

mod format;
mod tools;

use pb_mapper_computer_agent::Driver;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::sync::mpsc;

/// The longest message read: a file written through `write_file` is the
/// largest thing an agent sends.
const MAX_LINE: usize = 16 * 1024 * 1024;
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// Calls served at once.
const CONCURRENT: usize = 16;

const INSTRUCTIONS: &str = "\
Drives a remote computer (macOS or Windows) through pb-mapper: GUI, shell and files.
- Look first: `screenshot` returns a picture with a capture id; x/y in other tools are pixels of the latest capture (or of `capture`).
- Prefer exact targets: `ui_tree` lists accessibility elements with ids like s3:17; `click` with `element`, `ui_action` and `type_text` with `element` act on them without pixels. `find_text` locates text in a capture; `click` with `text` clicks it.
- Batch observation: pass `screenshot: true` to an action to get the result in the same call.
- Shell: `run_command` runs to completion (builds, tests, git); `start_job` + `job` keep long-running programs such as the app under test, and their output.
- Paths: the computer service (accessibility, native input, shell, files) serves first; when it is unreachable, on UAC or a lock screen, or without a permission, pictures and input come through the remote desktop session instead, and the result says so. After such a fallback take a new screenshot before clicking.
- Keys: chords like \"cmd+s\", \"ctrl+shift+t\", \"enter\"; \"primary\" is Cmd on macOS and Ctrl on Windows.";

/// Serve `driver` on this process's stdin and stdout until stdin ends.
pub async fn serve(driver: Arc<Driver>) -> std::io::Result<()> {
    serve_on(
        driver,
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await
}

pub async fn serve_on<R, W>(driver: Arc<Driver>, mut input: R, mut output: W) -> std::io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (replies, mut outgoing) = mpsc::channel::<Value>(64);
    let writer = tokio::spawn(async move {
        while let Some(reply) = outgoing.recv().await {
            let mut line = serde_json::to_vec(&reply).unwrap_or_default();
            line.push(b'\n');
            if output.write_all(&line).await.is_err() || output.flush().await.is_err() {
                return;
            }
        }
    });
    let calls = Arc::new(tokio::sync::Semaphore::new(CONCURRENT));
    let mut line = Vec::new();
    loop {
        match next_line(&mut input, &mut line, MAX_LINE).await? {
            Line::End => break,
            Line::TooLarge => {
                let _ = replies
                    .send(error(Value::Null, -32600, "message too large"))
                    .await;
                continue;
            }
            Line::Message => {}
        }
        let text = String::from_utf8_lossy(&line);
        if text.trim().is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(text.trim()) {
            Ok(message) => message,
            Err(_) => {
                let _ = replies
                    .send(error(Value::Null, -32700, "parse error"))
                    .await;
                continue;
            }
        };
        // At most `CONCURRENT` calls at once: a client that sends more waits,
        // as its next line is read only when one ends.
        let Ok(permit) = Arc::clone(&calls).acquire_owned().await else {
            break;
        };
        let driver = Arc::clone(&driver);
        let replies = replies.clone();
        tokio::spawn(async move {
            if let Some(reply) = handle(&driver, message).await {
                let _ = replies.send(reply).await;
            }
            drop(permit);
        });
    }
    drop(replies);
    let _ = writer.await;
    Ok(())
}

enum Line {
    End,
    TooLarge,
    Message,
}

/// The next line into `line`, without its newline, when it is at most
/// `max` bytes; the rest of a longer one is discarded a buffer at a time,
/// up to its newline and no further.
async fn next_line<R: AsyncBufRead + Unpin>(
    input: &mut R,
    line: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<Line> {
    line.clear();
    let read = (&mut *input)
        .take(max as u64 + 1)
        .read_until(b'\n', line)
        .await?;
    if read == 0 {
        return Ok(Line::End);
    }
    let ended = line.last() == Some(&b'\n');
    if ended {
        line.pop();
    }
    if line.len() <= max {
        return Ok(Line::Message);
    }
    if !ended {
        loop {
            let buffer = input.fill_buf().await?;
            if buffer.is_empty() {
                break;
            }
            if let Some(at) = buffer.iter().position(|&b| b == b'\n') {
                input.consume(at + 1);
                break;
            }
            let all = buffer.len();
            input.consume(all);
        }
    }
    Ok(Line::TooLarge)
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

async fn handle(driver: &Driver, message: Value) -> Option<Value> {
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
            result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "pb-mapper-computer", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": INSTRUCTIONS,
                }),
            )
        }
        "ping" => result(id, json!({})),
        "tools/list" => result(id, json!({ "tools": tools::list() })),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            result(id, tools::call(driver, name, arguments).await)
        }
        _ => error(id, -32601, "method not found"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_oversized_line_is_skipped_to_its_end_and_no_further() {
        let mut input =
            BufReader::with_capacity(4, &b"12345678\n123456789abc\nnext\n123456789\nlast"[..]);
        let mut line = Vec::new();
        let mut seen = Vec::new();
        loop {
            match next_line(&mut input, &mut line, 8).await.unwrap() {
                Line::End => break,
                Line::TooLarge => seen.push("too large".to_string()),
                Line::Message => seen.push(String::from_utf8(line.clone()).unwrap()),
            }
        }
        assert_eq!(seen, ["12345678", "too large", "next", "too large", "last"]);
    }

    #[test]
    fn every_tool_has_a_schema() {
        let tools = tools::list();
        let tools = tools.as_array().unwrap();
        assert!(tools.len() >= 15);
        for tool in tools {
            assert!(tool["name"].as_str().is_some_and(|n| !n.is_empty()));
            assert!(tool["description"].as_str().is_some_and(|d| d.len() > 20));
            assert_eq!(tool["inputSchema"]["type"], "object");
        }
        let mut names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), tools.len());
    }
}
