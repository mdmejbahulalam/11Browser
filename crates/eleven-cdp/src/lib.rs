//! Chrome DevTools Protocol server.
//!
//! Slice 1: listener, HTTP discovery endpoints (`/json/version`,
//! `/json/list`), WebSocket framing and JSON-RPC dispatch, token auth, and
//! origin and host checks. The server binds loopback by default.

mod fetch;
mod http;
mod rpc;
mod shot;
mod worker;

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::{oneshot, Semaphore};

pub use fetch::FetchHub;
pub use rpc::{Connection, ErrorCode};
pub use shot::{
    layout_hook, pdf_from_snapshot, png_from_snapshot, snapshot_from_result, to_base64,
    SNAPSHOT_FULL_JS, SNAPSHOT_JS,
};
pub use worker::{NavOutcome, Settings, Worker, WorkerError};

/// Product string reported by `Browser.getVersion` and `/json/version`.
pub const PRODUCT: &str = concat!("11Browser/", env!("CARGO_PKG_VERSION"));
/// CDP protocol version reported to clients.
pub const PROTOCOL_VERSION: &str = "1.3";

/// Maximum simultaneous WebSocket connections.
const MAX_CONNECTIONS: usize = 64;
/// Maximum size of one WebSocket message or frame.
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Address to bind. Defaults to loopback, port 9222.
    pub addr: SocketAddr,
    /// If set, every request must present this token (`Authorization: Bearer`
    /// header or `?token=` query parameter).
    pub token: Option<String>,
    /// Origins allowed to open a WebSocket. A request without an `Origin`
    /// header (Node clients) is always allowed; one with an `Origin` must
    /// match an entry here, or `*` must be listed.
    pub allowed_origins: Vec<String>,
    /// Let pages reach loopback, private and link-local addresses.
    pub allow_private_network: bool,
    /// Wall-clock limit for one navigation.
    pub navigation_timeout: std::time::Duration,
    /// Fixed id for the browser WebSocket path (workers behind a balancer
    /// share one). Random when unset; 8 to 64 hex characters.
    pub browser_id: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            addr: SocketAddr::from(([127, 0, 0, 1], 9222)),
            token: None,
            allowed_origins: Vec::new(),
            allow_private_network: false,
            navigation_timeout: std::time::Duration::from_secs(60),
            browser_id: None,
        }
    }
}

impl ServerConfig {
    /// Defaults plus `CDP_TOKEN` from the environment (empty counts as unset).
    pub fn from_env() -> Self {
        let token = std::env::var("CDP_TOKEN").ok().filter(|t| !t.is_empty());
        // Workers behind the balancer share the id of the master.
        let browser_id = std::env::var("ELEVEN_BROWSER_ID")
            .ok()
            .filter(|t| (8..=64).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit()));
        Self {
            token,
            browser_id,
            ..Self::default()
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("cannot bind {0}: {1}")]
    Bind(SocketAddr, std::io::Error),
    #[error("cannot read random bytes: {0}")]
    Random(String),
}

/// Shared, immutable server state.
pub(crate) struct Shared {
    pub config: ServerConfig,
    /// Random id in the browser WebSocket path.
    pub browser_id: String,
    pub local_addr: SocketAddr,
    pub slots: Semaphore,
}

/// A running server. Dropping it (or calling [`RunningServer::shutdown`])
/// stops accepting connections.
pub struct RunningServer {
    local_addr: SocketAddr,
    browser_id: String,
    stop: Option<oneshot::Sender<()>>,
}

impl RunningServer {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// `ws://` URL of the browser endpoint (without token).
    pub fn ws_url(&self) -> String {
        format!(
            "ws://{}/devtools/browser/{}",
            self.local_addr, self.browser_id
        )
    }

    pub fn shutdown(mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
    }
}

pub(crate) fn random_hex(bytes: usize) -> Result<String, ServeError> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(|e| ServeError::Random(e.to_string()))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Bind and start serving on the current Tokio runtime.
pub async fn serve(config: ServerConfig) -> Result<RunningServer, ServeError> {
    let listener = TcpListener::bind(config.addr)
        .await
        .map_err(|e| ServeError::Bind(config.addr, e))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| ServeError::Bind(config.addr, e))?;
    let browser_id = match config.browser_id.clone() {
        Some(id) => id,
        None => random_hex(16)?,
    };
    let shared = Arc::new(Shared {
        config,
        browser_id: browser_id.clone(),
        local_addr,
        slots: Semaphore::new(MAX_CONNECTIONS),
    });
    let (stop, mut stopped) = oneshot::channel();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stopped => break,
                accepted = listener.accept() => {
                    let Ok((stream, _peer)) = accepted else { continue };
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        // A failing connection never affects the server.
                        let _ = http::handle_connection(stream, shared).await;
                    });
                }
            }
        }
    });
    Ok(RunningServer {
        local_addr,
        browser_id,
        stop: Some(stop),
    })
}

pub(crate) const fn max_message_bytes() -> usize {
    MAX_MESSAGE_BYTES
}
