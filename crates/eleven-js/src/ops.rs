//! Rust operations callable from JavaScript.
//!
//! Every op body runs through [`guard`], which converts a Rust panic into a
//! JavaScript exception. A panic must never unwind across the V8 boundary.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::Arc;

use deno_core::{op2, OpState};
use deno_error::JsErrorBox;
use eleven_dom::{Dom, NodeData, NodeId, NodeRef};
use futures_util::FutureExt;
use serde_json::{json, Value};

/// Run an op body, turning a panic into a catchable JS error.
pub fn guard<T>(f: impl FnOnce() -> Result<T, JsErrorBox>) -> Result<T, JsErrorBox> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned());
            Err(JsErrorBox::generic(format!(
                "internal error (panic): {msg}"
            )))
        }
    }
}

/// Liveness check used by the bootstrap and tests.
#[op2]
#[string]
pub fn op_eleven_ping(#[string] s: String) -> Result<String, JsErrorBox> {
    guard(|| Ok(format!("pong:{s}")))
}

/// The page's DOM, stored in the runtime's `OpState`.
///
/// The set holds `<script>` elements that must never execute: scripts that
/// already ran, and scripts created by an `innerHTML` assignment.
pub struct DomState(pub Dom, pub HashSet<NodeRef>);

impl DomState {
    pub fn new(dom: Dom) -> Self {
        Self(dom, HashSet::new())
    }
}

/// Geometry for one document: border boxes `[x, y, width, height]` by DOM node
/// index, plus the document height.
#[derive(Debug, Default, Clone)]
pub struct GeoLayout {
    pub boxes: std::collections::HashMap<u32, [f32; 4]>,
    pub height: f32,
}

/// Computes layout for a document at a viewport width. Installed by the host
/// (the CDP crate, when built with rendering); without one, geometry is empty.
pub type LayoutHook = std::sync::Arc<dyn Fn(&Dom, f32) -> GeoLayout + Send + Sync>;

/// Layout state in `OpState`: the hook, a revision bumped by every DOM
/// mutation, and the layout cached for the last revision.
pub struct Geo {
    pub hook: Option<LayoutHook>,
    pub rev: u64,
    pub viewport: (f32, f32),
    cached: Option<(u64, GeoLayout)>,
}

impl Default for Geo {
    fn default() -> Self {
        Self {
            hook: None,
            rev: 0,
            viewport: (800.0, 600.0),
            cached: None,
        }
    }
}

impl Geo {
    fn layout(&mut self, dom: &Dom) -> Option<&GeoLayout> {
        let hook = self.hook.clone()?;
        if self.cached.as_ref().is_none_or(|(r, _)| *r != self.rev) {
            self.cached = Some((self.rev, hook(dom, self.viewport.0)));
        }
        self.cached.as_ref().map(|(_, l)| l)
    }
}

/// DOM methods that only read; every other method invalidates the layout.
const READ_ONLY: &[&str] = &[
    "doc",
    "info",
    "templateContent",
    "children",
    "getAttr",
    "attrNames",
    "data",
    "textContent",
    "outerHTML",
    "innerHTML",
    "query",
    "queryAll",
    "matches",
    "closest",
];

/// `layoutBox node` -> `[x, y, w, h]` or null; `layoutHit x y` -> the
/// innermost element under the point (later siblings paint on top);
/// `layoutMetrics` -> `[viewport w, viewport h, document height]`, or null
/// when the host installed no layout.
fn geo_query(geo: &mut Geo, dom: &Dom, method: &str, args: &[Value]) -> Result<Value, String> {
    let viewport = geo.viewport;
    let Some(layout) = geo.layout(dom) else {
        return Ok(Value::Null);
    };
    match method {
        "layoutMetrics" => Ok(json!([viewport.0, viewport.1, layout.height])),
        "layoutBox" => {
            let n = node_arg(dom, args, 0)?;
            Ok(layout
                .boxes
                .get(&n.index())
                .map_or(Value::Null, |b| json!(b)))
        }
        "layoutHit" => {
            let num = |i: usize| args.get(i).and_then(Value::as_f64).unwrap_or(f64::NAN) as f32;
            let (x, y) = (num(0), num(1));
            // Document order: a later box on top of an earlier one wins, and
            // a descendant comes after its ancestor, so the last hit is innermost.
            let mut hit = None;
            for id in dom.descendants(dom.document()) {
                if dom.element(id).is_none() {
                    continue;
                }
                if let Some(b) = layout.boxes.get(&id.index()) {
                    if x >= b[0] && x < b[0] + b[2] && y >= b[1] && y < b[1] + b[3] {
                        hit = Some(id);
                    }
                }
            }
            Ok(to_ref(dom, hit))
        }
        other => Err(format!("unknown dom method: {other}")),
    }
}

/// Single entry point for DOM operations: `method` plus a JSON argument list.
/// Nodes cross the boundary as `[index, generation]` pairs.
#[op2]
#[serde]
pub fn op_eleven_dom(
    state: &mut OpState,
    #[string] method: String,
    #[serde] args: Vec<serde_json::Value>,
) -> Result<serde_json::Value, JsErrorBox> {
    guard(|| {
        let mut geo = state.try_take::<Geo>().unwrap_or_default();
        let result = (|| {
            let st = state
                .try_borrow_mut::<DomState>()
                .ok_or_else(|| JsErrorBox::generic("no document loaded"))?;
            let DomState(dom, started) = st;
            if method.starts_with("layout") {
                return geo_query(&mut geo, dom, &method, &args).map_err(JsErrorBox::generic);
            }
            if !READ_ONLY.contains(&method.as_str()) {
                geo.rev = geo.rev.wrapping_add(1);
            }
            dom_call(dom, started, &method, &args).map_err(JsErrorBox::generic)
        })();
        state.put(geo);
        result
    })
}

/// Fill `n` cryptographically random bytes (at most 65536, like `getRandomValues`).
#[op2]
#[buffer]
pub fn op_eleven_random(#[smi] n: u32) -> Result<Vec<u8>, JsErrorBox> {
    guard(|| {
        if n > 65_536 {
            return Err(JsErrorBox::generic("QuotaExceededError"));
        }
        let mut buf = vec![0u8; n as usize];
        getrandom::fill(&mut buf).map_err(|e| JsErrorBox::generic(e.to_string()))?;
        Ok(buf)
    })
}

fn url_parts(u: &url::Url) -> serde_json::Value {
    let host = u.host_str().unwrap_or("");
    let port = u.port().map(|p| p.to_string()).unwrap_or_default();
    json!({
        "href": u.as_str(),
        "protocol": format!("{}:", u.scheme()),
        "username": u.username(),
        "password": u.password().unwrap_or(""),
        "hostname": host,
        "port": port,
        "pathname": u.path(),
        "search": u.query().filter(|q| !q.is_empty()).map(|q| format!("?{q}")).unwrap_or_default(),
        "hash": u.fragment().filter(|f| !f.is_empty()).map(|f| format!("#{f}")).unwrap_or_default(),
        "origin": u.origin().ascii_serialization(),
    })
}

/// Parse a URL (WHATWG rules) against an optional base.
#[op2]
#[serde]
pub fn op_eleven_url_parse(
    #[string] input: String,
    #[string] base: Option<String>,
) -> Result<serde_json::Value, JsErrorBox> {
    guard(|| {
        let parsed = match base.as_deref().filter(|b| !b.is_empty()) {
            Some(b) => url::Url::parse(b)
                .and_then(|b| b.join(&input))
                .map_err(|e| e.to_string()),
            None => url::Url::parse(&input).map_err(|e| e.to_string()),
        };
        parsed
            .map(|u| url_parts(&u))
            .map_err(|_| JsErrorBox::type_error(format!("Invalid URL: {input}")))
    })
}

/// Apply a URL setter (`pathname`, `search`, ...) and return the new parts.
#[op2]
#[serde]
pub fn op_eleven_url_set(
    #[string] href: String,
    #[string] field: String,
    #[string] value: String,
) -> Result<serde_json::Value, JsErrorBox> {
    guard(|| {
        let mut u = url::Url::parse(&href).map_err(|e| JsErrorBox::type_error(e.to_string()))?;
        match field.as_str() {
            "protocol" => {
                let _ = u.set_scheme(value.trim_end_matches(':'));
            }
            "username" => {
                let _ = u.set_username(&value);
            }
            "password" => {
                let _ = u.set_password(Some(&value));
            }
            "hostname" => {
                let _ = u.set_host(Some(&value));
            }
            "port" => {
                let _ = u.set_port(value.parse().ok());
            }
            "pathname" => u.set_path(&value),
            "search" => u.set_query(Some(value.trim_start_matches('?')).filter(|q| !q.is_empty())),
            "hash" => {
                u.set_fragment(Some(value.trim_start_matches('#')).filter(|f| !f.is_empty()));
            }
            other => return Err(JsErrorBox::generic(format!("unknown url field: {other}"))),
        }
        Ok(url_parts(&u))
    })
}

// ---- network ----------------------------------------------------------------

/// Most response bodies kept between `op_eleven_fetch` and its body read.
const MAX_PENDING_BODIES: usize = 64;

/// Network state in `OpState`: the HTTP client (built on first use unless the
/// host installed one), the cookie jar it shares with `document.cookie`, and
/// response bodies waiting to be read.
pub struct NetState {
    pub client: Option<Arc<eleven_net::Client>>,
    pub jar: Arc<eleven_net::CookieJar>,
    pub user_agent: Option<String>,
    bodies: BTreeMap<u32, Vec<u8>>,
    next_body: u32,
}

impl Default for NetState {
    fn default() -> Self {
        Self {
            client: None,
            jar: Arc::new(eleven_net::CookieJar::new()),
            user_agent: None,
            bodies: BTreeMap::new(),
            next_body: 1,
        }
    }
}

impl NetState {
    /// Use `client` (and its cookie jar) for all page requests.
    pub fn install(&mut self, client: Arc<eleven_net::Client>) {
        self.jar = client.cookie_jar().clone();
        self.client = Some(client);
    }

    pub fn client(&mut self) -> Result<Arc<eleven_net::Client>, JsErrorBox> {
        if let Some(c) = &self.client {
            return Ok(c.clone());
        }
        let mut b = eleven_net::Client::builder().cookie_jar(self.jar.clone());
        if let Some(ua) = &self.user_agent {
            b = b.user_agent(ua.clone());
        }
        let c = Arc::new(b.build().map_err(|e| JsErrorBox::generic(e.to_string()))?);
        self.client = Some(c.clone());
        Ok(c)
    }

    fn store_body(&mut self, body: Vec<u8>) -> u32 {
        while self.bodies.len() >= MAX_PENDING_BODIES {
            self.bodies.pop_first();
        }
        let id = self.next_body;
        self.next_body = self.next_body.wrapping_add(1).max(1);
        self.bodies.insert(id, body);
        id
    }
}

fn fetch_failed(e: impl std::fmt::Display) -> JsErrorBox {
    JsErrorBox::type_error(format!("Failed to fetch: {e}"))
}

fn build_request(req: &Value, body: Vec<u8>) -> Result<eleven_net::Request, JsErrorBox> {
    let method = req["method"].as_str().unwrap_or("GET");
    let method = eleven_net::Method::from_bytes(method.as_bytes())
        .map_err(|_| fetch_failed("bad method"))?;
    let url = req["url"]
        .as_str()
        .ok_or_else(|| fetch_failed("missing url"))
        .and_then(|u| url::Url::parse(u).map_err(fetch_failed))?;
    let headers = req["headers"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| Some((p[0].as_str()?.to_owned(), p[1].as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let has_body = req["hasBody"] == true;
    Ok(eleven_net::Request {
        method,
        url,
        headers,
        body: has_body.then_some(body),
    })
}

/// Perform an HTTP request through `eleven-net` (SSRF policy, redirects and
/// cookies included). Returns the response head; read the body with
/// `op_eleven_fetch_body`.
#[op2(async(lazy))]
#[serde]
pub async fn op_eleven_fetch(
    state: Rc<RefCell<OpState>>,
    #[serde] req: serde_json::Value,
    #[buffer(copy)] body: Vec<u8>,
) -> Result<serde_json::Value, JsErrorBox> {
    let work = async {
        let (client, request) = {
            let mut st = state.borrow_mut();
            let net = st
                .try_borrow_mut::<NetState>()
                .ok_or_else(|| JsErrorBox::generic("network unavailable"))?;
            (net.client()?, build_request(&req, body)?)
        };
        let resp = client.send(request).await.map_err(fetch_failed)?;
        let headers: Vec<Value> = resp
            .headers
            .iter()
            .map(|(k, v)| json!([k.as_str(), String::from_utf8_lossy(v.as_bytes())]))
            .collect();
        let head = json!({
            "status": resp.status,
            "url": resp.url.as_str(),
            "redirected": !resp.redirects.is_empty(),
            "headers": headers,
        });
        let mut st = state.borrow_mut();
        let net = st
            .try_borrow_mut::<NetState>()
            .ok_or_else(|| JsErrorBox::generic("network unavailable"))?;
        let id = net.store_body(resp.body);
        Ok::<_, JsErrorBox>((head, id))
    };
    // A panic inside the request path must not unwind into the runtime.
    match AssertUnwindSafe(work).catch_unwind().await {
        Ok(Ok((mut head, id))) => {
            head["bodyId"] = json!(id);
            Ok(head)
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err(JsErrorBox::generic("internal error (panic) during fetch")),
    }
}

/// Take the body stored by `op_eleven_fetch` (empty if already taken).
#[op2]
#[buffer]
pub fn op_eleven_fetch_body(state: &mut OpState, #[smi] id: u32) -> Result<Vec<u8>, JsErrorBox> {
    guard(|| {
        Ok(state
            .try_borrow_mut::<NetState>()
            .and_then(|n| n.bodies.remove(&id))
            .unwrap_or_default())
    })
}

/// `document.cookie` getter: non-HttpOnly cookies for `url`.
#[op2]
#[string]
pub fn op_eleven_cookie_get(
    state: &mut OpState,
    #[string] url: String,
) -> Result<String, JsErrorBox> {
    guard(|| {
        let (Some(net), Ok(u)) = (state.try_borrow::<NetState>(), url::Url::parse(&url)) else {
            return Ok(String::new());
        };
        let now = eleven_net::now_unix();
        Ok(net
            .jar
            .matching(&u, now)
            .iter()
            .filter(|c| !c.http_only)
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; "))
    })
}

/// `document.cookie` setter. Script may not create HttpOnly cookies.
#[op2(fast)]
pub fn op_eleven_cookie_set(
    state: &mut OpState,
    #[string] url: &str,
    #[string] header: &str,
) -> Result<(), JsErrorBox> {
    guard(|| {
        let http_only = header
            .split(';')
            .skip(1)
            .any(|a| a.trim().eq_ignore_ascii_case("httponly"));
        if let (false, Some(net), Ok(u)) = (
            http_only,
            state.try_borrow::<NetState>(),
            url::Url::parse(url),
        ) {
            net.jar.set_from_header(&u, header, eleven_net::now_unix());
        }
        Ok(())
    })
}

deno_core::extension!(
    eleven_core,
    ops = [
        op_eleven_ping,
        op_eleven_dom,
        op_eleven_random,
        op_eleven_url_parse,
        op_eleven_url_set,
        op_eleven_fetch,
        op_eleven_fetch_body,
        op_eleven_cookie_get,
        op_eleven_cookie_set
    ]
);

// ---- DOM dispatch -----------------------------------------------------------

fn str_arg(args: &[Value], i: usize) -> Result<&str, String> {
    args.get(i)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("argument {i} must be a string"))
}

fn node_arg(dom: &Dom, args: &[Value], i: usize) -> Result<NodeId, String> {
    let bad = || format!("argument {i} must be a node");
    let pair = args.get(i).and_then(Value::as_array).ok_or_else(bad)?;
    let part = |k: usize| {
        pair.get(k)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(bad)
    };
    let r = NodeRef::from_parts(part(0)?, part(1)?);
    dom.resolve(r)
        .ok_or_else(|| "node was removed (stale handle)".to_owned())
}

fn opt_node_arg(dom: &Dom, args: &[Value], i: usize) -> Result<Option<NodeId>, String> {
    match args.get(i) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => node_arg(dom, args, i).map(Some),
    }
}

fn to_ref(dom: &Dom, id: Option<NodeId>) -> Value {
    id.and_then(|i| dom.node_ref(i)).map_or(Value::Null, |r| {
        let (i, g) = r.parts();
        json!([i, g])
    })
}

fn refs(dom: &Dom, ids: impl IntoIterator<Item = NodeId>) -> Value {
    Value::Array(ids.into_iter().map(|i| to_ref(dom, Some(i))).collect())
}

fn dom_err(e: impl ToString) -> String {
    e.to_string()
}

fn node_info(dom: &Dom, id: NodeId) -> Value {
    let mut ns = String::new();
    let (t, name) = match dom.data(id) {
        NodeData::Element(e) => {
            ns = e.name.ns.to_string();
            (1, e.local_name().to_owned())
        }
        NodeData::Text(_) => (3, "#text".to_owned()),
        NodeData::ProcessingInstruction { target, .. } => (7, target.clone()),
        NodeData::Comment(_) => (8, "#comment".to_owned()),
        NodeData::Document => (9, "#document".to_owned()),
        NodeData::Doctype { name, .. } => (10, name.clone()),
        NodeData::DocumentFragment => (11, "#document-fragment".to_owned()),
    };
    json!({
        "t": t,
        "name": name,
        "ns": ns,
        "parent": to_ref(dom, dom.parent(id)),
        "first": to_ref(dom, dom.first_child(id)),
        "last": to_ref(dom, dom.last_child(id)),
        "prev": to_ref(dom, dom.prev_sibling(id)),
        "next": to_ref(dom, dom.next_sibling(id)),
    })
}

fn remove_children(dom: &mut Dom, id: NodeId) -> Result<(), String> {
    let kids: Vec<NodeId> = dom.children(id).collect();
    for k in kids {
        dom.remove(k).map_err(dom_err)?;
    }
    Ok(())
}

fn dom_call(
    dom: &mut Dom,
    started: &mut HashSet<NodeRef>,
    method: &str,
    args: &[Value],
) -> Result<Value, String> {
    match method {
        "doc" => Ok(to_ref(dom, Some(dom.document()))),
        "createElement" => {
            let tag = str_arg(args, 0)?;
            if tag.is_empty() || tag.contains(|c: char| c.is_whitespace() || "<>/\"'=".contains(c))
            {
                return Err(format!("invalid tag name: {tag:?}"));
            }
            let id = dom.create_html_element(tag);
            Ok(to_ref(dom, Some(id)))
        }
        "createText" => {
            let id = dom.create_text(str_arg(args, 0)?);
            Ok(to_ref(dom, Some(id)))
        }
        "createComment" => {
            let id = dom.create_comment(str_arg(args, 0)?);
            Ok(to_ref(dom, Some(id)))
        }
        "createFragment" => {
            let id = dom.create_fragment();
            Ok(to_ref(dom, Some(id)))
        }
        "info" => Ok(node_info(dom, node_arg(dom, args, 0)?)),
        "templateContent" => {
            let n = node_arg(dom, args, 0)?;
            let c = dom.element(n).and_then(|e| e.template_contents);
            Ok(to_ref(dom, c))
        }
        "children" => {
            let n = node_arg(dom, args, 0)?;
            Ok(refs(dom, dom.children(n)))
        }
        "append" => {
            let (p, c) = (node_arg(dom, args, 0)?, node_arg(dom, args, 1)?);
            dom.append_child(p, c).map_err(dom_err)?;
            Ok(Value::Null)
        }
        "insertBefore" => {
            let (p, c) = (node_arg(dom, args, 0)?, node_arg(dom, args, 1)?);
            let reference = opt_node_arg(dom, args, 2)?;
            dom.insert_before(p, c, reference).map_err(dom_err)?;
            Ok(Value::Null)
        }
        "removeChild" => {
            let (p, c) = (node_arg(dom, args, 0)?, node_arg(dom, args, 1)?);
            if dom.parent(c) != Some(p) {
                return Err("the node to be removed is not a child of this node".into());
            }
            dom.detach(c);
            Ok(Value::Null)
        }
        "detach" => {
            let n = node_arg(dom, args, 0)?;
            dom.detach(n);
            Ok(Value::Null)
        }
        "free" => {
            let n = node_arg(dom, args, 0)?;
            dom.remove(n).map_err(dom_err)?;
            Ok(Value::Null)
        }
        "getAttr" => {
            let n = node_arg(dom, args, 0)?;
            let name = str_arg(args, 1)?.to_ascii_lowercase();
            Ok(dom
                .element(n)
                .and_then(|e| e.attr(&name))
                .map_or(Value::Null, |v| json!(v)))
        }
        "setAttr" => {
            let n = node_arg(dom, args, 0)?;
            if !dom.set_attribute(n, str_arg(args, 1)?, str_arg(args, 2)?) {
                return Err("not an element".into());
            }
            Ok(Value::Null)
        }
        "removeAttr" => {
            let n = node_arg(dom, args, 0)?;
            dom.remove_attribute(n, str_arg(args, 1)?);
            Ok(Value::Null)
        }
        "attrNames" => {
            let n = node_arg(dom, args, 0)?;
            let names: Vec<&str> = dom.element(n).map_or_else(Vec::new, |e| {
                e.attrs.iter().map(|a| &*a.name.local).collect()
            });
            Ok(json!(names))
        }
        "data" | "textContent" => {
            let n = node_arg(dom, args, 0)?;
            Ok(json!(dom.text_content(n)))
        }
        "setData" => {
            let n = node_arg(dom, args, 0)?;
            let s = str_arg(args, 1)?.to_owned();
            match dom.data_mut(n) {
                NodeData::Text(t) | NodeData::Comment(t) => *t = s,
                _ => return Err("not a character-data node".into()),
            }
            Ok(Value::Null)
        }
        "setTextContent" => {
            let n = node_arg(dom, args, 0)?;
            let s = str_arg(args, 1)?;
            match dom.data_mut(n) {
                NodeData::Text(t) | NodeData::Comment(t) => *t = s.to_owned(),
                NodeData::Element(_) | NodeData::DocumentFragment => {
                    remove_children(dom, n)?;
                    if !s.is_empty() {
                        let t = dom.create_text(s);
                        dom.append_child(n, t).map_err(dom_err)?;
                    }
                }
                _ => {}
            }
            Ok(Value::Null)
        }
        "outerHTML" => Ok(json!(dom.outer_html(node_arg(dom, args, 0)?))),
        "innerHTML" => Ok(json!(dom.inner_html(node_arg(dom, args, 0)?))),
        "setInnerHTML" => {
            let n = node_arg(dom, args, 0)?;
            let ctx = dom
                .element(n)
                .map(|e| e.local_name().to_owned())
                .ok_or("innerHTML requires an element")?;
            let (tmp, frag) = eleven_dom::parse_html_fragment(str_arg(args, 1)?, &ctx);
            remove_children(dom, n)?;
            for c in tmp.children(frag) {
                let copy = dom.import_subtree(&tmp, c);
                dom.append_child(n, copy).map_err(dom_err)?;
                // Scripts inserted through innerHTML never execute.
                let scripts: Vec<NodeId> = std::iter::once(copy)
                    .chain(dom.descendants(copy))
                    .filter(|s| dom.element(*s).is_some_and(|e| e.local_name() == "script"))
                    .collect();
                started.extend(scripts.into_iter().filter_map(|s| dom.node_ref(s)));
            }
            Ok(Value::Null)
        }
        "query" => {
            let n = node_arg(dom, args, 0)?;
            let found = dom.query_selector(n, str_arg(args, 1)?).map_err(dom_err)?;
            Ok(to_ref(dom, found))
        }
        "queryAll" => {
            let n = node_arg(dom, args, 0)?;
            let all = dom
                .query_selector_all(n, str_arg(args, 1)?)
                .map_err(dom_err)?;
            Ok(refs(dom, all))
        }
        "matches" => {
            let n = node_arg(dom, args, 0)?;
            Ok(json!(dom.matches(n, str_arg(args, 1)?).map_err(dom_err)?))
        }
        "closest" => {
            let n = node_arg(dom, args, 0)?;
            let found = dom.closest(n, str_arg(args, 1)?).map_err(dom_err)?;
            Ok(to_ref(dom, found))
        }
        other => Err(format!("unknown dom method: {other}")),
    }
}
