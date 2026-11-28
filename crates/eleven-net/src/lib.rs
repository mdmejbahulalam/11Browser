//! HTTP client, cookie jar and charset decoding for 11Browser.

mod charset;
mod client;
mod cookies;
mod rules;
#[cfg(feature = "stealth")]
pub mod stealth;

pub use charset::decode_body;
pub use client::{
    Client, ClientBuilder, NetError, Request, Response, DEFAULT_MAX_BODY, DEFAULT_MAX_REDIRECTS,
    DEFAULT_USER_AGENT, MAX_BODY_ENV,
};
pub use cookies::{now_unix, Cookie, CookieJar};
pub use eleven_ssrf::{Policy, SsrfError};
pub use reqwest::Method;
pub use rules::{glob_match, Decision, Interceptor, NetEntry, Overrides, RequestRules};
