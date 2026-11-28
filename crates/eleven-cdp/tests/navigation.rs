#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::time::{Duration, Instant};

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
        "/" => Resp::html(
            "<title>Home</title><h1 id='h'>hi</h1>\
             <script>document.getElementById('h').textContent='ran'</script>",
        ),
        "/other" => Resp::html("<title>Other</title><p>other</p>"),
        "/redirect" => Resp::redirect(302, "/other"),
        "/spin" => Resp::html("<title>Spin</title><script>while(true){}</script>"),
        _ => Resp::new(404, "nope"),
    }
}

async fn start(cfg: impl FnOnce(&mut ServerConfig)) -> RunningServer {
    let mut c = ServerConfig {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        allow_private_network: true,
        ..ServerConfig::default()
    };
    cfg(&mut c);
    serve(c).await.unwrap()
}

async fn connect(server: &RunningServer) -> Ws {
    tokio_tungstenite::connect_async(server.ws_url())
        .await
        .unwrap()
        .0
}

/// Returns every message up to and including the response, then any events
/// that arrive within `tail` afterwards.
async fn call(
    ws: &mut Ws,
    id: i64,
    method: &str,
    params: Value,
    session: Option<&str>,
) -> (Vec<Value>, Value, Vec<Value>) {
    let mut msg = json!({ "id": id, "method": method, "params": params });
    if let Some(s) = session {
        msg["sessionId"] = json!(s);
    }
    ws.send(Message::text(msg.to_string())).await.unwrap();
    let mut before = Vec::new();
    let response = loop {
        let v = next(ws, Duration::from_secs(60)).await.unwrap();
        if v.get("id") == Some(&json!(id)) {
            break v;
        }
        before.push(v);
    };
    let mut after = Vec::new();
    while let Some(v) = next(ws, Duration::from_millis(300)).await {
        after.push(v);
    }
    (before, response, after)
}

async fn next(ws: &mut Ws, wait: Duration) -> Option<Value> {
    match tokio::time::timeout(wait, ws.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => Some(serde_json::from_str(t.as_str()).unwrap()),
        _ => None,
    }
}

fn names(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|e| match e["method"].as_str() {
            Some("Page.lifecycleEvent") => {
                format!("life:{}", e["params"]["name"].as_str().unwrap())
            }
            Some(m) => m.to_owned(),
            None => "response".to_owned(),
        })
        .collect()
}

async fn target(ws: &mut Ws, url: &str) -> (String, String) {
    let (_, r, _) = call(ws, 1, "Target.createTarget", json!({ "url": url }), None).await;
    let tid = r["result"]["targetId"].as_str().unwrap().to_owned();
    let (_, r, _) = call(
        ws,
        2,
        "Target.attachToTarget",
        json!({ "targetId": tid, "flatten": true }),
        None,
    )
    .await;
    let sid = r["result"]["sessionId"].as_str().unwrap().to_owned();
    (tid, sid)
}

#[tokio::test]
async fn navigate_emits_page_and_lifecycle_events_in_order() {
    let web = Server::start(site).await;
    let cdp = start(|_| {}).await;
    let mut ws = connect(&cdp).await;
    let (tid, sid) = target(&mut ws, "about:blank").await;
    call(&mut ws, 3, "Page.enable", json!({}), Some(&sid)).await;
    call(
        &mut ws,
        4,
        "Page.setLifecycleEventsEnabled",
        json!({ "enabled": true }),
        Some(&sid),
    )
    .await;

    let (before, resp, after) = call(
        &mut ws,
        5,
        "Page.navigate",
        json!({ "url": web.url("/") }),
        Some(&sid),
    )
    .await;
    assert_eq!(resp["result"]["frameId"], tid);
    assert_eq!(resp["result"]["loaderId"].as_str().unwrap().len(), 32);
    assert!(resp["result"].get("errorText").is_none());
    assert_eq!(resp["sessionId"], sid);
    assert_eq!(
        names(&before),
        [
            "Page.frameStartedLoading",
            "Page.frameNavigated",
            "life:init",
            "life:commit"
        ]
    );
    assert_eq!(
        names(&after),
        [
            "life:DOMContentLoaded",
            "Page.domContentEventFired",
            "life:load",
            "Page.loadEventFired",
            "Page.frameStoppedLoading",
            "life:networkAlmostIdle",
            "life:networkIdle",
        ]
    );
    // Every event is addressed to the session and carries the loader id.
    for e in before.iter().chain(after.iter()) {
        assert_eq!(e["sessionId"], sid);
    }
    assert_eq!(before[1]["params"]["frame"]["url"], web.url("/"));
    assert_eq!(before[1]["params"]["frame"]["id"], tid);
    assert_eq!(before[2]["params"]["loaderId"], resp["result"]["loaderId"]);

    let (_, tree, _) = call(&mut ws, 6, "Page.getFrameTree", json!({}), Some(&sid)).await;
    let frame = &tree["result"]["frameTree"]["frame"];
    assert_eq!(frame["url"], web.url("/"));
    assert_eq!(frame["id"], tid);
    assert_eq!(frame["loaderId"], resp["result"]["loaderId"]);
    assert_eq!(frame["mimeType"], "text/html");

    let (_, info, _) = call(
        &mut ws,
        7,
        "Target.getTargetInfo",
        json!({ "targetId": tid }),
        None,
    )
    .await;
    assert_eq!(info["result"]["targetInfo"]["title"], "Home");
    assert_eq!(info["result"]["targetInfo"]["url"], web.url("/"));
}

#[tokio::test]
async fn no_page_events_unless_enabled_and_lifecycle_is_opt_in() {
    let web = Server::start(site).await;
    let cdp = start(|_| {}).await;
    let mut ws = connect(&cdp).await;
    let (_, sid) = target(&mut ws, "about:blank").await;
    let (before, resp, after) = call(
        &mut ws,
        3,
        "Page.navigate",
        json!({ "url": web.url("/other") }),
        Some(&sid),
    )
    .await;
    assert!(resp["result"]["loaderId"].is_string());
    assert!(
        before.is_empty() && after.is_empty(),
        "{before:?} {after:?}"
    );

    call(&mut ws, 4, "Page.enable", json!({}), Some(&sid)).await;
    let (before, _, after) = call(
        &mut ws,
        5,
        "Page.navigate",
        json!({ "url": web.url("/") }),
        Some(&sid),
    )
    .await;
    let all = names(&before)
        .into_iter()
        .chain(names(&after))
        .collect::<Vec<_>>();
    assert!(all.iter().any(|n| n == "Page.loadEventFired"));
    assert!(!all.iter().any(|n| n.starts_with("life:")), "{all:?}");
}

#[tokio::test]
async fn create_target_with_url_loads_it_and_redirects_are_followed() {
    let web = Server::start(site).await;
    let cdp = start(|_| {}).await;
    let mut ws = connect(&cdp).await;
    let (_, r, _) = call(
        &mut ws,
        1,
        "Target.createTarget",
        json!({ "url": web.url("/redirect") }),
        None,
    )
    .await;
    let tid = r["result"]["targetId"].as_str().unwrap();
    let (_, info, _) = call(
        &mut ws,
        2,
        "Target.getTargetInfo",
        json!({ "targetId": tid }),
        None,
    )
    .await;
    assert_eq!(info["result"]["targetInfo"]["url"], web.url("/other"));
    assert_eq!(info["result"]["targetInfo"]["title"], "Other");
}

#[tokio::test]
async fn blocked_and_invalid_navigations_report_error_text() {
    let web = Server::start(site).await;
    let cdp = start(|c| c.allow_private_network = false).await;
    let mut ws = connect(&cdp).await;
    let (_, sid) = target(&mut ws, "about:blank").await;
    call(&mut ws, 3, "Page.enable", json!({}), Some(&sid)).await;
    for (id, url, expect) in [
        (4, web.url("/"), "net::ERR_BLOCKED_BY_CLIENT"),
        (
            5,
            "file:///C:/Windows/win.ini".to_owned(),
            "net::ERR_UNKNOWN_URL_SCHEME",
        ),
        (6, "not a url".to_owned(), "net::ERR_INVALID_URL"),
    ] {
        let (before, resp, after) = call(
            &mut ws,
            id,
            "Page.navigate",
            json!({ "url": url }),
            Some(&sid),
        )
        .await;
        assert_eq!(resp["result"]["errorText"], expect, "{url}");
        // A failed load commits nothing: no frameNavigated, no load events.
        assert!(!names(&before).contains(&"Page.frameNavigated".to_owned()));
        assert!(!names(&after).contains(&"Page.loadEventFired".to_owned()));
    }
    // The frame still shows the old document.
    let (_, tree, _) = call(&mut ws, 7, "Page.getFrameTree", json!({}), Some(&sid)).await;
    assert_eq!(tree["result"]["frameTree"]["frame"]["url"], "about:blank");
}

#[tokio::test]
async fn hostile_script_is_bounded_and_navigation_completes() {
    let web = Server::start(site).await;
    let cdp = start(|_| {}).await;
    let mut ws = connect(&cdp).await;
    let (_, sid) = target(&mut ws, "about:blank").await;
    let started = Instant::now();
    let (_, resp, _) = call(
        &mut ws,
        3,
        "Page.navigate",
        json!({ "url": web.url("/spin") }),
        Some(&sid),
    )
    .await;
    assert!(resp["result"]["loaderId"].is_string(), "{resp}");
    assert!(started.elapsed() < Duration::from_secs(20));
    let (_, v, _) = call(&mut ws, 4, "Browser.getVersion", json!({}), None).await;
    assert!(v["result"].is_object());
}

#[tokio::test]
async fn navigation_timeout_loses_the_page_but_not_the_connection() {
    let web = Server::start(site).await;
    let cdp = start(|c| c.navigation_timeout = Duration::from_millis(800)).await;
    let mut ws = connect(&cdp).await;
    let (_, sid) = target(&mut ws, "about:blank").await;
    let (_, resp, _) = call(
        &mut ws,
        3,
        "Page.navigate",
        json!({ "url": web.url("/spin") }),
        Some(&sid),
    )
    .await;
    assert_eq!(resp["error"]["message"], "Navigation timed out");
    // The page is gone, the connection is not.
    let (_, resp, _) = call(
        &mut ws,
        4,
        "Page.navigate",
        json!({ "url": web.url("/") }),
        Some(&sid),
    )
    .await;
    assert_eq!(resp["error"]["message"], "Target crashed");
    let (_, v, _) = call(&mut ws, 5, "Browser.getVersion", json!({}), None).await;
    assert!(v["result"].is_object());
    // A fresh target works.
    let (_, sid2) = {
        let (_, r, _) = call(
            &mut ws,
            6,
            "Target.createTarget",
            json!({ "url": "about:blank" }),
            None,
        )
        .await;
        let tid = r["result"]["targetId"].as_str().unwrap().to_owned();
        let (_, r, _) = call(
            &mut ws,
            7,
            "Target.attachToTarget",
            json!({ "targetId": tid }),
            None,
        )
        .await;
        (tid, r["result"]["sessionId"].as_str().unwrap().to_owned())
    };
    let (_, resp, _) = call(
        &mut ws,
        8,
        "Page.navigate",
        json!({ "url": web.url("/other") }),
        Some(&sid2),
    )
    .await;
    assert!(resp["result"]["loaderId"].is_string(), "{resp}");
}

#[tokio::test]
async fn bad_navigate_params() {
    let cdp = start(|_| {}).await;
    let mut ws = connect(&cdp).await;
    let (tid, sid) = target(&mut ws, "about:blank").await;
    let (_, r, _) = call(&mut ws, 3, "Page.navigate", json!({}), Some(&sid)).await;
    assert_eq!(r["error"]["code"], -32602);
    let (_, r, _) = call(
        &mut ws,
        4,
        "Page.navigate",
        json!({ "url": "about:blank", "frameId": "other" }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["error"]["code"], -32000);
    let (_, r, _) = call(
        &mut ws,
        5,
        "Page.navigate",
        json!({ "url": "about:blank", "frameId": tid }),
        Some(&sid),
    )
    .await;
    assert!(r["result"]["loaderId"].is_string());
    let long = "http://a/".to_owned() + &"x".repeat(10_000);
    let (_, r, _) = call(
        &mut ws,
        6,
        "Page.navigate",
        json!({ "url": long }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["error"]["code"], -32602);
}
