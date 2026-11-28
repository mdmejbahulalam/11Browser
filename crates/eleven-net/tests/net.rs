#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use eleven_net::{Client, CookieJar, NetError, Policy, Request};
use test_support::{Resp, Server};
use url::Url;

fn open() -> Client {
    Client::builder()
        .policy(Policy::permissive())
        .build()
        .unwrap()
}

#[tokio::test]
async fn fetches_html_and_decodes_text() {
    let s = Server::start(|_| Resp::html("<p>héllo</p>")).await;
    let r = open().get(&s.url("/")).await.unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.text(), "<p>héllo</p>");
    assert_eq!(r.content_type(), Some("text/html; charset=utf-8"));
}

#[tokio::test]
async fn gzip_is_decoded() {
    let s = Server::start(|_| Resp::html("<b>zipped</b>").gzip()).await;
    let r = open().get(&s.url("/")).await.unwrap();
    assert_eq!(r.text(), "<b>zipped</b>");
}

#[tokio::test]
async fn latin1_charset_header_is_honored() {
    let s = Server::start(|_| {
        Resp::new(200, b"caf\xe9".to_vec()).header("Content-Type", "text/html; charset=iso-8859-1")
    })
    .await;
    let r = open().get(&s.url("/")).await.unwrap();
    assert_eq!(r.text(), "café");
    assert_eq!(r.body, b"caf\xe9"); // raw bytes untouched
}

#[tokio::test]
async fn follows_redirect_chain_with_relative_locations() {
    let s = Server::start(|r| match r.path.as_str() {
        "/a" => Resp::redirect(301, "/b"),
        "/b" => Resp::redirect(302, "c?x=1"),
        "/c?x=1" => Resp::html("done"),
        _ => Resp::new(404, ""),
    })
    .await;
    let r = open().get(&s.url("/a")).await.unwrap();
    assert_eq!(r.text(), "done");
    assert_eq!(r.url.path(), "/c");
    assert_eq!(r.url.query(), Some("x=1"));
    let hops: Vec<&str> = r.redirects.iter().map(|u| u.path()).collect();
    assert_eq!(hops, ["/a", "/b"]);
}

#[tokio::test]
async fn redirect_loop_is_cut_off() {
    let s = Server::start(|_| Resp::redirect(302, "/")).await;
    let c = Client::builder()
        .policy(Policy::permissive())
        .max_redirects(5)
        .build()
        .unwrap();
    assert!(matches!(
        c.get(&s.url("/")).await,
        Err(NetError::TooManyRedirects(5))
    ));
}

fn post(url: Url) -> Request {
    Request {
        method: reqwest::Method::POST,
        url,
        headers: vec![("Content-Type".into(), "text/plain".into())],
        body: Some(b"payload".to_vec()),
    }
}

#[tokio::test]
async fn post_302_becomes_get_and_307_keeps_method_and_body() {
    let s = Server::start(|r| match r.path.as_str() {
        "/to302" => Resp::redirect(302, "/echo"),
        "/to307" => Resp::redirect(307, "/echo"),
        "/echo" => Resp::html(&format!(
            "{} {}",
            r.method,
            String::from_utf8_lossy(&r.body)
        )),
        _ => Resp::new(404, ""),
    })
    .await;
    let c = open();
    let r = c
        .send(post(Url::parse(&s.url("/to302")).unwrap()))
        .await
        .unwrap();
    assert_eq!(r.text(), "GET ");
    let r = c
        .send(post(Url::parse(&s.url("/to307")).unwrap()))
        .await
        .unwrap();
    assert_eq!(r.text(), "POST payload");
}

#[tokio::test]
async fn cookies_set_on_redirect_are_sent_on_next_hop_and_later() {
    let s = Server::start(|r| match r.path.as_str() {
        "/login" => Resp::redirect(302, "/home")
            .header("Set-Cookie", "sid=abc123; Path=/; HttpOnly")
            .header("Set-Cookie", "scoped=1; Path=/admin"),
        "/home" | "/admin/x" | "/other" => Resp::html(r.header("cookie").unwrap_or("none")),
        _ => Resp::new(404, ""),
    })
    .await;
    let c = open();
    let r = c.get(&s.url("/login")).await.unwrap();
    assert_eq!(r.text(), "sid=abc123"); // sent on the redirect hop itself
    assert_eq!(c.get(&s.url("/other")).await.unwrap().text(), "sid=abc123");
    assert_eq!(
        c.get(&s.url("/admin/x")).await.unwrap().text(),
        "scoped=1; sid=abc123"
    );
    assert_eq!(c.cookie_jar().len(), 2);
}

#[tokio::test]
async fn shared_jar_between_clients() {
    let s = Server::start(|r| match r.path.as_str() {
        "/set" => Resp::html("ok").header("Set-Cookie", "k=v"),
        _ => Resp::html(r.header("cookie").unwrap_or("none")),
    })
    .await;
    let jar = Arc::new(CookieJar::new());
    let mk = || {
        Client::builder()
            .policy(Policy::permissive())
            .cookie_jar(jar.clone())
            .build()
            .unwrap()
    };
    mk().get(&s.url("/set")).await.unwrap();
    assert_eq!(mk().get(&s.url("/get")).await.unwrap().text(), "k=v");
}

#[tokio::test]
async fn body_cap_applies_to_plain_and_decompressed_bodies() {
    let s = Server::start(|r| match r.path.as_str() {
        "/big" => Resp::new(200, vec![b'a'; 10_000]),
        "/bomb" => Resp::new(200, vec![0u8; 5_000_000]).gzip(), // tiny on the wire
        _ => Resp::new(200, "small"),
    })
    .await;
    let c = Client::builder()
        .policy(Policy::permissive())
        .max_body(1000)
        .build()
        .unwrap();
    assert!(matches!(
        c.get(&s.url("/big")).await,
        Err(NetError::BodyTooLarge { limit: 1000 })
    ));
    assert!(matches!(
        c.get(&s.url("/bomb")).await,
        Err(NetError::BodyTooLarge { .. })
    ));
    assert_eq!(c.get(&s.url("/small")).await.unwrap().body, b"small");
}

#[tokio::test]
async fn http_proxy_receives_absolute_form_requests() {
    let proxy = Server::start(|r| Resp::html(&format!("via proxy: {} {}", r.method, r.path))).await;
    let c = Client::builder()
        .policy(Policy::permissive())
        .proxy(format!("http://127.0.0.1:{}", proxy.addr.port()))
        .build()
        .unwrap();
    let r = c.get("http://example.test/page").await.unwrap();
    assert_eq!(r.text(), "via proxy: GET http://example.test/page");
}

#[tokio::test]
async fn invalid_proxy_is_rejected_at_build() {
    let err = Client::builder()
        .proxy("::not a url::")
        .build()
        .err()
        .unwrap();
    assert!(matches!(err, NetError::InvalidProxy(_)), "{err}");
}

// ---- SSRF on the real client path ----------------------------------------

#[tokio::test]
async fn default_policy_blocks_loopback_even_when_a_server_is_there() {
    let s = Server::start(|_| Resp::html("secret")).await;
    let c = Client::builder().build().unwrap();
    let err = c.get(&s.url("/")).await.unwrap_err();
    assert!(matches!(err, NetError::Ssrf(_)), "{err}");
}

#[tokio::test]
async fn default_policy_blocks_special_targets() {
    let c = Client::builder().build().unwrap();
    for u in [
        "http://localhost/",
        "http://anything.localhost/",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://2130706433/",
        "http://10.0.0.1/",
        "file:///C:/Windows/win.ini",
        "ftp://example.com/",
    ] {
        let err = c.get(u).await.unwrap_err();
        assert!(matches!(err, NetError::Ssrf(_)), "{u}: {err}");
    }
}

#[tokio::test]
async fn invalid_urls_are_errors() {
    assert!(matches!(
        open().get("not a url").await,
        Err(NetError::Url(_))
    ));
}
