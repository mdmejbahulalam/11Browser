#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;

use eleven_cdp::{serve, RunningServer, ServerConfig};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

fn config() -> ServerConfig {
    ServerConfig {
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    }
}

async fn http(addr: SocketAddr, request: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    let text = String::from_utf8_lossy(&out).into_owned();
    let status = text.split(' ').nth(1).unwrap().parse().unwrap();
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    (status, body)
}

fn get(path: &str, extra: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra}\r\n")
}

async fn ws_connect(
    server: &RunningServer,
    headers: &[(&str, &str)],
    query: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    tokio_tungstenite::tungstenite::Error,
> {
    let mut req = format!("{}{query}", server.ws_url())
        .into_client_request()
        .unwrap();
    for (k, v) in headers {
        req.headers_mut().insert(
            tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
            v.parse().unwrap(),
        );
    }
    tokio_tungstenite::connect_async(req)
        .await
        .map(|(ws, _)| ws)
}

async fn call(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    msg: &str,
) -> serde_json::Value {
    ws.send(Message::text(msg)).await.unwrap();
    match ws.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str(t.as_str()).unwrap(),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn default_config_binds_loopback() {
    assert!(ServerConfig::default().addr.ip().is_loopback());
}

#[tokio::test]
async fn json_version_and_list() {
    let server = serve(config()).await.unwrap();
    let (status, body) = http(server.local_addr(), &get("/json/version", "")).await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["Protocol-Version"], "1.3");
    assert!(v["Browser"].as_str().unwrap().starts_with("11Browser/"));
    let expected = server
        .ws_url()
        .replace(&server.local_addr().to_string(), "127.0.0.1");
    assert_eq!(v["webSocketDebuggerUrl"], expected);

    let (status, body) = http(server.local_addr(), &get("/json/list", "")).await;
    assert_eq!((status, body.as_str()), (200, "[]"));
    let (status, _) = http(server.local_addr(), &get("/nope", "")).await;
    assert_eq!(status, 404);
    let (status, _) = http(
        server.local_addr(),
        "POST /json/version HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    )
    .await;
    assert_eq!(status, 405);
}

#[tokio::test]
async fn websocket_roundtrip_and_malformed_messages() {
    let server = serve(config()).await.unwrap();
    let mut ws = ws_connect(&server, &[], "").await.unwrap();
    let v = call(&mut ws, r#"{"id":1,"method":"Browser.getVersion"}"#).await;
    assert_eq!(v["id"], 1);
    assert_eq!(v["result"]["protocolVersion"], "1.3");
    let v = call(&mut ws, "garbage").await;
    assert_eq!(v["error"]["code"], -32700);
    let v = call(&mut ws, r#"{"id":2,"method":"Nope.x"}"#).await;
    assert_eq!(v["error"]["code"], -32601);
    // The connection is still usable after errors.
    let v = call(&mut ws, r#"{"id":3,"method":"Browser.getVersion"}"#).await;
    assert_eq!(v["id"], 3);
}

#[tokio::test]
async fn wrong_websocket_path_is_rejected() {
    let server = serve(config()).await.unwrap();
    let (status, _) = http(
        server.local_addr(),
        &get(
            "/devtools/browser/not-the-id",
            "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n",
        ),
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn token_is_required_when_configured() {
    let server = serve(ServerConfig {
        token: Some("s3cret".into()),
        ..config()
    })
    .await
    .unwrap();
    let addr = server.local_addr();
    assert_eq!(http(addr, &get("/json/version", "")).await.0, 401);
    assert_eq!(
        http(
            addr,
            &get("/json/version", "Authorization: Bearer wrong\r\n")
        )
        .await
        .0,
        401
    );
    assert_eq!(
        http(
            addr,
            &get("/json/version", "Authorization: Bearer s3cret\r\n")
        )
        .await
        .0,
        200
    );
    assert_eq!(
        http(addr, &get("/json/version?token=s3cret", "")).await.0,
        200
    );

    assert!(ws_connect(&server, &[], "").await.is_err());
    let mut ws = ws_connect(&server, &[], "?token=s3cret").await.unwrap();
    let v = call(&mut ws, r#"{"id":1,"method":"Browser.getVersion"}"#).await;
    assert_eq!(v["id"], 1);
    assert!(
        ws_connect(&server, &[("authorization", "Bearer s3cret")], "")
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn browser_origins_are_refused_unless_allowed() {
    let server = serve(config()).await.unwrap();
    // No Origin header (Node clients): allowed.
    assert!(ws_connect(&server, &[], "").await.is_ok());
    // A web page on another site: refused.
    assert!(ws_connect(&server, &[("origin", "https://evil.test")], "")
        .await
        .is_err());

    let server = serve(ServerConfig {
        allowed_origins: vec!["https://ok.test".into()],
        ..config()
    })
    .await
    .unwrap();
    assert!(ws_connect(&server, &[("origin", "https://ok.test")], "")
        .await
        .is_ok());
    assert!(ws_connect(&server, &[("origin", "https://evil.test")], "")
        .await
        .is_err());
}

#[tokio::test]
async fn dns_rebinding_host_is_refused() {
    let server = serve(config()).await.unwrap();
    let addr = server.local_addr();
    let rebinding = "GET /json/version HTTP/1.1\r\nHost: evil.test\r\n\r\n";
    assert_eq!(http(addr, rebinding).await.0, 403);
    let localhost = format!(
        "GET /json/version HTTP/1.1\r\nHost: localhost:{}\r\n\r\n",
        addr.port()
    );
    assert_eq!(http(addr, &localhost).await.0, 200);
    let v6 = "GET /json/version HTTP/1.1\r\nHost: [::1]:9222\r\n\r\n";
    assert_eq!(http(addr, v6).await.0, 200);
    let none = "GET /json/version HTTP/1.1\r\n\r\n";
    assert_eq!(http(addr, none).await.0, 403);
}

#[tokio::test]
async fn hostile_input_does_not_hurt_the_server() {
    let server = serve(config()).await.unwrap();
    let addr = server.local_addr();

    // Garbage, then an oversized head, then a connection that closes at once.
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(&[0xff, 0xfe, 0x00, 0x01, b'\r', b'\n', b'\r', b'\n'])
        .await
        .unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    let _ = s.write_all(&vec![b'a'; 20_000]).await;
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    drop(TcpStream::connect(addr).await.unwrap());

    // A message over the size limit closes that connection only.
    let mut ws = ws_connect(&server, &[], "").await.unwrap();
    let big = "x".repeat(17 * 1024 * 1024);
    let _ = ws.send(Message::text(big)).await;
    while let Some(m) = ws.next().await {
        if m.is_err() || matches!(m, Ok(Message::Close(_))) {
            break;
        }
    }

    let mut ws = ws_connect(&server, &[], "").await.unwrap();
    let v = call(&mut ws, r#"{"id":9,"method":"Browser.getVersion"}"#).await;
    assert_eq!(v["id"], 9);
}

#[tokio::test]
async fn shutdown_stops_accepting() {
    let server = serve(config()).await.unwrap();
    let addr = server.local_addr();
    assert_eq!(http(addr, &get("/json/version", "")).await.0, 200);
    server.shutdown();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(TcpStream::connect(addr).await.is_err());
}
