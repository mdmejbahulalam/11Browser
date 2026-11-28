#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::{Command, Output};
use std::time::Duration;

use test_support::{Resp, Server};

const BIN: &str = env!("CARGO_BIN_EXE_11browser");

async fn run(args: Vec<String>) -> Output {
    tokio::task::spawn_blocking(move || Command::new(BIN).args(args).output().unwrap())
        .await
        .unwrap()
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_owned()).collect()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn page(path: &str) -> Resp {
    match path {
        "/" => Resp::html(
            "<!DOCTYPE html><html><head><title>T</title></head><body><h1>Hello</h1>\
             <p>See <a href='/about'>about</a> and <a href='https://ext.test/x'>ext</a>.</p>\
             <script>ignored()</script></body></html>",
        ),
        "/bin" => Resp::new(200, (0u8..=255).collect::<Vec<u8>>())
            .header("Content-Type", "application/octet-stream"),
        "/login" => Resp::redirect(302, "/").header("Set-Cookie", "sid=xyz; Path=/; HttpOnly"),
        _ => Resp::new(404, "nope"),
    }
}

#[tokio::test]
async fn dump_html_text_links_markdown() {
    let s = Server::start(|r| page(&r.path)).await;
    let base = s.url("/");
    let run_dump = |d: &'static str| {
        let u = base.clone();
        async move {
            run(args(&[
                "--allow-private-network",
                "fetch",
                "-q",
                "--dump",
                d,
                &u,
            ]))
            .await
        }
    };

    let html = run_dump("html").await;
    assert!(html.status.success());
    assert!(stdout(&html).contains("<h1>Hello</h1>"));

    let text = run_dump("text").await;
    assert_eq!(stdout(&text), "Hello\nSee about and ext.\n");

    let links = run_dump("links").await;
    assert_eq!(
        stdout(&links),
        format!("{}\nhttps://ext.test/x\n", s.url("/about"))
    );

    let md = run_dump("markdown").await;
    assert_eq!(
        stdout(&md),
        format!(
            "# Hello\n\nSee [about]({}) and [ext](https://ext.test/x).\n",
            s.url("/about")
        )
    );
}

#[tokio::test]
async fn dump_original_is_binary_safe() {
    let s = Server::start(|r| page(&r.path)).await;
    let out = run(args(&[
        "--allow-private-network",
        "fetch",
        "-q",
        "--dump",
        "original",
        &s.url("/bin"),
    ]))
    .await;
    assert!(out.status.success());
    assert_eq!(out.stdout, (0u8..=255).collect::<Vec<u8>>());
}

#[tokio::test]
async fn dump_cookies_after_redirect() {
    let s = Server::start(|r| page(&r.path)).await;
    let out = run(args(&[
        "--allow-private-network",
        "fetch",
        "-q",
        "--dump",
        "cookies",
        &s.url("/login"),
    ]))
    .await;
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json[0]["name"], "sid");
    assert_eq!(json[0]["value"], "xyz");
    assert_eq!(json[0]["httpOnly"], true);
}

#[tokio::test]
async fn output_file_and_status_line() {
    let s = Server::start(|r| page(&r.path)).await;
    let dir = std::env::temp_dir().join(format!("11browser-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("out.md");
    let out = run(args(&[
        "--allow-private-network",
        "fetch",
        "--dump",
        "markdown",
        "-o",
        file.to_str().unwrap(),
        &s.url("/"),
    ]))
    .await;
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    assert!(std::fs::read_to_string(&file)
        .unwrap()
        .starts_with("# Hello"));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("HTTP 200 "), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn non_success_status_still_prints_body_and_reports_status() {
    let s = Server::start(|r| page(&r.path)).await;
    let out = run(args(&[
        "--allow-private-network",
        "fetch",
        "--dump",
        "text",
        &s.url("/missing"),
    ]))
    .await;
    assert!(out.status.success());
    assert_eq!(stdout(&out), "nope\n");
    assert!(String::from_utf8_lossy(&out.stderr).contains("HTTP 404"));
}

#[tokio::test]
async fn private_network_is_blocked_by_default() {
    let s = Server::start(|r| page(&r.path)).await;
    let out = run(args(&["fetch", &s.url("/")])).await;
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("blocked range"), "{err}");
}

fn js_page(path: &str) -> Resp {
    match path {
        "/app" => Resp::html(
            "<body><div id='root'>loading</div>\
             <script src='/app.js' defer></script></body>",
        ),
        "/app.js" => Resp::new(
            200,
            "document.getElementById('root').textContent = 'hydrated';\
             setTimeout(() => { document.body.setAttribute('data-late', '1'); }, 2000);",
        )
        .header("Content-Type", "text/javascript"),
        "/spin" => Resp::html("<script>while(true){}</script><p>after</p>"),
        _ => Resp::new(404, "nope"),
    }
}

#[tokio::test]
async fn js_dump_shows_dom_after_scripts() {
    let s = Server::start(|r| js_page(&r.path)).await;
    let plain = run(args(&[
        "--allow-private-network",
        "fetch",
        "-q",
        "--dump",
        "text",
        &s.url("/app"),
    ]))
    .await;
    assert_eq!(stdout(&plain), "loading\n");
    let with_js = run(args(&[
        "--allow-private-network",
        "fetch",
        "-q",
        "--js",
        "--dump",
        "text",
        &s.url("/app"),
    ]))
    .await;
    assert!(with_js.status.success(), "{:?}", with_js);
    assert_eq!(stdout(&with_js), "hydrated\n");
}

#[tokio::test]
async fn eval_prints_result_and_wait_until_controls_timers() {
    let s = Server::start(|r| js_page(&r.path)).await;
    let eval = |wait: &'static str| {
        let u = s.url("/app");
        async move {
            run(args(&[
                "--allow-private-network",
                "fetch",
                "-q",
                "--wait-until",
                wait,
                "--eval",
                "document.body.getAttribute('data-late')",
                &u,
            ]))
            .await
        }
    };
    let load = eval("load").await;
    assert!(load.status.success());
    assert_eq!(stdout(&load), "null\n");
    let idle = eval("networkidle").await;
    assert!(idle.status.success());
    assert_eq!(stdout(&idle), "1\n");
}

#[tokio::test]
async fn infinite_script_is_stopped_by_budget() {
    let s = Server::start(|r| js_page(&r.path)).await;
    let started = std::time::Instant::now();
    let out = tokio::task::spawn_blocking({
        let a = args(&[
            "--allow-private-network",
            "fetch",
            "--dump",
            "text",
            "--js",
            &s.url("/spin"),
        ]);
        move || {
            Command::new(BIN)
                .args(a)
                .env("ELEVEN_SCRIPT_BUDGET_MS", "300")
                .output()
                .unwrap()
        }
    })
    .await
    .unwrap();
    assert!(out.status.success());
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(stdout(&out), "after\n");
    assert!(String::from_utf8_lossy(&out.stderr).contains("script error"));
}

#[tokio::test]
async fn bad_input_fails_cleanly() {
    let out = run(args(&["fetch", "not a url"])).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid url"));
    let out = run(args(&["fetch", "file:///C:/Windows/win.ini"])).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not allowed"));
    let out = run(args(&["fetch", "--dump", "bogus", "http://example.test/"])).await;
    assert!(!out.status.success());
}

#[test]
fn serve_refuses_public_bind_without_token_and_serves_version() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::Stdio;

    let out = Command::new(BIN)
        .args(["serve", "--host", "0.0.0.0", "--port", "0"])
        .env_remove("CDP_TOKEN")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("CDP_TOKEN"));

    let mut child = Command::new(BIN)
        .args(["serve", "--port", "0"])
        .env_remove("CDP_TOKEN")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    // "CDP listening: ws://127.0.0.1:PORT/devtools/browser/ID (no token)"
    let authority = line
        .split("ws://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap()
        .to_owned();
    let mut s = std::net::TcpStream::connect(&authority).unwrap();
    write!(s, "GET /json/version HTTP/1.1\r\nHost: {authority}\r\n\r\n").unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    assert!(resp.contains("\"Protocol-Version\":\"1.3\""), "{resp}");
}

#[cfg(feature = "render")]
#[tokio::test]
async fn screenshot_writes_a_png_file() {
    let s = Server::start(|r| page(&r.path)).await;
    let out = std::env::temp_dir().join(format!("11b-shot-{}.png", std::process::id()));
    let o = run(args(&[
        "--allow-private-network",
        "fetch",
        "-q",
        "--screenshot",
        out.to_str().unwrap(),
        &s.url("/"),
    ]))
    .await;
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let png = std::fs::read(&out).unwrap();
    let _ = std::fs::remove_file(&out);
    assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 13, 10, 26, 10]);
    assert!(png.len() > 200);
}

#[cfg(feature = "render")]
#[tokio::test]
async fn screenshot_fetches_linked_css_and_images() {
    use std::sync::{Arc, Mutex};
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    let s = Server::start(move |r| {
        log.lock().unwrap().push(r.path.clone());
        match r.path.as_str() {
            "/" => Resp::html(
                "<!doctype html><link rel=stylesheet href=/s.css><link rel=stylesheet href=/print.css media=print>\
                 <p class=x>hi</p><img src=/i.png width=8 height=8>",
            ),
            "/s.css" => Resp::new(200, ".x{background:#00f;height:40px}").header("Content-Type", "text/css"),
            "/i.png" => Resp::new(200, vec![0x89, b'P', b'N', b'G']).header("Content-Type", "image/png"),
            _ => Resp::new(404, "nope"),
        }
    })
    .await;
    let out = std::env::temp_dir().join(format!("11b-link-{}.png", std::process::id()));
    let o = run(args(&[
        "--allow-private-network",
        "fetch",
        "-q",
        "--screenshot",
        out.to_str().unwrap(),
        &s.url("/"),
    ]))
    .await;
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let _ = std::fs::remove_file(&out);
    let seen = seen.lock().unwrap().clone();
    assert!(seen.contains(&"/s.css".to_owned()), "{seen:?}");
    assert!(seen.contains(&"/i.png".to_owned()), "{seen:?}");
    assert!(!seen.contains(&"/print.css".to_owned()), "{seen:?}");
}

#[cfg(feature = "render")]
#[tokio::test]
async fn screenshot_includes_canvas_drawing_and_inline_svg() {
    let s = Server::start(|r| match r.path.as_str() {
        "/draw" => Resp::html(
            "<!doctype html><body style='margin:0'><canvas id=c width=60 height=30></canvas>\
             <svg width=30 height=30><rect width=30 height=30 fill=red /></svg>\
             <script>const x = document.getElementById('c').getContext('2d');\
             x.fillStyle = '#0a0'; x.fillRect(0, 0, 60, 30); x.beginPath(); x.arc(30, 15, 10, 0, Math.PI * 2); x.fill();</script>",
        ),
        "/plain" => Resp::html(
            "<!doctype html><body style='margin:0'><canvas id=c width=60 height=30></canvas><svg width=30 height=30></svg>",
        ),
        _ => Resp::new(404, "nope"),
    })
    .await;
    let shot = |name: &str, path: &str| {
        let out = std::env::temp_dir().join(format!("11b-cv-{name}-{}.png", std::process::id()));
        (out, s.url(path))
    };
    let (a, ua) = shot("a", "/draw");
    let (b, ub) = shot("b", "/plain");
    for (out, url) in [(&a, &ua), (&b, &ub)] {
        let o = run(args(&[
            "--allow-private-network",
            "fetch",
            "-q",
            "--screenshot",
            out.to_str().unwrap(),
            url,
        ]))
        .await;
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    let (da, db) = (std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
    let _ = std::fs::remove_file(&a);
    let _ = std::fs::remove_file(&b);
    assert!(da.starts_with(&[0x89, b'P', b'N', b'G']));
    assert_ne!(da, db, "drawing must change the screenshot");
}
