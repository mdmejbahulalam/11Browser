#![allow(clippy::unwrap_used, clippy::expect_used)]

use eleven_mcp::{BrowserConfig, BrowserTools, Server};
use serde_json::{json, Value};
use test_support::{Req, Resp, Server as Web};

fn body_of(r: &Req) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

fn site(r: &Req) -> Resp {
    let (path, query) = r.path.split_once('?').unwrap_or((r.path.as_str(), ""));
    let signed_in = r.header("cookie").is_some_and(|c| c.contains("sid=ok"));
    match (r.method.as_str(), path) {
        ("GET", "/login") => Resp::html(
            "<title>Login</title><h1>Sign in</h1>\
             <form id='f' method='post' action='/login'>\
               <label for='u'>Username</label><input id='u' name='user'>\
               <label for='p'>Password</label><input id='p' name='pass' type='password'>\
               <input type='hidden' name='csrf' value='t0k'>\
               <button type='submit' name='go' value='1'>Log in</button>\
             </form>",
        ),
        ("POST", "/login") => {
            let b = body_of(r);
            if b.contains("user=ada") && b.contains("pass=p%40ss+word") && b.contains("csrf=t0k") && b.contains("go=1") {
                Resp::redirect(302, "/home").header("Set-Cookie", "sid=ok; Path=/")
            } else {
                Resp::html(&format!("<title>Login</title><p>Invalid credentials</p><pre>{b}</pre>"))
            }
        }
        ("GET", "/home") if signed_in => Resp::html("<title>Home</title><p>Welcome ada</p>"),
        ("GET", "/home") => Resp::redirect(302, "/login"),
        ("GET", "/search") => Resp::html(&format!("<title>Search</title><p>query:{query}</p>")),
        ("GET", "/find") => Resp::html(
            "<title>Find</title><form action='/search'><input name='q' aria-label='Query'>\
             <input name='lang' type='hidden' value='en'></form>",
        ),
        ("GET", "/nav") => Resp::html(
            "<title>Nav</title><a href='/home'>Home link</a>\
             <button onclick=\"location.href='/search?q=js'\">Jump</button>\
             <button id='later' onclick=\"setTimeout(function(){location.href='/search?q=later'}, 50)\">Later</button>",
        ),
        ("GET", "/widgets") => Resp::html(
            "<title>Widgets</title><p id='state'>idle</p>\
             <label><input type='checkbox' id='c' onchange=\"document.getElementById('state').textContent='checked='+this.checked\"> Agree</label>\
             <select id='s' aria-label='Colour' onchange=\"document.getElementById('state').textContent='colour='+this.value\">\
               <option value='r'>Red</option><option value='g'>Green</option></select>\
             <input id='t' aria-label='Text' onkeydown=\"window.keys=(window.keys||'')+event.key\">\
             <button id='d' disabled>Off</button>\
             <button id='slow' onclick=\"setTimeout(function(){document.getElementById('state').textContent='Loaded'}, 800)\">Load</button>\
             <div id='box'></div>",
        ),
        _ => Resp::new(404, "nope"),
    }
}

struct Fixture {
    _rt: tokio::runtime::Runtime,
    web: Web,
}

fn fixture() -> Fixture {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let web = rt.block_on(Web::start(site));
    Fixture { _rt: rt, web }
}

fn server() -> Server<BrowserTools> {
    let tools = BrowserTools::new(BrowserConfig {
        allow_private_network: true,
        ..BrowserConfig::default()
    })
    .unwrap();
    let mut s = Server::new(tools);
    let r = rpc(
        &mut s,
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
    );
    assert!(r["result"].is_object());
    s
}

fn rpc(s: &mut Server<BrowserTools>, msg: Value) -> Value {
    serde_json::from_str(&s.handle_line(&msg.to_string()).unwrap()).unwrap()
}

fn tool(s: &mut Server<BrowserTools>, name: &str, args: Value) -> (bool, String) {
    let r = rpc(
        s,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}),
    );
    assert!(r.get("error").is_none(), "{r}");
    (
        r["result"]["isError"].as_bool().unwrap(),
        r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
}

fn ok(s: &mut Server<BrowserTools>, name: &str, args: Value) -> String {
    let (err, text) = tool(s, name, args);
    assert!(!err, "{name} failed: {text}");
    text
}

fn code(text: &str) -> String {
    let v: Value = serde_json::from_str(text).unwrap();
    v["code"].as_str().unwrap().to_owned()
}

/// The ref of the first snapshot element line containing `needle`.
fn ref_of(s: &mut Server<BrowserTools>, needle: &str) -> String {
    let snap = ok(s, "browser_snapshot", json!({}));
    let line = snap
        .lines()
        .find(|l| l.starts_with("- [") && l.contains(needle))
        .unwrap_or_else(|| panic!("no element with {needle:?} in:\n{snap}"));
    line[3..line.find(']').unwrap()].to_owned()
}

fn eval(s: &mut Server<BrowserTools>, e: &str) -> String {
    ok(s, "browser_evaluate", json!({ "expression": e }))
}

#[test]
fn lists_the_action_tools() {
    let mut s = server();
    let r = rpc(
        &mut s,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    );
    let names: Vec<&str> = r["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for n in [
        "browser_click",
        "browser_fill",
        "browser_type",
        "browser_press_key",
        "browser_select_option",
        "browser_wait_for",
    ] {
        assert!(names.contains(&n), "{n} missing from {names:?}");
    }
}

#[test]
fn login_form_posts_follows_the_redirect_and_keeps_the_cookie() {
    let f = fixture();
    let mut s = server();
    ok(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/home") }),
    );
    // Not signed in: /home redirected to /login.
    assert_eq!(eval(&mut s, "location.pathname"), "\"/login\"");

    let user = ref_of(&mut s, "\"Username\"");
    let pass = ref_of(&mut s, "\"Password\"");
    let go = ref_of(&mut s, "\"Log in\"");
    let t = ok(
        &mut s,
        "browser_fill",
        json!({ "ref": user, "value": "ada" }),
    );
    assert!(t.contains("Filled") && t.contains("Page:"), "{t}");
    ok(
        &mut s,
        "browser_type",
        json!({ "ref": pass, "text": "p@ss word" }),
    );
    assert_eq!(
        eval(&mut s, "document.getElementById('p').value"),
        "\"p@ss word\""
    );

    let t = ok(&mut s, "browser_click", json!({ "ref": go }));
    assert!(t.contains("Navigated to") && t.contains("/home"), "{t}");
    assert!(t.contains("Title: Home"), "{t}");
    let snap = ok(&mut s, "browser_snapshot", json!({}));
    assert!(snap.contains("Welcome ada"), "{snap}");
    assert_eq!(eval(&mut s, "document.cookie"), "\"sid=ok\"");

    // The old page's refs are gone.
    let (err, text) = tool(&mut s, "browser_click", json!({ "ref": go }));
    assert!(err);
    assert_eq!(code(&text), "stale_ref");
}

#[test]
fn wrong_credentials_stay_on_the_login_page() {
    let f = fixture();
    let mut s = server();
    ok(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/login") }),
    );
    let user = ref_of(&mut s, "\"Username\"");
    ok(
        &mut s,
        "browser_fill",
        json!({ "ref": user, "value": "mallory" }),
    );
    let go = ref_of(&mut s, "\"Log in\"");
    let t = ok(&mut s, "browser_click", json!({ "ref": go }));
    assert!(t.contains("Navigated to") && t.contains("/login"), "{t}");
    let snap = ok(&mut s, "browser_snapshot", json!({}));
    assert!(snap.contains("Invalid credentials"), "{snap}");
    assert_eq!(eval(&mut s, "document.cookie"), "\"\"");
}

#[test]
fn enter_in_a_get_form_submits_the_query() {
    let f = fixture();
    let mut s = server();
    ok(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/find") }),
    );
    let q = ref_of(&mut s, "\"Query\"");
    let t = ok(
        &mut s,
        "browser_type",
        json!({ "ref": q, "text": "hello & world", "submit": true }),
    );
    assert!(t.contains("/search?q=hello+%26+world&lang=en"), "{t}");
    let snap = ok(&mut s, "browser_snapshot", json!({}));
    assert!(snap.contains("query:q=hello+%26+world&lang=en"), "{snap}");
}

#[test]
fn press_key_enter_without_ref_uses_the_focused_field() {
    let f = fixture();
    let mut s = server();
    ok(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/find") }),
    );
    let q = ref_of(&mut s, "\"Query\"");
    ok(&mut s, "browser_fill", json!({ "ref": q, "value": "rust" }));
    let t = ok(&mut s, "browser_press_key", json!({ "key": "Enter" }));
    assert!(t.contains("/search?q=rust&lang=en"), "{t}");
}

#[test]
fn links_and_script_navigation_are_followed() {
    let f = fixture();
    let mut s = server();
    ok(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/nav") }),
    );
    let link = ref_of(&mut s, "\"Home link\"");
    let t = ok(&mut s, "browser_click", json!({ "ref": link }));
    assert!(t.contains("Navigated to") && t.contains("/login"), "{t}"); // /home bounces to /login

    ok(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/nav") }),
    );
    let jump = ref_of(&mut s, "\"Jump\"");
    let t = ok(&mut s, "browser_click", json!({ "ref": jump }));
    assert!(t.contains("/search?q=js"), "{t}");

    // A navigation scheduled by a timer is followed once the page settles.
    ok(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/nav") }),
    );
    let later = ref_of(&mut s, "\"Later\"");
    let t = ok(&mut s, "browser_click", json!({ "ref": later }));
    assert!(t.contains("/search?q=later"), "{t}");
}

#[test]
fn checkbox_select_and_keys_fire_page_events() {
    let f = fixture();
    let mut s = server();
    ok(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/widgets") }),
    );
    let c = ref_of(&mut s, "checkbox");
    ok(&mut s, "browser_click", json!({ "ref": c }));
    assert_eq!(
        eval(&mut s, "document.getElementById('state').textContent"),
        "\"checked=true\""
    );
    ok(&mut s, "browser_click", json!({ "ref": c }));
    assert_eq!(
        eval(&mut s, "document.getElementById('state').textContent"),
        "\"checked=false\""
    );

    let sel = ref_of(&mut s, "\"Colour\"");
    let t = ok(
        &mut s,
        "browser_select_option",
        json!({ "ref": sel, "values": ["Green"] }),
    );
    assert!(t.contains("Selected"), "{t}");
    assert_eq!(
        eval(&mut s, "document.getElementById('state').textContent"),
        "\"colour=g\""
    );
    let snap = ok(&mut s, "browser_snapshot", json!({}));
    assert!(
        snap.contains("g=\"Green\"*") && !snap.contains("r=\"Red\"*"),
        "{snap}"
    );

    let txt = ref_of(&mut s, "\"Text\"");
    ok(&mut s, "browser_type", json!({ "ref": txt, "text": "ab" }));
    ok(
        &mut s,
        "browser_press_key",
        json!({ "ref": txt, "key": "Backspace" }),
    );
    assert_eq!(eval(&mut s, "window.keys"), "\"abBackspace\"");
    assert_eq!(eval(&mut s, "document.getElementById('t').value"), "\"a\"");
}

#[test]
fn wait_for_text_appearing_and_timing_out() {
    let f = fixture();
    let mut s = server();
    ok(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/widgets") }),
    );
    let slow = ref_of(&mut s, "\"Load\"");
    ok(&mut s, "browser_click", json!({ "ref": slow }));
    let t = ok(&mut s, "browser_wait_for", json!({ "text": "Loaded" }));
    assert!(t.contains("Wait condition met"), "{t}");
    ok(&mut s, "browser_wait_for", json!({ "textGone": "idle" }));
    ok(&mut s, "browser_wait_for", json!({ "time": 2 }));

    let (err, text) = tool(
        &mut s,
        "browser_wait_for",
        json!({ "text": "never appears", "timeout": 1 }),
    );
    assert!(err);
    assert_eq!(code(&text), "wait_timeout");
}

#[test]
fn action_errors_are_structured() {
    let f = fixture();
    let mut s = server();
    let (err, text) = tool(&mut s, "browser_click", json!({ "ref": "e1" }));
    assert!(err);
    assert_eq!(code(&text), "no_page");

    ok(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/widgets") }),
    );
    let (err, text) = tool(&mut s, "browser_click", json!({ "ref": "e999" }));
    assert!(err);
    assert_eq!(code(&text), "stale_ref");

    let off = ref_of(&mut s, "\"Off\"");
    let (err, text) = tool(&mut s, "browser_click", json!({ "ref": off }));
    assert!(err);
    assert_eq!(code(&text), "element_disabled");

    let c = ref_of(&mut s, "checkbox");
    let (err, text) = tool(&mut s, "browser_fill", json!({ "ref": c, "value": "x" }));
    assert!(err);
    assert_eq!(code(&text), "wrong_element_type");

    let sel = ref_of(&mut s, "\"Colour\"");
    let (err, text) = tool(
        &mut s,
        "browser_select_option",
        json!({ "ref": sel, "values": ["Blue"] }),
    );
    assert!(err);
    assert_eq!(code(&text), "option_not_found");
    assert!(text.contains("Red"), "{text}");

    for (name, args) in [
        ("browser_click", json!({})),
        ("browser_click", json!({ "ref": "nope" })),
        ("browser_fill", json!({ "ref": "e1" })),
        (
            "browser_type",
            json!({ "ref": "e1", "text": "x", "submit": "yes" }),
        ),
        ("browser_press_key", json!({ "key": "" })),
        (
            "browser_select_option",
            json!({ "ref": "e1", "values": [] }),
        ),
        ("browser_wait_for", json!({})),
        ("browser_wait_for", json!({ "time": 99 })),
    ] {
        let (err, text) = tool(&mut s, name, args);
        assert!(err, "{name}");
        assert_eq!(code(&text), "invalid_argument", "{name}: {text}");
    }
}
