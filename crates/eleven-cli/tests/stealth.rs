#![cfg(feature = "stealth")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M7 gate: the identity a page sees (navigator, client hints) agrees with
//! what the server received (headers), the seed is deterministic, the
//! automation marker is masked, shims look native, and tracker lists block.

use std::process::Command;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use test_support::{Resp, Server};

const BIN: &str = env!("CARGO_BIN_EXE_11browser");

type Seen = Arc<Mutex<Vec<(String, String, String, String)>>>;

fn probe(seed: &str, url: &str, js: &str, extra: &[&str]) -> std::process::Output {
    Command::new(BIN)
        .args([
            "--allow-private-network",
            "--stealth",
            "--stealth-seed",
            seed,
        ])
        .args(extra)
        .args(["fetch", "-q", "--eval", js, url])
        .output()
        .unwrap()
}

const JS: &str = "JSON.stringify({ua: navigator.userAgent, wd: navigator.webdriver, \
  brands: navigator.userAgentData.brands, mobile: navigator.userAgentData.mobile, \
  platform: navigator.userAgentData.platform, navPlatform: navigator.platform, \
  lang: navigator.languages, cores: navigator.hardwareConcurrency, \
  screen: [screen.width, screen.height], \
  native: Function.prototype.toString.call(navigator.userAgentData.getHighEntropyValues), \
  ts: Function.prototype.toString.call(Function.prototype.toString)})";

#[tokio::test]
async fn page_identity_matches_request_headers_and_is_deterministic() {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let s = Server::start(move |r| {
        log.lock().unwrap().push((
            r.header("user-agent").unwrap_or("").to_owned(),
            r.header("sec-ch-ua").unwrap_or("").to_owned(),
            r.header("sec-ch-ua-platform").unwrap_or("").to_owned(),
            r.header("accept-language").unwrap_or("").to_owned(),
        ));
        Resp::html("<p>hi</p>")
    })
    .await;
    let url = s.url("/");
    let (u1, u2) = (url.clone(), url.clone());
    let a = tokio::task::spawn_blocking(move || probe("5", &u1, JS, &[]))
        .await
        .unwrap();
    let b = tokio::task::spawn_blocking(move || probe("5", &u2, JS, &[]))
        .await
        .unwrap();
    assert!(a.status.success(), "{}", String::from_utf8_lossy(&a.stderr));
    assert_eq!(a.stdout, b.stdout, "same seed, same identity");
    let v: Value = serde_json::from_str(
        String::from_utf8_lossy(&a.stdout)
            .trim()
            .trim_matches('"')
            .replace("\\\"", "\"")
            .as_str(),
    )
    .or_else(|_| serde_json::from_slice(&a.stdout))
    .unwrap();
    let v = if v.is_string() {
        serde_json::from_str(v.as_str().unwrap()).unwrap()
    } else {
        v
    };
    assert_eq!(v["wd"], false);
    assert_eq!(v["mobile"], false);
    assert_eq!(v["platform"], "Windows");
    assert_eq!(v["navPlatform"], "Win32");
    assert_eq!(v["lang"][0], "en-US");
    // The request the page was fetched with carries the same identity.
    let first = seen.lock().unwrap()[0].clone();
    assert_eq!(first.0, v["ua"].as_str().unwrap());
    assert_eq!(first.2, "\"Windows\"");
    assert_eq!(first.3, "en-US,en;q=0.9");
    let expect = v["brands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            format!(
                "\"{}\";v=\"{}\"",
                b["brand"].as_str().unwrap(),
                b["version"].as_str().unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        first.1, expect,
        "Sec-CH-UA must equal navigator.userAgentData.brands"
    );
    assert!(v["ua"].as_str().unwrap().contains("Chrome/140.0.0.0"));
    // Shims print like built-ins.
    assert!(
        v["native"].as_str().unwrap().contains("[native code]"),
        "{}",
        v["native"]
    );
    assert!(v["ts"].as_str().unwrap().contains("[native code]"));
}

#[tokio::test]
async fn seeds_vary_the_identity_and_tracker_lists_block() {
    let s = Server::start(|_| Resp::html("<p>hi</p>")).await;
    let url = s.url("/");
    let js = "navigator.hardwareConcurrency + ',' + screen.width + ',' + navigator.userAgentData.brands[0].brand";
    let mut seen = std::collections::HashSet::new();
    for seed in 0..12u32 {
        let (u, seed) = (url.clone(), seed.to_string());
        let o = tokio::task::spawn_blocking(move || probe(&seed, &u, js, &[]))
            .await
            .unwrap();
        assert!(o.status.success());
        seen.insert(o.stdout);
    }
    assert!(seen.len() > 1, "seeds must change the identity");

    let list = std::env::temp_dir().join(format!("11b-trackers-{}.txt", std::process::id()));
    std::fs::write(&list, "# test list\n127.0.0.1\n").unwrap();
    let l = list.to_str().unwrap().to_owned();
    let o = tokio::task::spawn_blocking(move || probe("1", &url, "1", &["--tracker-list", &l]))
        .await
        .unwrap();
    let _ = std::fs::remove_file(&list);
    assert!(!o.status.success(), "a listed host must be refused");
    assert!(String::from_utf8_lossy(&o.stderr)
        .to_lowercase()
        .contains("block"));
}

#[tokio::test(flavor = "multi_thread")]
async fn timezone_is_pinned_to_utc_whatever_the_machine_uses() {
    let s = Server::start(|_| Resp::html("<p>hi</p>")).await;
    let out = probe(
        "5",
        &s.url("/"),
        "Intl.DateTimeFormat().resolvedOptions().timeZone + '|' + new Date(2020, 5, 1, 12).getTimezoneOffset() + '|' + new Date(2020, 5, 1, 12).getHours() + '|' + new Date(0).toString().slice(0, 33)",
        &[],
    );
    let t = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        t.trim(),
        "UTC|0|12|Thu Jan 01 1970 00:00:00 GMT+0000",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
