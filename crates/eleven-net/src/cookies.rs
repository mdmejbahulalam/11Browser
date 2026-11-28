//! Own cookie jar (RFC 6265, simplified).
//!
//! Deliberately small: no public-suffix list (a single-label `Domain` that is
//! not the request host is rejected instead), SameSite is stored but not
//! enforced. Time is passed in as unix seconds so behavior is testable.

use std::net::IpAddr;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use url::{Host, Url};

const MAX_COOKIE_BYTES: usize = 4096;
const MAX_COOKIES: usize = 3000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub host_only: bool,
    /// Unix seconds; `None` for a session cookie.
    pub expires: Option<i64>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: Option<String>,
    #[serde(default)]
    created: u64,
}

impl Cookie {
    /// A cookie set by the embedder (for example over CDP). `domain` must
    /// already be lowercase and without a leading dot.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        value: String,
        domain: String,
        path: String,
        host_only: bool,
        expires: Option<i64>,
        secure: bool,
        http_only: bool,
        same_site: Option<String>,
    ) -> Self {
        Self {
            name,
            value,
            domain,
            path,
            host_only,
            expires,
            secure,
            http_only,
            same_site,
            created: 0,
        }
    }

    fn expired(&self, now: i64) -> bool {
        self.expires.is_some_and(|e| e <= now)
    }
}

#[derive(Debug, Default)]
struct Inner {
    cookies: Vec<Cookie>,
    seq: u64,
}

#[derive(Debug, Default)]
pub struct CookieJar {
    inner: Mutex<Inner>,
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn domain_match(host: &str, domain: &str) -> bool {
    host == domain
        || (host.len() > domain.len()
            && host.ends_with(domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
            && host.parse::<IpAddr>().is_err())
}

fn path_match(req_path: &str, cookie_path: &str) -> bool {
    req_path == cookie_path
        || (req_path.starts_with(cookie_path)
            && (cookie_path.ends_with('/')
                || req_path.as_bytes().get(cookie_path.len()) == Some(&b'/')))
}

fn default_path(req_path: &str) -> String {
    match req_path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(i) => req_path[..i].to_owned(),
    }
}

fn host_of(url: &Url) -> Option<String> {
    match url.host()? {
        Host::Domain(d) => Some(d.to_ascii_lowercase()),
        Host::Ipv4(i) => Some(i.to_string()),
        Host::Ipv6(i) => Some(i.to_string()),
    }
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.lock().cookies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A poisoned jar still holds valid data.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Store one `Set-Cookie` header received from `url`. Returns whether the
    /// jar changed.
    pub fn set_from_header(&self, url: &Url, header: &str, now: i64) -> bool {
        let Some(host) = host_of(url) else {
            return false;
        };
        let mut parts = header.split(';');
        let Some((name, value)) = parts.next().and_then(|nv| nv.split_once('=')) else {
            return false;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() || name.len() + value.len() > MAX_COOKIE_BYTES {
            return false;
        }

        let mut domain_attr: Option<String> = None;
        let mut path_attr: Option<String> = None;
        let mut expires: Option<i64> = None;
        let mut max_age: Option<i64> = None;
        let (mut secure, mut http_only) = (false, false);
        let mut same_site = None;
        for attr in parts {
            let (k, v) = match attr.split_once('=') {
                Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim()),
                None => (attr.trim().to_ascii_lowercase(), ""),
            };
            match k.as_str() {
                "domain" => {
                    let d = v.trim_start_matches('.').to_ascii_lowercase();
                    if !d.is_empty() {
                        domain_attr = Some(d);
                    }
                }
                "path" if v.starts_with('/') => path_attr = Some(v.to_owned()),
                "expires" => {
                    expires = httpdate::parse_http_date(v)
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64);
                }
                "max-age" => max_age = v.parse::<i64>().ok(),
                "secure" => secure = true,
                "httponly" => http_only = true,
                "samesite" => same_site = Some(v.to_owned()),
                _ => {}
            }
        }

        let (domain, host_only) = match domain_attr {
            Some(d) => {
                let acceptable = domain_match(&host, &d) && (d.contains('.') || d == host);
                if !acceptable {
                    return false;
                }
                (d, false)
            }
            None => (host, true),
        };
        let path = path_attr.unwrap_or_else(|| default_path(url.path()));
        if secure && url.scheme() != "https" {
            return false;
        }
        if name.starts_with("__Secure-") && !secure {
            return false;
        }
        if name.starts_with("__Host-") && !(secure && host_only && path == "/") {
            return false;
        }

        // Max-Age beats Expires.
        let expires = match max_age {
            Some(secs) => Some(now.saturating_add(secs)),
            None => expires,
        };

        let mut inner = self.lock();
        let key = |c: &Cookie| c.name == name && c.domain == domain && c.path == path;
        let existing = inner.cookies.iter().position(key);
        if expires.is_some_and(|e| e <= now) {
            // Deletion.
            return match existing {
                Some(i) => {
                    inner.cookies.remove(i);
                    true
                }
                None => false,
            };
        }
        let created = match existing {
            Some(i) => inner.cookies.remove(i).created,
            None => {
                inner.seq += 1;
                inner.seq
            }
        };
        inner.cookies.push(Cookie {
            name: name.to_owned(),
            value: value.to_owned(),
            domain,
            path,
            host_only,
            expires,
            secure,
            http_only,
            same_site,
            created,
        });
        if inner.cookies.len() > MAX_COOKIES {
            // Evict the oldest.
            if let Some(i) = inner
                .cookies
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.created)
                .map(|(i, _)| i)
            {
                inner.cookies.remove(i);
            }
        }
        true
    }

    /// Store a cookie directly. An already expired cookie deletes its
    /// match. Returns false if the cookie is empty-named or too large.
    pub fn insert(&self, mut c: Cookie, now: i64) -> bool {
        if c.name.is_empty() || c.name.len() + c.value.len() > MAX_COOKIE_BYTES {
            return false;
        }
        let mut inner = self.lock();
        let existing = inner
            .cookies
            .iter()
            .position(|o| o.name == c.name && o.domain == c.domain && o.path == c.path);
        let created = match existing {
            Some(i) => inner.cookies.remove(i).created,
            None => {
                inner.seq += 1;
                inner.seq
            }
        };
        if c.expired(now) {
            return true;
        }
        c.created = created;
        inner.cookies.push(c);
        if inner.cookies.len() > MAX_COOKIES {
            if let Some(i) = inner
                .cookies
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.created)
                .map(|(i, _)| i)
            {
                inner.cookies.remove(i);
            }
        }
        true
    }

    /// Remove cookies called `name`, optionally only for one domain and
    /// path. Returns how many were removed.
    pub fn remove(&self, name: &str, domain: Option<&str>, path: Option<&str>) -> usize {
        let mut inner = self.lock();
        let before = inner.cookies.len();
        inner.cookies.retain(|c| {
            !(c.name == name
                && domain.is_none_or(|d| c.domain == d)
                && path.is_none_or(|p| c.path == p))
        });
        before - inner.cookies.len()
    }

    pub fn clear(&self) {
        self.lock().cookies.clear();
    }

    /// Cookies that should accompany a request to `url`.
    pub fn matching(&self, url: &Url, now: i64) -> Vec<Cookie> {
        let Some(host) = host_of(url) else {
            return Vec::new();
        };
        let https = matches!(url.scheme(), "https" | "wss");
        let mut inner = self.lock();
        inner.cookies.retain(|c| !c.expired(now));
        let mut out: Vec<Cookie> = inner
            .cookies
            .iter()
            .filter(|c| {
                let host_ok = if c.host_only {
                    host == c.domain
                } else {
                    domain_match(&host, &c.domain)
                };
                host_ok && path_match(url.path(), &c.path) && (!c.secure || https)
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            b.path
                .len()
                .cmp(&a.path.len())
                .then(a.created.cmp(&b.created))
        });
        out
    }

    /// Value for the `Cookie` request header, if any cookie applies.
    pub fn cookie_header(&self, url: &Url, now: i64) -> Option<String> {
        let cookies = self.matching(url, now);
        if cookies.is_empty() {
            return None;
        }
        Some(
            cookies
                .iter()
                .map(|c| format!("{}={}", c.name, c.value))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    /// Snapshot of all unexpired cookies.
    pub fn all(&self, now: i64) -> Vec<Cookie> {
        let mut v: Vec<Cookie> = self
            .lock()
            .cookies
            .iter()
            .filter(|c| !c.expired(now))
            .cloned()
            .collect();
        v.sort_by_key(|c| c.created);
        v
    }

    pub fn to_json(&self, now: i64) -> String {
        // Serializing plain data cannot fail.
        serde_json::to_string_pretty(&self.all(now)).unwrap_or_else(|_| "[]".to_owned())
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        let mut cookies: Vec<Cookie> = serde_json::from_str(json)?;
        for (i, c) in cookies.iter_mut().enumerate() {
            c.created = i as u64 + 1;
        }
        let seq = cookies.len() as u64;
        Ok(Self {
            inner: Mutex::new(Inner { cookies, seq }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn host_only_cookie_is_not_sent_to_subdomains() {
        let jar = CookieJar::new();
        assert!(jar.set_from_header(&u("https://example.com/"), "a=1", NOW));
        assert_eq!(
            jar.cookie_header(&u("https://example.com/x"), NOW)
                .as_deref(),
            Some("a=1")
        );
        assert_eq!(jar.cookie_header(&u("https://www.example.com/"), NOW), None);
    }

    #[test]
    fn domain_cookie_is_sent_to_subdomains() {
        let jar = CookieJar::new();
        assert!(jar.set_from_header(
            &u("https://www.example.com/"),
            "a=1; Domain=.example.com",
            NOW
        ));
        assert!(jar
            .cookie_header(&u("https://api.example.com/"), NOW)
            .is_some());
        assert!(jar.cookie_header(&u("https://example.com/"), NOW).is_some());
        assert!(jar
            .cookie_header(&u("https://notexample.com/"), NOW)
            .is_none());
    }

    #[test]
    fn rejects_foreign_and_public_suffix_domains() {
        let jar = CookieJar::new();
        assert!(!jar.set_from_header(&u("https://a.example.com/"), "a=1; Domain=other.com", NOW));
        assert!(!jar.set_from_header(&u("https://a.example.com/"), "a=1; Domain=com", NOW));
        assert!(!jar.set_from_header(
            &u("https://a.example.com/"),
            "a=1; Domain=b.example.com",
            NOW
        ));
        assert!(jar.is_empty());
    }

    #[test]
    fn ip_hosts_only_get_host_only_cookies() {
        let jar = CookieJar::new();
        assert!(jar.set_from_header(&u("http://127.0.0.1:8080/"), "a=1", NOW));
        assert!(jar.cookie_header(&u("http://127.0.0.1:9/"), NOW).is_some());
        assert!(!jar.set_from_header(&u("http://127.0.0.1/"), "b=1; Domain=0.0.1", NOW));
    }

    #[test]
    fn path_scoping_and_default_path() {
        let jar = CookieJar::new();
        jar.set_from_header(&u("https://e.com/a/b/page"), "d=1", NOW); // default path /a/b
        jar.set_from_header(&u("https://e.com/"), "p=1; Path=/x", NOW);
        assert!(jar
            .cookie_header(&u("https://e.com/a/b/c"), NOW)
            .unwrap()
            .contains("d=1"));
        assert!(jar.cookie_header(&u("https://e.com/a/bc"), NOW).is_none());
        assert!(jar
            .cookie_header(&u("https://e.com/x/y"), NOW)
            .unwrap()
            .contains("p=1"));
        assert!(jar.cookie_header(&u("https://e.com/xy"), NOW).is_none());
    }

    #[test]
    fn longer_paths_come_first() {
        let jar = CookieJar::new();
        jar.set_from_header(&u("https://e.com/"), "a=root; Path=/", NOW);
        jar.set_from_header(&u("https://e.com/"), "b=deep; Path=/x/y", NOW);
        assert_eq!(
            jar.cookie_header(&u("https://e.com/x/y/z"), NOW).as_deref(),
            Some("b=deep; a=root")
        );
    }

    #[test]
    fn secure_cookies_need_https() {
        let jar = CookieJar::new();
        assert!(!jar.set_from_header(&u("http://e.com/"), "a=1; Secure", NOW));
        assert!(jar.set_from_header(&u("https://e.com/"), "a=1; Secure", NOW));
        assert!(jar.cookie_header(&u("http://e.com/"), NOW).is_none());
        assert!(jar.cookie_header(&u("https://e.com/"), NOW).is_some());
    }

    #[test]
    fn prefixes_are_enforced() {
        let jar = CookieJar::new();
        assert!(!jar.set_from_header(&u("https://e.com/"), "__Secure-a=1", NOW));
        assert!(jar.set_from_header(&u("https://e.com/"), "__Secure-a=1; Secure", NOW));
        assert!(!jar.set_from_header(
            &u("https://e.com/"),
            "__Host-b=1; Secure; Domain=e.com; Path=/",
            NOW
        ));
        assert!(!jar.set_from_header(&u("https://e.com/"), "__Host-b=1; Secure; Path=/x", NOW));
        assert!(jar.set_from_header(&u("https://e.com/"), "__Host-b=1; Secure; Path=/", NOW));
    }

    #[test]
    fn max_age_beats_expires_and_zero_deletes() {
        let jar = CookieJar::new();
        let url = u("https://e.com/");
        jar.set_from_header(
            &url,
            "a=1; Max-Age=100; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
            NOW,
        );
        assert!(jar.cookie_header(&url, NOW + 50).is_some());
        assert!(jar.cookie_header(&url, NOW + 101).is_none());
        jar.set_from_header(&url, "b=1", NOW);
        assert!(jar.set_from_header(&url, "b=; Max-Age=0", NOW));
        assert!(jar.cookie_header(&url, NOW).is_none());
    }

    #[test]
    fn expires_date_is_honored() {
        let jar = CookieJar::new();
        let url = u("https://e.com/");
        // 2027-01-15 08:00:00 UTC = 1_800_000_000
        jar.set_from_header(&url, "a=1; Expires=Fri, 15 Jan 2027 08:00:00 GMT", NOW - 10);
        assert!(jar.cookie_header(&url, NOW - 1).is_some());
        assert!(jar.cookie_header(&url, NOW + 1).is_none());
    }

    #[test]
    fn replacing_keeps_one_cookie_and_original_order() {
        let jar = CookieJar::new();
        let url = u("https://e.com/");
        jar.set_from_header(&url, "a=1", NOW);
        jar.set_from_header(&url, "b=1", NOW);
        jar.set_from_header(&url, "a=2", NOW);
        assert_eq!(jar.len(), 2);
        assert_eq!(jar.cookie_header(&url, NOW).as_deref(), Some("a=2; b=1"));
    }

    #[test]
    fn malformed_headers_are_ignored() {
        let jar = CookieJar::new();
        let url = u("https://e.com/");
        for h in [
            "",
            "novalue",
            "=v",
            "  =x",
            &format!("a={}", "x".repeat(5000)),
        ] {
            assert!(!jar.set_from_header(&url, h, NOW), "{h:.20}");
        }
        assert!(jar.is_empty());
    }

    #[test]
    fn json_roundtrip() {
        let jar = CookieJar::new();
        let url = u("https://e.com/");
        jar.set_from_header(&url, "a=1; HttpOnly; SameSite=Lax; Max-Age=999", NOW);
        let json = jar.to_json(NOW);
        assert!(json.contains("\"httpOnly\": true"), "{json}");
        let back = CookieJar::from_json(&json).unwrap();
        assert_eq!(back.all(NOW), jar.all(NOW));
        assert!(CookieJar::from_json("not json").is_err());
    }
}
