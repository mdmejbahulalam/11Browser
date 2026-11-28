//! HTTP client: SSRF-checked DNS and redirects, own cookie jar, body cap.

use std::error::Error as StdError;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use eleven_ssrf::{Policy, SsrfError};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE,
};
use reqwest::Method;
use url::Url;

use crate::charset::decode_body;
use crate::cookies::{now_unix, CookieJar};
use crate::rules::{Decision, RequestRules};

pub const DEFAULT_USER_AGENT: &str = concat!(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) 11Browser/",
    env!("CARGO_PKG_VERSION")
);
pub const DEFAULT_MAX_BODY: usize = 64 * 1024 * 1024;
pub const DEFAULT_MAX_REDIRECTS: usize = 20;
/// Environment variable overriding the response body cap (bytes).
pub const MAX_BODY_ENV: &str = "ELEVEN_MAX_BODY_BYTES";

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error(transparent)]
    Ssrf(#[from] SsrfError),
    #[error("invalid url: {0}")]
    Url(#[from] url::ParseError),
    #[error("invalid proxy `{0}`")]
    InvalidProxy(String),
    #[error("too many redirects (limit {0})")]
    TooManyRedirects(usize),
    #[error("response body exceeds {limit} bytes")]
    BodyTooLarge { limit: usize },
    #[error("invalid header: {0}")]
    Header(String),
    #[error("request failed: {0}")]
    Http(reqwest::Error),
    #[error("blocked by request rules: {0}")]
    Blocked(String),
    /// An interceptor failed the request with this CDP-style reason.
    #[error("request failed by interceptor: {0}")]
    Failed(String),
}

fn map_reqwest(e: reqwest::Error) -> NetError {
    // The DNS resolver returns SsrfError; find it anywhere in the source chain.
    let mut cur: Option<&(dyn StdError + 'static)> = Some(&e);
    while let Some(err) = cur {
        if let Some(s) = err.downcast_ref::<SsrfError>() {
            return NetError::Ssrf(s.clone());
        }
        cur = err.source();
    }
    NetError::Http(e)
}

/// DNS resolver that refuses blocked addresses (rebinding-safe: the
/// connection uses exactly the addresses validated here).
struct GuardedResolver {
    policy: Policy,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let policy = self.policy;
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| -> Box<dyn StdError + Send + Sync> { Box::new(e) })?
                .collect();
            if addrs.is_empty() {
                return Err(
                    Box::new(SsrfError::NoAddresses(host)) as Box<dyn StdError + Send + Sync>
                );
            }
            for a in &addrs {
                policy
                    .check_ip(a.ip())
                    .map_err(|e| -> Box<dyn StdError + Send + Sync> { Box::new(e) })?;
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl Request {
    pub fn get(url: Url) -> Self {
        Self {
            method: Method::GET,
            url,
            headers: Vec::new(),
            body: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    /// Final URL after redirects.
    pub url: Url,
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    /// Every URL visited before the final one.
    pub redirects: Vec<Url>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub fn content_type(&self) -> Option<&str> {
        self.header(CONTENT_TYPE.as_str())
    }

    /// Body decoded using the declared or sniffed charset.
    pub fn text(&self) -> String {
        decode_body(&self.body, self.content_type()).0
    }
}

pub struct ClientBuilder {
    policy: Policy,
    user_agent: String,
    timeout: Duration,
    max_body: usize,
    max_redirects: usize,
    proxy: Option<String>,
    jar: Option<Arc<CookieJar>>,
    rules: Option<Arc<RequestRules>>,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        let max_body = std::env::var(MAX_BODY_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_MAX_BODY);
        Self {
            policy: Policy::default(),
            user_agent: DEFAULT_USER_AGENT.to_owned(),
            timeout: Duration::from_secs(30),
            max_body,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            proxy: None,
            jar: None,
            rules: None,
        }
    }
}

impl ClientBuilder {
    pub fn policy(mut self, p: Policy) -> Self {
        self.policy = p;
        self
    }
    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = ua.into();
        self
    }
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }
    pub fn max_body(mut self, bytes: usize) -> Self {
        self.max_body = bytes;
        self
    }
    pub fn max_redirects(mut self, n: usize) -> Self {
        self.max_redirects = n;
        self
    }
    /// HTTP(S) or SOCKS5 proxy URL. With a proxy, hostnames are resolved by
    /// the proxy, so only literal IPs and local names are SSRF-checked here.
    /// Give the proxy itself as an IP address (a hostname that resolves to a
    /// private address is refused unless private networks are allowed).
    pub fn proxy(mut self, url: impl Into<String>) -> Self {
        self.proxy = Some(url.into());
        self
    }
    pub fn cookie_jar(mut self, jar: Arc<CookieJar>) -> Self {
        self.jar = Some(jar);
        self
    }

    /// Share request rules (blocked URLs, extra headers) with the embedder.
    pub fn rules(mut self, rules: Arc<RequestRules>) -> Self {
        self.rules = Some(rules);
        self
    }

    pub fn build(self) -> Result<Client, NetError> {
        #[cfg_attr(not(feature = "stealth"), allow(unused_mut))]
        let mut user_agent = self.user_agent;
        #[cfg(feature = "stealth")]
        let identity = crate::stealth::active();
        #[cfg(feature = "stealth")]
        let mut default_headers = HeaderMap::new();
        #[cfg(feature = "stealth")]
        if let Some(id) = &identity {
            // The stealth identity wins so the UA and client hints agree.
            user_agent = id.user_agent.clone();
            for (k, v) in &id.headers {
                if let Ok(v) = HeaderValue::from_str(v) {
                    default_headers.insert(HeaderName::from_static(k), v);
                }
            }
        }
        let mut b = reqwest::Client::builder()
            .user_agent(user_agent)
            .timeout(self.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(GuardedResolver {
                policy: self.policy,
            }));
        #[cfg(feature = "stealth")]
        {
            b = b.default_headers(default_headers);
        }
        if let Some(p) = self.proxy {
            let proxy = reqwest::Proxy::all(&p).map_err(|_| NetError::InvalidProxy(p.clone()))?;
            b = b.proxy(proxy);
        } else {
            b = b.no_proxy();
        }
        Ok(Client {
            http: b.build().map_err(map_reqwest)?,
            policy: self.policy,
            jar: self.jar.unwrap_or_default(),
            rules: self.rules.unwrap_or_default(),
            max_body: self.max_body,
            max_redirects: self.max_redirects,
        })
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    policy: Policy,
    jar: Arc<CookieJar>,
    rules: Arc<RequestRules>,
    max_body: usize,
    max_redirects: usize,
}

impl Client {
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    pub fn cookie_jar(&self) -> &Arc<CookieJar> {
        &self.jar
    }

    /// The request rules this client consults (shared with its builder).
    pub fn rules(&self) -> &Arc<RequestRules> {
        &self.rules
    }

    pub async fn get(&self, url: &str) -> Result<Response, NetError> {
        self.send(Request::get(Url::parse(url)?)).await
    }

    /// Send a request, following redirects manually so every hop is
    /// SSRF-checked and cookies are applied per hop.
    pub async fn send(&self, req: Request) -> Result<Response, NetError> {
        let Request {
            mut method,
            mut url,
            mut headers,
            mut body,
        } = req;
        let mut visited: Vec<Url> = Vec::new();

        for _ in 0..=self.max_redirects {
            if let Err(e) = self.policy.check_url(&url) {
                let e: NetError = e.into();
                self.rules.record(&method, &url, None, Some(e.to_string()));
                return Err(e);
            }
            #[cfg(feature = "stealth")]
            let tracker = crate::stealth::active()
                .zip(url.host_str())
                .is_some_and(|(id, h)| id.blocks(h));
            #[cfg(not(feature = "stealth"))]
            let tracker = false;
            if tracker || self.rules.is_blocked(&url) {
                let e = NetError::Blocked(url.to_string());
                self.rules.record(&method, &url, None, Some(e.to_string()));
                return Err(e);
            }
            if let Some(hook) = self.rules.interceptor() {
                let snapshot = Request {
                    method: method.clone(),
                    url: url.clone(),
                    headers: headers.clone(),
                    body: body.clone(),
                };
                match hook.intercept(&snapshot, self.rules.is_document()).await {
                    Decision::Continue(o) => {
                        if let Some(u) = o.url {
                            // A rewritten URL gets the same checks as any other.
                            self.policy.check_url(&u)?;
                            if self.rules.is_blocked(&u) {
                                return Err(NetError::Blocked(u.to_string()));
                            }
                            url = u;
                        }
                        if let Some(m) = o.method {
                            method = m;
                        }
                        if let Some(h) = o.headers {
                            headers = h;
                        }
                        if let Some(b) = o.body {
                            body = Some(b);
                        }
                    }
                    Decision::Fulfill {
                        status,
                        headers: h,
                        body: b,
                    } => {
                        if b.len() > self.max_body {
                            return Err(NetError::BodyTooLarge {
                                limit: self.max_body,
                            });
                        }
                        let mut map = HeaderMap::new();
                        for (k, v) in h {
                            if let (Ok(k), Ok(v)) = (
                                HeaderName::from_bytes(k.as_bytes()),
                                HeaderValue::from_str(&v),
                            ) {
                                map.append(k, v);
                            }
                        }
                        self.rules.record(&method, &url, Some(status), None);
                        return Ok(Response {
                            url,
                            status,
                            headers: map,
                            body: b,
                            redirects: visited,
                        });
                    }
                    Decision::Fail(reason) => {
                        self.rules.record(&method, &url, None, Some(reason.clone()));
                        return Err(NetError::Failed(reason));
                    }
                }
            }

            let mut rb = self.http.request(method.clone(), url.clone());
            let extra = self.rules.headers_for(&headers);
            for (k, v) in headers.iter().chain(extra.iter()) {
                let name = HeaderName::from_bytes(k.as_bytes())
                    .map_err(|e| NetError::Header(e.to_string()))?;
                let value =
                    HeaderValue::from_str(v).map_err(|e| NetError::Header(e.to_string()))?;
                rb = rb.header(name, value);
            }
            if let Some(c) = self.jar.cookie_header(&url, now_unix()) {
                rb = rb.header(COOKIE, c);
            }
            if let Some(b) = &body {
                rb = rb.body(b.clone());
            }

            let mut resp = match rb.send().await {
                Ok(r) => r,
                Err(e) => {
                    let e = map_reqwest(e);
                    self.rules.record(&method, &url, None, Some(e.to_string()));
                    return Err(e);
                }
            };
            self.rules
                .record(&method, &url, Some(resp.status().as_u16()), None);
            let now = now_unix();
            for sc in resp.headers().get_all(SET_COOKIE) {
                if let Ok(s) = sc.to_str() {
                    self.jar.set_from_header(&url, s, now);
                }
            }

            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) {
                    let next = url.join(loc)?;
                    // 303 always, and 301/302 for POST, switch to GET without a body.
                    if status == 303 || (matches!(status, 301 | 302) && method == Method::POST) {
                        method = Method::GET;
                        body = None;
                        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                    }
                    // Never forward caller credentials to another origin.
                    if next.origin() != url.origin() {
                        headers.retain(|(k, _)| {
                            !(k.eq_ignore_ascii_case("authorization")
                                || k.eq_ignore_ascii_case("proxy-authorization")
                                || k.eq_ignore_ascii_case("cookie"))
                        });
                    }
                    visited.push(std::mem::replace(&mut url, next));
                    continue;
                }
            }

            let headers = resp.headers().clone();
            let mut data = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(map_reqwest)? {
                if data.len() + chunk.len() > self.max_body {
                    return Err(NetError::BodyTooLarge {
                        limit: self.max_body,
                    });
                }
                data.extend_from_slice(&chunk);
            }
            return Ok(Response {
                url,
                status,
                headers,
                body: data,
                redirects: visited,
            });
        }
        Err(NetError::TooManyRedirects(self.max_redirects))
    }
}
