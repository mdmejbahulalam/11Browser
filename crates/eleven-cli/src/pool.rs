//! `serve --workers N`: a master that owns the public port and balances raw
//! TCP connections (HTTP discovery and WebSocket alike) over N worker
//! processes, each a plain `11browser serve` on a loopback port.
//!
//! - A connection goes to the ready worker with the fewest open connections;
//!   with none ready the client gets `503` with `Retry-After`.
//! - Workers share one browser id (`ELEVEN_BROWSER_ID`), so a discovery
//!   request and the WebSocket that follows may land on different workers.
//! - Dead workers are replaced. A worker is recycled (stops taking new
//!   connections, a replacement starts, it is killed once idle or after the
//!   drain timeout) after `max_connections` connections, `max_age` seconds or
//!   `max_rss` MiB resident memory.
//! - The master caps open connections, so a flood gets 503 instead of
//!   exhausting file descriptors.

use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};

#[derive(clap::Args, Clone)]
pub struct PoolArgs {
    /// Run this many worker processes behind a balancer (0: serve in-process).
    #[arg(long, default_value_t = 0)]
    pub workers: usize,

    /// Recycle a worker after it accepted this many connections (0: never).
    #[arg(long, default_value_t = 0)]
    pub worker_max_connections: u64,

    /// Recycle a worker above this resident memory, in MiB (0: never).
    #[arg(long, default_value_t = 0)]
    pub worker_max_rss: u64,

    /// Recycle a worker after this many seconds (0: never).
    #[arg(long, default_value_t = 0)]
    pub worker_max_age: u64,

    /// Seconds a recycled worker may keep serving its open connections.
    #[arg(long, default_value_t = 30)]
    pub worker_drain_timeout: u64,
}

/// What the master needs to start workers.
pub struct Settings {
    pub addr: SocketAddr,
    pub pool: PoolArgs,
    pub ready_file: Option<PathBuf>,
    /// Global flags forwarded to every worker.
    pub forward: Vec<String>,
}

const MAX_WORKERS: usize = 64;
const MAX_OPEN: usize = 2048;
const START_TIMEOUT: Duration = Duration::from_secs(30);

struct Worker {
    child: Child,
    port: u16,
    active: Arc<AtomicUsize>,
    accepted: u64,
    started: Instant,
    draining_since: Option<Instant>,
    rss_checked: Instant,
    /// Refused a connection: never picked again, removed next tick.
    dead: bool,
}

#[derive(Default)]
struct Pool {
    workers: Vec<Worker>,
    starting: usize,
    next_id: u64,
    /// Spawning is paused until this moment after a failed start.
    backoff_until: Option<Instant>,
}

fn random_id() -> String {
    let s = std::collections::hash_map::RandomState::new();
    let mut out = String::new();
    for i in 0..2u64 {
        let mut h = s.build_hasher();
        h.write_u64(i);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// Keeps a worker's open-connection count right however the task ends.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub async fn run(settings: Settings) -> Result<()> {
    let n = settings.pool.workers.clamp(1, MAX_WORKERS);
    let listener = TcpListener::bind(settings.addr)
        .await
        .with_context(|| format!("binding {}", settings.addr))?;
    let addr = listener.local_addr()?;
    let browser_id = random_id();
    let pool = Arc::new(Mutex::new(Pool::default()));
    let settings = Arc::new(settings);
    eprintln!("CDP pool listening: ws://{addr}/devtools/browser/{browser_id} ({n} workers)");

    tokio::spawn(supervise(pool.clone(), settings.clone(), browser_id, n));
    let open = Arc::new(tokio::sync::Semaphore::new(MAX_OPEN));
    // The readiness file appears once a worker can take connections, and is
    // rewritten whenever the set of worker pids changes.
    if let Some(path) = settings.ready_file.clone() {
        let pool = pool.clone();
        let port = addr.port();
        tokio::spawn(async move {
            let mut last: Vec<u32> = Vec::new();
            loop {
                let mut pids: Vec<u32> = pool
                    .lock()
                    .map(|p| p.workers.iter().filter_map(|w| w.child.id()).collect())
                    .unwrap_or_default();
                pids.sort_unstable();
                if !pids.is_empty() && pids != last {
                    let _ = write_ready(&path, port, &pids);
                    last = pids;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }
    let accept = async {
        loop {
            let Ok((conn, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let permit = open.clone().try_acquire_owned().ok();
            let pool = pool.clone();
            let max = settings.pool.worker_max_connections;
            tokio::spawn(async move {
                let _permit = permit;
                if _permit.is_none() {
                    refuse(conn).await;
                    return;
                }
                proxy(conn, pool, max).await;
            });
        }
    };
    tokio::select! {
        () = accept => {}
        r = tokio::signal::ctrl_c() => { r.context("waiting for ctrl-c")?; }
    }
    if let Some(path) = &settings.ready_file {
        let _ = std::fs::remove_file(path);
    }
    // Dropping the pool kills the workers (kill_on_drop).
    drop(pool);
    Ok(())
}

fn write_ready(path: &std::path::Path, port: u16, workers: &[u32]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(
        &tmp,
        format!(
            "{{\"pid\":{},\"port\":{port},\"workers\":{workers:?}}}\n",
            std::process::id()
        ),
    )?;
    std::fs::rename(tmp, path)
}

async fn refuse(mut conn: TcpStream) {
    let _ = conn
        .write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
    let _ = conn.shutdown().await;
}

async fn proxy(mut conn: TcpStream, pool: Arc<Mutex<Pool>>, max_connections: u64) {
    // A worker that refuses the connection is marked dead and the next one
    // is tried; with none left the client gets 503.
    for _ in 0..4 {
        let pick = {
            let Ok(mut p) = pool.lock() else { return };
            // Connecting to a dead worker's port can take seconds on some
            // systems, so notice exited workers before picking.
            for w in p.workers.iter_mut() {
                if !w.dead && matches!(w.child.try_wait(), Ok(Some(_))) {
                    w.dead = true;
                }
            }
            let best = p
                .workers
                .iter_mut()
                .filter(|w| w.draining_since.is_none() && !w.dead)
                .min_by_key(|w| w.active.load(Ordering::SeqCst));
            best.map(|w| {
                w.accepted += 1;
                // A full worker stops taking connections at once.
                if max_connections > 0 && w.accepted >= max_connections {
                    w.draining_since = Some(Instant::now());
                }
                w.active.fetch_add(1, Ordering::SeqCst);
                (w.port, w.child.id(), Slot(w.active.clone()))
            })
        };
        let Some((port, pid, slot)) = pick else { break };
        let target = tokio::time::timeout(
            Duration::from_secs(5),
            TcpStream::connect(("127.0.0.1", port)),
        )
        .await;
        match target {
            Ok(Ok(mut up)) => {
                // Resets and closed pipes are the normal end of a connection.
                let _ = tokio::io::copy_bidirectional(&mut conn, &mut up).await;
                return;
            }
            _ => {
                drop(slot);
                if let Ok(mut p) = pool.lock() {
                    if let Some(w) = p.workers.iter_mut().find(|w| w.child.id() == pid) {
                        w.dead = true;
                    }
                }
            }
        }
    }
    refuse(conn).await;
}

async fn supervise(pool: Arc<Mutex<Pool>>, settings: Arc<Settings>, browser_id: String, n: usize) {
    let drain = Duration::from_secs(settings.pool.worker_drain_timeout);
    loop {
        let mut to_spawn = 0usize;
        let mut rss_check: Vec<(usize, u32)> = Vec::new();
        {
            let Ok(mut p) = pool.lock() else { return };
            // Reap workers that exited, whatever the reason.
            p.workers
                .retain_mut(|w| !matches!(w.child.try_wait(), Ok(Some(_))));
            let max_age = settings.pool.worker_max_age;
            for (i, w) in p.workers.iter_mut().enumerate() {
                if w.draining_since.is_none()
                    && max_age > 0
                    && w.started.elapsed().as_secs() >= max_age
                {
                    w.draining_since = Some(Instant::now());
                }
                if w.draining_since.is_none()
                    && settings.pool.worker_max_rss > 0
                    && w.rss_checked.elapsed() >= Duration::from_secs(2)
                {
                    w.rss_checked = Instant::now();
                    if let Some(pid) = w.child.id() {
                        rss_check.push((i, pid));
                    }
                }
            }
            // Retire drained workers (idle, or past the drain timeout).
            p.workers.retain_mut(|w| {
                if w.dead {
                    let _ = w.child.start_kill();
                }
                !w.dead
            });
            p.workers.retain_mut(|w| match w.draining_since {
                Some(t) if w.active.load(Ordering::SeqCst) == 0 || t.elapsed() >= drain => {
                    let _ = w.child.start_kill();
                    false
                }
                _ => true,
            });
        }
        // Resident memory is read outside the lock (it runs a process).
        for (_, pid) in rss_check {
            let over = rss_mib(pid)
                .await
                .is_some_and(|m| m >= settings.pool.worker_max_rss);
            if over {
                if let Ok(mut p) = pool.lock() {
                    if let Some(w) = p.workers.iter_mut().find(|w| w.child.id() == Some(pid)) {
                        if w.draining_since.is_none() {
                            w.draining_since = Some(Instant::now());
                        }
                    }
                }
            }
        }
        {
            let Ok(mut p) = pool.lock() else { return };
            let live = p
                .workers
                .iter()
                .filter(|w| w.draining_since.is_none())
                .count();
            let backed_off = p.backoff_until.is_some_and(|t| Instant::now() < t);
            if !backed_off {
                to_spawn = n.saturating_sub(live + p.starting);
                p.starting += to_spawn;
            }
        }
        for _ in 0..to_spawn {
            let (pool, settings, id) = (pool.clone(), settings.clone(), browser_id.clone());
            tokio::spawn(async move {
                let serial = pool
                    .lock()
                    .map(|mut p| {
                        p.next_id += 1;
                        p.next_id
                    })
                    .unwrap_or(0);
                let started = start_worker(&settings, &id, serial).await;
                let Ok(mut p) = pool.lock() else { return };
                p.starting = p.starting.saturating_sub(1);
                match started {
                    Ok((child, port)) => p.workers.push(Worker {
                        child,
                        port,
                        active: Arc::new(AtomicUsize::new(0)),
                        accepted: 0,
                        started: Instant::now(),
                        draining_since: None,
                        rss_checked: Instant::now(),
                        dead: false,
                    }),
                    Err(e) => {
                        eprintln!("worker failed to start: {e:#}");
                        p.backoff_until = Some(Instant::now() + Duration::from_secs(1));
                    }
                }
            });
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn start_worker(settings: &Settings, browser_id: &str, serial: u64) -> Result<(Child, u16)> {
    let exe = std::env::current_exe().context("finding the executable")?;
    let file =
        std::env::temp_dir().join(format!("11b-worker-{}-{serial}.json", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let mut cmd = Command::new(exe);
    cmd.args(&settings.forward)
        .args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "0",
            "--ready-file",
        ])
        .arg(&file)
        .env("ELEVEN_BROWSER_ID", browser_id)
        .env("ELEVEN_WORKER", "1")
        // The pipe closes when the master dies, which tells the worker to exit.
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().context("spawning a worker")?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if let Ok(text) = std::fs::read_to_string(&file) {
            if let Some(port) = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v["port"].as_u64())
                .and_then(|p| u16::try_from(p).ok())
            {
                let _ = std::fs::remove_file(&file);
                return Ok((child, port));
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            anyhow::bail!("worker exited early ({status})");
        }
        if Instant::now() >= deadline {
            let _ = child.start_kill();
            anyhow::bail!("worker not ready after {}s", START_TIMEOUT.as_secs());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Resident memory of a process in MiB, `None` when it cannot be read.
async fn rss_mib(pid: u32) -> Option<u64> {
    #[cfg(windows)]
    {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        // "name","pid","session","n","12,345 K"
        let last = text.lines().next()?.rsplit("\",\"").next()?;
        let kib: u64 = last
            .chars()
            .filter(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .ok()?;
        Some(kib / 1024)
    }
    #[cfg(not(windows))]
    {
        let s = tokio::fs::read_to_string(format!("/proc/{pid}/statm"))
            .await
            .ok()?;
        let pages: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
        Some(pages * 4096 / (1024 * 1024))
    }
}
