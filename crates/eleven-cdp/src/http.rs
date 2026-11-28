//! Connection handling: HTTP discovery endpoints and the WebSocket upgrade.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

use crate::{rpc, worker, Shared};

const MAX_HEAD_BYTES: usize = 8 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(5);

struct Head {
    len: usize,
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
}

impl Head {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Peek (without consuming) until the request head is complete.
async fn peek_head(stream: &TcpStream) -> Option<Head> {
    let mut buf = vec![0u8; MAX_HEAD_BYTES];
    let deadline = tokio::time::Instant::now() + HEAD_TIMEOUT;
    let mut last = 0;
    loop {
        let n = tokio::time::timeout_at(deadline, stream.peek(&mut buf))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            return None;
        }
        if let Some(pos) = find_end(&buf[..n]) {
            return parse_head(&buf[..pos], pos + 4);
        }
        if n == MAX_HEAD_BYTES {
            return None;
        }
        if n == last {
            // Nothing new yet; peek returns immediately with the same bytes.
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        last = n;
    }
}

fn find_end(b: &[u8]) -> Option<usize> {
    b.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_head(raw: &[u8], len: usize) -> Option<Head> {
    let text = String::from_utf8_lossy(raw);
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    Some(Head {
        len,
        method,
        path: path.to_owned(),
        query: query.to_owned(),
        headers,
    })
}

/// Host must be `localhost` or an IP literal: a DNS name pointing at the
/// server (DNS rebinding) is refused.
fn host_ok(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    name.eq_ignore_ascii_case("localhost") || name.parse::<std::net::IpAddr>().is_ok()
}

fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

fn token_ok(head: &Head, expected: &str) -> bool {
    let from_header = head
        .header("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| ct_eq(t.trim(), expected));
    let from_query = head
        .query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .any(|(k, v)| k == "token" && ct_eq(v, expected));
    from_header || from_query
}

fn origin_ok(head: &Head, allowed: &[String]) -> bool {
    match head.header("origin") {
        None => true,
        Some(o) => allowed.iter().any(|a| a == "*" || a == o),
    }
}

async fn respond(stream: &mut TcpStream, status: &str, ctype: &str, body: &str) {
    let msg = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(msg.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn consume(stream: &mut TcpStream, len: usize) {
    use tokio::io::AsyncReadExt;
    let mut sink = vec![0u8; len];
    let _ = stream.read_exact(&mut sink).await;
}

pub(crate) async fn handle_connection(
    mut stream: TcpStream,
    shared: Arc<Shared>,
) -> std::io::Result<()> {
    let Some(head) = peek_head(&stream).await else {
        respond(&mut stream, "400 Bad Request", "text/plain", "bad request").await;
        return Ok(());
    };
    let is_ws = head
        .header("upgrade")
        .is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    if !is_ws {
        consume(&mut stream, head.len).await;
    }

    let host_valid = head.header("host").is_some_and(host_ok);
    if !host_valid {
        consume(&mut stream, if is_ws { head.len } else { 0 }).await;
        respond(
            &mut stream,
            "403 Forbidden",
            "text/plain",
            "host not allowed",
        )
        .await;
        return Ok(());
    }
    if let Some(expected) = &shared.config.token {
        if !token_ok(&head, expected) {
            consume(&mut stream, if is_ws { head.len } else { 0 }).await;
            respond(
                &mut stream,
                "401 Unauthorized",
                "text/plain",
                "unauthorized",
            )
            .await;
            return Ok(());
        }
    }

    if is_ws {
        return websocket(stream, &head, shared).await;
    }
    if head.method != "GET" {
        respond(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain",
            "GET only",
        )
        .await;
        return Ok(());
    }
    let host = head
        .header("host")
        .map_or_else(|| shared.local_addr.to_string(), str::to_owned);
    match head.path.trim_end_matches('/') {
        "/json/version" => {
            let body = json!({
                "Browser": crate::PRODUCT,
                "Protocol-Version": crate::PROTOCOL_VERSION,
                "User-Agent": format!("Mozilla/5.0 (compatible; {})", crate::PRODUCT),
                "V8-Version": "",
                "WebKit-Version": "",
                "webSocketDebuggerUrl": format!("ws://{host}/devtools/browser/{}", shared.browser_id),
            });
            respond(&mut stream, "200 OK", "application/json", &body.to_string()).await;
        }
        "/json" | "/json/list" => {
            // Page targets arrive in slice 2.
            respond(&mut stream, "200 OK", "application/json", "[]").await;
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", "not found").await,
    }
    Ok(())
}

async fn websocket(mut stream: TcpStream, head: &Head, shared: Arc<Shared>) -> std::io::Result<()> {
    let expected = format!("/devtools/browser/{}", shared.browser_id);
    if head.path != expected {
        consume(&mut stream, head.len).await;
        respond(
            &mut stream,
            "404 Not Found",
            "text/plain",
            "no such endpoint",
        )
        .await;
        return Ok(());
    }
    if !origin_ok(head, &shared.config.allowed_origins) {
        consume(&mut stream, head.len).await;
        respond(
            &mut stream,
            "403 Forbidden",
            "text/plain",
            "origin not allowed",
        )
        .await;
        return Ok(());
    }
    let Ok(_permit) = shared.slots.try_acquire() else {
        consume(&mut stream, head.len).await;
        respond(
            &mut stream,
            "503 Service Unavailable",
            "text/plain",
            "too many connections",
        )
        .await;
        return Ok(());
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(crate::max_message_bytes()))
        .max_frame_size(Some(crate::max_message_bytes()));
    let Ok(mut ws) = tokio_tungstenite::accept_async_with_config(stream, Some(config)).await else {
        return Ok(());
    };
    let (hub, mut paused) = crate::fetch::FetchHub::new();
    let mut conn = rpc::Connection::with_settings(worker::Settings {
        allow_private_network: shared.config.allow_private_network,
        navigation_timeout: shared.config.navigation_timeout,
        // A fresh jar per connection: cookies never leak between clients.
        jar: std::sync::Arc::default(),
        hub: hub.clone(),
    });
    // Commands run one at a time, in order. While one runs (a navigation can
    // take seconds) the loop keeps reading: `Fetch.*` commands are answered
    // at once, since a paused request is exactly what a running command is
    // waiting for; everything else waits in `queue`.
    let mut queue: VecDeque<String> = VecDeque::new();
    loop {
        let text = match queue.pop_front() {
            Some(t) => t,
            None => tokio::select! {
                msg = ws.next() => match msg {
                    Some(Ok(Message::Text(t))) => match fast_path(&hub, t.as_str()) {
                        Some(reply) => {
                            if !send_text(&mut ws, reply).await { break; }
                            continue;
                        }
                        None => t.as_str().to_owned(),
                    },
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => continue,
                },
                p = paused.recv() => {
                    if let Some(p) = p {
                        let mut ok = true;
                        for ev in p.to_events() {
                            ok = ok && send_text(&mut ws, ev).await;
                        }
                        if !ok { break; }
                    }
                    continue;
                }
            },
        };
        let fut = conn.handle(&text);
        tokio::pin!(fut);
        let replies = loop {
            tokio::select! {
                r = &mut fut => break r,
                msg = ws.next() => match msg {
                    Some(Ok(Message::Text(t))) => match fast_path(&hub, t.as_str()) {
                        Some(reply) => {
                            if !send_text(&mut ws, reply).await { return Ok(()); }
                        }
                        None => {
                            if queue.len() >= MAX_QUEUED { return Ok(()); }
                            queue.push_back(t.as_str().to_owned());
                        }
                    },
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return Ok(()),
                    Some(Ok(_)) => {}
                },
                p = paused.recv() => {
                    if let Some(p) = p {
                        for ev in p.to_events() {
                            if !send_text(&mut ws, ev).await { return Ok(()); }
                        }
                    }
                }
            }
        };
        for reply in replies {
            if !send_text(&mut ws, reply).await {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Most commands that may wait behind a running one.
const MAX_QUEUED: usize = 1024;

/// Answer `Fetch.*` commands without waiting for the running command.
fn fast_path(hub: &crate::fetch::FetchHub, text: &str) -> Option<String> {
    if !text.contains("\"Fetch.") {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    hub.handle(&v)
}

async fn send_text<S>(ws: &mut S, text: String) -> bool
where
    S: futures_util::Sink<Message> + Unpin,
{
    ws.send(Message::text(text)).await.is_ok()
}
