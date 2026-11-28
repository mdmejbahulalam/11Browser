//! MCP over HTTP (the "streamable HTTP" transport, POST only): each request
//! body is one JSON-RPC message, answered with `application/json`, or `202`
//! for notifications. There is no server-to-client stream, so GET is refused.
//!
//! One server means one browser and one MCP session: requests are handled
//! one at a time. Guards mirror the CDP server: the Host header must be
//! `localhost` or an IP literal (DNS rebinding), a browser Origin must be
//! allow-listed, and an optional bearer token is compared in constant time.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::{Server, Tools, MAX_MESSAGE_BYTES};

const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// The one endpoint.
pub const PATH: &str = "/mcp";

#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub addr: SocketAddr,
    /// Required as `Authorization: Bearer <token>` when set.
    pub token: Option<String>,
    /// Origins allowed to call from a browser (`*` for any). Requests with no
    /// Origin header (MCP clients, curl) are always allowed.
    pub allowed_origins: Vec<String>,
}

struct Head {
    method: String,
    path: String,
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

fn respond(s: &mut TcpStream, status: &str, extra: &str, body: &str) {
    let ctype = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    let msg = format!(
        "HTTP/1.1 {status}\r\n{ctype}{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.write_all(msg.as_bytes());
}

fn problem(s: &mut TcpStream, status: &str, extra: &str, message: &str) {
    let body = serde_json::json!({ "error": message }).to_string();
    respond(s, status, extra, &body);
}

/// Read the request head; returns it with any body bytes already read.
fn read_head(s: &mut TcpStream) -> Option<(Head, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    let end = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
        if buf.len() > MAX_HEAD_BYTES {
            return None;
        }
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let text = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?;
    let path = target.split('?').next().unwrap_or("").to_owned();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    Some((
        Head {
            method,
            path,
            headers,
        },
        buf[end + 4..].to_vec(),
    ))
}

fn handle<T: Tools>(mut s: TcpStream, server: &Mutex<Server<T>>, cfg: &HttpConfig) {
    let _ = s.set_read_timeout(Some(IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(IO_TIMEOUT));
    let Some((head, mut body)) = read_head(&mut s) else {
        return problem(&mut s, "400 Bad Request", "", "malformed request");
    };
    // Host and Origin first: a rebinding page never gets as far as the token.
    if !head.header("host").is_some_and(host_ok) {
        return problem(&mut s, "403 Forbidden", "", "host not allowed");
    }
    if let Some(o) = head.header("origin") {
        if !cfg.allowed_origins.iter().any(|a| a == "*" || a == o) {
            return problem(&mut s, "403 Forbidden", "", "origin not allowed");
        }
    }
    if let Some(expected) = &cfg.token {
        let ok = head
            .header("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|t| ct_eq(t.trim(), expected));
        if !ok {
            return problem(
                &mut s,
                "401 Unauthorized",
                "WWW-Authenticate: Bearer\r\n",
                "a bearer token is required",
            );
        }
    }
    if head.path != PATH {
        return problem(&mut s, "404 Not Found", "", "the endpoint is /mcp");
    }
    if head.method != "POST" {
        return problem(
            &mut s,
            "405 Method Not Allowed",
            "Allow: POST\r\n",
            "use POST",
        );
    }
    if head.header("transfer-encoding").is_some() {
        return problem(&mut s, "411 Length Required", "", "send a Content-Length");
    }
    let Some(len) = head
        .header("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    else {
        return problem(&mut s, "411 Length Required", "", "send a Content-Length");
    };
    if len > MAX_MESSAGE_BYTES {
        return problem(&mut s, "413 Payload Too Large", "", "message too large");
    }
    while body.len() < len {
        let mut chunk = vec![0u8; (len - body.len()).min(8192)];
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return problem(&mut s, "400 Bad Request", "", "truncated body"),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(len);
    let Ok(text) = String::from_utf8(body) else {
        return problem(&mut s, "400 Bad Request", "", "body is not UTF-8");
    };
    let reply = server
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .handle_line(&text);
    match reply {
        Some(r) => respond(&mut s, "200 OK", "", &r),
        None => respond(&mut s, "202 Accepted", "", ""),
    }
}

/// Bind and serve until the process ends. `on_bound` gets the real address
/// (useful with port 0). Call from a plain thread.
pub fn serve_http<T: Tools + Send + 'static>(
    server: Server<T>,
    cfg: HttpConfig,
    on_bound: impl FnOnce(SocketAddr),
) -> io::Result<()> {
    let listener = TcpListener::bind(cfg.addr)?;
    on_bound(listener.local_addr()?);
    let server = Arc::new(Mutex::new(server));
    let cfg = Arc::new(cfg);
    let live = Arc::new(AtomicUsize::new(0));
    for conn in listener.incoming() {
        let Ok(mut s) = conn else { continue };
        if live.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            live.fetch_sub(1, Ordering::SeqCst);
            problem(
                &mut s,
                "503 Service Unavailable",
                "",
                "too many connections",
            );
            continue;
        }
        let (server, cfg, done) = (server.clone(), cfg.clone(), live.clone());
        let spawned = std::thread::Builder::new()
            .name("mcp-http".into())
            .spawn(move || {
                handle(s, &server, &cfg);
                done.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            // The closure (and its count) never ran.
            live.fetch_sub(1, Ordering::SeqCst);
        }
    }
    Ok(())
}
