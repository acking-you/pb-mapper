//! The driver's tools for agents, apart from what carries them: the
//! catalogue (`catalogue`), a tool call's structured answer (`call`,
//! `Reply`), and the JSON-RPC handler (`handle`) that serves one computer
//! over stdio here, and a fleet (`pb-mapper-computer-fleet`) over HTTP in
//! `pb-mapper-computer-gateway`.
//!
//! Over stdio one JSON-RPC message is a line in, one a line out, requests
//! served concurrently. Only JSON-RPC goes to stdout; logs go to stderr.

mod call;
mod format;
mod reply;
mod rpc;
mod tools;

pub use call::call;
pub use reply::{Image, Part, Reply, mcp_result};
pub use rpc::{INVALID_REQUEST, PARSE_ERROR, Scope, handle, rpc_error, version_supported};
pub use tools::{Catalogue, LIST_COMPUTERS, catalogue, is_tool, shared_capture};

use pb_mapper_computer_agent::Driver;
use serde_json::Value;
use std::sync::Arc;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::sync::mpsc;

/// The longest message read: a file written through `write_file` is the
/// largest thing an agent sends.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// Calls served at once.
const CONCURRENT: usize = 16;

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
                    .send(rpc_error(Value::Null, INVALID_REQUEST, "message too large"))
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
                    .send(rpc_error(Value::Null, PARSE_ERROR, "parse error"))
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
            if let Some(reply) = handle(Scope::Computer(&driver), message).await {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

    /// One computer's tools, and a fleet's: the same tools, each naming
    /// the computer it works, and the fleet's listing. Where captures are
    /// shared, the schema asks for the capture a call is refused without.
    #[test]
    fn every_tool_has_a_schema_and_a_fleet_names_the_computer() {
        let tools = catalogue(Catalogue::Own);
        assert!(tools.len() >= 15);
        for tool in &tools {
            assert!(tool["name"].as_str().is_some_and(|n| !n.is_empty()));
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(is_tool(tool["name"].as_str().unwrap()));
        }
        let mut names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), tools.len());

        let fleet = catalogue(Catalogue::Fleet);
        assert_eq!(fleet.len(), tools.len() + 1);
        assert_eq!(fleet[0]["name"], LIST_COMPUTERS);
        assert!(!is_tool(LIST_COMPUTERS));
        for tool in &fleet[1..] {
            let schema = &tool["inputSchema"];
            assert_eq!(schema["required"][0], "computer", "{tool}");
            assert_eq!(schema["properties"]["computer"]["type"], "string");
        }

        // What the schema requires is what a call is refused without.
        let required = |listed: &[Value], name: &str| -> Vec<String> {
            let tool = listed.iter().find(|tool| tool["name"] == name).unwrap();
            let required = tool["inputSchema"]["required"].as_array().unwrap();
            required
                .iter()
                .map(|key| key.as_str().unwrap().to_string())
                .collect()
        };
        let shared = catalogue(Catalogue::Shared);
        assert_eq!(shared.len(), tools.len());
        for name in ["move_pointer", "drag"] {
            assert!(!required(&tools, name).contains(&"capture".into()));
            for listed in [&shared, &fleet] {
                let required = required(listed, name);
                assert!(required.contains(&"capture".into()), "{name}");
                let mut arguments = serde_json::Map::new();
                for key in required.iter().filter(|key| *key != "capture") {
                    arguments.insert(key.clone(), json!(1));
                }
                assert!(shared_capture(name, &Value::Object(arguments.clone())).is_err());
                arguments.insert("capture".into(), json!(1));
                assert!(shared_capture(name, &Value::Object(arguments)).is_ok());
            }
            assert!(!required(&shared, name).contains(&"computer".into()));
        }
    }
}
