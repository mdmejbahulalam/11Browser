#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M6: `scrape` and `serve --workers`, including the chaos gate (kill a
//! worker, hang a page, flood connections; the server stays healthy).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use test_support::{Resp, Server};

const BIN: &str = env!("CARGO_BIN_EXE_11browser");

/// A master process that is killed when the test ends.
struct Master {
    child: Child,
    ready: PathBuf,
}

impl Drop for Master {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.ready);
    }
}

fn start_master(tag: &str, extra: &[&str]) -> Master {
    let ready = std::env::temp_dir().join(format!("11b-pool-{tag}-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&ready);
    let child = Command::new(BIN)
        .args(["serve", "--port", "0"])
        .args(extra)
        .arg("--ready-file")
        .arg(&ready)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Master { child, ready }
}

fn read_ready(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn wait_ready(m: &Master) -> Value {
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        if let Some(v) = read_ready(&m.ready) {
            return v;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("master never became ready");
}

/// Plain HTTP/1.1 GET, returning (status, body).
fn http_get(port: u64, path: &str) -> std::io::Result<(u16, String)> {
    let mut s = TcpStream::connect(("127.0.0.1", u16::try_from(port).unwrap()))?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    // A reset after the response is fine; keep what arrived.
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    Ok((status, body))
}

/// Retry until the request gets a 200 (workers may be starting or recycling).
fn get_ok(port: u64, path: &str) -> String {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok((200, body)) = http_get(port, path) {
            return body;
        }
        assert!(Instant::now() < end, "no 200 for {path}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn kill_pid(pid: u64) {
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output();
    #[cfg(not(windows))]
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
}

#[test]
fn scrape_runs_in_parallel_keeps_input_order_and_isolates_failures() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let s = rt.block_on(Server::start(|r| match r.path.as_str() {
        "/slow" => {
            std::thread::sleep(Duration::from_millis(400));
            Resp::html("<p>slow page</p>")
        }
        p if p.starts_with("/p") => Resp::html(&format!("<p>page {p}</p>")),
        _ => Resp::new(404, "nope"),
    }));
    let urls = [
        s.url("/slow"),
        s.url("/p1"),
        "http://127.0.0.1:1/".to_owned(),
        s.url("/p2"),
    ];
    let out = Command::new(BIN)
        .args([
            "--allow-private-network",
            "scrape",
            "--concurrency",
            "4",
            "--timeout",
            "5",
        ])
        .args(&urls)
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let a = v.as_array().unwrap();
    assert_eq!(a.len(), 4);
    assert!(a[0]["text"].as_str().unwrap().contains("slow page"), "{v}");
    assert!(a[1]["text"].as_str().unwrap().contains("page /p1"), "{v}");
    assert!(a[2]["error"].is_string(), "{v}");
    assert!(a[3]["text"].as_str().unwrap().contains("page /p2"), "{v}");
    assert_eq!(
        out.status.code(),
        Some(1),
        "any failure makes the exit code non-zero"
    );

    let out = Command::new(BIN)
        .args([
            "--allow-private-network",
            "scrape",
            "--format",
            "text",
            "--eval",
            "1 + 1",
        ])
        .arg(s.url("/p1"))
        .output()
        .unwrap();
    assert!(out.status.success());
    let t = String::from_utf8_lossy(&out.stdout);
    assert!(t.contains("== ") && t.contains("\n2\n"), "{t}");
}

#[test]
fn pool_serves_discovery_through_the_balancer_and_survives_a_killed_worker() {
    let m = start_master("kill", &["--workers", "2"]);
    let ready = wait_ready(&m);
    let port = ready["port"].as_u64().unwrap();
    let body = get_ok(port, "/json/version");
    assert!(body.contains("webSocketDebuggerUrl"), "{body}");
    // Wait for both workers, then kill one: the pool must stay healthy and
    // bring the worker back.
    let end = Instant::now() + Duration::from_secs(60);
    let pids = loop {
        let w = read_ready(&m.ready).map(|v| v["workers"].as_array().cloned().unwrap_or_default());
        if let Some(w) = w.filter(|w| w.len() == 2) {
            break w;
        }
        assert!(Instant::now() < end, "two workers never came up");
        std::thread::sleep(Duration::from_millis(100));
    };
    kill_pid(pids[0].as_u64().unwrap());
    for _ in 0..5 {
        get_ok(port, "/json/version");
    }
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let w = read_ready(&m.ready).map(|v| v["workers"].as_array().cloned().unwrap_or_default());
        if let Some(w) = w.filter(|w| w.len() == 2 && !w.contains(&pids[0])) {
            assert_ne!(w, pids);
            break;
        }
        assert!(Instant::now() < end, "the killed worker was not replaced");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn pool_answers_503_until_a_worker_is_ready() {
    let m = start_master("503", &["--workers", "1"]);
    let port = wait_ready(&m)["port"].as_u64().unwrap();
    get_ok(port, "/json/version");
    let pid = read_ready(&m.ready).unwrap()["workers"][0]
        .as_u64()
        .unwrap();
    kill_pid(pid);
    let (mut saw_503, mut healthy) = (false, false);
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        match http_get(port, "/json/version") {
            Ok((503, _)) => saw_503 = true,
            Ok((200, _)) if saw_503 => {
                healthy = true;
                break;
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_503, "with no worker ready the master must answer 503");
    assert!(healthy, "the replacement worker must take over");
}

#[test]
fn pool_recycles_workers_after_max_connections_and_survives_a_flood() {
    let m = start_master(
        "recycle",
        &[
            "--workers",
            "1",
            "--worker-max-connections",
            "2",
            "--worker-drain-timeout",
            "2",
        ],
    );
    let port = wait_ready(&m)["port"].as_u64().unwrap();
    let first = read_ready(&m.ready).unwrap()["workers"].clone();
    // Six requests span at least three workers' lifetimes.
    for _ in 0..6 {
        get_ok(port, "/json/version");
    }
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let now = read_ready(&m.ready).unwrap()["workers"].clone();
        if now != first {
            break;
        }
        assert!(Instant::now() < end, "worker was never recycled");
        std::thread::sleep(Duration::from_millis(100));
    }
    // Flood: many idle connections at once, then the server still answers.
    let idle: Vec<TcpStream> = (0..300)
        .filter_map(|_| TcpStream::connect(("127.0.0.1", u16::try_from(port).unwrap())).ok())
        .collect();
    assert!(!idle.is_empty());
    drop(idle);
    get_ok(port, "/json/version");
}

#[test]
fn obey_robots_blocks_forbidden_urls_for_fetch_and_scrape() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let s = rt.block_on(Server::start(|r| match r.path.as_str() {
        "/robots.txt" => Resp::new(200, "User-agent: *\nDisallow: /secret\n"),
        _ => Resp::html("<p>page</p>"),
    }));
    let fetch = |path: &str, robots: bool| {
        let mut c = Command::new(BIN);
        c.arg("--allow-private-network");
        if robots {
            c.arg("--obey-robots");
        }
        c.args(["fetch", "-q", "--dump", "text"])
            .arg(s.url(path))
            .output()
            .unwrap()
    };
    assert!(fetch("/ok", true).status.success());
    let blocked = fetch("/secret/a", true);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("robots"));
    assert!(fetch("/secret/a", false).status.success());

    let out = Command::new(BIN)
        .args(["--allow-private-network", "--obey-robots", "scrape"])
        .arg(s.url("/ok"))
        .arg(s.url("/secret/b"))
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v[0]["text"].as_str().unwrap().contains("page"), "{v}");
    assert!(v[1]["error"].as_str().unwrap().contains("robots"), "{v}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hanging_page_does_not_take_a_pooled_worker_down() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let s = Server::start(|r| match r.path.as_str() {
        "/spin" => Resp::html("<title>Spin</title><script>while(true){}</script>"),
        _ => Resp::html("<title>Fine</title><p>ok</p>"),
    })
    .await;
    let spin = s.url("/spin");
    let m = tokio::task::spawn_blocking(|| {
        start_master("hang", &["--workers", "1", "--allow-private-network"])
    })
    .await
    .unwrap();
    let port = tokio::task::spawn_blocking({
        let ready = m.ready.clone();
        move || {
            let end = Instant::now() + Duration::from_secs(60);
            loop {
                if let Some(v) = read_ready(&ready) {
                    return v["port"].as_u64().unwrap();
                }
                assert!(Instant::now() < end, "never ready");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    })
    .await
    .unwrap();
    let body = tokio::task::spawn_blocking(move || get_ok(port, "/json/version"))
        .await
        .unwrap();
    let v: Value = serde_json::from_str(&body).unwrap();
    let ws_url = v["webSocketDebuggerUrl"].as_str().unwrap().to_owned();
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_url.as_str())
        .await
        .unwrap();
    ws.send(Message::text(
        serde_json::json!({"id": 1, "method": "Target.createTarget", "params": {"url": spin}})
            .to_string(),
    ))
    .await
    .unwrap();
    let started = Instant::now();
    let answered = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(Ok(Message::Text(t))) = ws.next().await {
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v["id"] == 1 {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(
        answered,
        Ok(true),
        "createTarget on a spinning page never answered"
    );
    assert!(started.elapsed() < Duration::from_secs(60));
    // The worker still serves new connections.
    let body = tokio::task::spawn_blocking(move || get_ok(port, "/json/version"))
        .await
        .unwrap();
    assert!(body.contains("webSocketDebuggerUrl"));
    drop(m);
}
