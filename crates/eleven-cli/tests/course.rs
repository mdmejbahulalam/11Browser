#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Obstacle course: a local, offline, deterministic suite of capability and
//! speed stages served from fixtures, run through the real CLI. It must stay
//! at 100%. In a `stealth` build it runs a second time with `--stealth`.

use std::process::Command;
use std::time::{Duration, Instant};

use test_support::{Req, Resp, Server};

const BIN: &str = env!("CARGO_BIN_EXE_11browser");

fn big_page() -> String {
    let mut s = String::from("<!doctype html><ul>");
    for i in 0..5000 {
        s.push_str(&format!("<li class=i data-n={i}>item {i}</li>"));
    }
    s.push_str("</ul>");
    s
}

fn site(r: &Req) -> Resp {
    let js = |body: &str| Resp::new(200, body.to_owned()).header("Content-Type", "text/javascript");
    match r.path.as_str() {
        "/hello" => Resp::html("<h1>Hello</h1><p id=p>para</p>"),
        "/inline" => Resp::html(
            "<div id=x></div><script>document.getElementById('x').textContent='built'</script>",
        ),
        "/external" => Resp::html("<script src=/a.js></script>"),
        "/a.js" => js("window.v = 42;"),
        "/order" => Resp::html(
            "<script>window.log=['a']</script><script defer src=/d.js></script>\
             <script async src=/e.js></script><script>window.log.push('b')</script>",
        ),
        "/d.js" => js("window.log.push('defer')"),
        "/e.js" => js("window.log.push('async')"),
        "/r1" => Resp::redirect(302, "/r2"),
        "/r2" => Resp::redirect(301, "/hello"),
        "/cookie" => Resp::html("<p>c</p>").header("Set-Cookie", "sid=abc; Path=/"),
        "/cookie-echo" => Resp::new(200, r.header("cookie").unwrap_or("none").to_owned()),
        "/cookie-rt" => Resp::html(
            "<script>document.cookie='k=v';fetch('/cookie-echo').then(r=>r.text()).then(t=>window.__r=t)</script>",
        ),
        "/data.json" => {
            Resp::new(200, "{\"n\":7,\"s\":[1,2]}").header("Content-Type", "application/json")
        }
        "/fetch-json" => Resp::html(
            "<script>fetch('/data.json').then(r=>r.json()).then(j=>window.__r=j.n+j.s.length)</script>",
        ),
        "/echo" => Resp::new(200, [r.method.as_bytes(), b":", &r.body].concat()),
        "/fetch-post" => Resp::html(
            "<script>fetch('/echo',{method:'POST',body:'payload'}).then(r=>r.text()).then(t=>window.__r=t)</script>",
        ),
        "/xhr" => Resp::html(
            "<script>var x=new XMLHttpRequest();x.open('GET','/data.json');x.onload=function(){window.__r=x.status+':'+JSON.parse(x.responseText).n};x.send()</script>",
        ),
        "/xhr-sync" => Resp::html(
            "<script>var x=new XMLHttpRequest();try{x.open('GET','/data.json',false);x.send();window.__r='allowed'}catch(e){window.__r=e.name}</script>",
        ),
        "/m.js" => js("export const a = 21; export default 'dflt';"),
        "/module" => Resp::html(
            "<script type=module>import d, {a} from '/m.js'; window.__r = a*2 + d</script>",
        ),
        "/dynimport" => Resp::html("<script>import('/m.js').then(m=>window.__r=m.a)</script>"),
        "/storage" => Resp::html(
            "<script>localStorage.setItem('a','1');sessionStorage.setItem('b','2');\
             window.__r=localStorage.getItem('a')+sessionStorage.getItem('b')+localStorage.length</script>",
        ),
        "/timers" => Resp::html(
            "<script>window.o=[];setTimeout(()=>o.push('t10'),10);setTimeout(()=>o.push('t0'),0);\
             Promise.resolve().then(()=>o.push('micro'));o.push('sync');setTimeout(()=>window.__r=o.join(),20)</script>",
        ),
        "/mutation" => Resp::html(
            "<div id=t></div><script>var t=document.getElementById('t'),n=0;new MutationObserver(m=>{n+=m.length;window.__r='m'+n}).observe(t,{childList:true});\
             t.appendChild(document.createElement('b'));t.appendChild(document.createElement('i'))</script>",
        ),
        "/events" => Resp::html(
            "<div id=o><span id=i></span></div><script>var o=document.getElementById('o'),i=document.getElementById('i'),l=[];o.addEventListener('ping',e=>l.push('o'+e.detail));\
             i.addEventListener('ping',e=>l.push('i'+e.detail));i.dispatchEvent(new CustomEvent('ping',{bubbles:true,detail:5}));window.__r=l.join()</script>",
        ),
        "/form" => Resp::html(
            "<form id=f action=/echo method=post><input name=q value='a b'><input type=checkbox name=c checked>\
             <select name=s><option value=1>one<option value=2 selected>two</select></form>",
        ),
        "/select" => Resp::html(
            "<div class=a><p class='b c'>1</p><p>2</p></div><div class=a><p class=b>3</p></div>",
        ),
        "/template" => Resp::html(
            "<template id=t><li>x</li><li>y</li></template><ul id=u></ul>\
             <script>var t=document.getElementById('t'),u=document.getElementById('u');u.appendChild(t.content.cloneNode(true));u.insertAdjacentHTML('beforeend','<li>z</li>')</script>",
        ),
        "/shadow" => Resp::html(
            "<div id=h></div><script>var s=document.getElementById('h').attachShadow({mode:'open'});s.innerHTML='<p class=in>deep</p>';\
             window.__r=s.querySelector('.in').textContent+(document.querySelector('.in')===null)</script>",
        ),
        "/named" => Resp::html(
            "<div id=zz></div><script>window.__r=(zz===document.getElementById('zz'))+','+(window.zz!==undefined)+','+new KeyboardEvent('keydown',{key:'a'}).key+','+(typeof nothere)</script>",
        ),
        "/iframe" => Resp::html(
            "<iframe id=f srcdoc='<p id=q>framed</p>'></iframe><script>window.__r=document.getElementById('f').contentDocument.getElementById('q').textContent+','+new DOMParser().parseFromString('<title>T</title><b>x</b>','text/html').title</script>",
        ),
        "/frame-src" => Resp::html("<iframe id=f src='/framed'></iframe>"),
        "/framed" => Resp::html("<p id=w>from src</p>"),
        "/url" => Resp::html(
            "<script>var u=new URL('../x/y?a=1&b=2#h','http://e.test/p/q/r');var p=new URLSearchParams(u.search);\
             window.__r=u.href+'|'+p.get('b')+'|'+u.hash</script>",
        ),
        "/encoding" => Resp::html(
            "<script>var b=new TextEncoder().encode('h\u{e9}');window.__r=btoa('hi')+atob('aGk=')+b.length+crypto.getRandomValues(new Uint8Array(4)).length</script>",
        ),
        "/style" => Resp::html(
            "<style>.k{color:red}#e{display:none}</style><p id=e class='k z' data-foo-bar=7>t</p>\
             <script>var e=document.getElementById('e');e.classList.add('n');e.classList.remove('z');e.dataset.baz='q';var cs=getComputedStyle(e);\
             window.__r=e.className+'|'+e.dataset.fooBar+'|'+e.getAttribute('data-baz')+'|'+e.classList.contains('k')+'|'+cs.display+'|'+cs.color+'|'+getComputedStyle(document.body).display</script>",
        ),
        "/errors" => Resp::html(
            "<script>throw new Error('boom')</script><script>window.after='ran'</script>",
        ),
        "/abort" => Resp::html(
            "<script>var c=new AbortController();c.abort();fetch('/data.json',{signal:c.signal}).catch(e=>window.__r=e.name)</script>",
        ),
        "/big" => Resp::html(&big_page()),
        "/links" => Resp::html("<a href='/hello'>one</a> <a href='https://ext.test/x'>two</a>"),
        "/pic" => Resp::html(
            "<body style='margin:0'><div style='width:50px;height:50px;background:#0a0'></div>",
        ),
        _ => Resp::new(404, "nope"),
    }
}

/// One stage: its fixture path, an expression read after the page settled,
/// and the exact expected output.
struct Stage {
    name: &'static str,
    path: &'static str,
    js: &'static str,
    want: &'static str,
}

const fn st(name: &'static str, path: &'static str, js: &'static str, want: &'static str) -> Stage {
    Stage {
        name,
        path,
        js,
        want,
    }
}

fn stages() -> Vec<Stage> {
    #[allow(unused_mut)]
    let v = vec![
        st("static-dom", "/hello", "document.querySelector('h1').textContent", "Hello"),
        st("inline-script", "/inline", "document.getElementById('x').textContent", "built"),
        st("external-script", "/external", "String(window.v)", "42"),
        st("script-order", "/order", "window.log.join()", "a,b,defer,async"),
        st("redirect-chain", "/r1", "location.pathname", "/hello"),
        st("cookie-set", "/cookie", "document.cookie", "sid=abc"),
        st("cookie-roundtrip", "/cookie-rt", "window.__r", "k=v"),
        st("fetch-json", "/fetch-json", "String(window.__r)", "9"),
        st("fetch-post", "/fetch-post", "window.__r", "POST:payload"),
        st("xhr-async", "/xhr", "window.__r", "200:7"),
        st("xhr-sync-rejected", "/xhr-sync", "window.__r", "NotSupportedError"),
        st("es-module", "/module", "String(window.__r)", "42dflt"),
        st("dynamic-import", "/dynimport", "String(window.__r)", "21"),
        st("storage", "/storage", "window.__r", "121"),
        st("timers-and-microtasks", "/timers", "window.__r", "sync,micro,t0,t10"),
        st("mutation-observer", "/mutation", "window.__r", "m2"),
        st("event-bubbling", "/events", "window.__r", "i5,o5"),
        st(
            "form-data",
            "/form",
            "Array.from(new FormData(document.getElementById('f')).entries()).join('|')",
            "q,a b|c,on|s,2",
        ),
        st(
            "selectors",
            "/select",
            "document.querySelectorAll('div.a > p.b').length+','+document.querySelectorAll('p:not(.b)').length",
            "2,1",
        ),
        st(
            "template-and-html",
            "/template",
            "document.getElementById('u').innerHTML",
            "<li>x</li><li>y</li><li>z</li>",
        ),
        st("shadow-dom", "/shadow", "window.__r", "deeptrue"),
        st("named-access-and-ui-events", "/named", "window.__r", "true,true,a,undefined"),
        st("iframe-srcdoc-and-domparser", "/iframe", "window.__r", "framed,T"),
        st(
            "iframe-src",
            "/frame-src",
            "document.getElementById('f').contentDocument.getElementById('w').textContent",
            "from src",
        ),
        st("url-apis", "/url", "window.__r", "http://e.test/p/x/y?a=1&b=2#h|2|#h"),
        st("encoding-crypto", "/encoding", "window.__r", "aGk=hi34"),
        st("style-and-dataset", "/style", "window.__r", "k n|7|q|true|none|rgb(255, 0, 0)|block"),
        st("error-isolation", "/errors", "window.after", "ran"),
        st("abort-fetch", "/abort", "window.__r", "AbortError"),
    ];
    v
}

fn run_cli(args: &[&str], extra: &[&str]) -> std::process::Output {
    Command::new(BIN)
        .args(["--allow-private-network"])
        .args(extra)
        .args(args)
        .output()
        .unwrap()
}

fn course(extra: &[&str]) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let s = rt.block_on(Server::start(site));
    let mut failures = Vec::new();
    let mut count = 0;
    for stage in stages() {
        count += 1;
        let o = run_cli(
            &[
                "fetch",
                "--wait-until",
                "networkidle",
                "--eval",
                stage.js,
                &s.url(stage.path),
            ],
            extra,
        );
        let got = String::from_utf8_lossy(&o.stdout).trim().to_owned();
        if got != stage.want {
            failures.push(format!(
                "{}: want {:?}, got {:?} {}",
                stage.name,
                stage.want,
                got,
                String::from_utf8_lossy(&o.stderr).trim()
            ));
        }
    }
    // Dumps and tools.
    let mut check = |name: &str, ok: bool, detail: String| {
        count += 1;
        if !ok {
            failures.push(format!("{name}: {detail}"));
        }
    };
    let o = run_cli(&["fetch", "-q", "--dump", "links", &s.url("/links")], extra);
    let t = String::from_utf8_lossy(&o.stdout).into_owned();
    check(
        "dump-links",
        t.contains("/hello") && t.contains("https://ext.test/x"),
        t,
    );
    let o = run_cli(
        &["fetch", "-q", "--dump", "markdown", &s.url("/hello")],
        extra,
    );
    let t = String::from_utf8_lossy(&o.stdout).into_owned();
    check("dump-markdown", t.contains("# Hello"), t);
    let o = run_cli(
        &["fetch", "-q", "--dump", "cookies", &s.url("/cookie")],
        extra,
    );
    let t = String::from_utf8_lossy(&o.stdout).into_owned();
    check("dump-cookies", t.contains("sid"), t);
    let o = run_cli(
        &[
            "scrape",
            "--concurrency",
            "3",
            &s.url("/hello"),
            &s.url("/links"),
            &s.url("/hello"),
        ],
        extra,
    );
    let t = String::from_utf8_lossy(&o.stdout).into_owned();
    check(
        "scrape-order",
        o.status.success() && t.matches("\"status\": 200").count() == 3,
        t,
    );
    // Speed: 5000 elements parsed and queried inside a generous budget.
    let start = Instant::now();
    let o = run_cli(
        &[
            "fetch",
            "-q",
            "--eval",
            "document.querySelectorAll('li.i[data-n]').length",
            &s.url("/big"),
        ],
        extra,
    );
    let t = String::from_utf8_lossy(&o.stdout).trim().to_owned();
    check(
        "speed-big-page",
        t == "5000" && start.elapsed() < Duration::from_secs(10),
        format!("{t} in {:?}", start.elapsed()),
    );
    #[cfg(feature = "render")]
    {
        let out = std::env::temp_dir().join(format!("11b-course-{}.png", std::process::id()));
        let o = run_cli(
            &[
                "fetch",
                "-q",
                "--screenshot",
                out.to_str().unwrap(),
                &s.url("/pic"),
            ],
            extra,
        );
        let bytes = std::fs::read(&out).unwrap_or_default();
        let _ = std::fs::remove_file(&out);
        check(
            "screenshot",
            o.status.success() && bytes.starts_with(&[0x89, b'P', b'N', b'G']) && bytes.len() > 100,
            String::from_utf8_lossy(&o.stderr).into_owned(),
        );
    }
    assert!(
        failures.is_empty(),
        "{} of {count} stages failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn obstacle_course_passes() {
    course(&[]);
}

#[cfg(feature = "stealth")]
#[test]
fn obstacle_course_passes_with_stealth() {
    course(&["--stealth", "--stealth-seed", "3"]);
}
