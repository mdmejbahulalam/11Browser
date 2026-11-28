#![allow(clippy::unwrap_used, clippy::expect_used)]
use eleven_browser::{Browser, Error};
use test_support::{Resp, Server};

#[test]
fn page_loads_runs_scripts_and_queries() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let s = rt.block_on(Server::start(|r| match r.path.as_str() {
        "/" => Resp::html(
            "<title>T</title><p id=a class=k>x</p><a href='/n'>go</a>\
             <script>document.getElementById('a').textContent='built'</script>",
        ),
        _ => Resp::new(404, "nope"),
    }));
    let b = Browser::new().allow_private_network(true);
    let mut p = b.new_page().unwrap();
    assert_eq!(p.goto(&s.url("/")).unwrap().status, 200);
    assert_eq!(p.title(), Some("T"));
    assert_eq!(p.eval("1+1").unwrap(), 2);
    assert_eq!(p.select("p.k").unwrap()[0].text, "built");
    assert_eq!(p.select("p.k").unwrap()[0].attr("id"), Some("a"));
    assert_eq!(p.links().unwrap(), vec![s.url("/n")]);
    assert!(p.content().unwrap().contains("built"));
    assert!(matches!(
        p.eval("throw new Error('x')"),
        Err(Error::Script(_))
    ));
}

#[test]
fn private_targets_are_blocked_by_default() {
    let b = Browser::new();
    let mut p = b.new_page().unwrap();
    assert!(p.goto("http://127.0.0.1:1/").is_err());
}

#[test]
fn page_actions_click_fill_type_select_press_and_errors() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let s = rt.block_on(Server::start(|r| match r.path.as_str() {
        "/" => Resp::html(
            "<a id=go href='/next'>go</a><form action='/echo' method=get>\
             <input name=q id=q><input name=t id=t><select name=s id=s><option value=1>one<option value=2>two</select>\
             </form><button id=dis disabled>x</button>",
        ),
        "/next" => Resp::html("<title>Next</title><p>arrived</p>"),
        p if p.starts_with("/echo") => Resp::html(&format!("<title>Echo</title><p>{p}</p>")),
        _ => Resp::new(404, "nope"),
    }));
    let mut p = Browser::new()
        .allow_private_network(true)
        .new_page()
        .unwrap();
    p.goto(&s.url("/")).unwrap();
    p.fill("#q", "a b").unwrap();
    p.type_text("#t", "xy").unwrap();
    p.select_option("#s", "two").unwrap();
    assert_eq!(p.eval("document.getElementById('q').value").unwrap(), "a b");
    assert_eq!(p.eval("document.getElementById('t').value").unwrap(), "xy");
    assert_eq!(p.eval("document.getElementById('s').value").unwrap(), "2");
    p.press("#q", "Enter").unwrap();
    assert_eq!(p.title(), Some("Echo"));
    assert!(p.text().unwrap().contains("q=a+b"), "{}", p.text().unwrap());
    p.goto(&s.url("/")).unwrap();
    p.click("#go").unwrap();
    assert_eq!(p.title(), Some("Next"));
    p.goto(&s.url("/")).unwrap();
    assert!(matches!(p.click("#nope"), Err(Error::Action(_))));
    assert!(matches!(p.click("#dis"), Err(Error::Action(_))));
    assert!(matches!(p.fill("#s", "x"), Err(Error::Action(_))));
}

#[cfg(feature = "render")]
#[test]
fn screenshot_returns_a_png() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let s = rt.block_on(Server::start(|_| {
        Resp::html(
            "<body style='margin:0'><div style='width:50px;height:50px;background:#0a0'></div>",
        )
    }));
    let mut p = Browser::new()
        .allow_private_network(true)
        .new_page()
        .unwrap();
    p.goto(&s.url("/")).unwrap();
    let png = p.screenshot(false).unwrap();
    assert_eq!(&png[..4], &[0x89, b'P', b'N', b'G']);
}
