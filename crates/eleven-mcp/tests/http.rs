#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};

use eleven_mcp::{serve_http, HttpConfig, NoTools, Server};

fn start(token: Option<&str>, origins: &[&str]) -> SocketAddr {
    let (tx, rx) = std::sync::mpsc::channel();
    let cfg = HttpConfig {
        addr: "127.0.0.1:0".parse().unwrap(),
        token: token.map(str::to_owned),
        allowed_origins: origins.iter().map(|s| (*s).to_owned()).collect(),
    };
    std::thread::spawn(move || {
        let _ = serve_http(Server::new(NoTools), cfg, move |a| {
            let _ = tx.send(a);
        });
    });
    rx.recv().unwrap()
}

/// Send raw request text; returns (status line, body).
fn raw(addr: SocketAddr, req: &str) -> (String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap_or((&out, ""));
    (
        head.lines().next().unwrap_or("").to_owned(),
        body.to_owned(),
    )
}

fn post(addr: SocketAddr, extra: &str, body: &str) -> (String, String) {
    raw(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra}Content-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    )
}

const INIT: &str =
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;

#[test]
fn post_answers_requests_and_accepts_notifications() {
    let a = start(None, &[]);
    let (st, body) = post(a, "", INIT);
    assert!(st.contains("200"), "{st}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["serverInfo"]["name"], "11browser");
    let (st, body) = post(
        a,
        "",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    );
    assert!(st.contains("202") && body.is_empty(), "{st} {body}");
    // Pretty-printed JSON (newlines in the body) is one message.
    let (st, body) = post(
        a,
        "",
        "{\n \"jsonrpc\":\"2.0\",\n \"id\":2,\n \"method\":\"tools/list\"\n}",
    );
    assert!(st.contains("200") && body.contains("tools"), "{st} {body}");
}

#[test]
fn only_post_to_mcp_is_served() {
    let a = start(None, &[]);
    let (st, _) = raw(a, "GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(st.contains("405"), "{st}");
    let (st, _) = raw(
        a,
        "POST /other HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n",
    );
    assert!(st.contains("404"), "{st}");
    let (st, _) = raw(a, "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(st.contains("411"), "{st}");
    let (st, _) = raw(
        a,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 99999999\r\n\r\n",
    );
    assert!(st.contains("413"), "{st}");
    let (st, _) = raw(a, "garbage\r\n\r\n");
    assert!(st.contains("400") || st.contains("403"), "{st}");
}

#[test]
fn host_and_origin_guards() {
    let a = start(None, &["https://app.example"]);
    let bad_host = raw(
        a,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: evil.example\r\nContent-Length: {}\r\n\r\n{INIT}",
            INIT.len()
        ),
    );
    assert!(bad_host.0.contains("403"), "{bad_host:?}");
    let (st, _) = post(a, "Origin: https://evil.example\r\n", INIT);
    assert!(st.contains("403"), "{st}");
    let (st, _) = post(a, "Origin: https://app.example\r\n", INIT);
    assert!(st.contains("200"), "{st}");
    let (st, _) = post(a, "", INIT); // no Origin: not a browser
    assert!(st.contains("200"), "{st}");
}

#[test]
fn bearer_token_is_required_when_set() {
    let a = start(Some("s3cret"), &[]);
    let (st, _) = post(a, "", INIT);
    assert!(st.contains("401"), "{st}");
    let (st, _) = post(a, "Authorization: Bearer nope\r\n", INIT);
    assert!(st.contains("401"), "{st}");
    let (st, _) = post(a, "Authorization: Bearer s3cret\r\n", INIT);
    assert!(st.contains("200"), "{st}");
}
