//! One worker thread per page.
//!
//! A JavaScript engine must be driven from a plain thread, so each target
//! gets its own thread that owns the loaded page. The async side sends
//! commands and awaits replies with a timeout; a stuck or panicking page
//! can never block the server, only its own target.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use eleven_js::{Page, PageOptions, WaitUntil};
use eleven_net::{Client, NetError, Policy};
use serde_json::{json, Value};
use tokio::sync::oneshot;

impl Default for Settings {
    fn default() -> Self {
        Self {
            jar: Arc::default(),
            hub: Arc::default(),
            allow_private_network: false,
            navigation_timeout: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    /// Cookie jar shared by every page of one connection.
    pub jar: Arc<eleven_net::CookieJar>,
    /// Live request interception (the `Fetch` domain) for this connection.
    pub hub: Arc<crate::fetch::FetchHub>,
    /// Allow requests to loopback, private and link-local addresses.
    pub allow_private_network: bool,
    /// Wall-clock limit for one navigation, including scripts.
    pub navigation_timeout: Duration,
}

/// Result of loading a document.
#[derive(Debug, Clone, Default)]
pub struct NavOutcome {
    /// Final URL after redirects.
    pub url: String,
    pub title: String,
    pub status: u16,
    /// CDP `errorText` when the document could not be loaded.
    pub error: Option<String>,
    /// The page went idle (no timers, network or injected scripts left).
    pub idle: bool,
    pub script_errors: Vec<String>,
    /// Response headers of the document (empty for about:blank).
    pub headers: Vec<(String, String)>,
    /// Document body size in bytes.
    pub body_len: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("page worker is gone")]
    Gone,
    #[error("navigation timed out")]
    TimedOut,
}

/// Why a Runtime command did not produce a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtError {
    /// The parameters were wrong (CDP -32602).
    Params(String),
    /// The command failed (CDP -32000).
    Failed(String),
}

/// Console output and uncaught errors collected since the last drain.
#[derive(Debug, Clone, Default)]
pub struct Drained {
    /// `(level, text)` pairs from `console.*`.
    pub console: Vec<(String, String)>,
    /// Uncaught errors from scripts, listeners and timers.
    pub errors: Vec<String>,
}

enum Cmd {
    Navigate {
        url: String,
        init_scripts: Vec<String>,
        reply: oneshot::Sender<NavOutcome>,
    },
    Runtime {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value, RtError>>,
    },
    Drain {
        reply: oneshot::Sender<Drained>,
    },
    Follow {
        reply: oneshot::Sender<Option<NavOutcome>>,
    },
}

pub struct Worker {
    tx: mpsc::Sender<Cmd>,
    timeout: Duration,
    rules: Arc<eleven_net::RequestRules>,
}

struct State {
    client: Arc<Client>,
    page: Option<Page>,
    /// Errors recorded while the page loaded were already reported.
    load_errors_sent: bool,
}

/// Remote-object registry and value serialization (see `cdp.js`).
const SHIM: &str = include_str!("cdp.js");
/// Real-time limit for a command that awaits a promise.
const AWAIT_LIMIT: Duration = Duration::from_secs(10);
/// Virtual-time limit for a command that awaits a promise.
const AWAIT_VIRTUAL_MS: u64 = 60_000;

fn script_budget() -> Duration {
    PageOptions::from_env().script_budget
}

fn call_shim(page: &mut Page, func: &str, arg: &Value) -> Result<Value, RtError> {
    let literal =
        serde_json::to_string(&arg.to_string()).map_err(|e| RtError::Failed(e.to_string()))?;
    let code = format!("JSON.stringify(__cdp.{func}(JSON.parse({literal})))");
    let v = page
        .engine()
        .eval("ext:cdp/call", &code, script_budget())
        .map_err(|e| RtError::Failed(e.to_string()))?;
    match v.as_str() {
        Some(s) => serde_json::from_str(s).map_err(|e| RtError::Failed(e.to_string())),
        None => Ok(json!({})),
    }
}

/// Drive timers and network until a pending promise settles.
fn settle(page: &mut Page, mut out: Value) -> Result<Value, RtError> {
    let started = std::time::Instant::now();
    let mut virtual_ms = 0;
    while let Some(id) = out.get("pending").cloned() {
        if started.elapsed() > AWAIT_LIMIT || virtual_ms > AWAIT_VIRTUAL_MS {
            return Err(RtError::Failed("Promise did not settle".into()));
        }
        let budget = script_budget();
        let _ = page.engine().run_timers(1000, 10_000, budget);
        let _ = page
            .engine()
            .run_pending_for(budget, Duration::from_millis(50));
        virtual_ms += 1000;
        out = call_shim(page, "poll", &id)?;
    }
    Ok(out)
}

fn shape(out: Value) -> Value {
    match out.get("exceptionDetails") {
        Some(d) => json!({ "result": d["exception"].clone(), "exceptionDetails": d }),
        None => json!({ "result": out["result"].clone() }),
    }
}

fn str_param<'a>(params: &'a Value, name: &str) -> Result<&'a str, RtError> {
    params.get(name).and_then(Value::as_str).ok_or_else(|| {
        RtError::Params(format!("Invalid parameters: {name}: string value expected"))
    })
}

fn runtime(state: &mut State, method: &str, params: &Value) -> Result<Value, RtError> {
    // Validate before touching the page.
    match method {
        "Runtime.evaluate" => {
            str_param(params, "expression")?;
        }
        "Runtime.callFunctionOn" => {
            str_param(params, "functionDeclaration")?;
        }
        "Runtime.getProperties" | "Runtime.releaseObject" => {
            str_param(params, "objectId")?;
        }
        "Runtime.releaseObjectGroup" => {
            str_param(params, "objectGroup")?;
        }
        m if m.starts_with("DOM.") || m.starts_with("Input.") || m == "Page.getLayoutMetrics" => {}
        _ => return Err(RtError::Failed(format!("'{method}' wasn't found"))),
    }
    if state.page.is_none() {
        navigate(state, "about:blank", Vec::new());
    }
    let Some(page) = state.page.as_mut() else {
        return Err(RtError::Failed("No page".into()));
    };
    let flag = |name: &str| params.get(name).and_then(Value::as_bool).unwrap_or(false);
    let group = params.get("objectGroup").cloned().unwrap_or(Value::Null);
    match method {
        "Runtime.evaluate" => {
            let p = json!({
                "kind": "evaluate",
                "expression": params["expression"],
                "returnByValue": flag("returnByValue"),
                "awaitPromise": flag("awaitPromise"),
                "group": group,
            });
            let out = call_shim(page, "run", &p)?;
            Ok(shape(settle(page, out)?))
        }
        "Runtime.callFunctionOn" => {
            let p = json!({
                "kind": "call",
                "functionDeclaration": params["functionDeclaration"],
                "objectId": params.get("objectId").cloned().unwrap_or(Value::Null),
                "args": params.get("arguments").cloned().unwrap_or_else(|| json!([])),
                "returnByValue": flag("returnByValue"),
                "awaitPromise": flag("awaitPromise"),
                "group": group,
            });
            // `null` objectId means "no receiver": the shim treats undefined only.
            let mut p = p;
            if p["objectId"].is_null() {
                if let Some(o) = p.as_object_mut() {
                    o.remove("objectId");
                }
            }
            let out = call_shim(page, "run", &p)?;
            Ok(shape(settle(page, out)?))
        }
        "Runtime.getProperties" => {
            let p = json!({ "objectId": params["objectId"], "group": group });
            let out = call_shim(page, "props", &p)?;
            Ok(json!({ "result": out["result"].clone() }))
        }
        "Runtime.releaseObject" => {
            call_shim(page, "release", &params["objectId"])?;
            Ok(json!({}))
        }
        "Runtime.releaseObjectGroup" => {
            call_shim(page, "releaseGroup", &params["objectGroup"])?;
            Ok(json!({}))
        }
        _ => {
            let out = call_shim(page, "dom", &json!({ "method": method, "params": params }))?;
            match out.get("error").and_then(Value::as_str) {
                Some(m) if out["invalid"] == true => Err(RtError::Params(m.to_owned())),
                Some(m) => Err(RtError::Failed(m.to_owned())),
                None => Ok(out["result"].clone()),
            }
        }
    }
}

fn drain(state: &mut State) -> Drained {
    let mut d = Drained::default();
    if let Some(page) = state.page.as_mut() {
        if let Ok(entries) = page.engine().take_console() {
            d.console = entries.into_iter().map(|e| (e.level, e.text)).collect();
        }
        if !state.load_errors_sent {
            state.load_errors_sent = true;
            d.errors.extend(page.errors().iter().cloned());
        }
        if let Ok(errs) = page.engine().take_js_errors() {
            d.errors.extend(errs);
        }
    }
    d
}

fn failed(error: &str) -> NavOutcome {
    NavOutcome {
        error: Some(error.to_owned()),
        ..NavOutcome::default()
    }
}

fn net_error_text(e: &NetError) -> &'static str {
    match e {
        NetError::Ssrf(_) | NetError::Blocked(_) => "net::ERR_BLOCKED_BY_CLIENT",
        NetError::Failed(reason) => crate::fetch::reason_text(reason),
        NetError::Url(_) => "net::ERR_INVALID_URL",
        NetError::TooManyRedirects(_) => "net::ERR_TOO_MANY_REDIRECTS",
        _ => "net::ERR_FAILED",
    }
}

/// How far a chain of page-requested navigations is followed.
const MAX_NAV_CHAIN: usize = 8;

/// A document request: a GET, or a form POST with its body.
struct Load {
    url: String,
    post: Option<(String, Vec<u8>)>,
}

fn navigate(state: &mut State, url: &str, init_scripts: Vec<String>) -> NavOutcome {
    load(
        state,
        Load {
            url: url.to_owned(),
            post: None,
        },
        init_scripts,
    )
}

/// Let the page finish what it started (timers, requests), then follow the
/// navigation it asked for (link click, form submit, `location = ...`), and
/// any it asks for next. `None` when the page stayed where it was.
fn follow(state: &mut State) -> Option<NavOutcome> {
    let mut last = None;
    for _ in 0..MAX_NAV_CHAIN {
        let Some(page) = state.page.as_mut() else {
            break;
        };
        let _ = page.settle();
        let navs = page.engine().take_navigations().unwrap_or_default();
        // A later navigation replaces an earlier one that has not started yet.
        let Some(nav) = navs.into_iter().next_back() else {
            break;
        };
        let post = match (nav.method.as_str(), nav.body, nav.content_type) {
            ("POST", Some(body), Some(ct)) => Some((ct, body.into_bytes())),
            _ => None,
        };
        let out = load(state, Load { url: nav.url, post }, Vec::new());
        let failed = out.error.is_some();
        last = Some(out);
        if failed {
            break;
        }
    }
    last
}

fn load(state: &mut State, req: Load, init_scripts: Vec<String>) -> NavOutcome {
    let url = req.url.as_str();
    // The old page is gone as soon as a navigation starts.
    state.page = None;
    let mut headers: Vec<(String, String)> = Vec::new();
    let (html, final_url, status) = if url == "about:blank" {
        (String::new(), "about:blank".to_owned(), 200)
    } else {
        let parsed = match url::Url::parse(url) {
            Ok(u) if matches!(u.scheme(), "http" | "https") => u,
            Ok(_) => return failed("net::ERR_UNKNOWN_URL_SCHEME"),
            Err(_) => return failed("net::ERR_INVALID_URL"),
        };
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(_) => return failed("net::ERR_FAILED"),
        };
        state.client.rules().set_document(true);
        let fetched = match req.post {
            None => rt.block_on(state.client.get(parsed.as_str())),
            Some((content_type, body)) => {
                let mut request = eleven_net::Request::get(parsed.clone());
                request.method = eleven_net::Method::POST;
                request
                    .headers
                    .push(("content-type".to_owned(), content_type));
                request.body = Some(body);
                rt.block_on(state.client.send(request))
            }
        };
        state.client.rules().set_document(false);
        match fetched {
            Ok(r) => {
                headers = r
                    .headers
                    .iter()
                    .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                    .collect();
                (r.text(), r.url.to_string(), r.status)
            }
            Err(e) => return failed(net_error_text(&e)),
        }
    };
    let mut opts = PageOptions::from_env();
    opts.layout_hook = crate::shot::layout_hook();
    opts.client = Some(state.client.clone());
    opts.wait_until = WaitUntil::NetworkIdle;
    opts.init_scripts = init_scripts;
    let mut page = match Page::load(&html, &final_url, opts) {
        Ok(p) => p,
        Err(_) => return failed("net::ERR_FAILED"),
    };
    let idle = page.settle().unwrap_or(false);
    let title = page
        .engine()
        .eval("ext:cdp/title", "document.title", Duration::from_secs(2))
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let script_errors = page.errors().to_vec();
    // Install the Runtime helper; ignore failure (Runtime calls will report it).
    let _ = page
        .engine()
        .eval("ext:cdp/shim", SHIM, Duration::from_secs(2));
    // The next drain reports the errors collected while loading.
    state.load_errors_sent = false;
    state.page = Some(page);
    NavOutcome {
        url: final_url,
        title,
        status,
        error: None,
        idle,
        script_errors,
        headers,
        body_len: html.len(),
    }
}

impl Worker {
    pub fn spawn(settings: &Settings) -> std::io::Result<Worker> {
        let policy = if settings.allow_private_network {
            Policy::permissive()
        } else {
            Policy::default()
        };
        let rules = Arc::new(eleven_net::RequestRules::new());
        let client = Client::builder()
            .policy(policy)
            .cookie_jar(settings.jar.clone())
            .rules(rules.clone())
            .timeout(settings.navigation_timeout.min(Duration::from_secs(30)))
            .build()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let (tx, rx) = mpsc::channel::<Cmd>();
        let client = Arc::new(client);
        std::thread::Builder::new()
            .name("cdp-page".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                // The page is not Send: it lives and dies on this thread.
                let mut state = State {
                    client,
                    page: None,
                    load_errors_sent: true,
                };
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        Cmd::Runtime {
                            method,
                            params,
                            reply,
                        } => {
                            let out = catch_unwind(AssertUnwindSafe(|| {
                                runtime(&mut state, &method, &params)
                            }))
                            .unwrap_or_else(|_| {
                                state.page = None;
                                Err(RtError::Failed("Execution context was destroyed".into()))
                            });
                            let _ = reply.send(out);
                        }
                        Cmd::Drain { reply } => {
                            let out = catch_unwind(AssertUnwindSafe(|| drain(&mut state)))
                                .unwrap_or_default();
                            let _ = reply.send(out);
                        }
                        Cmd::Follow { reply } => {
                            let out = catch_unwind(AssertUnwindSafe(|| follow(&mut state)))
                                .unwrap_or_else(|_| {
                                    state.page = None;
                                    Some(failed("net::ERR_FAILED"))
                                });
                            let _ = reply.send(out);
                        }
                        Cmd::Navigate {
                            url,
                            init_scripts,
                            reply,
                        } => {
                            let out = catch_unwind(AssertUnwindSafe(|| {
                                navigate(&mut state, &url, init_scripts)
                            }))
                            .unwrap_or_else(|_| {
                                state.page = None;
                                failed("net::ERR_FAILED")
                            });
                            let _ = reply.send(out);
                        }
                    }
                }
            })?;
        Ok(Worker {
            tx,
            timeout: settings.navigation_timeout,
            rules,
        })
    }

    /// Request rules applied to every request this page makes.
    pub fn rules(&self) -> &eleven_net::RequestRules {
        &self.rules
    }

    /// Run one Runtime-domain method on the page.
    pub async fn runtime(&self, method: &str, params: Value) -> Result<Value, WorkerError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Runtime {
                method: method.to_owned(),
                params,
                reply,
            })
            .map_err(|_| WorkerError::Gone)?;
        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(out)) => Ok(out.unwrap_or_else(|e| {
                let (code, msg) = match e {
                    RtError::Params(m) => (-32602, m),
                    RtError::Failed(m) => (-32000, m),
                };
                json!({ "__error": { "code": code, "message": msg } })
            })),
            Ok(Err(_)) => Err(WorkerError::Gone),
            Err(_) => Err(WorkerError::TimedOut),
        }
    }

    /// Collect console output and uncaught errors since the last call.
    pub async fn drain(&self) -> Result<Drained, WorkerError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Drain { reply })
            .map_err(|_| WorkerError::Gone)?;
        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(_)) => Err(WorkerError::Gone),
            Err(_) => Err(WorkerError::TimedOut),
        }
    }

    /// Let the page settle and follow the navigations it requested (link
    /// clicks, form submissions, `location` changes). `None` if it stayed put.
    pub async fn follow(&self) -> Result<Option<NavOutcome>, WorkerError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Follow { reply })
            .map_err(|_| WorkerError::Gone)?;
        // A chain of loads may take several navigation timeouts' worth.
        match tokio::time::timeout(self.timeout * 2, rx).await {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(_)) => Err(WorkerError::Gone),
            Err(_) => Err(WorkerError::TimedOut),
        }
    }

    /// Load `url` into this page. On timeout the worker is considered lost.
    pub async fn navigate(
        &self,
        url: &str,
        init_scripts: Vec<String>,
    ) -> Result<NavOutcome, WorkerError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Navigate {
                url: url.to_owned(),
                init_scripts,
                reply,
            })
            .map_err(|_| WorkerError::Gone)?;
        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(_)) => Err(WorkerError::Gone),
            Err(_) => Err(WorkerError::TimedOut),
        }
    }
}
