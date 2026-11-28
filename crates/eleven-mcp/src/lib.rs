//! MCP server core: JSON-RPC 2.0 framing, the `initialize` handshake and the
//! tool registry. Transport-independent: [`Server::handle_line`] takes one
//! message and returns the reply, if any. [`run_stdio`] drives it over a
//! newline-delimited stream.
//!
//! Tool failures are results with `isError: true` and a structured body
//! (`code`, `message`, `hint`); protocol faults are JSON-RPC errors.

use std::io::{self, BufRead, Write};

use serde_json::{json, Value};

mod browser;
mod http;
pub use http::{serve_http, HttpConfig};

pub use browser::{BrowserConfig, BrowserTools};

/// Protocol revisions this server speaks, newest first.
pub const SUPPORTED_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// Longest accepted message (one line on stdio).
pub const MAX_MESSAGE_BYTES: usize = 1 << 20;

pub const SERVER_NAME: &str = "11browser";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// A tool as shown by `tools/list`.
#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments (an object schema).
    pub input_schema: Value,
}

impl ToolDef {
    fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": self.input_schema,
        })
    }
}

/// What a tool returns.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub text: String,
    pub is_error: bool,
    /// A base64 PNG returned as image content after the text.
    pub png: Option<String>,
    /// A base64 PDF returned as an embedded resource after the text.
    pub pdf: Option<String>,
}

impl ToolResult {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
            png: None,
            pdf: None,
        }
    }

    /// A structured failure: `{code, message, hint}` as the result text.
    pub fn error(code: &str, message: &str, hint: &str) -> Self {
        Self {
            text: json!({ "code": code, "message": message, "hint": hint }).to_string(),
            is_error: true,
            png: None,
            pdf: None,
        }
    }

    fn to_json(&self) -> Value {
        let mut content = vec![json!({ "type": "text", "text": self.text })];
        if let Some(png) = &self.png {
            content.push(json!({ "type": "image", "data": png, "mimeType": "image/png" }));
        }
        if let Some(pdf) = &self.pdf {
            content.push(json!({ "type": "resource", "resource": { "uri": "page.pdf", "mimeType": "application/pdf", "blob": pdf } }));
        }
        json!({ "content": content, "isError": self.is_error })
    }
}

/// The set of tools a server offers.
pub trait Tools {
    fn list(&self) -> Vec<ToolDef>;
    /// Run `name`; `None` if there is no such tool.
    fn call(&mut self, name: &str, args: &Value) -> Option<ToolResult>;
}

/// No tools at all.
#[derive(Debug, Default)]
pub struct NoTools;

impl Tools for NoTools {
    fn list(&self) -> Vec<ToolDef> {
        Vec::new()
    }
    fn call(&mut self, _name: &str, _args: &Value) -> Option<ToolResult> {
        None
    }
}

/// One MCP session.
pub struct Server<T: Tools> {
    tools: T,
    version: Option<&'static str>,
}

fn reply_ok(id: &Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

fn reply_err(id: &Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

impl<T: Tools> Server<T> {
    pub fn new(tools: T) -> Self {
        Self {
            tools,
            version: None,
        }
    }

    pub fn tools(&self) -> &T {
        &self.tools
    }

    /// Handle one JSON-RPC message; the reply to send, if any.
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return Some(reply_err(&Value::Null, PARSE_ERROR, "Parse error")),
        };
        let Some(obj) = msg.as_object() else {
            // Batches are not part of the 2025-06-18 revision.
            return Some(reply_err(
                &Value::Null,
                INVALID_REQUEST,
                "Invalid Request: a single JSON object is expected",
            ));
        };
        if obj.get("jsonrpc") != Some(&json!("2.0")) {
            return Some(reply_err(
                &Value::Null,
                INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\"",
            ));
        }
        let id = obj.get("id");
        if let Some(i) = id {
            if !(i.is_string() || i.is_number()) {
                return Some(reply_err(
                    &Value::Null,
                    INVALID_REQUEST,
                    "Invalid Request: id must be a string or number",
                ));
            }
        }
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            // A response from the client (or junk): nothing to answer.
            return match id {
                Some(i) if !obj.contains_key("result") && !obj.contains_key("error") => Some(
                    reply_err(i, INVALID_REQUEST, "Invalid Request: method expected"),
                ),
                _ => None,
            };
        };
        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
        // Notifications (initialized, cancelled, ...) get no reply. Requests
        // are served without waiting for `notifications/initialized`.
        id.map(|id| self.request(id, method, &params))
    }

    fn request(&mut self, id: &Value, method: &str, params: &Value) -> String {
        match method {
            "initialize" => self.initialize(id, params),
            "ping" => reply_ok(id, json!({})),
            "tools/list" | "tools/call" if self.version.is_none() => reply_err(
                id,
                INVALID_REQUEST,
                "Server not initialized: send initialize first",
            ),
            "tools/list" => {
                let tools: Vec<Value> = self.tools.list().iter().map(ToolDef::to_json).collect();
                reply_ok(id, json!({ "tools": tools }))
            }
            "tools/call" => self.call(id, params),
            other => reply_err(id, METHOD_NOT_FOUND, &format!("Method not found: {other}")),
        }
    }

    fn initialize(&mut self, id: &Value, params: &Value) -> String {
        let Some(asked) = params.get("protocolVersion").and_then(Value::as_str) else {
            return reply_err(
                id,
                INVALID_PARAMS,
                "Invalid params: protocolVersion: string expected",
            );
        };
        // Agree to the client's revision if we know it, else offer our newest.
        let version = SUPPORTED_VERSIONS
            .iter()
            .copied()
            .find(|v| *v == asked)
            .unwrap_or(SUPPORTED_VERSIONS[0]);
        self.version = Some(version);
        reply_ok(
            id,
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
            }),
        )
    }

    fn call(&mut self, id: &Value, params: &Value) -> String {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return reply_err(id, INVALID_PARAMS, "Invalid params: name: string expected");
        };
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(a) if a.is_object() => a.clone(),
            Some(_) => {
                return reply_err(
                    id,
                    INVALID_PARAMS,
                    "Invalid params: arguments: object expected",
                )
            }
        };
        match self.tools.call(name, &args) {
            Some(r) => reply_ok(id, r.to_json()),
            None => reply_err(id, INVALID_PARAMS, &format!("Unknown tool: {name}")),
        }
    }
}

enum Line {
    Eof,
    Text(String),
    TooLong,
}

/// Read one `\n`-terminated line of at most `max` bytes. A longer line is
/// consumed to its end and reported as [`Line::TooLong`] without buffering it.
fn read_line<R: BufRead>(r: &mut R, max: usize) -> io::Result<Line> {
    let mut buf: Vec<u8> = Vec::new();
    let mut too_long = false;
    let mut any = false;
    loop {
        let chunk = r.fill_buf()?;
        if chunk.is_empty() {
            return Ok(if !any {
                Line::Eof
            } else if too_long {
                Line::TooLong
            } else {
                Line::Text(String::from_utf8_lossy(&buf).into_owned())
            });
        }
        any = true;
        let (take, done) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (i, true),
            None => (chunk.len(), false),
        };
        if !too_long {
            if buf.len() + take > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        r.consume(take + usize::from(done));
        if done {
            return Ok(if too_long {
                Line::TooLong
            } else {
                Line::Text(String::from_utf8_lossy(&buf).into_owned())
            });
        }
    }
}

/// Serve `server` over newline-delimited JSON until the input ends.
pub fn run_stdio<T: Tools, R: BufRead, W: Write>(
    server: &mut Server<T>,
    mut input: R,
    mut output: W,
) -> io::Result<()> {
    loop {
        let reply = match read_line(&mut input, MAX_MESSAGE_BYTES)? {
            Line::Eof => return Ok(()),
            Line::TooLong => Some(reply_err(
                &Value::Null,
                INVALID_REQUEST,
                "Invalid Request: message too large",
            )),
            Line::Text(t) if t.trim().is_empty() => None,
            Line::Text(t) => server.handle_line(t.trim_end_matches('\r')),
        };
        if let Some(r) = reply {
            output.write_all(r.as_bytes())?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}
