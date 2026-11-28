//! JSON-RPC framing, per-connection state and method dispatch.
//!
//! Targets and sessions belong to the connection that created them: each
//! [`Connection`] owns its own registry, so another connection can neither
//! see nor touch them, and they vanish when the connection is dropped.
//! Commands on one connection run one at a time, in order.

use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use serde_json::{json, Map, Value};

use crate::worker::{NavOutcome, Settings, Worker, WorkerError};

/// Maximum targets one connection may hold open.
pub const MAX_TARGETS: usize = 256;
const MAX_URL_BYTES: usize = 8 * 1024;
const MAX_SCRIPT_BYTES: usize = 1024 * 1024;
const MAX_INIT_SCRIPTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ErrorCode {
    ParseError = -32700,
    InvalidRequest = -32600,
    MethodNotFound = -32601,
    InvalidParams = -32602,
    Internal = -32603,
    /// CDP: generic server error.
    Server = -32000,
    /// CDP: "Session with given id not found."
    SessionNotFound = -32001,
}

type MethodResult = Result<Value, (ErrorCode, String)>;

fn err(code: ErrorCode, msg: impl Into<String>) -> (ErrorCode, String) {
    (code, msg.into())
}

fn error_body(code: ErrorCode, message: &str) -> Value {
    json!({ "code": code as i32, "message": message })
}

fn user_agent() -> String {
    format!("Mozilla/5.0 (compatible; {})", crate::PRODUCT)
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn event(method: &str, params: Value, session: Option<&str>) -> String {
    let mut m = json!({ "method": method, "params": params });
    if let (Some(s), Some(o)) = (session, m.as_object_mut()) {
        o.insert("sessionId".into(), json!(s));
    }
    m.to_string()
}

fn cookie_json(c: &eleven_net::Cookie) -> Value {
    let domain = if c.host_only {
        c.domain.clone()
    } else {
        format!(".{}", c.domain)
    };
    let mut v = json!({
        "name": c.name,
        "value": c.value,
        "domain": domain,
        "path": c.path,
        "expires": c.expires.map_or(-1.0, |e| e as f64),
        "size": c.name.len() + c.value.len(),
        "httpOnly": c.http_only,
        "secure": c.secure,
        "session": c.expires.is_none(),
        "priority": "Medium",
        "sameParty": false,
        "sourceScheme": "Unset",
        "sourcePort": -1,
    });
    let same = c.same_site.as_deref().map(str::to_ascii_lowercase);
    let norm = match same.as_deref() {
        Some("strict") => Some("Strict"),
        Some("lax") => Some("Lax"),
        Some("none") => Some("None"),
        _ => None,
    };
    if let (Some(n), Some(o)) = (norm, v.as_object_mut()) {
        o.insert("sameSite".into(), json!(n));
    }
    v
}

/// Store one CDP `CookieParam`. Returns false when it is invalid.
fn set_cookie(jar: &eleven_net::CookieJar, p: &Value, page_url: Option<&str>, now: i64) -> bool {
    let (Some(name), Some(value)) = (
        p.get("name").and_then(Value::as_str),
        p.get("value").and_then(Value::as_str),
    ) else {
        return false;
    };
    let from_url = p
        .get("url")
        .and_then(Value::as_str)
        .or(page_url)
        .and_then(|u| url::Url::parse(u).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https"));
    let secure = p.get("secure").and_then(Value::as_bool).unwrap_or(false);
    let (domain, host_only) = match p.get("domain").and_then(Value::as_str) {
        Some(d) if !d.is_empty() => (
            d.trim_start_matches('.').to_ascii_lowercase(),
            !d.starts_with('.'),
        ),
        _ => match from_url.as_ref().and_then(|u| u.host_str()) {
            Some(h) => (h.to_ascii_lowercase(), true),
            None => return false,
        },
    };
    if secure && from_url.as_ref().is_some_and(|u| u.scheme() != "https") {
        return false;
    }
    let path = match p.get("path").and_then(Value::as_str) {
        Some(x) if x.starts_with('/') => x.to_owned(),
        _ => "/".to_owned(),
    };
    let expires = p
        .get("expires")
        .and_then(Value::as_f64)
        .filter(|e| *e > 0.0)
        .map(|e| e as i64);
    let same_site = p.get("sameSite").and_then(Value::as_str).map(str::to_owned);
    jar.insert(
        eleven_net::Cookie::new(
            name.to_owned(),
            value.to_owned(),
            domain,
            path,
            host_only,
            expires,
            secure,
            p.get("httpOnly").and_then(Value::as_bool).unwrap_or(false),
            same_site,
        ),
        now,
    )
}

fn string_param<'a>(params: &'a Value, name: &str) -> Result<&'a str, (ErrorCode, String)> {
    params.get(name).and_then(Value::as_str).ok_or_else(|| {
        err(
            ErrorCode::InvalidParams,
            format!("Invalid parameters: {name}: string value expected"),
        )
    })
}

struct InitScript {
    id: String,
    source: String,
    world: Option<String>,
}

struct Target {
    url: String,
    title: String,
    attached: bool,
    worker: Option<Worker>,
    loader_id: String,
    mime_type: String,
    page_enabled: bool,
    lifecycle_enabled: bool,
    /// Screencast state: (next frame session id, hash of the last frame sent).
    screencast: Option<(u64, u64)>,
    runtime_enabled: bool,
    network_enabled: bool,
    /// `(identifier, source)` from `Page.addScriptToEvaluateOnNewDocument`.
    /// A script with a `worldName` only declares an isolated world that must
    /// exist in every new document; it is not run.
    init_scripts: Vec<InitScript>,
    script_seq: u64,
    /// Last execution context id handed out (main and isolated worlds share
    /// one counter, so it also moves when an isolated world is created).
    context_seq: i64,
    /// Id of the page's main (default) context; changes on every navigation.
    main_context: i64,
}

/// Messages produced while handling one command.
#[derive(Default)]
struct Out {
    /// Events sent before the response.
    before: Vec<String>,
    /// Events sent after the response.
    after: Vec<String>,
}

/// State of one client connection.
pub struct Connection {
    settings: Settings,
    targets: BTreeMap<String, Target>,
    context_id: String,
    discover: bool,
    auto_attach: bool,
    out: Out,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // Let requests paused for this connection go so no page thread waits
        // for a client that is gone.
        for id in self.targets.keys() {
            self.settings.hub.unregister(id);
        }
    }
}

impl Default for Connection {
    fn default() -> Self {
        Self::new()
    }
}

fn session_of(target_id: &str) -> String {
    format!("{target_id}-session")
}

fn origin_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map_or_else(|| "://".to_owned(), |u| u.origin().ascii_serialization())
}

impl Connection {
    pub fn new() -> Self {
        Self::with_settings(Settings::default())
    }

    pub fn with_settings(settings: Settings) -> Self {
        Self {
            settings,
            targets: BTreeMap::new(),
            context_id: crate::random_hex(16).unwrap_or_else(|_| "0".repeat(32)),
            discover: false,
            auto_attach: false,
            out: Out::default(),
        }
    }

    /// Number of live targets (for tests and diagnostics).
    pub fn target_count(&self) -> usize {
        self.targets.len()
    }

    fn info(&self, id: &str, t: &Target) -> Value {
        json!({
            "targetId": id,
            "type": "page",
            "title": t.title,
            "url": t.url,
            "attached": t.attached,
            "canAccessOpener": false,
            "browserContextId": self.context_id,
        })
    }

    fn frame(id: &str, t: &Target) -> Value {
        json!({
            "id": id,
            "loaderId": t.loader_id,
            "url": t.url,
            "domainAndRegistry": "",
            "securityOrigin": origin_of(&t.url),
            "mimeType": t.mime_type,
            "secureContextType": "InsecureScripts",
            "crossOriginIsolatedContextType": "NotIsolated",
            "gatedAPIFeatures": [],
        })
    }

    fn attach(&mut self, id: &str) -> Result<String, (ErrorCode, String)> {
        let Some(t) = self.targets.get_mut(id) else {
            return Err(err(ErrorCode::Server, "No target with given id found"));
        };
        let session = session_of(id);
        if !t.attached {
            t.attached = true;
            let info = self.info(id, &self.targets[id]);
            self.out.before.push(event(
                "Target.attachedToTarget",
                json!({ "sessionId": session, "targetInfo": info, "waitingForDebugger": false }),
                None,
            ));
        }
        Ok(session)
    }

    fn target_of_session(&self, sid: &str) -> Option<String> {
        let id = sid.strip_suffix("-session")?;
        self.targets.contains_key(id).then(|| id.to_owned())
    }

    fn detach(&mut self, id: &str) {
        if let Some(t) = self.targets.get_mut(id) {
            if t.attached {
                t.attached = false;
                self.settings.hub.release(id);
                t.page_enabled = false;
                t.lifecycle_enabled = false;
                self.out.before.push(event(
                    "Target.detachedFromTarget",
                    json!({ "sessionId": session_of(id), "targetId": id }),
                    None,
                ));
            }
        }
    }

    async fn dispatch(&mut self, method: &str, params: &Value) -> MethodResult {
        match method {
            "Browser.getVersion" => Ok(json!({
                "protocolVersion": crate::PROTOCOL_VERSION,
                "product": crate::PRODUCT,
                "revision": "",
                "userAgent": user_agent(),
                "jsVersion": "",
            })),
            "Target.getBrowserContexts" => Ok(json!({ "browserContextIds": [] })),
            // Accepted and ignored (no downloads or permission prompts here).
            "Browser.setDownloadBehavior"
            | "Browser.setPermission"
            | "Browser.grantPermissions"
            | "Browser.resetPermissions" => Ok(json!({})),
            "Storage.getCookies" | "Storage.setCookies" | "Storage.clearCookies" => {
                self.cookies(method, params, None)
            }
            "Target.setDiscoverTargets" => {
                let on = params
                    .get("discover")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let newly = on && !self.discover;
                self.discover = on;
                if newly {
                    let infos: Vec<String> = self
                        .targets
                        .iter()
                        .map(|(id, t)| {
                            event(
                                "Target.targetCreated",
                                json!({ "targetInfo": self.info(id, t) }),
                                None,
                            )
                        })
                        .collect();
                    self.out.before.extend(infos);
                }
                Ok(json!({}))
            }
            "Target.setAutoAttach" => {
                let on = params
                    .get("autoAttach")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let newly = on && !self.auto_attach;
                self.auto_attach = on;
                if newly {
                    let ids: Vec<String> = self.targets.keys().cloned().collect();
                    for id in ids {
                        self.attach(&id)?;
                    }
                }
                Ok(json!({}))
            }
            "Target.getTargets" => {
                let infos: Vec<Value> = self
                    .targets
                    .iter()
                    .map(|(id, t)| self.info(id, t))
                    .collect();
                Ok(json!({ "targetInfos": infos }))
            }
            "Target.getTargetInfo" => {
                if params.get("targetId").is_none() {
                    return Ok(json!({ "targetInfo": {
                        "targetId": "browser", "type": "browser", "title": "",
                        "url": "", "attached": true, "canAccessOpener": false,
                    }}));
                }
                let id = string_param(params, "targetId")?;
                match self.targets.get(id) {
                    Some(t) => Ok(json!({ "targetInfo": self.info(id, t) })),
                    None => Err(err(ErrorCode::Server, "No target with given id found")),
                }
            }
            "Target.createTarget" => self.create_target(params).await,
            "Target.attachToTarget" => {
                let id = string_param(params, "targetId")?.to_owned();
                let session = self.attach(&id)?;
                Ok(json!({ "sessionId": session }))
            }
            "Target.detachFromTarget" => {
                let sid = string_param(params, "sessionId")?;
                let Some(id) = self.target_of_session(sid) else {
                    return Err(err(ErrorCode::Server, "No session with given id"));
                };
                self.detach(&id);
                Ok(json!({}))
            }
            "Target.closeTarget" => {
                let id = string_param(params, "targetId")?.to_owned();
                if !self.targets.contains_key(&id) {
                    return Err(err(ErrorCode::Server, "No target with given id found"));
                }
                self.detach(&id);
                self.settings.hub.unregister(&id);
                self.targets.remove(&id);
                self.out.before.push(event(
                    "Target.targetDestroyed",
                    json!({ "targetId": id }),
                    None,
                ));
                Ok(json!({ "success": true }))
            }
            other => Err(err(
                ErrorCode::MethodNotFound,
                format!("'{other}' wasn't found"),
            )),
        }
    }

    async fn create_target(&mut self, params: &Value) -> MethodResult {
        let url = string_param(params, "url")?;
        if url.len() > MAX_URL_BYTES {
            return Err(err(ErrorCode::InvalidParams, "url too long"));
        }
        if self.targets.len() >= MAX_TARGETS {
            return Err(err(ErrorCode::Server, "Too many targets"));
        }
        let id = crate::random_hex(16)
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?
            .to_ascii_uppercase();
        let worker =
            Worker::spawn(&self.settings).map_err(|e| err(ErrorCode::Server, e.to_string()))?;
        let url = if url.is_empty() { "about:blank" } else { url };
        self.settings.hub.register(&id);
        worker
            .rules()
            .set_interceptor(Some(self.settings.hub.interceptor(&id)));
        self.targets.insert(
            id.clone(),
            Target {
                url: "about:blank".to_owned(),
                title: String::new(),
                attached: false,
                worker: Some(worker),
                loader_id: crate::random_hex(16)
                    .map_err(|e| err(ErrorCode::Internal, e.to_string()))?
                    .to_ascii_uppercase(),
                mime_type: "text/html".to_owned(),
                page_enabled: false,
                lifecycle_enabled: false,
                screencast: None,
                runtime_enabled: false,
                network_enabled: false,
                init_scripts: Vec::new(),
                script_seq: 0,
                context_seq: 1,
                main_context: 1,
            },
        );
        if self.discover {
            let info = self.info(&id, &self.targets[&id]);
            self.out.before.push(event(
                "Target.targetCreated",
                json!({ "targetInfo": info }),
                None,
            ));
        }
        if self.auto_attach {
            self.attach(&id)?;
        }
        if url != "about:blank" {
            // Load errors do not fail target creation; the page stays blank.
            let _ = self.navigate(&id, url).await;
        }
        Ok(json!({ "targetId": id }))
    }

    /// Load `url` into target `id`, queueing Page events if enabled.
    async fn navigate(&mut self, id: &str, url: &str) -> MethodResult {
        let Some(t) = self.targets.get(id) else {
            return Err(err(ErrorCode::Server, "No target with given id found"));
        };
        if t.worker.is_none() {
            return Err(err(ErrorCode::Server, "Target crashed"));
        }
        let loader_id = crate::random_hex(16)
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?
            .to_ascii_uppercase();
        let session = session_of(id);
        let page_events = t.page_enabled;
        if page_events {
            self.out.before.push(event(
                "Page.frameStartedLoading",
                json!({ "frameId": id }),
                Some(&session),
            ));
        }
        let result = match self.targets.get(id).and_then(|t| t.worker.as_ref()) {
            Some(w) => {
                let scripts = self.targets[id]
                    .init_scripts
                    .iter()
                    .filter(|s| s.world.is_none())
                    .map(|s| s.source.clone())
                    .collect();
                w.navigate(url, scripts).await
            }
            None => return Err(err(ErrorCode::Server, "Target crashed")),
        };
        let outcome: NavOutcome = match result {
            Ok(o) => o,
            Err(e) => {
                // The page is lost: drop its worker and report.
                if let Some(t) = self.targets.get_mut(id) {
                    t.worker = None;
                }
                let msg = match e {
                    WorkerError::TimedOut => "Navigation timed out",
                    WorkerError::Gone => "Target crashed",
                };
                return Err(err(ErrorCode::Server, msg));
            }
        };
        let net_events = self.targets.get(id).is_some_and(|t| t.network_enabled);
        // When interception announced the request live, reuse its id and do
        // not announce it a second time.
        let announced = self.settings.hub.take_announced(id);
        let loader_id = announced.clone().unwrap_or(loader_id);
        if net_events {
            let ts = now_secs();
            if announced.is_none() {
                self.out.before.push(event(
                    "Network.requestWillBeSent",
                    json!({
                        "requestId": loader_id, "loaderId": loader_id, "documentURL": url,
                        "request": { "url": url, "method": "GET", "headers": {},
                                     "initialPriority": "VeryHigh", "referrerPolicy": "strict-origin-when-cross-origin" },
                        "timestamp": ts, "wallTime": ts, "initiator": { "type": "other" },
                        "type": "Document", "frameId": id, "hasUserGesture": false,
                    }),
                    Some(&session),
                ));
            }
            let tail = match &outcome.error {
                Some(e) => event(
                    "Network.loadingFailed",
                    json!({ "requestId": loader_id, "timestamp": ts, "type": "Document",
                            "errorText": e, "canceled": false }),
                    Some(&session),
                ),
                None => {
                    let headers: Map<String, Value> = outcome
                        .headers
                        .iter()
                        .map(|(k, v)| (k.clone(), json!(v)))
                        .collect();
                    let mime = outcome
                        .headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                        .map_or("text/html", |(_, v)| {
                            v.split(';').next().unwrap_or("text/html")
                        })
                        .trim()
                        .to_owned();
                    self.out.after.push(event(
                        "Network.responseReceived",
                        json!({
                            "requestId": loader_id, "loaderId": loader_id, "timestamp": ts,
                            "type": "Document", "frameId": id,
                            "response": { "url": outcome.url, "status": outcome.status,
                                          "statusText": "", "headers": headers,
                                          "mimeType": mime, "connectionReused": false,
                                          "encodedDataLength": outcome.body_len,
                                          "securityState": "unknown" },
                        }),
                        Some(&session),
                    ));
                    event(
                        "Network.loadingFinished",
                        json!({ "requestId": loader_id, "timestamp": ts,
                                "encodedDataLength": outcome.body_len }),
                        Some(&session),
                    )
                }
            };
            self.out.after.push(tail);
        }
        if let Some(error) = outcome.error.clone() {
            if page_events {
                self.out.after.push(event(
                    "Page.frameStoppedLoading",
                    json!({ "frameId": id }),
                    Some(&session),
                ));
            }
            return Ok(json!({ "frameId": id, "loaderId": loader_id, "errorText": error }));
        }

        let lifecycle = self.targets[id].lifecycle_enabled;
        if let Some(t) = self.targets.get_mut(id) {
            t.url = outcome.url.clone();
            t.title = outcome.title.clone();
            t.loader_id = loader_id.clone();
            t.mime_type = "text/html".to_owned();
            t.context_seq += 1;
            t.main_context = t.context_seq;
        }
        if self.targets.get(id).is_some_and(|t| t.runtime_enabled) {
            self.out.before.push(event(
                "Runtime.executionContextsCleared",
                json!({}),
                Some(&session),
            ));
            let ev = self.context_event(id);
            self.out.before.extend(ev);
            let mut worlds: Vec<String> = Vec::new();
            for s in &self.targets[id].init_scripts {
                if let Some(w) = &s.world {
                    if !worlds.contains(w) {
                        worlds.push(w.clone());
                    }
                }
            }
            for w in worlds {
                let ev = self.isolated_world_event(id, &w);
                self.out.before.extend(ev);
            }
        }
        self.drain_events(id).await;
        if self.discover {
            let info = self.info(id, &self.targets[id]);
            self.out.after.push(event(
                "Target.targetInfoChanged",
                json!({ "targetInfo": info }),
                None,
            ));
        }
        if page_events {
            let frame = Self::frame(id, &self.targets[id]);
            let s = Some(session.as_str());
            let ts = now_secs();
            let life = |name: &str| {
                event(
                    "Page.lifecycleEvent",
                    json!({ "frameId": id, "loaderId": loader_id, "name": name, "timestamp": ts }),
                    s,
                )
            };
            self.out.before.push(event(
                "Page.frameNavigated",
                json!({ "frame": frame, "type": "Navigation" }),
                s,
            ));
            let mut after = Vec::new();
            if lifecycle {
                self.out.before.push(life("init"));
                self.out.before.push(life("commit"));
                after.push(life("DOMContentLoaded"));
            }
            after.push(event(
                "Page.domContentEventFired",
                json!({ "timestamp": ts }),
                s,
            ));
            if lifecycle {
                after.push(life("load"));
            }
            after.push(event("Page.loadEventFired", json!({ "timestamp": ts }), s));
            after.push(event(
                "Page.frameStoppedLoading",
                json!({ "frameId": id }),
                s,
            ));
            if lifecycle && outcome.idle {
                after.push(life("networkAlmostIdle"));
                after.push(life("networkIdle"));
            }
            self.out.after.extend(after);
        }
        Ok(json!({ "frameId": id, "loaderId": loader_id }))
    }

    /// Methods addressed to an attached session.
    async fn dispatch_session(
        &mut self,
        target: &str,
        method: &str,
        params: &Value,
    ) -> MethodResult {
        match method {
            "Page.enable" => {
                if let Some(t) = self.targets.get_mut(target) {
                    t.page_enabled = true;
                }
                Ok(json!({}))
            }
            "Page.disable" => {
                if let Some(t) = self.targets.get_mut(target) {
                    t.page_enabled = false;
                    t.lifecycle_enabled = false;
                }
                Ok(json!({}))
            }
            "Page.setLifecycleEventsEnabled" => {
                let on = params
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some(t) = self.targets.get_mut(target) {
                    t.lifecycle_enabled = on;
                }
                Ok(json!({}))
            }
            "Page.getFrameTree" => match self.targets.get(target) {
                Some(t) => Ok(json!({ "frameTree": { "frame": Self::frame(target, t) } })),
                None => Err(err(
                    ErrorCode::SessionNotFound,
                    "Session with given id not found.",
                )),
            },
            "Page.captureScreenshot" => self.capture_screenshot(target, params).await,
            "Page.printToPDF" => self.print_to_pdf(target).await,
            "Page.startScreencast" => {
                if let Some(t) = self.targets.get_mut(target) {
                    t.screencast = Some((1, 0));
                }
                self.screencast_frame(target).await?;
                Ok(json!({}))
            }
            "Page.screencastFrameAck" => {
                if self
                    .targets
                    .get(target)
                    .is_some_and(|t| t.screencast.is_some())
                {
                    self.screencast_frame(target).await?;
                }
                Ok(json!({}))
            }
            "Page.stopScreencast" => {
                if let Some(t) = self.targets.get_mut(target) {
                    t.screencast = None;
                }
                Ok(json!({}))
            }
            "Page.navigate" => {
                let url = string_param(params, "url")?;
                if url.len() > MAX_URL_BYTES {
                    return Err(err(ErrorCode::InvalidParams, "url too long"));
                }
                if let Some(fid) = params.get("frameId").and_then(Value::as_str) {
                    if fid != target {
                        return Err(err(ErrorCode::Server, "No frame for given id found"));
                    }
                }
                let url = url.to_owned();
                self.navigate(target, &url).await
            }
            "Runtime.enable" => {
                let already = self.targets.get(target).is_some_and(|t| t.runtime_enabled);
                if let Some(t) = self.targets.get_mut(target) {
                    t.runtime_enabled = true;
                }
                if !already {
                    let ev = self.context_event(target);
                    self.out.before.extend(ev);
                }
                Ok(json!({}))
            }
            "Runtime.disable" => {
                if let Some(t) = self.targets.get_mut(target) {
                    t.runtime_enabled = false;
                }
                Ok(json!({}))
            }
            "Network.enable" => {
                if let Some(t) = self.targets.get_mut(target) {
                    t.network_enabled = true;
                }
                self.settings.hub.set_network(target, true);
                Ok(json!({}))
            }
            "Network.disable" => {
                if let Some(t) = self.targets.get_mut(target) {
                    t.network_enabled = false;
                }
                self.settings.hub.set_network(target, false);
                Ok(json!({}))
            }
            "Page.addScriptToEvaluateOnNewDocument" => {
                let src = string_param(params, "source")?.to_owned();
                if src.len() > MAX_SCRIPT_BYTES {
                    return Err(err(ErrorCode::InvalidParams, "source too long"));
                }
                let Some(t) = self.targets.get_mut(target) else {
                    return Err(err(ErrorCode::Server, "Target crashed"));
                };
                if t.init_scripts.len() >= MAX_INIT_SCRIPTS {
                    return Err(err(ErrorCode::Server, "Too many scripts"));
                }
                t.script_seq += 1;
                let ident = t.script_seq.to_string();
                let world = params
                    .get("worldName")
                    .and_then(Value::as_str)
                    .filter(|w| !w.is_empty())
                    .map(str::to_owned);
                t.init_scripts.push(InitScript {
                    id: ident.clone(),
                    source: src,
                    world,
                });
                Ok(json!({ "identifier": ident }))
            }
            "Page.removeScriptToEvaluateOnNewDocument" => {
                let ident = string_param(params, "identifier")?.to_owned();
                if let Some(t) = self.targets.get_mut(target) {
                    t.init_scripts.retain(|s| s.id != ident);
                }
                Ok(json!({}))
            }
            "Page.createIsolatedWorld" => {
                let name = params
                    .get("worldName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let Some(t) = self.targets.get_mut(target) else {
                    return Err(err(ErrorCode::Server, "Target crashed"));
                };
                // Scripts run in one world; an isolated world is announced
                // with its own id so clients can wait for it.
                let runtime = t.runtime_enabled;
                let ev = self.isolated_world_event(target, &name);
                let cid = self.targets.get(target).map_or(0, |t| t.context_seq);
                if runtime {
                    self.out.before.extend(ev);
                }
                Ok(json!({ "executionContextId": cid }))
            }
            "Emulation.setUserAgentOverride" | "Network.setUserAgentOverride" => {
                let ua = string_param(params, "userAgent")?.to_owned();
                self.rules_of(target)?.set_user_agent(Some(ua));
                Ok(json!({}))
            }
            // Accepted and ignored: there is no rendering, focus, emulation,
            // security, audit or performance state to configure.
            "Audits.enable"
            | "Performance.enable"
            | "Performance.disable"
            | "Log.enable"
            | "Log.disable"
            | "WebMCP.enable"
            | "Inspector.enable"
            | "Target.setAutoAttach"
            | "Runtime.addBinding"
            | "Runtime.removeBinding"
            | "Emulation.setFocusEmulationEnabled"
            | "Emulation.setDeviceMetricsOverride"
            | "Emulation.clearDeviceMetricsOverride"
            | "Emulation.setTouchEmulationEnabled"
            | "Emulation.setEmulatedMedia"
            | "Emulation.setEmulatedVisionDeficiency"
            | "Emulation.setDefaultBackgroundColorOverride"
            | "Page.setBypassCSP"
            | "Page.bringToFront"
            | "Page.setInterceptFileChooserDialog"
            | "Network.setCacheDisabled"
            | "Network.setBypassServiceWorker"
            | "Security.setIgnoreCertificateErrors" => Ok(json!({})),
            "Network.setBlockedURLs" => {
                let urls = params
                    .get("urls")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        err(
                            ErrorCode::InvalidParams,
                            "Invalid parameters: urls: array value expected",
                        )
                    })?
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                self.rules_of(target)?.set_blocked(urls);
                Ok(json!({}))
            }
            "Network.setExtraHTTPHeaders" => {
                let obj = params
                    .get("headers")
                    .and_then(Value::as_object)
                    .ok_or_else(|| {
                        err(
                            ErrorCode::InvalidParams,
                            "Invalid parameters: headers: object value expected",
                        )
                    })?;
                let headers = obj
                    .iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                    .collect();
                self.rules_of(target)?.set_extra_headers(headers);
                Ok(json!({}))
            }
            "Network.getCookies"
            | "Network.getAllCookies"
            | "Network.setCookie"
            | "Network.setCookies"
            | "Network.deleteCookies"
            | "Network.clearBrowserCookies" => {
                let page_url = self.targets.get(target).map(|t| t.url.clone());
                self.cookies(method, params, page_url)
            }
            "Runtime.runIfWaitingForDebugger" | "DOM.enable" | "DOM.disable" => Ok(json!({})),
            "DOM.getDocument"
            | "DOM.describeNode"
            | "DOM.querySelector"
            | "DOM.querySelectorAll"
            | "DOM.getOuterHTML"
            | "DOM.getAttributes"
            | "DOM.resolveNode"
            | "DOM.requestNode"
            | "DOM.focus"
            | "DOM.getContentQuads"
            | "DOM.getBoxModel"
            | "DOM.scrollIntoViewIfNeeded"
            | "Page.getLayoutMetrics"
            | "Input.dispatchMouseEvent"
            | "Input.dispatchKeyEvent"
            | "Input.insertText" => self.runtime(target, method, params).await,
            "Runtime.evaluate"
            | "Runtime.callFunctionOn"
            | "Runtime.getProperties"
            | "Runtime.releaseObject"
            | "Runtime.releaseObjectGroup" => self.runtime(target, method, params).await,
            other => Err(err(
                ErrorCode::MethodNotFound,
                format!("'{other}' wasn't found"),
            )),
        }
    }

    fn rules_of(&self, id: &str) -> Result<&eleven_net::RequestRules, (ErrorCode, String)> {
        self.targets
            .get(id)
            .and_then(|t| t.worker.as_ref())
            .map(Worker::rules)
            .ok_or_else(|| err(ErrorCode::Server, "Target crashed"))
    }

    fn cookies(&self, method: &str, params: &Value, page_url: Option<String>) -> MethodResult {
        let jar = &self.settings.jar;
        let now = eleven_net::now_unix();
        match method {
            "Network.getCookies" => {
                let urls: Vec<String> = match params.get("urls").and_then(Value::as_array) {
                    Some(a) => a
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect(),
                    None => page_url.into_iter().collect(),
                };
                let mut out: Vec<Value> = Vec::new();
                for u in urls {
                    let Ok(u) = url::Url::parse(&u) else {
                        continue;
                    };
                    for c in jar.matching(&u, now) {
                        let v = cookie_json(&c);
                        if !out.contains(&v) {
                            out.push(v);
                        }
                    }
                }
                Ok(json!({ "cookies": out }))
            }
            "Network.getAllCookies" | "Storage.getCookies" => {
                let cookies: Vec<Value> = jar.all(now).iter().map(cookie_json).collect();
                Ok(json!({ "cookies": cookies }))
            }
            "Network.setCookie" => {
                let ok = set_cookie(jar, params, page_url.as_deref(), now);
                Ok(json!({ "success": ok }))
            }
            "Network.setCookies" | "Storage.setCookies" => {
                let list = params
                    .get("cookies")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        err(
                            ErrorCode::InvalidParams,
                            "Invalid parameters: cookies: array value expected",
                        )
                    })?;
                for c in list {
                    if !set_cookie(jar, c, page_url.as_deref(), now) {
                        return Err(err(ErrorCode::Server, "Invalid cookie fields"));
                    }
                }
                Ok(json!({}))
            }
            "Network.deleteCookies" => {
                let name = string_param(params, "name")?;
                let mut domain = params
                    .get("domain")
                    .and_then(Value::as_str)
                    .map(|d| d.trim_start_matches('.').to_ascii_lowercase());
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let target_url = params
                    .get("url")
                    .and_then(Value::as_str)
                    .and_then(|u| url::Url::parse(u).ok());
                if let (Some(u), None, None) = (&target_url, &domain, &path) {
                    // Only a url: delete the cookies that would be sent to it.
                    for c in jar.matching(u, now).iter().filter(|c| c.name == name) {
                        jar.remove(name, Some(&c.domain), Some(&c.path));
                    }
                    return Ok(json!({}));
                }
                if let Some(u) = target_url {
                    if domain.is_none() {
                        domain = u.host_str().map(str::to_ascii_lowercase);
                    }
                }
                if domain.is_none() && path.is_none() && params.get("url").is_none() {
                    return Err(err(
                        ErrorCode::InvalidParams,
                        "At least one of the url and domain needs to be specified",
                    ));
                }
                jar.remove(name, domain.as_deref(), path.as_deref());
                Ok(json!({}))
            }
            _ => {
                jar.clear();
                Ok(json!({}))
            }
        }
    }

    /// `Runtime.executionContextCreated` for the target's current context.
    fn context_event(&self, id: &str) -> Option<String> {
        let t = self.targets.get(id)?;
        let session = session_of(id);
        Some(event(
            "Runtime.executionContextCreated",
            json!({ "context": {
                "id": t.main_context,
                "origin": origin_of(&t.url),
                "name": "",
                "uniqueId": format!("{id}.{}", t.main_context),
                "auxData": { "isDefault": true, "type": "default", "frameId": id },
            }}),
            Some(&session),
        ))
    }

    /// Allocate a new context id for an isolated world and announce it.
    fn isolated_world_event(&mut self, id: &str, name: &str) -> Option<String> {
        let t = self.targets.get_mut(id)?;
        t.context_seq += 1;
        let cid = t.context_seq;
        Some(event(
            "Runtime.executionContextCreated",
            json!({ "context": {
                "id": cid, "origin": origin_of(&t.url), "name": name,
                "uniqueId": format!("{id}.{cid}"),
                "auxData": { "isDefault": false, "type": "isolated", "frameId": id },
            }}),
            Some(&session_of(id)),
        ))
    }

    async fn capture_screenshot(&mut self, target: &str, params: &Value) -> MethodResult {
        if let Some(f) = params.get("format").and_then(Value::as_str) {
            if f != "png" {
                return Err(err(
                    ErrorCode::InvalidParams,
                    "only png screenshots are supported",
                ));
            }
        }
        let full = params
            .get("captureBeyondViewport")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let r = self
            .runtime(
                target,
                "Runtime.evaluate",
                &json!({ "expression": crate::shot::SNAPSHOT_FULL_JS, "returnByValue": true, "awaitPromise": true }),
            )
            .await?;
        let snap = crate::shot::snapshot_from_result(&r)
            .ok_or_else(|| err(ErrorCode::Server, "Could not read the page"))?
            .to_owned();
        let png = tokio::task::spawn_blocking(move || crate::shot::png_from_snapshot(&snap, full))
            .await
            .map_err(|_| err(ErrorCode::Server, "Screenshot failed"))?
            .map_err(|m| err(ErrorCode::Server, &m))?;
        Ok(json!({ "data": crate::shot::to_base64(&png) }))
    }

    /// Queue a `Page.screencastFrame` (PNG, whatever format was asked) when
    /// the rendered page differs from the last frame sent. There is no push
    /// loop: a frame is produced on start and after each ack.
    async fn screencast_frame(&mut self, target: &str) -> Result<(), (ErrorCode, String)> {
        use std::hash::{Hash, Hasher};
        let r = self
            .runtime(
                target,
                "Runtime.evaluate",
                &json!({ "expression": crate::shot::SNAPSHOT_FULL_JS, "returnByValue": true, "awaitPromise": true }),
            )
            .await?;
        let snap = crate::shot::snapshot_from_result(&r)
            .ok_or_else(|| err(ErrorCode::Server, "Could not read the page"))?
            .to_owned();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        snap.hash(&mut h);
        let hash = h.finish();
        let Some((id, last)) = self.targets.get(target).and_then(|t| t.screencast) else {
            return Ok(());
        };
        if last == hash {
            return Ok(());
        }
        let size = serde_json::from_str::<Value>(&snap).ok();
        let dim = |i: usize| {
            size.as_ref()
                .and_then(|v| v.get(i))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        };
        let (w, hgt) = (dim(0), dim(1));
        let png = tokio::task::spawn_blocking(move || crate::shot::png_from_snapshot(&snap, false))
            .await
            .map_err(|_| err(ErrorCode::Server, "Screenshot failed"))?
            .map_err(|m| err(ErrorCode::Server, &m))?;
        if let Some(t) = self.targets.get_mut(target) {
            t.screencast = Some((id + 1, hash));
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        self.out.after.push(event(
            "Page.screencastFrame",
            json!({
                "data": crate::shot::to_base64(&png),
                "metadata": {
                    "offsetTop": 0, "pageScaleFactor": 1, "deviceWidth": w,
                    "deviceHeight": hgt, "scrollOffsetX": 0, "scrollOffsetY": 0,
                    "timestamp": ts,
                },
                "sessionId": id,
            }),
            Some(&session_of(target)),
        ));
        Ok(())
    }

    async fn print_to_pdf(&mut self, target: &str) -> MethodResult {
        let r = self
            .runtime(
                target,
                "Runtime.evaluate",
                &json!({ "expression": crate::shot::SNAPSHOT_FULL_JS, "returnByValue": true, "awaitPromise": true }),
            )
            .await?;
        let snap = crate::shot::snapshot_from_result(&r)
            .ok_or_else(|| err(ErrorCode::Server, "Could not read the page"))?
            .to_owned();
        let pdf = tokio::task::spawn_blocking(move || crate::shot::pdf_from_snapshot(&snap))
            .await
            .map_err(|_| err(ErrorCode::Server, "PDF rendering failed"))?
            .map_err(|m| err(ErrorCode::Server, &m))?;
        Ok(json!({ "data": crate::shot::to_base64(&pdf) }))
    }

    async fn runtime(&mut self, id: &str, method: &str, params: &Value) -> MethodResult {
        let result = match self.targets.get(id).and_then(|t| t.worker.as_ref()) {
            Some(w) => w.runtime(method, params.clone()).await,
            None => return Err(err(ErrorCode::Server, "Target crashed")),
        };
        let out = match result {
            Ok(v) => v,
            Err(e) => {
                if let Some(t) = self.targets.get_mut(id) {
                    t.worker = None;
                }
                let msg = match e {
                    WorkerError::TimedOut => "Runtime command timed out",
                    WorkerError::Gone => "Target crashed",
                };
                return Err(err(ErrorCode::Server, msg));
            }
        };
        self.drain_events(id).await;
        if let Some(e) = out.get("__error") {
            let code = if e["code"] == -32602 {
                ErrorCode::InvalidParams
            } else {
                ErrorCode::Server
            };
            return Err(err(code, e["message"].as_str().unwrap_or("error")));
        }
        Ok(out)
    }

    /// Turn console output and uncaught errors into Runtime events.
    async fn drain_events(&mut self, id: &str) {
        let Some(t) = self.targets.get(id) else {
            return;
        };
        if !t.runtime_enabled {
            // Still drain so the buffers do not grow without bound.
            if let Some(w) = t.worker.as_ref() {
                let _ = w.drain().await;
            }
            return;
        }
        let ctx = t.main_context;
        let Some(w) = t.worker.as_ref() else {
            return;
        };
        let Ok(d) = w.drain().await else {
            return;
        };
        let session = session_of(id);
        let ts_ms = now_secs() * 1000.0;
        for (level, text) in d.console {
            let kind = match level.as_str() {
                "warn" => "warning",
                "log" | "info" | "debug" | "error" | "trace" => level.as_str(),
                _ => "log",
            };
            let kind = kind.to_owned();
            self.out.after.push(event(
                "Runtime.consoleAPICalled",
                json!({
                    "type": kind,
                    "args": [{ "type": "string", "value": text }],
                    "executionContextId": ctx,
                    "timestamp": ts_ms,
                }),
                Some(&session),
            ));
        }
        for (n, text) in d.errors.into_iter().enumerate() {
            self.out.after.push(event(
                "Runtime.exceptionThrown",
                json!({
                    "timestamp": ts_ms,
                    "exceptionDetails": {
                        "exceptionId": n + 1,
                        "text": "Uncaught",
                        "lineNumber": 0,
                        "columnNumber": 0,
                        "exception": { "type": "string", "value": text },
                        "executionContextId": ctx,
                    },
                }),
                Some(&session),
            ));
        }
    }

    /// Handle one text message. Returns the messages to send, in order:
    /// events produced before the response, the response, later events.
    ///
    /// Never panics: a panicking method becomes an internal error response.
    pub async fn handle(&mut self, text: &str) -> Vec<String> {
        let value: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(_) => {
                return vec![
                    json!({ "error": error_body(ErrorCode::ParseError, "Invalid JSON") })
                        .to_string(),
                ]
            }
        };
        let Some(obj) = value.as_object() else {
            return vec![json!({ "error": error_body(ErrorCode::InvalidRequest, "Message must be an object") }).to_string()];
        };
        let Some(id) = obj.get("id").and_then(Value::as_i64) else {
            return vec![json!({ "error": error_body(ErrorCode::InvalidRequest, "Message must have integer 'id' property") }).to_string()];
        };
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return vec![json!({ "id": id, "error": error_body(ErrorCode::InvalidRequest, "Message must have string 'method' property") }).to_string()];
        };
        let session_id = obj.get("sessionId").and_then(Value::as_str);
        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

        self.out = Out::default();
        let fut = async {
            match session_id {
                Some(sid) => match self.target_of_session(sid) {
                    Some(t) => self.dispatch_session(&t, method, &params).await,
                    None => Err(err(
                        ErrorCode::SessionNotFound,
                        "Session with given id not found.",
                    )),
                },
                None => self.dispatch(method, &params).await,
            }
        };
        let result = AssertUnwindSafe(fut)
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(err(ErrorCode::Internal, "internal error (panic)")));

        // Debug aid: ELEVEN_CDP_TRACE=1 logs failures, =all logs every command.
        if let Ok(mode) = std::env::var("ELEVEN_CDP_TRACE") {
            match &result {
                Err((code, msg)) => eprintln!("cdp error {method}: {} {msg}", *code as i32),
                Ok(_) if mode == "all" => eprintln!("cdp ok {method} {params}"),
                Ok(_) => {}
            }
        }
        let mut resp: Map<String, Value> = Map::new();
        resp.insert("id".into(), json!(id));
        match result {
            Ok(r) => resp.insert("result".into(), r),
            Err((code, msg)) => resp.insert("error".into(), error_body(code, &msg)),
        };
        if let Some(sid) = session_id {
            resp.insert("sessionId".into(), json!(sid));
        }
        let out = std::mem::take(&mut self.out);
        let mut msgs = out.before;
        msgs.push(Value::Object(resp).to_string());
        msgs.extend(out.after);
        msgs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn last(c: &mut Connection, text: &str) -> Value {
        serde_json::from_str(c.handle(text).await.last().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn version_roundtrip() {
        let v = last(
            &mut Connection::new(),
            r#"{"id":7,"method":"Browser.getVersion"}"#,
        )
        .await;
        assert_eq!(v["id"], 7);
        assert_eq!(v["result"]["protocolVersion"], "1.3");
        assert!(v["result"]["product"]
            .as_str()
            .unwrap()
            .starts_with("11Browser/"));
    }

    #[tokio::test]
    async fn malformed_messages_get_errors_not_panics() {
        let mut c = Connection::new();
        assert_eq!(last(&mut c, "not json").await["error"]["code"], -32700);
        assert_eq!(last(&mut c, "[1,2]").await["error"]["code"], -32600);
        assert_eq!(
            last(&mut c, r#"{"method":"x"}"#).await["error"]["code"],
            -32600
        );
        assert_eq!(
            last(&mut c, r#"{"id":"1","method":"x"}"#).await["error"]["code"],
            -32600
        );
        let v = last(&mut c, r#"{"id":3,"method":5}"#).await;
        assert_eq!(v["id"], 3);
        assert_eq!(v["error"]["code"], -32600);
        let v = last(&mut c, r#"{"id":4,"method":"Nope.nothing"}"#).await;
        assert_eq!(v["id"], 4);
        assert_eq!(v["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn unknown_session_is_reported_and_echoed() {
        let v = last(
            &mut Connection::new(),
            r#"{"id":1,"method":"Page.enable","sessionId":"x-session"}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32001);
        assert_eq!(v["sessionId"], "x-session");
    }

    #[tokio::test]
    async fn huge_and_nested_input_is_safe() {
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert_eq!(
            last(&mut Connection::new(), &deep).await["error"]["code"],
            -32700
        );
    }

    #[tokio::test]
    async fn target_lifecycle() {
        let mut c = Connection::new();
        let v = last(
            &mut c,
            r#"{"id":1,"method":"Target.createTarget","params":{"url":"about:blank"}}"#,
        )
        .await;
        let tid = v["result"]["targetId"].as_str().unwrap().to_owned();
        assert_eq!(c.target_count(), 1);

        let msgs = c
            .handle(&format!(
                r#"{{"id":2,"method":"Target.attachToTarget","params":{{"targetId":"{tid}","flatten":true}}}}"#
            ))
            .await;
        assert_eq!(msgs.len(), 2);
        let ev: Value = serde_json::from_str(&msgs[0]).unwrap();
        assert_eq!(ev["method"], "Target.attachedToTarget");
        assert_eq!(ev["params"]["sessionId"], format!("{tid}-session"));
        assert_eq!(ev["params"]["targetInfo"]["canAccessOpener"], false);
        // Attaching again is idempotent and sends no second event.
        let again = c
            .handle(&format!(
                r#"{{"id":3,"method":"Target.attachToTarget","params":{{"targetId":"{tid}"}}}}"#
            ))
            .await;
        assert_eq!(again.len(), 1);

        let msgs = c
            .handle(&format!(
                r#"{{"id":4,"method":"Target.closeTarget","params":{{"targetId":"{tid}"}}}}"#
            ))
            .await;
        let names: Vec<String> = msgs
            .iter()
            .map(|m| {
                let v: Value = serde_json::from_str(m).unwrap();
                v["method"].as_str().unwrap_or("response").to_owned()
            })
            .collect();
        assert_eq!(
            names,
            [
                "Target.detachedFromTarget",
                "Target.targetDestroyed",
                "response"
            ]
        );
        assert_eq!(c.target_count(), 0);
    }

    #[tokio::test]
    async fn target_cap_is_enforced() {
        let mut c = Connection::new();
        for i in 0..MAX_TARGETS {
            let v = last(
                &mut c,
                &format!(r#"{{"id":{i},"method":"Target.createTarget","params":{{"url":""}}}}"#),
            )
            .await;
            assert!(v["result"]["targetId"].is_string());
        }
        let v = last(
            &mut c,
            r#"{"id":999,"method":"Target.createTarget","params":{"url":""}}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32000);
    }
}
