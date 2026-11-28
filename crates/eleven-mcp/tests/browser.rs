#![allow(clippy::unwrap_used, clippy::expect_used)]

use eleven_mcp::{BrowserConfig, BrowserTools, Server};
use serde_json::{json, Value};
use test_support::{Req, Resp, Server as Web};

fn site(r: &Req) -> Resp {
    match r.path.as_str() {
        "/" => Resp::html(
            "<title>Home</title><h1 id='h'>hello</h1>\
             <script>window.x = 41; console.log('boot');</script>",
        )
        .header("Set-Cookie", "sid=abc; Path=/"),
        "/who" => Resp::html(&format!("<p>{}</p>", r.header("cookie").unwrap_or("none"))),
        "/form" => Resp::html(
            "<title>Form</title><h1>Sign in</h1><p>Welcome back.</p>\
             <a href='/about'>About us</a>\
             <label for='em'>Email</label><input id='em' name='email' value='a@b.c'>\
             <label>Remember <input type='checkbox' id='rm' checked></label>\
             <select id='co' aria-label='Country'>\
               <option value='us'>United States</option><option value='bd' selected>Bangladesh</option>\
             </select>\
             <input type='hidden' name='csrf' value='secret'>\
             <div style='display: none'><button>Ghost</button>invisible text</div>\
             <button id='go' disabled>Sign in</button>\
             <script>var hiddenScript = 'not text';</script><style>.x{}</style>",
        ),
        "/other" => Resp::html("<title>Other</title><button>Only</button>"),
        "/broken" => Resp::html("<title>B</title><script>throw new Error('boom')</script>"),
        _ => Resp::new(404, "nope"),
    }
}

/// A web server on its own runtime, kept alive while the test thread (which
/// is not inside any runtime) drives the MCP server.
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

fn server(private: bool) -> Server<BrowserTools> {
    let tools = BrowserTools::new(BrowserConfig {
        allow_private_network: private,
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

/// Call a tool; returns `(is_error, text)`.
fn tool(s: &mut Server<BrowserTools>, name: &str, args: Value) -> (bool, String) {
    let r = rpc(
        s,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
               "params":{"name":name,"arguments":args}}),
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

fn code(text: &str) -> String {
    let v: Value = serde_json::from_str(text).unwrap();
    v["code"].as_str().unwrap().to_owned()
}

#[test]
fn lists_the_tools_with_schemas() {
    let mut s = server(true);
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
    assert_eq!(
        names,
        [
            "browser_navigate",
            "browser_snapshot",
            "browser_evaluate",
            "browser_click",
            "browser_fill",
            "browser_type",
            "browser_press_key",
            "browser_select_option",
            "browser_wait_for",
            "browser_console_messages",
            "browser_network_requests",
            "browser_screenshot",
            "browser_pdf",
            "browser_close"
        ]
    );
    let (err, text) = tool(&mut s, "browser_pdf", json!({}));
    assert!(err);
    assert_eq!(code(&text), "no_page");
    let (err, text) = tool(&mut s, "browser_screenshot", json!({}));
    assert!(err);
    assert_eq!(code(&text), "no_page");
    for t in r["result"]["tools"].as_array().unwrap() {
        assert_eq!(t["inputSchema"]["type"], "object");
    }
}

#[test]
fn navigate_then_evaluate() {
    let f = fixture();
    let mut s = server(true);
    let (err, text) = tool(&mut s, "browser_navigate", json!({ "url": f.web.url("/") }));
    assert!(!err, "{text}");
    assert!(
        text.contains("Status: 200") && text.contains("Title: Home"),
        "{text}"
    );

    let eval = |s: &mut Server<BrowserTools>, e: &str| {
        tool(s, "browser_evaluate", json!({ "expression": e }))
    };
    assert_eq!(eval(&mut s, "document.title"), (false, "\"Home\"".into()));
    assert_eq!(eval(&mut s, "window.x + 1"), (false, "42".into()));
    assert_eq!(
        eval(&mut s, "Promise.resolve({a: [1, 'b']})"),
        (false, r#"{"a":[1,"b"]}"#.into())
    );
    assert_eq!(eval(&mut s, "undefined"), (false, "undefined".into()));
    assert_eq!(eval(&mut s, "null"), (false, "null".into()));
    assert_eq!(eval(&mut s, "0/0"), (false, "NaN".into()));

    let (err, text) = eval(&mut s, "(() => { throw new Error('nope') })()");
    assert!(err);
    assert_eq!(code(&text), "evaluation_failed");
    assert!(text.contains("nope"), "{text}");
    let (err, text) = eval(&mut s, "this is not js");
    assert!(err);
    assert_eq!(code(&text), "evaluation_failed");

    // A script error during load is reported, and the page still works.
    let (err, text) = tool(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/broken") }),
    );
    assert!(!err);
    assert!(
        text.contains("Script errors: 1") && text.contains("boom"),
        "{text}"
    );
}

#[test]
fn evaluate_needs_a_page_and_arguments_are_checked() {
    let mut s = server(true);
    let (err, text) = tool(&mut s, "browser_evaluate", json!({ "expression": "1" }));
    assert!(err);
    assert_eq!(code(&text), "no_page");
    for (name, args) in [
        ("browser_navigate", json!({})),
        ("browser_navigate", json!({ "url": 5 })),
        ("browser_evaluate", json!({})),
    ] {
        let (err, text) = tool(&mut s, name, args);
        assert!(err);
        assert_eq!(code(&text), "invalid_argument");
    }
}

#[test]
fn private_addresses_are_blocked_by_default_and_bad_urls_fail_cleanly() {
    let f = fixture();
    let mut s = server(false);
    let (err, text) = tool(&mut s, "browser_navigate", json!({ "url": f.web.url("/") }));
    assert!(err);
    assert_eq!(code(&text), "blocked_by_policy");
    assert!(text.contains("--allow-private-network"));

    for url in ["file:///etc/passwd", "not a url", "ftp://example.com/"] {
        let (err, text) = tool(&mut s, "browser_navigate", json!({ "url": url }));
        assert!(err, "{url}");
        assert_eq!(code(&text), "navigation_failed", "{url}");
    }
    // A failed navigation leaves no page to evaluate in.
    let (err, text) = tool(&mut s, "browser_evaluate", json!({ "expression": "1" }));
    assert!(err);
    assert_eq!(code(&text), "no_page");
}

#[test]
fn close_discards_the_page_and_cookies() {
    let f = fixture();
    let mut s = server(true);
    tool(&mut s, "browser_navigate", json!({ "url": f.web.url("/") }));
    tool(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/who") }),
    );
    let (_, who) = tool(
        &mut s,
        "browser_evaluate",
        json!({ "expression": "document.querySelector('p').textContent" }),
    );
    assert_eq!(who, "\"sid=abc\"");

    let (err, text) = tool(&mut s, "browser_close", json!({}));
    assert!(!err);
    assert_eq!(text, "Browser closed");
    let (err, text) = tool(&mut s, "browser_evaluate", json!({ "expression": "1" }));
    assert!(err);
    assert_eq!(code(&text), "no_page");

    // A fresh session has no cookies.
    tool(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/who") }),
    );
    let (_, who) = tool(
        &mut s,
        "browser_evaluate",
        json!({ "expression": "document.querySelector('p').textContent" }),
    );
    assert_eq!(who, "\"none\"");
    assert_eq!(tool(&mut s, "browser_close", json!({})).1, "Browser closed");
    assert_eq!(
        tool(&mut s, "browser_close", json!({})).1,
        "Nothing was open"
    );
}

/// The ref of the first element line containing `needle`.
fn ref_of(snapshot: &str, needle: &str) -> String {
    let line = snapshot
        .lines()
        .find(|l| l.starts_with("- [") && l.contains(needle))
        .unwrap_or_else(|| panic!("no element line with {needle}:\n{snapshot}"));
    line[3..line.find(']').unwrap()].to_owned()
}

fn snap(s: &mut Server<BrowserTools>, args: Value) -> (bool, String) {
    tool(s, "browser_snapshot", args)
}

#[test]
fn snapshot_describes_text_and_interactive_elements() {
    let f = fixture();
    let mut s = server(true);
    tool(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/form") }),
    );
    let (err, text) = snap(&mut s, json!({}));
    assert!(!err, "{text}");

    assert!(
        text.starts_with(&format!("URL: {}\nTitle: Form\n", f.web.url("/form"))),
        "{text}"
    );
    let (page_text, elements) = text.split_once("\n\nElements:\n").unwrap();
    // Readable text: no script, style or hidden content.
    assert!(
        page_text.contains("Sign in") && page_text.contains("Welcome back."),
        "{text}"
    );
    assert!(
        !page_text.contains("not text") && !page_text.contains("invisible"),
        "{text}"
    );
    assert!(!page_text.contains(".x{}"), "{text}");

    assert!(
        elements.contains(r#"link "About us" href="/about""#),
        "{text}"
    );
    assert!(
        elements.contains(r#"textbox "Email" type=text value="a@b.c""#),
        "{text}"
    );
    assert!(
        elements.contains(r#"checkbox "Remember" type=checkbox checked"#),
        "{text}"
    );
    assert!(
        elements.contains(r#"combobox "Country" options=[us="United States", bd="Bangladesh"*]"#),
        "{text}"
    );
    assert!(elements.contains(r#"button "Sign in" disabled"#), "{text}");
    assert!(
        !elements.contains("Ghost") && !elements.contains("csrf"),
        "{text}"
    );

    // Refs are unique, and stay with their element across snapshots.
    let refs: Vec<String> = elements
        .lines()
        .filter(|l| l.starts_with("- ["))
        .map(|l| l[3..l.find(']').unwrap()].to_owned())
        .collect();
    assert_eq!(refs.len(), 5);
    let mut uniq = refs.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), 5);
    let (_, again) = snap(&mut s, json!({}));
    assert_eq!(ref_of(&again, "Email"), ref_of(&text, "Email"));

    // Changes show up in the next snapshot.
    tool(
        &mut s,
        "browser_evaluate",
        json!({ "expression": "document.getElementById('em').value = 'new@x.y'" }),
    );
    let (_, changed) = snap(&mut s, json!({}));
    assert!(changed.contains(r#"value="new@x.y""#), "{changed}");
}

#[test]
fn scoped_snapshot_and_stale_refs() {
    let f = fixture();
    let mut s = server(true);
    let (err, text) = snap(&mut s, json!({}));
    assert!(err);
    assert_eq!(code(&text), "no_page");

    tool(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/form") }),
    );
    let (_, full) = snap(&mut s, json!({}));
    let select = ref_of(&full, "Country");
    let email = ref_of(&full, "Email");

    // Scoped to one element: only that element is listed.
    let (err, scoped) = snap(&mut s, json!({ "ref": select }));
    assert!(!err, "{scoped}");
    assert!(scoped.contains(&format!("Scope: {select}\n")), "{scoped}");
    assert!(
        scoped.contains("Country") && !scoped.contains("Email"),
        "{scoped}"
    );

    // Malformed and unknown refs.
    for bad in [json!("x1"), json!(7), json!("e")] {
        let (err, text) = snap(&mut s, json!({ "ref": bad }));
        assert!(err);
        assert_eq!(code(&text), "invalid_argument");
    }
    let (err, text) = snap(&mut s, json!({ "ref": "e99999" }));
    assert!(err);
    assert_eq!(code(&text), "stale_ref");
    assert!(text.contains("browser_snapshot"));

    // A removed element's ref goes stale; the others still work.
    tool(
        &mut s,
        "browser_evaluate",
        json!({ "expression": "document.getElementById('em').remove()" }),
    );
    let (err, text) = snap(&mut s, json!({ "ref": email }));
    assert!(err);
    assert_eq!(code(&text), "stale_ref");
    assert!(!snap(&mut s, json!({ "ref": select })).0);

    // After navigation every old ref is stale and numbers are not reused.
    let before: u32 = select[1..].parse().unwrap();
    tool(
        &mut s,
        "browser_navigate",
        json!({ "url": f.web.url("/other") }),
    );
    let (err, text) = snap(&mut s, json!({ "ref": select }));
    assert!(err);
    assert_eq!(code(&text), "stale_ref");
    let (_, other) = snap(&mut s, json!({}));
    let only: u32 = ref_of(&other, "Only")[1..].parse().unwrap();
    assert!(only > before, "{only} should be above {before}");
}

#[cfg(feature = "render")]
#[test]
fn screenshot_returns_a_png_image() {
    let fx = fixture();
    let mut s = server(true);
    let (err, _) = tool(
        &mut s,
        "browser_navigate",
        json!({"url": fx.web.url("/form")}),
    );
    assert!(!err);
    let r = rpc(
        &mut s,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
               "params":{"name":"browser_screenshot","arguments":{"fullPage":true}}}),
    );
    assert_eq!(r["result"]["isError"], false, "{r}");
    let img = &r["result"]["content"][1];
    assert_eq!(img["type"], "image");
    assert_eq!(img["mimeType"], "image/png");
    let data = img["data"].as_str().unwrap();
    // base64 of the PNG signature
    assert!(
        data.starts_with("iVBORw0KGgo"),
        "{}",
        &data[..20.min(data.len())]
    );
}
