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
        "/" => Resp::html(
            "<title>Home</title><h1 id='h'>hi</h1>\
             <script>console.log('boot', 1); console.warn('careful');\
             setTimeout(() => { throw new Error('late'); }, 10);</script>",
        ),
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

async fn next(ws: &mut Ws, wait: Duration) -> Option<Value> {
    match tokio::time::timeout(wait, ws.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => Some(serde_json::from_str(t.as_str()).unwrap()),
        _ => None,
    }
}

async fn call(
    ws: &mut Ws,
    id: i64,
    method: &str,
    params: Value,
    session: &str,
) -> (Vec<Value>, Value, Vec<Value>) {
    let msg = json!({ "id": id, "method": method, "params": params, "sessionId": session });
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

async fn reply(ws: &mut Ws, id: i64) -> Value {
    loop {
        let v = next(ws, Duration::from_secs(60)).await.unwrap();
        if v.get("id") == Some(&json!(id)) {
            return v;
        }
    }
}

async fn session(ws: &mut Ws, url: &str) -> String {
    ws.send(Message::text(
        json!({"id":1,"method":"Target.createTarget","params":{"url":url}}).to_string(),
    ))
    .await
    .unwrap();
    let r = reply(ws, 1).await;
    let tid = r["result"]["targetId"].as_str().unwrap().to_owned();
    ws.send(Message::text(
        json!({"id":2,"method":"Target.attachToTarget","params":{"targetId":tid,"flatten":true}})
            .to_string(),
    ))
    .await
    .unwrap();
    let r = reply(ws, 2).await;
    r["result"]["sessionId"].as_str().unwrap().to_owned()
}

async fn eval(ws: &mut Ws, id: i64, sid: &str, expr: &str, extra: Value) -> Value {
    let mut p = json!({ "expression": expr });
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    call(ws, id, "Runtime.evaluate", p, sid).await.1
}

#[tokio::test]
async fn evaluate_primitives_and_by_value() {
    let cdp = start().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let sid = session(&mut ws, "about:blank").await;

    let r = eval(&mut ws, 3, &sid, "1 + 2", json!({})).await;
    assert_eq!(r["result"]["result"]["type"], "number");
    assert_eq!(r["result"]["result"]["value"], 3);

    let r = eval(&mut ws, 4, &sid, "'a' + 'b'", json!({})).await;
    assert_eq!(r["result"]["result"]["value"], "ab");

    let r = eval(&mut ws, 5, &sid, "undefined", json!({})).await;
    assert_eq!(r["result"]["result"]["type"], "undefined");

    let r = eval(&mut ws, 6, &sid, "NaN", json!({})).await;
    assert_eq!(r["result"]["result"]["unserializableValue"], "NaN");

    let r = eval(
        &mut ws,
        7,
        &sid,
        "({a: [1, 2], b: 'x'})",
        json!({ "returnByValue": true }),
    )
    .await;
    assert_eq!(
        r["result"]["result"]["value"],
        json!({"a": [1, 2], "b": "x"})
    );
}

#[tokio::test]
async fn objects_get_ids_and_properties() {
    let cdp = start().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let sid = session(&mut ws, "about:blank").await;

    let r = eval(&mut ws, 3, &sid, "({n: 1, s: 'two'})", json!({})).await;
    let obj = &r["result"]["result"];
    assert_eq!(obj["type"], "object");
    assert_eq!(obj["className"], "Object");
    let oid = obj["objectId"].as_str().unwrap().to_owned();

    let (_, r, _) = call(
        &mut ws,
        4,
        "Runtime.getProperties",
        json!({ "objectId": oid }),
        &sid,
    )
    .await;
    let props = r["result"]["result"].as_array().unwrap();
    let n = props.iter().find(|p| p["name"] == "n").unwrap();
    assert_eq!(n["value"]["value"], 1);

    // callFunctionOn with `this`.
    let (_, r, _) = call(
        &mut ws,
        5,
        "Runtime.callFunctionOn",
        json!({
            "functionDeclaration": "function(k) { return this.s + k; }",
            "objectId": oid,
            "arguments": [{ "value": "!" }],
            "returnByValue": true,
        }),
        &sid,
    )
    .await;
    assert_eq!(r["result"]["result"]["value"], "two!");

    // Release makes the id unusable.
    call(
        &mut ws,
        6,
        "Runtime.releaseObject",
        json!({ "objectId": oid }),
        &sid,
    )
    .await;
    let (_, r, _) = call(
        &mut ws,
        7,
        "Runtime.getProperties",
        json!({ "objectId": oid }),
        &sid,
    )
    .await;
    assert!(r["error"].is_object() || r["result"]["exceptionDetails"].is_object());
}

#[tokio::test]
async fn exceptions_and_await_promise() {
    let cdp = start().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let sid = session(&mut ws, "about:blank").await;

    let r = eval(&mut ws, 3, &sid, "throw new Error('boom')", json!({})).await;
    let d = &r["result"]["exceptionDetails"];
    assert!(d.is_object());
    assert!(d["exception"]["description"]
        .as_str()
        .unwrap()
        .contains("boom"));

    let r = eval(&mut ws, 4, &sid, "(", json!({})).await;
    assert!(r["result"]["exceptionDetails"].is_object());

    let r = eval(
        &mut ws,
        5,
        &sid,
        "new Promise(r => setTimeout(() => r(42), 50))",
        json!({ "awaitPromise": true, "returnByValue": true }),
    )
    .await;
    assert_eq!(r["result"]["result"]["value"], 42);

    let r = eval(
        &mut ws,
        6,
        &sid,
        "Promise.reject(new Error('no'))",
        json!({ "awaitPromise": true }),
    )
    .await;
    assert!(r["result"]["exceptionDetails"].is_object());
}

#[tokio::test]
async fn bad_params_are_invalid_params() {
    let cdp = start().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let sid = session(&mut ws, "about:blank").await;
    let (_, r, _) = call(&mut ws, 3, "Runtime.evaluate", json!({}), &sid).await;
    assert_eq!(r["error"]["code"], -32602);
}

#[tokio::test]
async fn enable_announces_context_and_console_and_errors_are_events() {
    let web = Server::start(site).await;
    let cdp = start().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let sid = session(&mut ws, "about:blank").await;

    let (before, _, _) = call(&mut ws, 3, "Runtime.enable", json!({}), &sid).await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0]["method"], "Runtime.executionContextCreated");
    assert_eq!(before[0]["params"]["context"]["auxData"]["isDefault"], true);
    let first_ctx = before[0]["params"]["context"]["id"].as_i64().unwrap();

    let (before, resp, after) = call(
        &mut ws,
        4,
        "Page.navigate",
        json!({ "url": web.url("/") }),
        &sid,
    )
    .await;
    assert!(resp["result"].get("errorText").is_none());
    let methods: Vec<_> = before
        .iter()
        .chain(after.iter())
        .map(|e| e["method"].as_str().unwrap_or("").to_owned())
        .collect();
    assert!(methods.contains(&"Runtime.executionContextsCleared".to_owned()));
    let created = before
        .iter()
        .find(|e| e["method"] == "Runtime.executionContextCreated")
        .unwrap();
    assert!(created["params"]["context"]["id"].as_i64().unwrap() > first_ctx);

    let consoles: Vec<_> = after
        .iter()
        .filter(|e| e["method"] == "Runtime.consoleAPICalled")
        .collect();
    assert!(consoles.iter().any(|e| e["params"]["type"] == "log"));
    assert!(consoles.iter().any(|e| e["params"]["type"] == "warning"));
    assert!(after
        .iter()
        .any(|e| e["method"] == "Runtime.exceptionThrown"));

    // Runtime.disable stops the events.
    call(&mut ws, 5, "Runtime.disable", json!({}), &sid).await;
    let (_, _, after) = call(
        &mut ws,
        6,
        "Runtime.evaluate",
        json!({ "expression": "console.log('quiet')" }),
        &sid,
    )
    .await;
    assert!(after.is_empty());
}

#[tokio::test]
async fn page_state_is_visible_to_evaluate() {
    let web = Server::start(site).await;
    let cdp = start().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let sid = session(&mut ws, &web.url("/")).await;
    let r = eval(
        &mut ws,
        3,
        &sid,
        "document.getElementById('h').textContent",
        json!({ "returnByValue": true }),
    )
    .await;
    assert_eq!(r["result"]["result"]["value"], "hi");
}

#[tokio::test]
async fn console_events_use_the_main_context_even_with_isolated_worlds() {
    let web = Server::start(site).await;
    let cdp = start().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let sid = session(&mut ws, "about:blank").await;
    call(&mut ws, 3, "Runtime.enable", json!({}), &sid).await;
    // Puppeteer's utility world: a second context is created on every load.
    call(
        &mut ws,
        4,
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": "1", "worldName": "util" }),
        &sid,
    )
    .await;
    let (before, response, after) = call(
        &mut ws,
        5,
        "Page.navigate",
        json!({ "url": web.url("/") }),
        &sid,
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    let all: Vec<&Value> = before.iter().chain(after.iter()).collect();
    let created: Vec<&&Value> = all
        .iter()
        .filter(|v| v["method"] == "Runtime.executionContextCreated")
        .collect();
    let default_id = created
        .iter()
        .find(|v| v["params"]["context"]["auxData"]["isDefault"] == true)
        .map(|v| v["params"]["context"]["id"].clone())
        .expect("default context announced");
    let isolated_id = created
        .iter()
        .find(|v| v["params"]["context"]["auxData"]["isDefault"] == false)
        .map(|v| v["params"]["context"]["id"].clone())
        .expect("isolated world announced");
    assert_ne!(default_id, isolated_id);
    let consoles: Vec<&&Value> = all
        .iter()
        .filter(|v| v["method"] == "Runtime.consoleAPICalled")
        .collect();
    assert!(!consoles.is_empty());
    for c in consoles {
        assert_eq!(c["params"]["executionContextId"], default_id, "{c}");
    }
}
