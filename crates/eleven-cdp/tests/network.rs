#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::time::Duration;

use eleven_cdp::{serve, RunningServer, ServerConfig};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use test_support::{Req, Resp, Server};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn site(r: &Req) -> Resp {
    match r.path.as_str() {
        "/set" => {
            Resp::html("<title>set</title>").header("Set-Cookie", "sid=abc; Path=/; HttpOnly")
        }
        "/echo" => Resp::html(&format!(
            "<title>echo</title><p id='c'>{}</p>",
            r.header("cookie").unwrap_or("none")
        )),
        "/hdr" => Resp::html(&format!(
            "<p id='h'>{}|{}</p>",
            r.header("x-test").unwrap_or("none"),
            r.header("user-agent").unwrap_or("none")
        )),
        "/ads/x" => Resp::new(200, "ad"),
        _ => Resp::new(404, "nope"),
    }
}

async fn start() -> RunningServer {
    serve(ServerConfig {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        allow_private_network: true,
        ..ServerConfig::default()
    })
    .await
    .unwrap()
}

/// Sends a command; returns the response and every event seen up to a short
/// quiet period afterwards (plus those before it).
async fn call(
    ws: &mut Ws,
    id: i64,
    method: &str,
    params: Value,
    sid: Option<&str>,
) -> (Value, Vec<Value>) {
    let mut m = json!({ "id": id, "method": method, "params": params });
    if let Some(s) = sid {
        m["sessionId"] = json!(s);
    }
    ws.send(Message::text(m.to_string())).await.unwrap();
    let mut events = Vec::new();
    let mut resp = None;
    loop {
        let wait = if resp.is_some() { 300 } else { 60_000 };
        match tokio::time::timeout(Duration::from_millis(wait), ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => {
                let v: Value = serde_json::from_str(t.as_str()).unwrap();
                if v.get("id") == Some(&json!(id)) {
                    resp = Some(v);
                } else {
                    events.push(v);
                }
            }
            _ => break,
        }
    }
    (resp.unwrap(), events)
}

async fn open() -> (RunningServer, Ws, String) {
    let cdp = start().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let (r, _) = call(
        &mut ws,
        1,
        "Target.createTarget",
        json!({ "url": "about:blank" }),
        None,
    )
    .await;
    let tid = r["result"]["targetId"].as_str().unwrap().to_owned();
    let (r, _) = call(
        &mut ws,
        2,
        "Target.attachToTarget",
        json!({ "targetId": tid, "flatten": true }),
        None,
    )
    .await;
    let sid = r["result"]["sessionId"].as_str().unwrap().to_owned();
    (cdp, ws, sid)
}

#[tokio::test]
async fn server_cookies_are_visible_and_sent_back() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open().await;
    call(
        &mut ws,
        3,
        "Page.navigate",
        json!({ "url": web.url("/set") }),
        Some(&sid),
    )
    .await;
    let (r, _) = call(&mut ws, 4, "Network.getCookies", json!({}), Some(&sid)).await;
    let cookies = r["result"]["cookies"].as_array().unwrap();
    assert_eq!(cookies.len(), 1);
    assert_eq!(cookies[0]["name"], "sid");
    assert_eq!(cookies[0]["value"], "abc");
    assert_eq!(cookies[0]["httpOnly"], true);
    assert_eq!(cookies[0]["session"], true);

    call(
        &mut ws,
        5,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;
    let (r, _) = call(
        &mut ws,
        6,
        "Runtime.evaluate",
        json!({ "expression": "document.getElementById('c').textContent", "returnByValue": true }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["result"]["result"]["value"], "sid=abc");
}

#[tokio::test]
async fn set_delete_and_clear_cookies() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open().await;
    let url = web.url("/echo");

    let (r, _) = call(
        &mut ws,
        3,
        "Network.setCookie",
        json!({ "name": "a", "value": "1", "url": url }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["result"]["success"], true);
    let (r, _) = call(
        &mut ws,
        4,
        "Network.setCookies",
        json!({ "cookies": [{ "name": "b", "value": "2", "url": url, "expires": 4102444800.0 }] }),
        Some(&sid),
    )
    .await;
    assert!(r.get("error").is_none());

    // Secure cookie on a plain-http URL is rejected.
    let (r, _) = call(
        &mut ws,
        5,
        "Network.setCookie",
        json!({ "name": "s", "value": "x", "url": url, "secure": true }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["result"]["success"], false);

    let (r, _) = call(
        &mut ws,
        6,
        "Network.getCookies",
        json!({ "urls": [url] }),
        Some(&sid),
    )
    .await;
    let names: Vec<_> = r["result"]["cookies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names.len(), 2);
    let b = r["result"]["cookies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "b")
        .unwrap();
    assert_eq!(b["session"], false);
    assert_eq!(b["expires"], 4102444800.0);

    call(
        &mut ws,
        7,
        "Network.deleteCookies",
        json!({ "name": "a", "url": url }),
        Some(&sid),
    )
    .await;
    let (r, _) = call(&mut ws, 8, "Network.getAllCookies", json!({}), Some(&sid)).await;
    assert_eq!(r["result"]["cookies"].as_array().unwrap().len(), 1);

    // Browser-level Storage domain sees the same jar.
    let (r, _) = call(&mut ws, 9, "Storage.getCookies", json!({}), None).await;
    assert_eq!(r["result"]["cookies"].as_array().unwrap().len(), 1);

    call(
        &mut ws,
        10,
        "Network.clearBrowserCookies",
        json!({}),
        Some(&sid),
    )
    .await;
    let (r, _) = call(&mut ws, 11, "Storage.getCookies", json!({}), None).await;
    assert!(r["result"]["cookies"].as_array().unwrap().is_empty());

    let (r, _) = call(&mut ws, 12, "Network.deleteCookies", json!({}), Some(&sid)).await;
    assert_eq!(r["error"]["code"], -32602);
    let (r, _) = call(&mut ws, 13, "Network.setCookies", json!({}), Some(&sid)).await;
    assert_eq!(r["error"]["code"], -32602);
}

#[tokio::test]
async fn cookies_do_not_leak_between_connections() {
    let web = Server::start(site).await;
    let cdp = start().await;
    let (mut a, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let (mut b, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    call(
        &mut a,
        1,
        "Storage.setCookies",
        json!({ "cookies": [{ "name": "k", "value": "v", "url": web.url("/") }] }),
        None,
    )
    .await;
    let (r, _) = call(&mut a, 2, "Storage.getCookies", json!({}), None).await;
    assert_eq!(r["result"]["cookies"].as_array().unwrap().len(), 1);
    let (r, _) = call(&mut b, 1, "Storage.getCookies", json!({}), None).await;
    assert!(r["result"]["cookies"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn document_request_emits_network_events_only_when_enabled() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open().await;

    let (_, events) = call(
        &mut ws,
        3,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;
    assert!(events
        .iter()
        .all(|e| !e["method"].as_str().unwrap().starts_with("Network.")));

    call(&mut ws, 4, "Network.enable", json!({}), Some(&sid)).await;
    let (_, events) = call(
        &mut ws,
        5,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;
    let names: Vec<_> = events
        .iter()
        .filter_map(|e| e["method"].as_str())
        .filter(|m| m.starts_with("Network."))
        .collect();
    assert_eq!(
        names,
        [
            "Network.requestWillBeSent",
            "Network.responseReceived",
            "Network.loadingFinished"
        ]
    );
    let resp = events
        .iter()
        .find(|e| e["method"] == "Network.responseReceived")
        .unwrap();
    assert_eq!(resp["params"]["response"]["status"], 200);
    assert_eq!(resp["params"]["response"]["mimeType"], "text/html");
}

#[tokio::test]
async fn blocked_navigation_reports_loading_failed() {
    let cdp = serve(ServerConfig {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    })
    .await
    .unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let (r, _) = call(
        &mut ws,
        1,
        "Target.createTarget",
        json!({ "url": "about:blank" }),
        None,
    )
    .await;
    let tid = r["result"]["targetId"].as_str().unwrap().to_owned();
    let (r, _) = call(
        &mut ws,
        2,
        "Target.attachToTarget",
        json!({ "targetId": tid, "flatten": true }),
        None,
    )
    .await;
    let sid = r["result"]["sessionId"].as_str().unwrap().to_owned();
    call(&mut ws, 3, "Network.enable", json!({}), Some(&sid)).await;
    let (r, events) = call(
        &mut ws,
        4,
        "Page.navigate",
        json!({ "url": "http://127.0.0.1:1/" }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["result"]["errorText"], "net::ERR_BLOCKED_BY_CLIENT");
    let failed = events
        .iter()
        .find(|e| e["method"] == "Network.loadingFailed")
        .unwrap();
    assert_eq!(failed["params"]["errorText"], "net::ERR_BLOCKED_BY_CLIENT");
}

async fn text_of(ws: &mut Ws, id: i64, sid: &str, expr: &str) -> Value {
    let (r, _) = call(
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
async fn blocked_urls_stop_navigation_and_page_fetches() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open().await;
    call(
        &mut ws,
        3,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;
    let ok = text_of(&mut ws, 4, &sid, "fetch('/ads/x').then(r => r.text())").await;
    assert_eq!(ok, "ad");

    let (r, _) = call(
        &mut ws,
        5,
        "Network.setBlockedURLs",
        json!({ "urls": ["*/ads/*"] }),
        Some(&sid),
    )
    .await;
    assert!(r.get("error").is_none());
    let blocked = text_of(
        &mut ws,
        6,
        &sid,
        "fetch('/ads/x').then(() => 'ok', e => 'blocked')",
    )
    .await;
    assert_eq!(blocked, "blocked");
    let (r, _) = call(
        &mut ws,
        7,
        "Page.navigate",
        json!({ "url": web.url("/ads/x") }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["result"]["errorText"], "net::ERR_BLOCKED_BY_CLIENT");

    call(
        &mut ws,
        8,
        "Network.setBlockedURLs",
        json!({ "urls": [] }),
        Some(&sid),
    )
    .await;
    // A failed navigation leaves an empty page, so load one again.
    call(
        &mut ws,
        11,
        "Page.navigate",
        json!({ "url": web.url("/echo") }),
        Some(&sid),
    )
    .await;
    let ok = text_of(&mut ws, 9, &sid, "fetch('/ads/x').then(r => r.text())").await;
    assert_eq!(ok, "ad");
    let (r, _) = call(&mut ws, 10, "Network.setBlockedURLs", json!({}), Some(&sid)).await;
    assert_eq!(r["error"]["code"], -32602);
}

#[tokio::test]
async fn extra_headers_and_user_agent_override_reach_the_server() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open().await;
    call(
        &mut ws,
        3,
        "Network.setExtraHTTPHeaders",
        json!({ "headers": { "X-Test": "yes" } }),
        Some(&sid),
    )
    .await;
    call(
        &mut ws,
        4,
        "Network.setUserAgentOverride",
        json!({ "userAgent": "Custom/1.0" }),
        Some(&sid),
    )
    .await;
    call(
        &mut ws,
        5,
        "Page.navigate",
        json!({ "url": web.url("/hdr") }),
        Some(&sid),
    )
    .await;
    let v = text_of(&mut ws, 6, &sid, "document.getElementById('h').textContent").await;
    assert_eq!(v, "yes|Custom/1.0");
}
