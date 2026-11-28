#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use eleven_js::{Page, PageOptions};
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

fn opts() -> PageOptions {
    let client = Client::builder()
        .policy(Policy::permissive())
        .build()
        .unwrap();
    PageOptions {
        client: Some(Arc::new(client)),
        ..PageOptions::default()
    }
}

fn js_resp(body: &str) -> Resp {
    Resp::new(200, body).header("Content-Type", "text/javascript")
}

fn site(r: &Req) -> Resp {
    match r.path.as_str() {
        "/a.js" => js_resp("(globalThis.log ||= []).push('a');"),
        "/b.js" => js_resp("(globalThis.log ||= []).push('b');"),
        "/d.js" => js_resp("(globalThis.log ||= []).push('d');"),
        "/m.js" => js_resp("(globalThis.log ||= []).push('m'); export const x = 7;"),
        "/dyn.js" => js_resp("export default 'dyn';"),
        "/lib/dep.js" => js_resp("export const v = 'dep';"),
        "/scoped/dep.js" => js_resp("export const v = 'scoped';"),
        "/scoped/use.js" => js_resp("import {v} from 'dep'; (globalThis.log ||= []).push(v);"),
        "/bad.js" => js_resp("throw new Error('boom');"),
        "/html-as-module.js" => Resp::html("<p>x</p>"),
        _ => Resp::new(404, "nope"),
    }
}

fn log(p: &mut Page) -> String {
    p.engine()
        .eval("t", "JSON.stringify(globalThis.log || [])", B)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

fn load(html: &str, base: &str) -> Page {
    Page::load(html, base, opts()).unwrap()
}

#[test]
fn classic_scripts_run_in_order() {
    let (_rt, s) = serve(site);
    let html = format!(
        "<script>(globalThis.log ||= []).push('i1')</script>\
         <script src='{}'></script>\
         <script>log.push('i2')</script>",
        s.url("/a.js")
    );
    let mut p = load(&html, &s.url("/"));
    assert_eq!(log(&mut p), r#"["i1","a","i2"]"#);
}

#[test]
fn defer_runs_after_parse_and_before_dcl() {
    let (_rt, s) = serve(site);
    let html = format!(
        "<script defer src='{}'></script>\
         <script>(globalThis.log ||= []).push('inline');\
         document.addEventListener('DOMContentLoaded',()=>log.push('dcl'));\
         window.addEventListener('load',()=>log.push('load'));</script>",
        s.url("/d.js")
    );
    let mut p = load(&html, &s.url("/"));
    assert_eq!(log(&mut p), r#"["inline","d","dcl","load"]"#);
}

#[test]
fn async_script_runs_after_dcl_before_load() {
    let (_rt, s) = serve(site);
    let html = format!(
        "<script async src='{}'></script>\
         <script>(globalThis.log ||= []).push('inline');\
         document.addEventListener('DOMContentLoaded',()=>log.push('dcl'));\
         window.addEventListener('load',()=>log.push('load'));</script>",
        s.url("/a.js")
    );
    let mut p = load(&html, &s.url("/"));
    assert_eq!(log(&mut p), r#"["inline","dcl","a","load"]"#);
}

#[test]
fn ready_state_progresses() {
    let mut p = load(
        "<script>globalThis.log=[document.readyState];\
         document.addEventListener('readystatechange',()=>log.push(document.readyState));</script>",
        "http://example.test/",
    );
    assert_eq!(log(&mut p), r#"["loading","interactive","complete"]"#);
}

#[test]
fn modules_run_deferred_with_imports_and_dynamic_import() {
    let (_rt, s) = serve(site);
    let html = format!(
        "<script type='module'>import {{x}} from '{m}';\
         (globalThis.log ||= []).push('mod'+x);\
         const d = await import('{d}'); log.push(d.default);</script>\
         <script>(globalThis.log ||= []).push('classic')</script>",
        m = s.url("/m.js"),
        d = s.url("/dyn.js")
    );
    let mut p = load(&html, &s.url("/"));
    assert_eq!(log(&mut p), r#"["classic","m","mod7","dyn"]"#);
    assert!(p.errors().is_empty(), "{:?}", p.errors());
}

#[test]
fn import_map_resolves_bare_specifiers_and_scopes() {
    let (_rt, s) = serve(site);
    let html = format!(
        "<script type='importmap'>{{\"imports\":{{\"dep\":\"/lib/dep.js\"}},\
         \"scopes\":{{\"/scoped/\":{{\"dep\":\"/scoped/dep.js\"}}}}}}</script>\
         <script type='module'>import {{v}} from 'dep'; (globalThis.log ||= []).push(v);</script>\
         <script type='module' src='{}'></script>",
        s.url("/scoped/use.js")
    );
    let mut p = load(&html, &s.url("/"));
    assert_eq!(log(&mut p), r#"["dep","scoped"]"#);
    assert!(p.errors().is_empty(), "{:?}", p.errors());
}

#[test]
fn script_errors_are_isolated() {
    let (_rt, s) = serve(site);
    let html = format!(
        "<script>throw new Error('inline boom')</script>\
         <script src='{}'></script>\
         <script src='{}'></script>\
         <script>(globalThis.log ||= []).push('after')</script>",
        s.url("/bad.js"),
        s.url("/missing.js")
    );
    let mut p = load(&html, &s.url("/"));
    assert_eq!(log(&mut p), r#"["after"]"#);
    assert_eq!(p.errors().len(), 3, "{:?}", p.errors());
}

#[test]
fn module_html_mime_is_rejected() {
    let (_rt, s) = serve(site);
    let html = format!(
        "<script type='module' src='{}'></script>",
        s.url("/html-as-module.js")
    );
    let p = load(&html, &s.url("/"));
    assert_eq!(p.errors().len(), 1);
    assert!(p.errors()[0].contains("text/html"), "{:?}", p.errors());
}

#[test]
fn nomodule_and_unknown_types_do_not_run() {
    let mut p = load(
        "<script nomodule>(globalThis.log ||= []).push('nomodule')</script>\
         <script type='application/json'>{\"a\":1}</script>\
         <script type='text/template'>log.push('tpl')</script>\
         <script>(globalThis.log ||= []).push('ok')</script>",
        "http://example.test/",
    );
    assert_eq!(log(&mut p), r#"["ok"]"#);
}

#[test]
fn current_script_is_set_during_execution() {
    let mut p = load(
        "<script id='me'>globalThis.out = document.currentScript && document.currentScript.id;\
         globalThis.log=[]</script>\
         <script>log.push(String(document.currentScript && document.currentScript.id))</script>",
        "http://example.test/",
    );
    let out = p.engine().eval("t", "out", B).unwrap();
    assert_eq!(out, serde_json::json!("me"));
    // The second script has no id, so currentScript.id is the empty string.
    assert_eq!(log(&mut p), r#"[""]"#);
}

#[test]
fn inner_html_scripts_do_not_run_but_appended_scripts_do() {
    let mut p = load(
        "<div id='d'></div><script>globalThis.log=[];\
         document.getElementById('d').innerHTML='<script>log.push(\"inner\")<\\/script>';\
         const s=document.createElement('script');s.textContent='log.push(\"dyn\")';\
         document.body.appendChild(s);</script>",
        "http://example.test/",
    );
    // The appended script runs once the page picks it up.
    p.run_new_scripts().unwrap();
    assert_eq!(log(&mut p), r#"["dyn"]"#);
}

#[test]
fn scripts_can_be_disabled() {
    let p = Page::load(
        "<script>throw 1</script><p>x</p>",
        "http://example.test/",
        PageOptions {
            run_scripts: false,
            ..opts()
        },
    )
    .unwrap();
    assert_eq!(p.scripts_run(), 0);
    assert!(p.errors().is_empty());
}

#[test]
fn wait_until_domcontentloaded_skips_async_and_load() {
    let (_rt, s) = serve(site);
    let html = format!(
        "<script async src='{}'></script>\
         <script>(globalThis.log ||= []).push('inline');\
         window.addEventListener('load',()=>log.push('load'));</script>",
        s.url("/a.js")
    );
    let mut p = Page::load(
        &html,
        &s.url("/"),
        PageOptions {
            wait_until: eleven_js::WaitUntil::DomContentLoaded,
            ..opts()
        },
    )
    .unwrap();
    assert_eq!(log(&mut p), r#"["inline"]"#);
}

#[test]
fn networkidle_runs_timers_and_reports_idle() {
    let mut p = Page::load(
        "<script>globalThis.log=[];setTimeout(()=>{log.push('t1');\
         setTimeout(()=>log.push('t2'),3000)},1000)</script>",
        "http://example.test/",
        PageOptions {
            wait_until: eleven_js::WaitUntil::NetworkIdle,
            ..opts()
        },
    )
    .unwrap();
    assert_eq!(log(&mut p), r#"["t1","t2"]"#);
    assert!(p.settle().unwrap());
}

#[test]
fn endless_interval_does_not_hang_networkidle() {
    let mut p = Page::load(
        "<script>globalThis.log=[];setInterval(()=>log.push(1),100)</script>",
        "http://example.test/",
        PageOptions {
            wait_until: eleven_js::WaitUntil::NetworkIdle,
            ..opts()
        },
    )
    .unwrap();
    assert!(!p.settle().unwrap());
}

#[test]
fn exhausted_phase_budget_skips_remaining_scripts() {
    let mut p = Page::load(
        "<script>globalThis.log=['a']</script><script>log.push('b')</script>",
        "http://example.test/",
        PageOptions {
            phase_budget: Duration::ZERO,
            ..opts()
        },
    )
    .unwrap();
    assert_eq!(log(&mut p), "[]");
    assert!(p.errors().iter().any(|e| e.contains("phase budget")));
}

#[test]
fn inline_style_and_html_interfaces() {
    let mut p = load(
        "<input id='i'><div id='d' style='color: red'></div><script>\
         const d=document.getElementById('d'), i=document.getElementById('i');\
         d.style.backgroundColor='blue'; d.style.setProperty('margin','0');\
         globalThis.log=[d.style.color, d.style.backgroundColor, d.getAttribute('style'),\
           'WebkitAnimation' in d.style, i instanceof HTMLInputElement,\
           d instanceof HTMLInputElement, d instanceof HTMLElement];\
         d.style.color=''; log.push(d.style.cssText);</script>",
        "http://example.test/",
    );
    assert_eq!(
        log(&mut p),
        r#"["red","blue","color: red; background-color: blue; margin: 0;",false,true,false,true,"background-color: blue; margin: 0;"]"#
    );
}
