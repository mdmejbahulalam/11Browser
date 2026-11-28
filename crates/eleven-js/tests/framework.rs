//! A real framework (React 18.3.1 production UMD, MIT, vendored in
//! `tests/fixtures`) mounting and updating through the page lifecycle.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use eleven_js::{Page, PageOptions, WaitUntil};
use eleven_net::{Client, Policy};
use test_support::{Req, Resp, Server};

const REACT: &str = include_str!("fixtures/react.production.min.js");
const REACT_DOM: &str = include_str!("fixtures/react-dom.production.min.js");

const APP: &str = r#"
const { createElement: h, useState, useEffect } = React;
function Counter() {
  const [n, setN] = useState(0);
  const [ready, setReady] = useState(false);
  useEffect(() => { setReady(true); }, []);
  return h('div', { id: 'app', 'data-ready': String(ready) },
    h('h1', null, 'Count: ' + n),
    h('button', { id: 'inc', onClick: () => setN(n + 1) }, 'inc'),
    h('ul', null, [1, 2, 3].map((i) => h('li', { key: i }, 'item ' + i))));
}
ReactDOM.createRoot(document.getElementById('root')).render(h(Counter));
"#;

fn site(r: &Req) -> Resp {
    let js = |b: &str| Resp::new(200, b.to_owned()).header("Content-Type", "text/javascript");
    match r.path.as_str() {
        "/react.js" => js(REACT),
        "/react-dom.js" => js(REACT_DOM),
        "/app.js" => js(APP),
        _ => Resp::new(404, "nope"),
    }
}

fn mount(s: &Server) -> Page {
    let client = Client::builder()
        .policy(Policy::permissive())
        .build()
        .unwrap();
    let html = "<!doctype html><body><div id='root'>server-rendered placeholder</div>\
        <script src='/react.js'></script>\
        <script src='/react-dom.js'></script>\
        <script src='/app.js' defer></script></body>";
    Page::load(
        html,
        &s.url("/"),
        PageOptions {
            client: Some(Arc::new(client)),
            wait_until: WaitUntil::NetworkIdle,
            script_budget: Duration::from_secs(5),
            ..PageOptions::default()
        },
    )
    .unwrap()
}

fn eval(p: &mut Page, code: &str) -> serde_json::Value {
    p.engine().eval("t", code, Duration::from_secs(10)).unwrap()
}

#[test]
fn react_mounts_updates_and_runs_effects() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let s = rt.block_on(Server::start(site));
    let mut p = mount(&s);
    assert!(p.errors().is_empty(), "{:?}", p.errors());

    let html = p.with_dom(|d| d.outer_html(d.document())).unwrap();
    assert!(html.contains("<h1>Count: 0</h1>"), "{html}");
    assert!(html.contains("item 3"), "{html}");
    assert!(!html.contains("placeholder"), "{html}");
    // The effect ran and its state update re-rendered.
    assert_eq!(
        eval(
            &mut p,
            "document.getElementById('app').getAttribute('data-ready')"
        ),
        serde_json::json!("true")
    );

    // A click goes through React's delegated listener and re-renders.
    eval(
        &mut p,
        "document.getElementById('inc').dispatchEvent(new Event('click', {bubbles: true}))",
    );
    p.settle().unwrap();
    assert_eq!(
        eval(&mut p, "document.querySelector('h1').textContent"),
        serde_json::json!("Count: 1")
    );
}
