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
            "<title>T</title><div id='a' class='x'><p>one</p><p>two</p></div>\
             <input id='i'><input id='c' type='checkbox'><button id='b'>go</button>\
             <script>window.log=[];\
             document.getElementById('b').addEventListener('click',()=>log.push('click'));\
             document.getElementById('i').addEventListener('input',()=>log.push('input'));\
             </script>",
        ),
        "/geo" => Resp::html(
            "<style>body{margin:0}#a{margin:10px 0 0 20px;width:120px;height:40px;background:#ccc}\n             #b{margin-left:20px;width:50px;height:30px;overflow:hidden}\n             #h{display:none;width:10px;height:10px}</style>\n             <div id=a><span id=s>x</span></div><div id=b></div><div id=h></div>"
        ),
        "/inline" => Resp::html(
            "<input id='i'>\
             <button id='b' onclick=\"window.n=(window.n||0)+1; return false\">go</button>\
             <a id='l' href='#x' onclick='return false'>l</a><svg id='s'></svg>",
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

async fn open(url: &str) -> (RunningServer, Ws, String) {
    let cdp = start().await;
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
    (cdp, ws, sid)
}

async fn js(ws: &mut Ws, sid: &str, id: i64, expr: &str) -> Value {
    let r = send(
        ws,
        id,
        "Runtime.evaluate",
        json!({ "expression": expr, "returnByValue": true }),
        Some(sid),
    )
    .await;
    r["result"]["result"]["value"].clone()
}

#[tokio::test]
async fn document_query_and_html() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open(&web.url("/")).await;
    let r = send(
        &mut ws,
        3,
        "DOM.getDocument",
        json!({ "depth": 1 }),
        Some(&sid),
    )
    .await;
    let root = &r["result"]["root"];
    assert_eq!(root["nodeName"], "#document");
    let root_id = root["nodeId"].as_i64().unwrap();

    let r = send(
        &mut ws,
        4,
        "DOM.querySelector",
        json!({ "nodeId": root_id, "selector": "#a" }),
        Some(&sid),
    )
    .await;
    let a = r["result"]["nodeId"].as_i64().unwrap();
    assert!(a > 0);

    let r = send(
        &mut ws,
        5,
        "DOM.querySelectorAll",
        json!({ "nodeId": a, "selector": "p" }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["result"]["nodeIds"].as_array().unwrap().len(), 2);

    let r = send(
        &mut ws,
        6,
        "DOM.querySelector",
        json!({ "nodeId": root_id, "selector": "#nope" }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["result"]["nodeId"], 0);

    let r = send(
        &mut ws,
        7,
        "DOM.getOuterHTML",
        json!({ "nodeId": a }),
        Some(&sid),
    )
    .await;
    assert!(r["result"]["outerHTML"]
        .as_str()
        .unwrap()
        .starts_with("<div id=\"a\""));

    let r = send(
        &mut ws,
        8,
        "DOM.describeNode",
        json!({ "nodeId": a, "depth": 1 }),
        Some(&sid),
    )
    .await;
    let n = &r["result"]["node"];
    assert_eq!(n["localName"], "div");
    assert_eq!(n["attributes"], json!(["id", "a", "class", "x"]));
    assert_eq!(n["children"].as_array().unwrap().len(), 2);

    // Invalid selector and unknown node are errors, not crashes.
    let r = send(
        &mut ws,
        9,
        "DOM.querySelector",
        json!({ "nodeId": root_id, "selector": "!!" }),
        Some(&sid),
    )
    .await;
    assert!(r["error"].is_object());
    let r = send(
        &mut ws,
        10,
        "DOM.getOuterHTML",
        json!({ "nodeId": 99999 }),
        Some(&sid),
    )
    .await;
    assert!(r["error"].is_object());
    let r = send(&mut ws, 11, "DOM.querySelector", json!({}), Some(&sid)).await;
    assert_eq!(r["error"]["code"], -32602);
}

#[tokio::test]
async fn resolve_node_round_trips_through_runtime() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open(&web.url("/")).await;
    let r = send(&mut ws, 3, "DOM.getDocument", json!({}), Some(&sid)).await;
    let root = r["result"]["root"]["nodeId"].as_i64().unwrap();
    let r = send(
        &mut ws,
        4,
        "DOM.querySelector",
        json!({ "nodeId": root, "selector": "#a" }),
        Some(&sid),
    )
    .await;
    let a = r["result"]["nodeId"].as_i64().unwrap();
    let r = send(
        &mut ws,
        5,
        "DOM.resolveNode",
        json!({ "nodeId": a }),
        Some(&sid),
    )
    .await;
    let obj = &r["result"]["object"];
    assert_eq!(obj["subtype"], "node");
    let oid = obj["objectId"].as_str().unwrap().to_owned();
    let r = send(
        &mut ws,
        6,
        "Runtime.callFunctionOn",
        json!({ "functionDeclaration": "function(){return this.id}", "objectId": oid,
                "returnByValue": true }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["result"]["result"]["value"], "a");
    let r = send(
        &mut ws,
        7,
        "DOM.requestNode",
        json!({ "objectId": oid }),
        Some(&sid),
    )
    .await;
    assert_eq!(r["result"]["nodeId"], a);
}

#[tokio::test]
async fn click_and_typing_reach_page_listeners() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open(&web.url("/")).await;
    let r = send(&mut ws, 3, "DOM.getDocument", json!({}), Some(&sid)).await;
    let root = r["result"]["root"]["nodeId"].as_i64().unwrap();
    let q = |sel: &'static str| json!({ "nodeId": root, "selector": sel });
    let b = send(&mut ws, 4, "DOM.querySelector", q("#b"), Some(&sid)).await["result"]["nodeId"]
        .as_i64()
        .unwrap();
    let i = send(&mut ws, 5, "DOM.querySelector", q("#i"), Some(&sid)).await["result"]["nodeId"]
        .as_i64()
        .unwrap();
    let c = send(&mut ws, 6, "DOM.querySelector", q("#c"), Some(&sid)).await["result"]["nodeId"]
        .as_i64()
        .unwrap();

    // Coordinates over empty space hit nothing and are a no-op; neither
    // coordinates nor a node id is an error.
    let r = send(
        &mut ws,
        7,
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed", "x": 1, "y": 1 }),
        Some(&sid),
    )
    .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = send(
        &mut ws,
        70,
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed" }),
        Some(&sid),
    )
    .await;
    assert!(r["error"].is_object());

    for (n, t) in [(8, "mousePressed"), (9, "mouseReleased")] {
        let r = send(
            &mut ws,
            n,
            "Input.dispatchMouseEvent",
            json!({ "type": t, "x": 1, "y": 1, "nodeId": b }),
            Some(&sid),
        )
        .await;
        assert!(r.get("error").is_none(), "{r}");
    }
    assert_eq!(js(&mut ws, &sid, 10, "log.join()").await, "click");

    send(&mut ws, 11, "DOM.focus", json!({ "nodeId": i }), Some(&sid)).await;
    send(
        &mut ws,
        12,
        "Input.insertText",
        json!({ "text": "ab" }),
        Some(&sid),
    )
    .await;
    send(
        &mut ws,
        13,
        "Input.dispatchKeyEvent",
        json!({ "type": "keyDown", "key": "c", "text": "c" }),
        Some(&sid),
    )
    .await;
    send(
        &mut ws,
        14,
        "Input.dispatchKeyEvent",
        json!({ "type": "keyDown", "key": "Backspace" }),
        Some(&sid),
    )
    .await;
    assert_eq!(
        js(&mut ws, &sid, 15, "document.getElementById('i').value").await,
        "ab"
    );
    assert_eq!(
        js(&mut ws, &sid, 16, "log.join()").await,
        "click,input,input,input"
    );

    for (n, t) in [(17, "mousePressed"), (18, "mouseReleased")] {
        send(
            &mut ws,
            n,
            "Input.dispatchMouseEvent",
            json!({ "type": t, "nodeId": c }),
            Some(&sid),
        )
        .await;
    }
    assert_eq!(
        js(&mut ws, &sid, 19, "document.getElementById('c').checked").await,
        true
    );
}

#[tokio::test]
async fn inline_handlers_constants_and_focus() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open(&web.url("/inline")).await;
    let r = send(&mut ws, 3, "DOM.getDocument", json!({}), Some(&sid)).await;
    let root = r["result"]["root"]["nodeId"].as_i64().unwrap();
    let b = send(
        &mut ws,
        4,
        "DOM.querySelector",
        json!({ "nodeId": root, "selector": "#b" }),
        Some(&sid),
    )
    .await["result"]["nodeId"]
        .as_i64()
        .unwrap();
    for (n, t) in [(5, "mousePressed"), (6, "mouseReleased")] {
        send(
            &mut ws,
            n,
            "Input.dispatchMouseEvent",
            json!({ "type": t, "nodeId": b }),
            Some(&sid),
        )
        .await;
    }
    // The inline onclick ran once.
    assert_eq!(js(&mut ws, &sid, 7, "window.n").await, 1);

    // Constants and checks that client libraries rely on.
    let probe = "[Node.ELEMENT_NODE, document.body.isConnected, \
                 document.getElementById('s') instanceof SVGElement, \
                 document.getElementById('b') instanceof SVGElement, \
                 document.getElementById('b') instanceof HTMLElement, \
                 document.createElement('i').isConnected].join()";
    assert_eq!(
        js(&mut ws, &sid, 8, probe).await,
        "1,true,true,false,true,false"
    );

    // focus() moves activeElement and fires events.
    let focus = "(() => { const i = document.getElementById('i'); const seen = []; \
                 i.addEventListener('focus', () => seen.push('focus')); \
                 i.focus(); return seen.join() + ':' + (document.activeElement === i); })()";
    assert_eq!(js(&mut ws, &sid, 9, focus).await, "focus:true");
}

#[tokio::test]
async fn playwright_style_page_apis_exist_and_agree() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open(&web.url("/inline")).await;
    let probe = "(() => { const b = document.getElementById('b'); \
        const r = b.getBoundingClientRect(); \
        const hit = document.elementFromPoint(r.x + 1, r.y + 1); \
        const hits = document.elementsFromPoint(r.x + 1, r.y + 1)[0] === b; \
        b.setAttribute('style', 'display: none'); \
        return [b.attributes.length >= 2, document.getElementById('i').type, \
          getComputedStyle(b).display, b.checkVisibility(), \
          hit === b, typeof MutationObserver, innerWidth, \
          hits, document.elementsFromPoint(r.x + 1, r.y + 1)[0] === b].join(); })()";
    assert_eq!(
        js(&mut ws, &sid, 3, probe).await,
        // Real layout stops hit-testing an element once it is hidden; the
        // synthetic layout (no `render`) keeps its slot.
        if cfg!(feature = "render") {
            "true,text,none,false,true,function,800,true,false"
        } else {
            "true,text,none,false,true,function,800,true,true"
        }
    );
}

#[tokio::test]
async fn layout_quads_hit_test_and_client_rects_agree() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open(&web.url("/inline")).await;
    let r = send(&mut ws, 3, "DOM.getDocument", json!({}), Some(&sid)).await;
    let root = r["result"]["root"]["nodeId"].as_i64().unwrap();
    let b = send(
        &mut ws,
        4,
        "DOM.querySelector",
        json!({ "nodeId": root, "selector": "#b" }),
        Some(&sid),
    )
    .await["result"]["nodeId"]
        .as_i64()
        .unwrap();

    // The element's rects match the quad the protocol reports.
    let r = send(
        &mut ws,
        5,
        "DOM.getContentQuads",
        json!({ "nodeId": b }),
        Some(&sid),
    )
    .await;
    let q: Vec<f64> = r["result"]["quads"][0]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert_eq!(q.len(), 8);
    let (cx, cy) = (
        (q[0] + q[2] + q[4] + q[6]) / 4.0,
        (q[1] + q[3] + q[5] + q[7]) / 4.0,
    );
    let rect = js(
        &mut ws,
        &sid,
        6,
        "(() => { const r = document.getElementById('b').getClientRects(); \
         const b = r[0]; return [r.length, b.x + b.width / 2, b.y + b.height / 2].join(); })()",
    )
    .await;
    assert_eq!(rect, format!("1,{cx},{cy}"));

    // The viewport is large enough to contain every element.
    let vp = js(
        &mut ws,
        &sid,
        7,
        "document.documentElement.clientWidth + ',' + (document.documentElement.clientHeight >= 600)",
    )
    .await;
    assert_eq!(vp, "800,true");

    // Clicking that point by coordinates reaches the element under it.
    for (n, t) in [(8, "mousePressed"), (9, "mouseReleased")] {
        let r = send(
            &mut ws,
            n,
            "Input.dispatchMouseEvent",
            json!({ "type": t, "x": cx, "y": cy, "button": "left", "clickCount": 1 }),
            Some(&sid),
        )
        .await;
        assert!(r.get("error").is_none(), "{r}");
    }
    assert_eq!(js(&mut ws, &sid, 10, "window.n").await, 1);
}

#[cfg(feature = "render")]
#[tokio::test]
async fn geometry_comes_from_real_layout_and_follows_mutations() {
    let web = Server::start(site).await;
    let (_cdp, mut ws, sid) = open(&web.url("/geo")).await;
    let probe = "(() => { const q = (id) => document.getElementById(id); \
        const a = q('a').getBoundingClientRect(); const b = q('b').getBoundingClientRect(); \
        const first = [a.x, a.y, a.width, a.height, b.x, b.y, b.width, b.height, \
          q('a').offsetWidth, q('a').offsetHeight, q('a').offsetLeft, q('a').offsetTop, \
          q('h').getBoundingClientRect().width, q('h').offsetHeight, innerHeight].join(); \
        const hit = document.elementFromPoint(30, 20); \
        const miss = document.elementFromPoint(5, 20); \
        q('a').style.height = '100px'; \
        const moved = q('b').getBoundingClientRect().y; \
        return [first, hit && hit.id, miss && miss.tagName, moved].join('|'); })()";
    assert_eq!(
        js(&mut ws, &sid, 3, probe).await,
        "20,10,120,40,20,50,50,30,120,40,20,10,0,0,600|a|BODY|110"
    );
}
