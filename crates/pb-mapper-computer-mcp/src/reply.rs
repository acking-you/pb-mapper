//! What a tool call answers, whatever carries it: the reply as JSON for
//! programs, and what a model reads, the text and pictures of an MCP result
//! in their order. A failure is the proto's [`Failure`]: its kind is what a
//! caller branches on.

use base64::Engine;
use bytes::Bytes;
use pb_mapper_computer_proto::Failure;
use serde_json::{Value, json};

/// A picture a tool answers with.
#[derive(Debug, Clone)]
pub struct Image {
    /// `image/png` or `image/jpeg`.
    pub mime: &'static str,
    pub bytes: Bytes,
}

/// One piece of what a model reads, in order.
#[derive(Debug, Clone)]
pub enum Part {
    Text(String),
    Image(Image),
}

/// A tool's answer: `result` for programs, `parts` for a model.
#[derive(Debug, Clone)]
pub struct Reply {
    pub result: Value,
    pub parts: Vec<Part>,
    /// Every byte a tool read (`read_file`), which `result` leaves out:
    /// what answers a program adds it ([`Self::for_programs`]), and what
    /// answers a model need not encode megabytes it never sends.
    pub data: Option<Bytes>,
}

impl Reply {
    /// An answer a model reads as `text` alone.
    pub fn new(result: Value, text: String) -> Self {
        Self {
            result,
            parts: vec![Part::Text(text)],
            data: None,
        }
    }

    /// `result` as a program gets it: with the bytes read, if any, as
    /// `base64`.
    pub fn for_programs(&self) -> Value {
        let mut result = self.result.clone();
        if let (Some(data), Some(fields)) = (&self.data, result.as_object_mut()) {
            let encoded = base64::engine::general_purpose::STANDARD.encode(data);
            fields.insert("base64".into(), encoded.into());
        }
        result
    }

    /// The same image and data layout in the native workbench and REST.
    pub fn envelope(&self) -> Value {
        let images:Vec<_>=self.images().map(|image|json!({
            "mime":image.mime,"data":base64::engine::general_purpose::STANDARD.encode(&image.bytes)
        })).collect();
        json!({"ok":true,"result":self.for_programs(),"text":self.text(),"images":images})
    }

    /// The text parts, a line apart.
    pub fn text(&self) -> String {
        let texts: Vec<&str> = self
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::Text(text) => Some(text.as_str()),
                Part::Image(_) => None,
            })
            .collect();
        texts.join("\n")
    }

    /// The pictures, in order.
    pub fn images(&self) -> impl Iterator<Item = &Image> {
        self.parts.iter().filter_map(|part| match part {
            Part::Image(image) => Some(image),
            Part::Text(_) => None,
        })
    }

    fn content(&self) -> Vec<Value> {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Text(text) => text_content(text),
                Part::Image(image) => json!({
                    "type": "image",
                    "data": base64::engine::general_purpose::STANDARD.encode(&image.bytes),
                    "mimeType": image.mime,
                }),
            })
            .collect()
    }
}

fn text_content(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

/// The MCP `tools/call` result of `outcome`.
pub fn mcp_result(outcome: &Result<Reply, Failure>) -> Value {
    match outcome {
        Ok(reply) => success(reply),
        Err(failure) => json!({
            "content": [text_content(&format!("error ({}): {}", failure.kind.as_str(), failure.message))],
            "isError": true,
        }),
    }
}

fn success(reply: &Reply) -> Value {
    let mut result = json!({ "content": reply.content(), "isError": false });
    if reply.result.is_object() {
        result["structuredContent"] = reply.result.clone();
    }
    result
}

pub(crate) fn tool_result(outcome: &Result<Reply, crate::ToolFailure>) -> Value {
    match outcome {
        Ok(reply) => success(reply),
        Err(error) => {
            let failure = &error.failure;
            let mut message = format!("error ({}): {}", failure.kind.as_str(), failure.message);
            if let Some(receipt) = &error.receipt {
                message.push_str(&format!(
                    " · action {} · {}",
                    receipt.action_id,
                    receipt.status.as_str()
                ));
            }
            json!({
                "content":[text_content(&message)],"isError":true,
                "structuredContent":{"error":failure,"receipt":error.receipt}
            })
        }
    }
}
