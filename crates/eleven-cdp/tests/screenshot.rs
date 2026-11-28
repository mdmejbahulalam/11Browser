#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(feature = "render")]

use std::net::SocketAddr;
use std::time::Duration;

use eleven_cdp::{serve, ServerConfig};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use test_support::{Req, Resp, Server};
use tokio_tungstenite::tungstenite::Message;

fn site(r: &Req) -> Resp {
    match r.path.as_str() {
        "/plain" => Resp::html("<body style='margin:0'><p>hello</p>"),
        "/scripted" => Resp::html(
            "<body style='margin:0'><p>hello</p>\
             <script>document.body.style.background = '#ff0000'</script>",
        ),
        "/tall" => {
            Resp::html("<body style='margin:0'><div style='height:2000px;background:#00f'></div>")
        }
        _ => Resp::new(404, "nope"),
    }
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn send(ws: &mut Ws, id: i64, method: &str, params: Value, sid: Option<&str>) -> Value {
    let mut m = json!({ "id": id, "method": method, "params": params });
    if let Some(s) = sid {
        m["sessionId"] = json!(s);
    }
    ws.send(Message::text(m.to_string())).await.unwrap();
    loop {
        let t = tokio::time::timeout(Duration::from_secs(60), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(t) = t {
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v.get("id") == Some(&json!(id)) {
                return v;
            }
        }
    }
}

async fn shot(url: &str, params: Value) -> Value {
    let cdp = serve(ServerConfig {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        allow_private_network: true,
        ..ServerConfig::default()
    })
    .await
    .unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let r = send(
        &mut ws,
        1,
        "Target.createTarget",
        json!({ "url": url }),
        None,
    )
    .await;
    let tid = r["result"]["targetId"].as_str().unwrap().to_owned();
    let r = send(
        &mut ws,
        2,
        "Target.attachToTarget",
        json!({ "targetId": tid, "flatten": true }),
        None,
    )
    .await;
    let sid = r["result"]["sessionId"].as_str().unwrap().to_owned();
    send(&mut ws, 3, "Page.captureScreenshot", params, Some(&sid)).await
}

#[tokio::test]
async fn capture_screenshot_renders_the_page_after_scripts_ran() {
    let web = Server::start(site).await;
    let plain = shot(&web.url("/plain"), json!({})).await;
    let scripted = shot(&web.url("/scripted"), json!({ "format": "png" })).await;
    let a = plain["result"]["data"].as_str().unwrap();
    let b = scripted["result"]["data"].as_str().unwrap();
    assert!(a.starts_with("iVBORw0KGgo"), "{plain}");
    assert!(b.starts_with("iVBORw0KGgo"), "{scripted}");
    assert_ne!(a, b, "the script's background must show in the screenshot");
}

#[tokio::test]
async fn full_page_is_taller_and_other_formats_are_refused() {
    let web = Server::start(site).await;
    let view = shot(&web.url("/tall"), json!({})).await;
    let full = shot(&web.url("/tall"), json!({ "captureBeyondViewport": true })).await;
    assert!(
        full["result"]["data"].as_str().unwrap().len()
            != view["result"]["data"].as_str().unwrap().len()
    );
    let jpeg = shot(&web.url("/plain"), json!({ "format": "jpeg" })).await;
    assert_eq!(jpeg["error"]["code"], -32602, "{jpeg}");
}

async fn frame_within(ws: &mut Ws, ms: u64) -> Option<Value> {
    let end = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        let left = end.checked_duration_since(tokio::time::Instant::now())?;
        let Ok(Some(Ok(Message::Text(t)))) = tokio::time::timeout(left, ws.next()).await else {
            return None;
        };
        let v: Value = serde_json::from_str(t.as_str()).unwrap();
        if v["method"] == "Page.screencastFrame" {
            return Some(v);
        }
    }
}

#[tokio::test]
async fn screencast_sends_a_frame_on_start_and_after_changes_only() {
    let web = Server::start(site).await;
    let cdp = serve(ServerConfig {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        allow_private_network: true,
        ..ServerConfig::default()
    })
    .await
    .unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(cdp.ws_url())
        .await
        .unwrap();
    let r = send(
        &mut ws,
        1,
        "Target.createTarget",
        json!({ "url": web.url("/plain") }),
        None,
    )
    .await;
    let tid = r["result"]["targetId"].as_str().unwrap().to_owned();
    let r = send(
        &mut ws,
        2,
        "Target.attachToTarget",
        json!({ "targetId": tid, "flatten": true }),
        None,
    )
    .await;
    let sid = r["result"]["sessionId"].as_str().unwrap().to_owned();
    send(
        &mut ws,
        3,
        "Page.startScreencast",
        json!({ "format": "png" }),
        Some(&sid),
    )
    .await;
    let f = frame_within(&mut ws, 20_000).await.expect("first frame");
    assert!(f["params"]["data"]
        .as_str()
        .unwrap()
        .starts_with("iVBORw0KGgo"));
    assert_eq!(f["params"]["sessionId"], 1);
    send(
        &mut ws,
        4,
        "Page.screencastFrameAck",
        json!({ "sessionId": 1 }),
        Some(&sid),
    )
    .await;
    assert!(
        frame_within(&mut ws, 500).await.is_none(),
        "unchanged page sends no frame"
    );
    send(
        &mut ws,
        5,
        "Runtime.evaluate",
        json!({ "expression": "document.body.style.background='#f00'" }),
        Some(&sid),
    )
    .await;
    send(
        &mut ws,
        6,
        "Page.screencastFrameAck",
        json!({ "sessionId": 1 }),
        Some(&sid),
    )
    .await;
    let f2 = frame_within(&mut ws, 20_000).await.expect("changed frame");
    assert_eq!(f2["params"]["sessionId"], 2);
    send(&mut ws, 7, "Page.stopScreencast", json!({}), Some(&sid)).await;
    send(
        &mut ws,
        8,
        "Page.screencastFrameAck",
        json!({ "sessionId": 2 }),
        Some(&sid),
    )
    .await;
    assert!(frame_within(&mut ws, 300).await.is_none());
}
