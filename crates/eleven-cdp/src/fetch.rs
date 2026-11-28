//! The CDP `Fetch` domain: live request interception.
//!
//! A page's request hits `eleven_net::Client`, which asks the interceptor
//! installed here. The interceptor parks the request, tells the websocket
//! loop to emit `Fetch.requestPaused`, and waits for the client's
//! `continueRequest`, `fulfillRequest` or `failRequest`. Those commands are
//! answered by [`FetchHub::handle`] directly from the websocket loop, so they
//! work while a navigation or another command is still running.
//!
//! Rewritten requests go back through the client's SSRF checks.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use eleven_net::{glob_match, Decision, Interceptor, Method, Overrides, Request};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

/// How long a paused request waits for the client before it fails.
const PAUSE_TIMEOUT: Duration = Duration::from_secs(30);
/// Most requests that may be paused at once, per connection.
const MAX_PENDING: usize = 256;

/// A request waiting for the client's decision.
pub struct Paused {
    pub target: String,
    pub request_id: String,
    pub req: Request,
    pub resource_type: &'static str,
    /// Also announce the request with `Network.requestWillBeSent` first, so
    /// clients that pair it with the paused event see both while the request
    /// waits (the navigation cannot finish until the client decides).
    pub announce: bool,
}

impl Paused {
    /// The events for this request: an optional `Network.requestWillBeSent`,
    /// then `Fetch.requestPaused`.
    pub fn to_events(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.announce {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64());
            let headers: serde_json::Map<String, Value> = self
                .req
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            out.push(
                json!({
                    "method": "Network.requestWillBeSent",
                    "params": {
                        "requestId": self.request_id,
                        "loaderId": self.request_id,
                        "documentURL": self.req.url.as_str(),
                        "request": {
                            "url": self.req.url.as_str(),
                            "method": self.req.method.as_str(),
                            "headers": headers,
                            "initialPriority": "VeryHigh",
                            "referrerPolicy": "strict-origin-when-cross-origin",
                        },
                        "timestamp": ts, "wallTime": ts,
                        "initiator": { "type": "other" },
                        "type": self.resource_type,
                        "frameId": self.target,
                        "hasUserGesture": false,
                    },
                    "sessionId": format!("{}-session", self.target),
                })
                .to_string(),
            );
        }
        out.push(self.to_event());
        out
    }

    /// The `Fetch.requestPaused` event for this request.
    pub fn to_event(&self) -> String {
        let headers: serde_json::Map<String, Value> = self
            .req
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        let mut request = json!({
            "url": self.req.url.as_str(),
            "method": self.req.method.as_str(),
            "headers": headers,
            "initialPriority": "High",
            "referrerPolicy": "strict-origin-when-cross-origin",
        });
        if let (Some(body), Some(o)) = (&self.req.body, request.as_object_mut()) {
            o.insert("hasPostData".into(), json!(true));
            o.insert("postData".into(), json!(String::from_utf8_lossy(body)));
        }
        json!({
            "method": "Fetch.requestPaused",
            "params": {
                "requestId": self.request_id,
                "request": request,
                "frameId": self.target,
                "resourceType": self.resource_type,
                "networkId": self.request_id,
            },
            "sessionId": format!("{}-session", self.target),
        })
        .to_string()
    }
}

struct Pending {
    target: String,
    tx: oneshot::Sender<Decision>,
}

#[derive(Default)]
struct Inner {
    /// Registered targets and their enabled URL patterns (empty = off).
    targets: HashMap<String, Vec<String>>,
    pending: HashMap<String, Pending>,
    seq: u64,
    /// Targets whose client enabled the Network domain.
    network: std::collections::HashSet<String>,
    /// Per target, the id of the document request last announced live.
    announced: HashMap<String, String>,
}

pub struct FetchHub {
    inner: Mutex<Inner>,
    tx: mpsc::UnboundedSender<Paused>,
}

impl std::fmt::Debug for FetchHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FetchHub")
    }
}

impl Default for FetchHub {
    fn default() -> Self {
        // Nobody listens: a paused request would be let through at once.
        let (tx, _rx) = mpsc::unbounded_channel();
        Self {
            inner: Mutex::default(),
            tx,
        }
    }
}

impl FetchHub {
    pub fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<Paused>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                inner: Mutex::default(),
                tx,
            }),
            rx,
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn register(&self, target: &str) {
        self.lock().targets.insert(target.to_owned(), Vec::new());
    }

    /// Turn interception off for `target` and let its paused requests go.
    pub fn release(&self, target: &str) {
        let mut inner = self.lock();
        if let Some(p) = inner.targets.get_mut(target) {
            p.clear();
        }
        let ids: Vec<String> = inner
            .pending
            .iter()
            .filter(|(_, p)| p.target == target)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(p) = inner.pending.remove(&id) {
                let _ = p.tx.send(Decision::Continue(Overrides::default()));
            }
        }
    }

    pub fn unregister(&self, target: &str) {
        self.release(target);
        let mut inner = self.lock();
        inner.targets.remove(target);
        inner.network.remove(target);
        inner.announced.remove(target);
    }

    /// Record whether `target`'s client has the Network domain enabled.
    pub fn set_network(&self, target: &str, on: bool) {
        let mut inner = self.lock();
        if on {
            inner.network.insert(target.to_owned());
        } else {
            inner.network.remove(target);
        }
    }

    /// The document request id announced live during the last navigation, if
    /// any. The caller then skips its own `Network.requestWillBeSent`.
    pub fn take_announced(&self, target: &str) -> Option<String> {
        self.lock().announced.remove(target)
    }

    pub fn interceptor(self: &Arc<Self>, target: &str) -> Arc<dyn Interceptor> {
        Arc::new(TargetInterceptor {
            hub: self.clone(),
            target: target.to_owned(),
        })
    }

    /// Answer a `Fetch.*` command, or `None` if `msg` is something else.
    pub fn handle(&self, msg: &Value) -> Option<String> {
        let method = msg.get("method")?.as_str()?;
        if !method.starts_with("Fetch.") {
            return None;
        }
        let id = msg.get("id").and_then(Value::as_i64)?;
        let session = msg.get("sessionId").and_then(Value::as_str);
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
        let result = self.run(method, session, &params);
        let mut out = match result {
            Ok(v) => json!({ "id": id, "result": v }),
            Err((code, m)) => json!({ "id": id, "error": { "code": code, "message": m } }),
        };
        if let (Some(s), Some(o)) = (session, out.as_object_mut()) {
            o.insert("sessionId".into(), json!(s));
        }
        Some(out.to_string())
    }

    fn run(&self, method: &str, session: Option<&str>, p: &Value) -> Result<Value, (i32, String)> {
        let Some(session) = session else {
            return Err((-32000, "Fetch requires a session".into()));
        };
        let target = session
            .strip_suffix("-session")
            .filter(|t| self.lock().targets.contains_key(*t))
            .ok_or((-32001, "Session with given id not found.".to_owned()))?
            .to_owned();
        let bad = |m: &str| (-32602, format!("Invalid parameters: {m}"));
        match method {
            "Fetch.enable" => {
                let patterns: Vec<String> = match p.get("patterns").and_then(Value::as_array) {
                    None => vec!["*".to_owned()],
                    Some(a) => a
                        .iter()
                        .filter(|x| {
                            x.get("requestStage")
                                .and_then(Value::as_str)
                                .is_none_or(|s| s == "Request")
                        })
                        .map(|x| {
                            x.get("urlPattern")
                                .and_then(Value::as_str)
                                .unwrap_or("*")
                                .to_owned()
                        })
                        .collect(),
                };
                if let Some(t) = self.lock().targets.get_mut(&target) {
                    *t = patterns;
                }
                Ok(json!({}))
            }
            "Fetch.disable" => {
                self.release(&target);
                Ok(json!({}))
            }
            "Fetch.continueRequest" | "Fetch.fulfillRequest" | "Fetch.failRequest" => {
                let rid = p
                    .get("requestId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| bad("requestId: string value expected"))?;
                let decision = decision_for(method, p).map_err(|m| bad(&m))?;
                let mut inner = self.lock();
                let owned = inner.pending.get(rid).is_some_and(|x| x.target == target);
                if !owned {
                    return Err((-32602, "Invalid InterceptionId.".into()));
                }
                if let Some(x) = inner.pending.remove(rid) {
                    let _ = x.tx.send(decision);
                }
                Ok(json!({}))
            }
            other => Err((-32601, format!("'{other}' wasn't found"))),
        }
    }
}

fn pairs(v: Option<&Value>) -> Result<Option<Vec<(String, String)>>, String> {
    let Some(a) = v.and_then(Value::as_array) else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for h in a {
        match (
            h.get("name").and_then(Value::as_str),
            h.get("value").and_then(Value::as_str),
        ) {
            (Some(n), Some(v)) => out.push((n.to_owned(), v.to_owned())),
            _ => return Err("headers: name and value strings expected".into()),
        }
    }
    Ok(Some(out))
}

fn b64(v: Option<&Value>) -> Result<Option<Vec<u8>>, String> {
    match v.and_then(Value::as_str) {
        None => Ok(None),
        Some(s) => STANDARD
            .decode(s)
            .map(Some)
            .map_err(|_| "base64 content expected".to_owned()),
    }
}

fn decision_for(method: &str, p: &Value) -> Result<Decision, String> {
    match method {
        "Fetch.continueRequest" => {
            let url = match p.get("url").and_then(Value::as_str) {
                Some(u) => Some(url::Url::parse(u).map_err(|_| "url: invalid".to_owned())?),
                None => None,
            };
            let method = match p.get("method").and_then(Value::as_str) {
                Some(m) => Some(
                    Method::from_bytes(m.as_bytes()).map_err(|_| "method: invalid".to_owned())?,
                ),
                None => None,
            };
            Ok(Decision::Continue(Overrides {
                url,
                method,
                headers: pairs(p.get("headers"))?,
                body: b64(p.get("postData"))?,
            }))
        }
        "Fetch.fulfillRequest" => {
            let status = p
                .get("responseCode")
                .and_then(Value::as_u64)
                .filter(|c| (100..=599).contains(c))
                .ok_or("responseCode: integer 100-599 expected")?;
            Ok(Decision::Fulfill {
                status: status as u16,
                headers: pairs(p.get("responseHeaders"))?.unwrap_or_default(),
                body: b64(p.get("body"))?.unwrap_or_default(),
            })
        }
        _ => {
            let reason = p
                .get("errorReason")
                .and_then(Value::as_str)
                .ok_or("errorReason: string value expected")?;
            Ok(Decision::Fail(reason.to_owned()))
        }
    }
}

/// CDP `errorReason` to Chrome's net error text.
pub fn reason_text(reason: &str) -> &'static str {
    match reason {
        "Aborted" => "net::ERR_ABORTED",
        "AccessDenied" => "net::ERR_ACCESS_DENIED",
        "AddressUnreachable" => "net::ERR_ADDRESS_UNREACHABLE",
        "BlockedByClient" => "net::ERR_BLOCKED_BY_CLIENT",
        "BlockedByResponse" => "net::ERR_BLOCKED_BY_RESPONSE",
        "ConnectionAborted" => "net::ERR_CONNECTION_ABORTED",
        "ConnectionClosed" => "net::ERR_CONNECTION_CLOSED",
        "ConnectionFailed" => "net::ERR_CONNECTION_FAILED",
        "ConnectionRefused" => "net::ERR_CONNECTION_REFUSED",
        "ConnectionReset" => "net::ERR_CONNECTION_RESET",
        "InternetDisconnected" => "net::ERR_INTERNET_DISCONNECTED",
        "NameNotResolved" => "net::ERR_NAME_NOT_RESOLVED",
        "TimedOut" => "net::ERR_TIMED_OUT",
        _ => "net::ERR_FAILED",
    }
}

struct TargetInterceptor {
    hub: Arc<FetchHub>,
    target: String,
}

impl Interceptor for TargetInterceptor {
    fn intercept<'a>(
        &'a self,
        req: &'a Request,
        document: bool,
    ) -> Pin<Box<dyn Future<Output = Decision> + Send + 'a>> {
        Box::pin(async move {
            let proceed = || Decision::Continue(Overrides::default());
            let (rid, rx) = {
                let mut inner = self.hub.lock();
                let matches = inner
                    .targets
                    .get(&self.target)
                    .is_some_and(|ps| ps.iter().any(|p| glob_match(p, req.url.as_str())));
                if !matches {
                    return proceed();
                }
                if inner.pending.len() >= MAX_PENDING {
                    return Decision::Fail("Failed".into());
                }
                inner.seq += 1;
                let rid = format!("interception-job-{}.0", inner.seq);
                if document && inner.network.contains(&self.target) {
                    inner.announced.insert(self.target.clone(), rid.clone());
                }
                let (tx, rx) = oneshot::channel();
                inner.pending.insert(
                    rid.clone(),
                    Pending {
                        target: self.target.clone(),
                        tx,
                    },
                );
                (rid, rx)
            };
            let announce = document && self.hub.lock().announced.get(&self.target) == Some(&rid);
            let sent = self.hub.tx.send(Paused {
                target: self.target.clone(),
                request_id: rid.clone(),
                req: req.clone(),
                resource_type: if document { "Document" } else { "Other" },
                announce,
            });
            if sent.is_err() {
                self.hub.lock().pending.remove(&rid);
                return proceed();
            }
            match tokio::time::timeout(PAUSE_TIMEOUT, rx).await {
                Ok(Ok(d)) => d,
                Ok(Err(_)) => proceed(),
                Err(_) => {
                    self.hub.lock().pending.remove(&rid);
                    Decision::Fail("TimedOut".into())
                }
            }
        })
    }
}
