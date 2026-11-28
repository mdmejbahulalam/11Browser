#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use eleven_js::Engine;
use eleven_net::{Client, Policy};
use test_support::{Req, Resp, Server};

const B: Duration = Duration::from_secs(10);

fn serve(
    handler: impl Fn(&Req) -> Resp + Send + Sync + 'static,
) -> (tokio::runtime::Runtime, Server) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let server = rt.block_on(Server::start(handler));
    (rt, server)
}

fn permissive_engine(page_url: &str) -> Engine {
    let mut e = Engine::new().unwrap();
    let client = Client::builder()
        .policy(Policy::permissive())
        .build()
        .unwrap();
    e.set_client(Arc::new(client));
    e.load_html_with_url("<body></body>", page_url).unwrap();
    e
}

fn js(e: &mut Engine, code: &str) -> serde_json::Value {
    e.eval("t", code, B).unwrap()
}

/// Run `code` (which should set `globalThis.out`), drain the event loop, return `out`.
fn run(e: &mut Engine, code: &str) -> serde_json::Value {
    js(e, code);
    e.run_pending(B).unwrap();
    js(e, "globalThis.out")
}

fn echo(r: &Req) -> Resp {
    match r.path.as_str() {
        "/json" => {
            Resp::new(200, r#"{"a":[1,2],"ok":true}"#).header("Content-Type", "application/json")
        }
        "/echo" => {
            let body = format!(
                "{} {} ct={} body={}",
                r.method,
                r.path,
                r.header("content-type").unwrap_or(""),
                String::from_utf8_lossy(&r.body)
            );
            Resp::new(200, body).header("X-Seen", "yes")
        }
        "/redir" => Resp::redirect(302, "/json"),
        "/404" => Resp::new(404, "nope"),
        "/cookie" => Resp::new(200, "set")
            .header("Set-Cookie", "vis=1; Path=/")
            .header("Set-Cookie", "hid=2; Path=/; HttpOnly"),
        "/cookies-seen" => Resp::new(200, r.header("cookie").unwrap_or("").to_owned()),
        _ => Resp::new(200, "hello"),
    }
}

#[test]
fn fetch_reads_text_json_status_and_headers() {
    let (_rt, s) = serve(echo);
    let mut e = permissive_engine(&s.url("/"));
    let out = run(
        &mut e,
        &format!(
            "(async () => {{\
               const t = await fetch('{0}');\
               const j = await (await fetch('/json')).json();\
               const n = await fetch('/404');\
               const x = await fetch('/echo', {{ headers: {{ 'X-Test': 'a' }} }});\
               globalThis.out = [await t.text(), t.status, t.ok, JSON.stringify(j), n.status, n.ok, n.statusText, x.headers.get('x-seen'), x.url.endsWith('/echo')].join('|');\
             }})(); 0",
            s.url("/hello")
        ),
    );
    assert_eq!(
        out,
        "hello|200|true|{\"a\":[1,2],\"ok\":true}|404|false|Not Found|yes|true"
    );
}

#[test]
fn fetch_sends_post_bodies_and_follows_redirects() {
    let (_rt, s) = serve(echo);
    let mut e = permissive_engine(&s.url("/"));
    let out = run(
        &mut e,
        "(async () => {\
           const a = await (await fetch('/echo', { method: 'POST', body: JSON.stringify({k: 1}), headers: {'content-type': 'application/json'} })).text();\
           const b = await (await fetch('/echo', { method: 'PUT', body: new URLSearchParams({x: 'a b', y: '2'}) })).text();\
           const r = await fetch('/redir');\
           globalThis.out = [a, b, r.redirected, new URL(r.url).pathname, (await r.json()).ok].join('\\n');\
         })(); 0",
    );
    assert_eq!(
        out,
        "POST /echo ct=application/json body={\"k\":1}\n\
         PUT /echo ct=application/x-www-form-urlencoded;charset=UTF-8 body=x=a+b&y=2\n\
         true\n/json\ntrue"
    );
}

#[test]
fn fetch_sends_multipart_form_data() {
    let (_rt, s) = serve(echo);
    let mut e = permissive_engine(&s.url("/"));
    let out = run(
        &mut e,
        "(async () => {\
           const fd = new FormData(); fd.append('name', 'v1'); fd.append('f', new Blob(['file-bytes'], {type: 'text/plain'}), 'a.txt');\
           globalThis.out = await (await fetch('/echo', { method: 'POST', body: fd })).text();\
         })(); 0",
    );
    let s = out.as_str().unwrap();
    assert!(
        s.contains("ct=multipart/form-data; boundary=----11BrowserFormBoundary"),
        "{s}"
    );
    assert!(s.contains("name=\"name\"\r\n\r\nv1"), "{s}");
    assert!(
        s.contains("name=\"f\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nfile-bytes"),
        "{s}"
    );
}

#[test]
fn default_client_blocks_private_network() {
    let (_rt, s) = serve(echo);
    let mut e = Engine::new().unwrap(); // no set_client: SSRF guard on
    e.load_html_with_url("<body></body>", "https://example.test/")
        .unwrap();
    let out = run(
        &mut e,
        &format!(
            "fetch('{}').then(() => globalThis.out = 'fetched', (err) => globalThis.out = err.name + ':' + err.message); 0",
            s.url("/hello")
        ),
    );
    let s = out.as_str().unwrap();
    assert!(s.starts_with("TypeError:Failed to fetch"), "{s}");
    assert!(s.contains("blocked"), "{s}");
}

#[test]
fn connection_failure_rejects_with_type_error() {
    let mut e = permissive_engine("http://127.0.0.1:1/");
    let out = run(
        &mut e,
        "fetch('http://127.0.0.1:1/x').then(() => globalThis.out = 'ok', (err) => globalThis.out = err.name); 0",
    );
    assert_eq!(out, "TypeError");
}

#[test]
fn cookies_flow_between_responses_document_and_requests() {
    let (_rt, s) = serve(echo);
    let mut e = permissive_engine(&s.url("/"));
    run(&mut e, "fetch('/cookie').then(() => globalThis.out = 1); 0");
    assert_eq!(js(&mut e, "document.cookie"), "vis=1");
    js(
        &mut e,
        "document.cookie = 'fromjs=3; Path=/'; document.cookie = 'bad=1; HttpOnly'; 0",
    );
    let out = run(
        &mut e,
        "fetch('/cookies-seen').then((r) => r.text()).then((t) => globalThis.out = t); 0",
    );
    let seen = out.as_str().unwrap();
    for part in ["vis=1", "hid=2", "fromjs=3"] {
        assert!(seen.contains(part), "{seen}");
    }
    assert!(!seen.contains("bad=1"), "{seen}");
}

#[test]
fn xhr_json_and_event_order() {
    let (_rt, s) = serve(echo);
    let mut e = permissive_engine(&s.url("/"));
    let out = run(
        &mut e,
        "globalThis.log = [];\
         const x = new XMLHttpRequest(); x.responseType = 'json';\
         x.onreadystatechange = () => log.push('rs' + x.readyState);\
         x.onload = () => { log.push('load:' + x.status + ':' + JSON.stringify(x.response) + ':' + x.getResponseHeader('content-type')); };\
         x.onloadend = () => { globalThis.out = log.join(','); };\
         x.open('GET', '/json'); x.send(); 0",
    );
    assert_eq!(
        out,
        "rs1,rs2,rs3,rs4,load:200:{\"a\":[1,2],\"ok\":true}:application/json"
    );
}

#[test]
fn xhr_errors_and_sync_mode() {
    let mut e = permissive_engine("http://127.0.0.1:1/");
    let out = run(
        &mut e,
        "const x = new XMLHttpRequest(); const ev = [];\
         x.onerror = () => ev.push('error'); x.onloadend = () => { globalThis.out = ev.join() + ':' + x.status; };\
         x.open('GET', 'http://127.0.0.1:1/x'); x.send(); 0",
    );
    assert_eq!(out, "error:0");
    let v = js(
        &mut e,
        "try { new XMLHttpRequest().open('GET', '/', false); 'ok' } catch (err) { err.name }",
    );
    assert_eq!(v, "NotSupportedError");
}

#[test]
fn abort_signal_rejects_fetch() {
    let (_rt, s) = serve(echo);
    let mut e = permissive_engine(&s.url("/"));
    let out = run(
        &mut e,
        "const c = new AbortController(); c.abort();\
         fetch('/hello', { signal: c.signal }).catch((err) => globalThis.out = err.name); 0",
    );
    assert_eq!(out, "AbortError");
    let out = run(
        &mut e,
        "const c2 = new AbortController();\
         fetch('/hello', { signal: c2.signal }).catch((err) => globalThis.out = err.name); c2.abort(); 0",
    );
    assert_eq!(out, "AbortError");
}

#[test]
fn headers_request_response_basics_without_network() {
    let mut e = Engine::new().unwrap();
    e.load_html_with_url("<body></body>", "https://example.test/dir/page")
        .unwrap();
    let out = run(
        &mut e,
        "(async () => {\
           const h = new Headers({'Content-Type': 'text/plain'}); h.append('X-A', '1'); h.append('x-a', '2');\
           const r = new Response('body', { status: 201, headers: h });\
           const c = r.clone();\
           const j = await Response.json({z: 1}).json();\
           const req = new Request('sub?q=1', { method: 'post', body: 'data' });\
           let used = ''; await r.text(); try { await r.text(); } catch (e) { used = e.name; }\
           globalThis.out = [h.get('x-A'), r.status, r.statusText, r.ok, await c.text(), j.z, req.url, req.method, await req.text(), used, [...h.keys()].join()].join('|');\
         })(); 0",
    );
    assert_eq!(
        out,
        "1, 2|201|Created|true|body|1|https://example.test/dir/sub?q=1|POST|data|TypeError|content-type,x-a"
    );
}
