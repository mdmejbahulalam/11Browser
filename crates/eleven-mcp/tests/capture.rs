#![allow(clippy::unwrap_used, clippy::expect_used)]

use eleven_mcp::{BrowserConfig, BrowserTools, Server};
use serde_json::{json, Value};
use test_support::{Req, Resp, Server as Web};

fn site(r: &Req) -> Resp {
    match r.path.as_str() {
        "/" => Resp::html(
            "<title>Cap</title><script>console.log('hello', 1); console.warn('careful');\
             fetch('/api').then(() => fetch('/missing'));</script>\
             <script>throw new Error('kaboom')</script>",
        ),
        "/api" => Resp::new(200, "{}"),
        "/hop" => Resp::redirect(302, "/api"),
        "/next" => Resp::html("<title>Next</title><script>console.error('second page')</script>"),
        _ => Resp::new(404, "nope"),
    }
}

struct Fixture {
    _rt: tokio::runtime::Runtime,
    web: Web,
}

fn fixture() -> Fixture {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let web = rt.block_on(Web::start(site));
    Fixture { _rt: rt, web }
}

fn server() -> Server<BrowserTools> {
    let tools = BrowserTools::new(BrowserConfig {
        allow_private_network: true,
        ..BrowserConfig::default()
    })
    .unwrap();
    let mut s = Server::new(tools);
    rpc(
        &mut s,
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
    );
    s
}

fn rpc(s: &mut Server<BrowserTools>, msg: Value) -> Value {
    serde_json::from_str(&s.handle_line(&msg.to_string()).unwrap()).unwrap()
}

fn tool(s: &mut Server<BrowserTools>, name: &str, args: Value) -> (bool, String) {
    let r = rpc(
        s,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}),
    );
    (
        r["result"]["isError"].as_bool().unwrap(),
        r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
}

#[test]
fn console_and_errors_are_captured_across_pages() {
    let f = fixture();
    let mut s = server();
    assert_eq!(
        tool(&mut s, "browser_console_messages", json!({})).1,
        "(no console messages)"
    );
    tool(&mut s, "browser_navigate", json!({ "url": f.web.url("/") }));
    tool(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/next") }),
    );
    let (err, text) = tool(&mut s, "browser_console_messages", json!({}));
    assert!(!err);
    assert!(
        text.contains("[log] hello 1") && text.contains("[warn] careful"),
        "{text}"
    );
    assert!(
        text.contains("Uncaught") && text.contains("kaboom"),
        "{text}"
    );
    // Output of the first page survived the navigation; order is oldest first.
    assert!(
        text.find("hello").unwrap() < text.find("second page").unwrap(),
        "{text}"
    );
    let (_, errs) = tool(
        &mut s,
        "browser_console_messages",
        json!({ "level": "error", "clear": true }),
    );
    assert!(
        errs.contains("second page") && !errs.contains("hello"),
        "{errs}"
    );
    assert_eq!(
        tool(&mut s, "browser_console_messages", json!({})).1,
        "(no console messages)"
    );
    let (err, text) = tool(
        &mut s,
        "browser_console_messages",
        json!({ "level": "loud" }),
    );
    assert!(err && text.contains("invalid_argument"), "{text}");
}

#[test]
fn network_requests_show_documents_subrequests_and_failures() {
    let f = fixture();
    let mut s = server();
    tool(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/hop") }),
    );
    tool(&mut s, "browser_navigate", json!({ "url": f.web.url("/") }));
    let (_, text) = tool(&mut s, "browser_network_requests", json!({}));
    assert!(
        text.contains("GET 302") && text.contains("/hop (document)"),
        "{text}"
    );
    assert!(
        text.contains("GET 200") && text.contains("/api (document)"),
        "{text}"
    );
    assert!(
        text.contains("GET 404") && text.contains("/missing"),
        "{text}"
    );
    assert!(!text.contains("/missing (document)"), "{text}");

    let (_, bad) = tool(
        &mut s,
        "browser_network_requests",
        json!({ "failedOnly": true }),
    );
    assert!(
        bad.contains("/missing") && !bad.contains("GET 200"),
        "{bad}"
    );
    let (_, only) = tool(
        &mut s,
        "browser_network_requests",
        json!({ "filter": "/hop", "clear": true }),
    );
    assert_eq!(only.lines().count(), 1, "{only}");
    assert_eq!(
        tool(&mut s, "browser_network_requests", json!({})).1,
        "(no requests)"
    );
}

#[test]
fn blocked_requests_are_listed_as_failures() {
    let f = fixture();
    let tools = BrowserTools::new(BrowserConfig::default()).unwrap();
    let mut s = Server::new(tools);
    rpc(
        &mut s,
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
    );
    let (err, _) = tool(&mut s, "browser_navigate", json!({ "url": f.web.url("/") }));
    assert!(err);
    let (_, text) = tool(&mut s, "browser_network_requests", json!({}));
    assert!(
        text.contains("FAILED") && text.contains("(document)"),
        "{text}"
    );
}
