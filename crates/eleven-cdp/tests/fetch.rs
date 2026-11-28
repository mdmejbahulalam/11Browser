#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use eleven_cdp::{serve, RunningServer, ServerConfig};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use test_support::{Req, Resp, Server};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

static HITS: AtomicUsize = AtomicUsize::new(0);

fn site(r: &Req) -> Resp {
    HITS.fetch_add(1, Ordering::SeqCst);
    match r.path.as_str() {
        "/echo" => Resp::html(&format!(
            "<p id='h'>{}</p>",
            r.header("x-test").unwrap_or("none")
        )),
        _ => Resp::new(404, "nope"),
    }
}

async fn start(private: bool) -> RunningServer {
    serve(ServerConfig {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        allow_private_network: private,
        ..ServerConfig::default()
    })
    .await
    .unwrap()
}

async fn send(ws: &mut Ws, id: i64, method: &str, params: Value, sid: Option<&str>) {
    let mut m = json!({ "id": id, "method": method, "params": params });
    if let Some(s) = sid {
        m["sessionId"] = json!(s);
    }
    ws.send(Message::text(m.to_string())).await.unwrap();
}

async fn recv(ws: &mut Ws) -> Value {
    loop {
        let m = tokio::time::timeout(Duration::from_secs(60), ws.next())
            .await
            .expect("timed out waiting for a message")
            .unwrap()
            .unwrap();
        if let Message::Text(t) = m {
            return serde_json::from_str(t.as_str()).unwrap();
        }
    }
}

/// Reads until the response to `id`; returns it and the events before it.
async fn until_response(ws: &mut Ws, id: i64) -> (Value, Vec<Value>) {
    let mut events = Vec::new();
    loop {
        let v = recv(ws).await;
        if v.get("id") == Some(&json!(id)) {
            return (v, events);
        }
        events.push(v);
    }
}

async fn call(ws: &mut Ws, id: i64, method: &str, params: Value, sid: Option<&str>) -> Value {
    send(ws, id, method, params, sid).await;
    until_response(ws, id).await.0
}

/// Reads until a `Fetch.requestPaused` event; returns it.
async fn paused(ws: &mut Ws) -> Value {
    loop {
        let v = recv(ws).await;
        if v["method"] == "Fetch.requestPaused" {
            return v;
        }
    }
}

async fn open(cdp: &RunningServer) -> (Ws, String) {
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let r = call(
        &mut ws,
        1,
        "Target.createTarget",
        json!({ "url": "about:blank" }),
        None,
    )
    .await;
    let tid = r["result"]["targetId"].as_str().unwrap().to_owned();
    let r = call(
        &mut ws,
        2,
        "Target.attachToTarget",
        json!({ "targetId": tid, "flatten": true }),
        None,
    )
    .await;
    let sid = r["result"]["sessionId"].as_str().unwrap().to_owned();
    (ws, sid)
}

async fn eval(ws: &mut Ws, id: i64, sid: &str, expr: &str) -> Value {
    let r = call(
        ws,
        id,
        "Runtime.evaluate",
        json!({ "expression": expr, "returnByValue": true, "awaitPromise": true }),
        Some(sid),
    )
    .await;
    r["result"]["result"]["value"].clone()
}

#[tokio::test]
async fn continue_during_navigation_while_other_commands_wait() {
    let web = Server::start(site).await;
    let cdp = start(true).await;
    let (mut ws, sid) = open(&cdp).await;
    call(&mut ws, 3, "Fetch.enable", json!({}), Some(&sid)).await;

    // The navigation is now in flight and parked on its document request.
    send(
        &mut ws,
        4,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;
    let p = paused(&mut ws).await;
    assert_eq!(p["sessionId"], sid);
    assert_eq!(p["params"]["resourceType"], "Document");
    assert_eq!(p["params"]["request"]["method"], "GET");
    let rid = p["params"]["requestId"].as_str().unwrap().to_owned();

    // Another ordinary command waits behind the navigation.
    send(&mut ws, 5, "Target.getTargets", json!({}), None).await;

    let r = call(
        &mut ws,
        6,
        "Fetch.continueRequest",
        json!({ "requestId": rid, "headers": [{ "name": "X-Test", "value": "rewritten" }] }),
        Some(&sid),
    )
    .await;
    assert!(r.get("error").is_none(), "{r}");

    // Navigation finishes first, then the queued command is answered.
    let (nav, _) = until_response(&mut ws, 4).await;
    assert!(nav["result"].get("errorText").is_none());
    let (targets, _) = until_response(&mut ws, 5).await;
    assert!(targets["result"]["targetInfos"].is_array());
    assert_eq!(
        eval(&mut ws, 7, &sid, "document.getElementById('h').textContent").await,
        "rewritten"
    );

    // Used or unknown ids are rejected.
    let r = call(
        &mut ws,
        8,
        "Fetch.continueRequest",
        json!({ "requestId": rid }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["error"]["code"], -32602);
}

#[tokio::test]
async fn fulfill_replaces_the_response_without_touching_the_network() {
    let web = Server::start(site).await;
    let cdp = start(true).await;
    let (mut ws, sid) = open(&cdp).await;
    call(&mut ws, 3, "Fetch.enable", json!({}), Some(&sid)).await;
    let before = HITS.load(Ordering::SeqCst);

    send(
        &mut ws,
        4,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;
    let p = paused(&mut ws).await;
    let body = "PGgxIGlkPSJ4Ij5tb2NrZWQ8L2gxPg=="; // <h1 id="x">mocked</h1>
    let r = call(
        &mut ws,
        5,
        "Fetch.fulfillRequest",
        json!({ "requestId": p["params"]["requestId"], "responseCode": 200,
                "responseHeaders": [{ "name": "Content-Type", "value": "text/html" }],
                "body": body }),
        Some(&sid),
    )
    .await;
    assert!(r.get("error").is_none(), "{r}");
    let (nav, _) = until_response(&mut ws, 4).await;
    assert!(nav["result"].get("errorText").is_none());
    assert_eq!(
        eval(&mut ws, 6, &sid, "document.getElementById('x').textContent").await,
        "mocked"
    );
    assert_eq!(
        HITS.load(Ordering::SeqCst),
        before,
        "server must not be hit"
    );
}

#[tokio::test]
async fn fail_request_reports_the_error_reason() {
    let web = Server::start(site).await;
    let cdp = start(true).await;
    let (mut ws, sid) = open(&cdp).await;
    call(&mut ws, 3, "Fetch.enable", json!({}), Some(&sid)).await;
    send(
        &mut ws,
        4,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;
    let p = paused(&mut ws).await;
    call(
        &mut ws,
        5,
        "Fetch.failRequest",
        json!({ "requestId": p["params"]["requestId"], "errorReason": "ConnectionRefused" }),
        Some(&sid),
    )
    .await;
    let (nav, _) = until_response(&mut ws, 4).await;
    assert_eq!(nav["result"]["errorText"], "net::ERR_CONNECTION_REFUSED");
}

#[tokio::test]
async fn page_subrequests_are_paused_and_patterns_filter() {
    let web = Server::start(site).await;
    let cdp = start(true).await;
    let (mut ws, sid) = open(&cdp).await;
    call(
        &mut ws,
        3,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;
    call(
        &mut ws,
        4,
        "Fetch.enable",
        json!({ "patterns": [{ "urlPattern": "*/data" }] }),
        Some(&sid),
    )
    .await;

    // Not matching the pattern: goes straight through.
    assert_eq!(
        eval(&mut ws, 5, &sid, "fetch('/echo').then(r => r.status)").await,
        200
    );

    // Matching: parked until we fulfil it.
    send(
        &mut ws,
        6,
        "Runtime.evaluate",
        json!({ "expression": "fetch('/data').then(r => r.text())",
                "returnByValue": true, "awaitPromise": true }),
        Some(&sid),
    )
    .await;
    let p = paused(&mut ws).await;
    assert_eq!(p["params"]["resourceType"], "Other");
    assert!(p["params"]["request"]["url"]
        .as_str()
        .unwrap()
        .ends_with("/data"));
    call(
        &mut ws,
        7,
        "Fetch.fulfillRequest",
        json!({ "requestId": p["params"]["requestId"], "responseCode": 200, "body": "bW9jaw==" }),
        Some(&sid),
    )
    .await;
    let (r, _) = until_response(&mut ws, 6).await;
    assert_eq!(r["result"]["result"]["value"], "mock");

    // Disabling stops interception.
    call(&mut ws, 8, "Fetch.disable", json!({}), Some(&sid)).await;
    assert_eq!(
        eval(&mut ws, 9, &sid, "fetch('/data').then(r => r.status)").await,
        404
    );
}

#[tokio::test]
async fn rewritten_urls_still_pass_the_ssrf_check() {
    // Private networks stay blocked here.
    let cdp = start(false).await;
    let (mut ws, sid) = open(&cdp).await;
    call(&mut ws, 3, "Fetch.enable", json!({}), Some(&sid)).await;
    send(
        &mut ws,
        4,
        "Page.navigate",
        json!({ "url": "http://example.test/" }),
        Some(&sid),
    )
    .await;
    let p = paused(&mut ws).await;
    call(
        &mut ws,
        5,
        "Fetch.continueRequest",
        json!({ "requestId": p["params"]["requestId"], "url": "http://127.0.0.1:9/" }),
        Some(&sid),
    )
    .await;
    let (nav, _) = until_response(&mut ws, 4).await;
    assert_eq!(nav["result"]["errorText"], "net::ERR_BLOCKED_BY_CLIENT");
}

#[tokio::test]
async fn bad_fetch_commands_are_errors_not_hangs() {
    let cdp = start(true).await;
    let (mut ws, sid) = open(&cdp).await;
    let r = call(&mut ws, 3, "Fetch.enable", json!({}), None).await;
    assert!(r["error"].is_object());
    let r = call(&mut ws, 4, "Fetch.enable", json!({}), Some("nope-session")).await;
    assert_eq!(r["error"]["code"], -32001);
    let r = call(&mut ws, 5, "Fetch.continueRequest", json!({}), Some(&sid)).await;
    assert_eq!(r["error"]["code"], -32602);
    let r = call(
        &mut ws,
        6,
        "Fetch.failRequest",
        json!({ "requestId": "x" }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["error"]["code"], -32602);
    let r = call(
        &mut ws,
        7,
        "Fetch.getResponseBody",
        json!({ "requestId": "x" }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["error"]["code"], -32601);
    let r = call(
        &mut ws,
        8,
        "Fetch.continueRequest",
        json!({ "requestId": "x", "url": "not a url" }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["error"]["code"], -32602);
}

#[tokio::test]
async fn closing_the_connection_releases_paused_pages() {
    let web = Server::start(site).await;
    let cdp = start(true).await;
    let (mut ws, sid) = open(&cdp).await;
    call(&mut ws, 3, "Fetch.enable", json!({}), Some(&sid)).await;
    send(
        &mut ws,
        4,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;
    let _ = paused(&mut ws).await;
    drop(ws);
    // The server must stay healthy for a new connection.
    let (mut ws2, sid2) = open(&cdp).await;
    let r = call(
        &mut ws2,
        3,
        "Runtime.evaluate",
        json!({ "expression": "1+1", "returnByValue": true }),
        Some(&sid2),
    )
    .await;
    assert_eq!(r["result"]["result"]["value"], 2);
}

#[tokio::test]
async fn document_request_is_announced_while_paused_and_only_once() {
    let web = Server::start(site).await;
    let cdp = start(true).await;
    let (mut ws, sid) = open(&cdp).await;
    call(&mut ws, 3, "Network.enable", json!({}), Some(&sid)).await;
    call(&mut ws, 4, "Fetch.enable", json!({}), Some(&sid)).await;
    send(
        &mut ws,
        5,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;

    // Both events arrive while the navigation is still parked, announce first.
    let mut announced = None;
    let p = loop {
        let v = recv(&mut ws).await;
        match v["method"].as_str() {
            Some("Network.requestWillBeSent") => {
                announced = Some(v["params"]["requestId"].clone());
            }
            Some("Fetch.requestPaused") => break v,
            _ => {}
        }
    };
    assert!(announced.is_some(), "announced before it was paused");
    assert_eq!(announced.as_ref(), Some(&p["params"]["networkId"]));
    assert_eq!(p["params"]["resourceType"], "Document");

    let rid = p["params"]["requestId"].clone();
    call(
        &mut ws,
        6,
        "Fetch.continueRequest",
        json!({ "requestId": rid }),
        Some(&sid),
    )
    .await;
    let (nav, mut events) = until_response(&mut ws, 5).await;
    assert!(nav["result"].get("errorText").is_none(), "{nav}");

    // Events that follow the reply: the response refers to the same request,
    // and nothing announces a second one.
    let resp = loop {
        let v = recv(&mut ws).await;
        if v["method"] == "Network.responseReceived" {
            break v;
        }
        events.push(v);
    };
    assert!(events
        .iter()
        .all(|e| e["method"] != "Network.requestWillBeSent"));
    assert_eq!(Some(&resp["params"]["requestId"]), announced.as_ref());
}
