#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Cursor;

use eleven_mcp::{run_stdio, NoTools, Server, ToolDef, ToolResult, Tools, MAX_MESSAGE_BYTES};
use serde_json::{json, Value};

struct Echo;

impl Tools for Echo {
    fn list(&self) -> Vec<ToolDef> {
        vec![ToolDef {
            name: "echo".into(),
            description: "Return the text argument".into(),
            input_schema: json!({ "type": "object", "properties": { "text": { "type": "string" } } }),
        }]
    }
    fn call(&mut self, name: &str, args: &Value) -> Option<ToolResult> {
        match name {
            "echo" => Some(ToolResult::text(args["text"].as_str().unwrap_or(""))),
            "fail" => Some(ToolResult::error("stale_ref", "gone", "snapshot again")),
            _ => None,
        }
    }
}

fn send<T: Tools>(s: &mut Server<T>, msg: Value) -> Value {
    serde_json::from_str(&s.handle_line(&msg.to_string()).expect("a reply")).unwrap()
}

fn init<T: Tools>(s: &mut Server<T>) -> Value {
    send(
        s,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"t","version":"0"}}}),
    )
}

#[test]
fn initialize_negotiates_the_version() {
    let mut s = Server::new(NoTools);
    let r = init(&mut s);
    assert_eq!(r["id"], 1);
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(r["result"]["serverInfo"]["name"], "11browser");
    assert!(r["result"]["capabilities"]["tools"].is_object());

    // An older known revision is echoed; an unknown one gets our newest.
    for (asked, got) in [("2024-11-05", "2024-11-05"), ("1999-01-01", "2025-06-18")] {
        let r = send(
            &mut s,
            json!({"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":asked}}),
        );
        assert_eq!(r["id"], "a");
        assert_eq!(r["result"]["protocolVersion"], got);
    }
    let r = send(
        &mut s,
        json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{}}),
    );
    assert_eq!(r["error"]["code"], -32602);
}

#[test]
fn tools_need_initialize_and_unknown_methods_fail() {
    let mut s = Server::new(Echo);
    let r = send(
        &mut s,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    );
    assert_eq!(r["error"]["code"], -32600);
    // ping works at any time.
    let r = send(&mut s, json!({"jsonrpc":"2.0","id":2,"method":"ping"}));
    assert_eq!(r["result"], json!({}));
    init(&mut s);
    let r = send(&mut s, json!({"jsonrpc":"2.0","id":3,"method":"nope/nope"}));
    assert_eq!(r["error"]["code"], -32601);
}

#[test]
fn list_and_call_tools() {
    let mut s = Server::new(Echo);
    init(&mut s);
    assert!(s
        .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .is_none());

    let r = send(
        &mut s,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    );
    let tools = r["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "echo");
    assert_eq!(tools[0]["inputSchema"]["type"], "object");

    let r = send(
        &mut s,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
               "params":{"name":"echo","arguments":{"text":"hi"}}}),
    );
    assert_eq!(r["result"]["isError"], false);
    assert_eq!(r["result"]["content"][0]["text"], "hi");

    // A tool failure is a result with a structured body, not a protocol error.
    let r = send(
        &mut s,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"fail"}}),
    );
    assert_eq!(r["result"]["isError"], true);
    let body: Value =
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["code"], "stale_ref");
    assert_eq!(body["hint"], "snapshot again");

    // Protocol faults: unknown tool, missing name, bad arguments.
    for p in [
        json!({"name":"missing"}),
        json!({}),
        json!({"name":"echo","arguments":[1]}),
    ] {
        let r = send(
            &mut s,
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":p}),
        );
        assert_eq!(r["error"]["code"], -32602, "{r}");
    }
}

#[test]
fn malformed_messages_get_errors_and_never_panic() {
    let mut s = Server::new(Echo);
    for (raw, code) in [
        ("{not json", -32700),
        ("[1,2]", -32600),
        ("42", -32600),
        (r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":{"a":1},"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":1}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":1,"method":5}"#, -32600),
    ] {
        let r: Value = serde_json::from_str(&s.handle_line(raw).expect(raw)).unwrap();
        assert_eq!(r["error"]["code"], code, "{raw}");
        assert_eq!(r["jsonrpc"], "2.0");
    }
    // Notifications and responses from the client get no reply.
    for raw in [
        r#"{"jsonrpc":"2.0","method":"anything"}"#,
        r#"{"jsonrpc":"2.0","id":9,"result":{}}"#,
    ] {
        assert!(s.handle_line(raw).is_none(), "{raw}");
    }
}

fn run(input: &[u8]) -> Vec<Value> {
    let mut s = Server::new(Echo);
    let mut out = Vec::new();
    run_stdio(&mut s, Cursor::new(input.to_vec()), &mut out).unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn stdio_is_one_reply_line_per_request() {
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
        "\r\n\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        "garbage\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#, // no trailing newline
    );
    let out = run(input.as_bytes());
    assert_eq!(out.len(), 3);
    assert_eq!(out[0]["id"], 1);
    assert_eq!(out[1]["error"]["code"], -32700);
    assert_eq!(out[2]["id"], 2);
}

#[test]
fn oversize_line_is_rejected_and_the_stream_recovers() {
    let mut input = vec![b'x'; MAX_MESSAGE_BYTES + 10];
    input.push(b'\n');
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#);
    input.push(b'\n');
    let out = run(&input);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0]["error"]["code"], -32600);
    assert_eq!(out[1]["id"], 7);
}
