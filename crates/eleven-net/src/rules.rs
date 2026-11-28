//! Per-client request rules set by an embedder (for example over CDP):
//! blocked URL patterns, extra headers and a User-Agent override. They are
//! applied to every hop of every request, inside the SSRF-checked client, so
//! a rule can add restrictions but never bypass the network policy.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use url::Url;

use crate::client::Request;
use crate::Method;

const MAX_PATTERNS: usize = 1000;
const MAX_HEADERS: usize = 100;

/// Changes an interceptor wants applied to a request it lets through. The
/// changed request is still SSRF-checked.
#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub url: Option<Url>,
    pub method: Option<Method>,
    pub headers: Option<Vec<(String, String)>>,
    pub body: Option<Vec<u8>>,
}

/// What an interceptor decided for one request.
#[derive(Debug)]
pub enum Decision {
    /// Send the request (optionally changed).
    Continue(Overrides),
    /// Answer without touching the network.
    Fulfill {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// Fail the request; the string is a CDP-style error reason.
    Fail(String),
}

/// Hook consulted before every request hop, after the embedder's rules and
/// before the SSRF check of the (possibly rewritten) URL.
pub trait Interceptor: Send + Sync {
    fn intercept<'a>(
        &'a self,
        req: &'a Request,
        document: bool,
    ) -> Pin<Box<dyn Future<Output = Decision> + Send + 'a>>;
}

/// One request hop seen by the client, kept when capture is on.
#[derive(Debug, Clone)]
pub struct NetEntry {
    pub method: String,
    pub url: String,
    pub document: bool,
    /// Response status, or `None` when the request failed.
    pub status: Option<u16>,
    pub error: Option<String>,
}

const MAX_LOG: usize = 1000;

#[derive(Default)]
struct Inner {
    capture: bool,
    log: std::collections::VecDeque<NetEntry>,
    blocked: Vec<String>,
    extra_headers: Vec<(String, String)>,
    user_agent: Option<String>,
    interceptor: Option<Arc<dyn Interceptor>>,
}

#[derive(Default)]
pub struct RequestRules {
    inner: Mutex<Inner>,
    document: AtomicBool,
}

impl std::fmt::Debug for RequestRules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RequestRules")
    }
}

/// `*` matches any run of characters (including none); everything else
/// matches literally.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    glob(pattern, text)
}

fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

impl RequestRules {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Replace the blocked URL patterns. Extra patterns beyond the cap are
    /// ignored.
    pub fn set_blocked(&self, patterns: Vec<String>) {
        self.lock().blocked = patterns.into_iter().take(MAX_PATTERNS).collect();
    }

    pub fn set_extra_headers(&self, headers: Vec<(String, String)>) {
        self.lock().extra_headers = headers.into_iter().take(MAX_HEADERS).collect();
    }

    pub fn set_user_agent(&self, ua: Option<String>) {
        self.lock().user_agent = ua.filter(|u| !u.is_empty());
    }

    /// Keep a capped log of request hops (off by default).
    pub fn set_capture(&self, on: bool) {
        self.lock().capture = on;
    }

    pub(crate) fn record(
        &self,
        method: &Method,
        url: &Url,
        status: Option<u16>,
        error: Option<String>,
    ) {
        let document = self.is_document();
        let mut g = self.lock();
        if !g.capture {
            return;
        }
        if g.log.len() >= MAX_LOG {
            g.log.pop_front();
        }
        g.log.push_back(NetEntry {
            method: method.to_string(),
            url: url.to_string(),
            document,
            status,
            error,
        });
    }

    /// Entries captured since the last call.
    pub fn take_log(&self) -> Vec<NetEntry> {
        self.lock().log.drain(..).collect()
    }

    pub fn set_interceptor(&self, i: Option<Arc<dyn Interceptor>>) {
        self.lock().interceptor = i;
    }

    pub fn interceptor(&self) -> Option<Arc<dyn Interceptor>> {
        self.lock().interceptor.clone()
    }

    /// Mark that requests made now are for a top-level document.
    pub fn set_document(&self, on: bool) {
        self.document.store(on, Ordering::Relaxed);
    }

    pub fn is_document(&self) -> bool {
        self.document.load(Ordering::Relaxed)
    }

    pub fn is_blocked(&self, url: &Url) -> bool {
        let inner = self.lock();
        inner.blocked.iter().any(|p| glob(p, url.as_str()))
    }

    /// Headers to add to a request that does not set them itself.
    pub fn headers_for(&self, existing: &[(String, String)]) -> Vec<(String, String)> {
        let inner = self.lock();
        let has = |n: &str| existing.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));
        let mut out: Vec<(String, String)> = inner
            .extra_headers
            .iter()
            .filter(|(k, _)| !has(k))
            .cloned()
            .collect();
        if let Some(ua) = &inner.user_agent {
            if !has("user-agent") {
                out.push(("user-agent".to_owned(), ua.clone()));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matches() {
        assert!(glob("*", "anything"));
        assert!(glob("*.png", "http://a/b.png"));
        assert!(!glob("*.png", "http://a/b.png?x"));
        assert!(glob("http://a/*/c", "http://a/b/c"));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("a*b*c", "aXXbYY"));
        assert!(glob("", ""));
        assert!(!glob("", "x"));
    }

    #[test]
    fn rules_apply() {
        let r = RequestRules::new();
        let u = Url::parse("http://h/ads/x.js").unwrap();
        assert!(!r.is_blocked(&u));
        r.set_blocked(vec!["*/ads/*".into()]);
        assert!(r.is_blocked(&u));
        r.set_extra_headers(vec![("X-A".into(), "1".into())]);
        r.set_user_agent(Some("UA".into()));
        let h = r.headers_for(&[("x-a".into(), "own".into())]);
        assert_eq!(h, vec![("user-agent".to_owned(), "UA".to_owned())]);
        assert_eq!(r.headers_for(&[]).len(), 2);
    }
}
