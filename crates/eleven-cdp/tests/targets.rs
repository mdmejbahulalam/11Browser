#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;

use eleven_cdp::{serve, RunningServer, ServerConfig};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn start() -> RunningServer {
    serve(ServerConfig {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    })
    .await
    .unwrap()
}

async fn connect(server: &RunningServer) -> Ws {
    tokio_tungstenite::connect_async(server.ws_url())
        .await
        .unwrap()
        .0
}

/// Send a command and return (events received before the response, response).
async fn call(ws: &mut Ws, id: i64, method: &str, params: Value) -> (Vec<Value>, Value) {
    call_in(ws, id, method, params, None).await
}

async fn call_in(
    ws: &mut Ws,
    id: i64,
    method: &str,
    params: Value,
    session: Option<&str>,
) -> (Vec<Value>, Value) {
    let mut msg = json!({ "id": id, "method": method, "params": params });
    if let Some(s) = session {
        msg["sessionId"] = json!(s);
    }
    ws.send(Message::text(msg.to_string())).await.unwrap();
    let mut events = Vec::new();
    loop {
        let Message::Text(t) = ws.next().await.unwrap().unwrap() else {
            panic!("expected text")
        };
        let v: Value = serde_json::from_str(t.as_str()).unwrap();
        if v.get("id") == Some(&json!(id)) {
            return (events, v);
        }
        events.push(v);
    }
}

async fn create(ws: &mut Ws, id: i64) -> String {
    let (_, r) = call(
        ws,
        id,
        "Target.createTarget",
        json!({ "url": "about:blank" }),
    )
    .await;
    r["result"]["targetId"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn create_list_attach_close() {
    let server = start().await;
    let mut ws = connect(&server).await;
    let tid = create(&mut ws, 1).await;
    assert_eq!(tid.len(), 32);

    let (_, r) = call(&mut ws, 2, "Target.getTargets", json!({})).await;
    let infos = r["result"]["targetInfos"].as_array().unwrap();
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0]["targetId"], tid);
    assert_eq!(infos[0]["type"], "page");
    assert_eq!(infos[0]["canAccessOpener"], false);
    assert_eq!(infos[0]["attached"], false);

    let (events, r) = call(
        &mut ws,
        3,
        "Target.attachToTarget",
        json!({ "targetId": tid, "flatten": true }),
    )
    .await;
    let session = format!("{tid}-session");
    assert_eq!(r["result"]["sessionId"], session);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["method"], "Target.attachedToTarget");
    assert_eq!(events[0]["params"]["targetInfo"]["canAccessOpener"], false);
    assert_eq!(events[0]["params"]["targetInfo"]["attached"], true);

    // A session-scoped call reaches the session (unknown method here) and
    // the response carries the session id.
    let (_, r) = call_in(&mut ws, 4, "Debugger.enable", json!({}), Some(&session)).await;
    assert_eq!(r["sessionId"], session);
    assert_eq!(r["error"]["code"], -32601);

    let (events, r) = call(&mut ws, 5, "Target.closeTarget", json!({ "targetId": tid })).await;
    assert_eq!(r["result"]["success"], true);
    let names: Vec<&str> = events
        .iter()
        .map(|e| e["method"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["Target.detachedFromTarget", "Target.targetDestroyed"]
    );

    // The session is gone.
    let (_, r) = call_in(&mut ws, 6, "Page.enable", json!({}), Some(&session)).await;
    assert_eq!(r["error"]["code"], -32001);
    let (_, r) = call(&mut ws, 7, "Target.getTargets", json!({})).await;
    assert!(r["result"]["targetInfos"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn auto_attach_and_discovery_events() {
    let server = start().await;
    let mut ws = connect(&server).await;

    let (_, r) = call(
        &mut ws,
        1,
        "Target.setDiscoverTargets",
        json!({ "discover": true }),
    )
    .await;
    assert!(r["result"].is_object());
    let (_, r) = call(
        &mut ws,
        2,
        "Target.setAutoAttach",
        json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true }),
    )
    .await;
    assert!(r["result"].is_object());

    let (events, r) = call(
        &mut ws,
        3,
        "Target.createTarget",
        json!({ "url": "about:blank" }),
    )
    .await;
    let tid = r["result"]["targetId"].as_str().unwrap();
    let names: Vec<&str> = events
        .iter()
        .map(|e| e["method"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Target.targetCreated", "Target.attachedToTarget"]);
    assert_eq!(events[1]["params"]["sessionId"], format!("{tid}-session"));
}

#[tokio::test]
async fn targets_belong_to_their_connection() {
    let server = start().await;
    let mut a = connect(&server).await;
    let mut b = connect(&server).await;
    let tid = create(&mut a, 1).await;
    let session = format!("{tid}-session");
    call(
        &mut a,
        2,
        "Target.attachToTarget",
        json!({ "targetId": tid }),
    )
    .await;

    // B cannot see, inspect, attach to, close, or use A's target and session.
    let (_, r) = call(&mut b, 1, "Target.getTargets", json!({})).await;
    assert!(r["result"]["targetInfos"].as_array().unwrap().is_empty());
    let (_, r) = call(
        &mut b,
        2,
        "Target.getTargetInfo",
        json!({ "targetId": tid }),
    )
    .await;
    assert_eq!(r["error"]["code"], -32000);
    let (_, r) = call(
        &mut b,
        3,
        "Target.attachToTarget",
        json!({ "targetId": tid }),
    )
    .await;
    assert_eq!(r["error"]["code"], -32000);
    let (_, r) = call(&mut b, 4, "Target.closeTarget", json!({ "targetId": tid })).await;
    assert_eq!(r["error"]["code"], -32000);
    let (_, r) = call(
        &mut b,
        5,
        "Target.detachFromTarget",
        json!({ "sessionId": session }),
    )
    .await;
    assert_eq!(r["error"]["code"], -32000);
    let (_, r) = call_in(&mut b, 6, "Page.enable", json!({}), Some(&session)).await;
    assert_eq!(r["error"]["code"], -32001);
    // B discovering targets does not reveal A's.
    let (events, _) = call(
        &mut b,
        7,
        "Target.setDiscoverTargets",
        json!({ "discover": true }),
    )
    .await;
    assert!(events.is_empty());

    // A is unaffected.
    let (_, r) = call(&mut a, 3, "Target.getTargets", json!({})).await;
    assert_eq!(r["result"]["targetInfos"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn targets_disappear_with_their_connection() {
    let server = start().await;
    let mut a = connect(&server).await;
    let tid = create(&mut a, 1).await;
    a.close(None).await.unwrap();
    drop(a);
    let mut b = connect(&server).await;
    let (_, r) = call(
        &mut b,
        1,
        "Target.getTargetInfo",
        json!({ "targetId": tid }),
    )
    .await;
    assert_eq!(r["error"]["code"], -32000);
}

#[tokio::test]
async fn bad_params_are_errors_not_crashes() {
    let server = start().await;
    let mut ws = connect(&server).await;
    for (id, method, params) in [
        (1, "Target.createTarget", json!({})),
        (2, "Target.createTarget", json!({ "url": 5 })),
        (3, "Target.attachToTarget", json!({ "targetId": 5 })),
        (4, "Target.closeTarget", json!([])),
        (5, "Target.detachFromTarget", json!({})),
    ] {
        let (_, r) = call(&mut ws, id, method, params).await;
        assert!(r["error"].is_object(), "{method}: {r}");
    }
    let long = "a".repeat(10_000);
    let (_, r) = call(&mut ws, 6, "Target.createTarget", json!({ "url": long })).await;
    assert_eq!(r["error"]["code"], -32602);
    let (_, r) = call(&mut ws, 7, "Browser.getVersion", json!({})).await;
    assert!(r["result"].is_object());
}
