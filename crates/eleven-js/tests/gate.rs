//! Robustness gate at page level: hostile pages must not hang or crash the
//! worker, and later scripts and the DOM must stay usable.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use eleven_js::{Page, PageOptions, WaitUntil};

const B: Duration = Duration::from_secs(10);

fn opts() -> PageOptions {
    PageOptions {
        script_budget: Duration::from_millis(300),
        phase_budget: Duration::from_secs(20),
        ..PageOptions::default()
    }
}

fn load(html: &str) -> Page {
    Page::load(html, "http://example.test/", opts()).unwrap()
}

fn log(p: &mut Page) -> String {
    p.engine()
        .eval("t", "JSON.stringify(globalThis.log || [])", B)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn infinite_inline_script_does_not_block_later_scripts() {
    let started = Instant::now();
    let mut p = load(
        "<script>globalThis.log=['before'];while(true){}</script>\
         <script>log.push('after')</script>",
    );
    assert_eq!(log(&mut p), r#"["before","after"]"#);
    assert_eq!(p.errors().len(), 1, "{:?}", p.errors());
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn infinite_module_is_terminated_and_page_continues() {
    let mut p = load(
        "<script type='module'>while(true){}</script>\
         <script>globalThis.log=['classic']</script>",
    );
    assert_eq!(log(&mut p), r#"["classic"]"#);
    assert_eq!(p.errors().len(), 1, "{:?}", p.errors());
}

#[test]
fn infinite_timer_and_listener_are_contained() {
    let mut p = Page::load(
        "<script>globalThis.log=[];\
         setTimeout(()=>{while(true){}},10);\
         setTimeout(()=>log.push('second'),20);\
         document.addEventListener('DOMContentLoaded',()=>{log.push('dcl')});</script>",
        "http://example.test/",
        PageOptions {
            wait_until: WaitUntil::NetworkIdle,
            ..opts()
        },
    )
    .unwrap();
    assert_eq!(log(&mut p), r#"["dcl","second"]"#);
}

#[test]
fn infinite_promise_chain_is_terminated() {
    let mut p = load(
        "<script>globalThis.log=[];\
         (function spin(){ Promise.resolve().then(spin); })();</script>\
         <script>log.push('next')</script>",
    );
    assert_eq!(log(&mut p), r#"["next"]"#);
}

#[test]
fn cyclic_reparent_from_a_page_script_throws_and_dom_survives() {
    let mut p = load(
        "<div id='a'><div id='b'><div id='c'></div></div></div>\
         <script>globalThis.log=[];\
         const a=document.getElementById('a'), c=document.getElementById('c');\
         try { c.appendChild(a); log.push('no-error'); }\
         catch(e){ log.push(e.name); }\
         try { a.insertBefore(a, c); log.push('no-error'); }\
         catch(e){ log.push(e.name); }\
         log.push(String(a.contains(c)));</script>",
    );
    assert_eq!(
        log(&mut p),
        r#"["HierarchyRequestError","HierarchyRequestError","true"]"#
    );
    let html = p.with_dom(|d| d.outer_html(d.document())).unwrap();
    assert!(html.contains("<div id=\"a\"><div id=\"b\"><div id=\"c\"></div></div></div>"));
}

#[test]
fn stale_node_handles_fail_cleanly() {
    let mut p = load(
        "<div id='host'></div><script>globalThis.log=[];\
         const host=document.getElementById('host');\
         const n=document.createElement('p'); host.appendChild(n);\
         host.innerHTML='';\
         try { n.textContent='x'; log.push('ok'); } catch(e){ log.push('threw'); }\
         log.push('alive');</script>",
    );
    let l = log(&mut p);
    assert!(l.ends_with(r#""alive"]"#), "{l}");
    assert!(p.errors().is_empty(), "{:?}", p.errors());
}

#[test]
fn deeply_nested_markup_is_flattened_then_truncated_quickly() {
    // Content after the cut-off is dropped; the part before it still runs.
    let html = format!(
        "<script>globalThis.log=['ran']</script>{}<script>log.push('late')</script>{}",
        "<div>".repeat(50_000),
        "</div>".repeat(50_000)
    );
    let started = Instant::now();
    let mut p = load(&html);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(log(&mut p), r#"["ran"]"#);
    // The tree is still walkable: the document serializes without overflow.
    let len = p.with_dom(|d| d.outer_html(d.document()).len()).unwrap();
    assert!(len > 0);
}

#[test]
fn memory_bomb_hits_heap_limit_and_page_continues() {
    let mut p = load(
        "<script>globalThis.log=[];const a=[];while(true){a.push(new Array(1e6).fill(1))}</script>\
         <script>log.push('after')</script>",
    );
    assert_eq!(log(&mut p), r#"["after"]"#);
    assert_eq!(p.errors().len(), 1, "{:?}", p.errors());
}

#[test]
fn throwing_everywhere_never_aborts_the_load() {
    let mut p = load(
        "<script>globalThis.log=[];throw 1</script>\
         <script>null.x</script>\
         <script type='module'>throw new Error('m')</script>\
         <script>JSON.parse('{')</script>\
         <script>log.push('end')</script>",
    );
    assert_eq!(log(&mut p), r#"["end"]"#);
    assert_eq!(p.errors().len(), 4, "{:?}", p.errors());
}

#[test]
fn page_scripts_cannot_reach_the_op_table() {
    let mut p = load(
        "<script>globalThis.log=[typeof Deno, typeof __bootstrap,\
         Object.getOwnPropertyNames(globalThis).filter(n=>/deno|^op_|bootstrap|__test/i.test(n)).length];\
         try { log.push(typeof globalThis.Deno?.core) } catch(e){ log.push('threw') }\
         try { log.push(typeof fetch, typeof XMLHttpRequest, typeof document.cookie) } catch(e){ log.push('threw') }</script>",
    );
    assert_eq!(
        log(&mut p),
        r#"["undefined","undefined",0,"undefined","function","function","string"]"#
    );
}
