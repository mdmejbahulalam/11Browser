//! The browser tools: one page per server, driven through the same page
//! worker the CDP server uses (so SSRF policy, budgets and cookies behave the
//! same). The tools block the calling thread; call them from a plain thread,
//! never from inside another Tokio runtime.

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use eleven_cdp::{NavOutcome, Settings, Worker, WorkerError};
use eleven_net::NetEntry;
use serde_json::{json, Value};

use crate::{ToolDef, ToolResult, Tools};

/// Longest result text returned to the client.
const MAX_RESULT_BYTES: usize = 256 * 1024;

/// How the browser behaves.
#[derive(Debug, Clone)]
pub struct BrowserConfig {
    /// Allow requests to loopback, private and link-local addresses.
    pub allow_private_network: bool,
    pub user_agent: Option<String>,
    /// Wall-clock limit for one navigation or evaluation.
    pub navigation_timeout: Duration,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            allow_private_network: false,
            user_agent: None,
            navigation_timeout: Duration::from_secs(60),
        }
    }
}

pub struct BrowserTools {
    rt: tokio::runtime::Runtime,
    cfg: BrowserConfig,
    worker: Option<Worker>,
    /// URL of the loaded document; `None` until a navigation succeeds.
    url: Option<String>,
    /// Highest element ref issued so far. It only grows, so a ref from an
    /// earlier page is never reissued to a different element.
    ref_counter: u64,
    /// Console output and uncaught errors, oldest first, capped.
    console: VecDeque<(String, String)>,
    /// Request hops, oldest first, capped.
    network: VecDeque<NetEntry>,
}

/// Entries kept per capture buffer.
const MAX_CAPTURED: usize = 1000;

fn push_capped<T>(buf: &mut VecDeque<T>, item: T) {
    if buf.len() >= MAX_CAPTURED {
        buf.pop_front();
    }
    buf.push_back(item);
}

/// The snapshot script (a function expression taking one argument).
const SNAPSHOT_JS: &str = include_str!("snapshot.js");
/// The action script (clicks, typing, selects, waits) acting on snapshot refs.
const ACTIONS_JS: &str = include_str!("actions.js");
const MAX_SNAPSHOT_TEXT: usize = 20_000;
const MAX_SNAPSHOT_ELEMENTS: usize = 500;

/// `e` followed by digits, as issued by snapshots.
pub(crate) fn is_ref(s: &str) -> bool {
    s.len() <= 20
        && s.strip_prefix('e')
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn stale_ref(r: &str) -> ToolResult {
    ToolResult::error(
        "stale_ref",
        &format!("{r} no longer refers to an element on the page"),
        "the page changed or navigated; call browser_snapshot for fresh refs",
    )
}

fn format_snapshot(v: &Value, scope: Option<&str>) -> String {
    let mut out = format!(
        "URL: {}\nTitle: {}\n",
        v["url"].as_str().unwrap_or(""),
        v["title"].as_str().unwrap_or("")
    );
    if let Some(s) = scope {
        out.push_str(&format!("Scope: {s}\n"));
    }
    let text = v["text"].as_str().unwrap_or("");
    out.push_str("\nPage text:\n");
    out.push_str(if text.is_empty() { "(none)" } else { text });
    out.push_str("\n\nElements:\n");
    let els = v["elements"].as_array().map_or(&[][..], Vec::as_slice);
    if els.is_empty() {
        out.push_str("(none)\n");
    }
    for e in els {
        out.push_str(&format!(
            "- [{}] {} {:?}",
            e["ref"].as_str().unwrap_or("?"),
            e["role"].as_str().unwrap_or("generic"),
            e["name"].as_str().unwrap_or("")
        ));
        if let Some(h) = e["href"].as_str() {
            out.push_str(&format!(" href={h:?}"));
        }
        if let Some(t) = e["type"].as_str() {
            out.push_str(&format!(" type={t}"));
        }
        if let Some(val) = e["value"].as_str() {
            out.push_str(&format!(" value={val:?}"));
        }
        if let Some(c) = e["checked"].as_bool() {
            out.push_str(if c { " checked" } else { " unchecked" });
        }
        if e["disabled"] == true {
            out.push_str(" disabled");
        }
        if let Some(opts) = e["options"].as_array() {
            let list: Vec<String> = opts
                .iter()
                .map(|o| {
                    let mark = if o["selected"] == true { "*" } else { "" };
                    format!(
                        "{}={:?}{mark}",
                        o["value"].as_str().unwrap_or(""),
                        o["text"].as_str().unwrap_or("")
                    )
                })
                .collect();
            out.push_str(&format!(" options=[{}]", list.join(", ")));
        }
        out.push('\n');
    }
    if v["truncated"] == true {
        out.push_str("\n[truncated: page text or element list was cut off]\n");
    }
    out
}

fn invalid(name: &str, kind: &str) -> ToolResult {
    ToolResult::error(
        "invalid_argument",
        &format!("{name}: {kind} expected"),
        "check the tool's input schema",
    )
}

fn truncate(mut s: String) -> String {
    if s.len() > MAX_RESULT_BYTES {
        let mut end = MAX_RESULT_BYTES;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str("\n[truncated]");
    }
    s
}

fn describe_nav(out: &NavOutcome) -> String {
    let mut text = format!(
        "Navigated to {}\nStatus: {}\nTitle: {}",
        out.url, out.status, out.title
    );
    if !out.script_errors.is_empty() {
        text.push_str(&format!("\nScript errors: {}", out.script_errors.len()));
        for e in out.script_errors.iter().take(3) {
            let first = e.lines().next().unwrap_or("");
            text.push_str(&format!("\n  {first}"));
        }
    }
    text
}

/// A `Runtime.evaluate` remote object as text: JSON for values, the bare
/// token for `undefined`, `NaN` and the like, else the description.
fn describe(r: &Value) -> String {
    if let Some(v) = r.get("value") {
        return v.to_string();
    }
    if let Some(u) = r.get("unserializableValue").and_then(Value::as_str) {
        return u.to_owned();
    }
    match r.get("type").and_then(Value::as_str) {
        Some("undefined") => "undefined".to_owned(),
        _ => r
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("[object]")
            .to_owned(),
    }
}

impl BrowserTools {
    pub fn new(cfg: BrowserConfig) -> io::Result<Self> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?;
        Ok(Self {
            rt,
            cfg,
            worker: None,
            url: None,
            ref_counter: 0,
            console: VecDeque::new(),
            network: VecDeque::new(),
        })
    }

    /// Move what the page logged and requested since the last call into the
    /// capture buffers. Must run before the page is replaced.
    fn collect(&mut self) {
        let Some(w) = self.worker.as_ref() else {
            return;
        };
        w.rules().set_capture(true);
        let drained = self.rt.block_on(w.drain()).unwrap_or_default();
        let net = w.rules().take_log();
        for c in drained.console {
            push_capped(&mut self.console, c);
        }
        for e in drained.errors {
            let first = e.lines().next().unwrap_or("").to_owned();
            push_capped(
                &mut self.console,
                ("error".to_owned(), format!("Uncaught: {first}")),
            );
        }
        for n in net {
            push_capped(&mut self.network, n);
        }
    }

    fn console_messages(&mut self, args: &Value) -> ToolResult {
        self.collect();
        let level = match args.get("level") {
            None | Some(Value::Null) => None,
            Some(Value::String(l))
                if ["log", "info", "warn", "error", "debug"].contains(&l.as_str()) =>
            {
                Some(l.as_str())
            }
            Some(_) => return invalid("level", "one of log, info, warn, error, debug"),
        };
        let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
        let lines: Vec<String> = self
            .console
            .iter()
            .filter(|(l, _)| level.is_none_or(|w| w == l))
            .map(|(l, t)| format!("[{l}] {t}"))
            .collect();
        if clear {
            self.console.clear();
        }
        ToolResult::text(truncate(if lines.is_empty() {
            "(no console messages)".to_owned()
        } else {
            lines.join("\n")
        }))
    }

    fn network_requests(&mut self, args: &Value) -> ToolResult {
        self.collect();
        let filter = args.get("filter").and_then(Value::as_str);
        let failed_only = args
            .get("failedOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
        let lines: Vec<String> = self
            .network
            .iter()
            .filter(|n| filter.is_none_or(|f| n.url.contains(f)))
            .filter(|n| !failed_only || n.error.is_some() || n.status.is_some_and(|s| s >= 400))
            .map(|n| {
                let kind = if n.document { " (document)" } else { "" };
                match (&n.error, n.status) {
                    (Some(e), _) => format!("{} FAILED {}{kind}: {e}", n.method, n.url),
                    (None, s) => format!("{} {} {}{kind}", n.method, s.unwrap_or(0), n.url),
                }
            })
            .collect();
        if clear {
            self.network.clear();
        }
        ToolResult::text(truncate(if lines.is_empty() {
            "(no requests)".to_owned()
        } else {
            lines.join("\n")
        }))
    }

    /// Start the page worker if there is none.
    fn ensure(&mut self) -> Result<(), ToolResult> {
        if self.worker.is_some() {
            return Ok(());
        }
        let settings = Settings {
            allow_private_network: self.cfg.allow_private_network,
            navigation_timeout: self.cfg.navigation_timeout,
            jar: Arc::default(),
            hub: Arc::default(),
        };
        let w = Worker::spawn(&settings).map_err(|e| {
            ToolResult::error(
                "browser_unavailable",
                &format!("could not start the page worker: {e}"),
                "retry; if it keeps failing restart the server",
            )
        })?;
        w.rules().set_user_agent(self.cfg.user_agent.clone());
        w.rules().set_capture(true);
        self.worker = Some(w);
        Ok(())
    }

    /// The page is lost (crash or timeout): forget it.
    fn lose(&mut self) {
        self.worker = None;
        self.url = None;
    }

    fn lost(&mut self, e: &WorkerError, what: &str) -> ToolResult {
        self.lose();
        match e {
            WorkerError::TimedOut => ToolResult::error(
                &format!("{what}_timeout"),
                &format!("the page did not finish within the time limit ({what})"),
                "the page was discarded; navigate again",
            ),
            WorkerError::Gone => ToolResult::error(
                "page_crashed",
                "the page worker stopped",
                "the page was discarded; navigate again",
            ),
        }
    }

    fn navigate(&mut self, args: &Value) -> ToolResult {
        let Some(url) = args.get("url").and_then(Value::as_str) else {
            return invalid("url", "string");
        };
        if let Err(e) = self.ensure() {
            return e;
        }
        let Some(w) = self.worker.as_ref() else {
            return invalid("url", "string");
        };
        let out = self.rt.block_on(w.navigate(url, Vec::new()));
        let out = match out {
            Ok(o) => o,
            Err(e) => return self.lost(&e, "navigation"),
        };
        match self.finish_load(out, url) {
            Ok(out) => ToolResult::text(truncate(describe_nav(&out))),
            Err(e) => e,
        }
    }

    /// Follow the navigations the loaded page requested (script redirects,
    /// link clicks, form submissions), then record the final URL. `asked`
    /// names the page for error messages.
    fn finish_load(&mut self, mut out: NavOutcome, asked: &str) -> Result<NavOutcome, ToolResult> {
        if out.error.is_none() {
            if let Some(next) = self.follow()? {
                out = next;
            }
        }
        if let Some(err) = out.error {
            self.url = None;
            return Err(if err == "net::ERR_BLOCKED_BY_CLIENT" {
                ToolResult::error(
                    "blocked_by_policy",
                    &format!("{asked} was blocked: {err}"),
                    "private, loopback and link-local addresses are blocked unless the server runs with --allow-private-network",
                )
            } else {
                ToolResult::error(
                    "navigation_failed",
                    &format!("{asked} could not be loaded: {err}"),
                    "check the URL and that the host is reachable",
                )
            });
        }
        self.url = Some(out.url.clone());
        Ok(out)
    }

    /// Let the page settle and load the page it navigated to, if any.
    fn follow(&mut self) -> Result<Option<NavOutcome>, ToolResult> {
        let Some(w) = self.worker.as_ref() else {
            return Ok(None);
        };
        match self.rt.block_on(w.follow()) {
            Ok(o) => Ok(o),
            Err(e) => Err(self.lost(&e, "navigation")),
        }
    }

    /// Run an action script on a ref (or on the focused element), follow any
    /// navigation it caused and report where the page is now.
    fn act(&mut self, op: &str, mut a: Value) -> ToolResult {
        if let Some(o) = a.as_object_mut() {
            o.insert("op".to_owned(), json!(op));
        }
        let expr = format!("({ACTIONS_JS})({a})");
        let r = match self.eval_value(&expr) {
            Ok(r) => r,
            Err(e) => return e,
        };
        let v = &r["value"];
        if v["stale"] == true {
            return stale_ref(a["ref"].as_str().unwrap_or(""));
        }
        if let Some(e) = v.get("error") {
            return ToolResult::error(
                e["code"].as_str().unwrap_or("action_failed"),
                e["message"].as_str().unwrap_or("the action failed"),
                e["hint"].as_str().unwrap_or(""),
            );
        }
        let mut text = v["summary"].as_str().unwrap_or("Done").to_owned();
        let moved = match self.follow() {
            Ok(m) => m,
            Err(e) => return e,
        };
        match moved {
            Some(out) => match self.finish_load(out, "the page the action navigated to") {
                Ok(out) => {
                    text.push_str("\n\n");
                    text.push_str(&describe_nav(&out));
                }
                Err(e) => return e,
            },
            None => match self.eval_value("[location.href, document.title]") {
                Ok(r) => {
                    let p = &r["value"];
                    text.push_str(&format!(
                        "\n\nPage: {}\nTitle: {}",
                        p[0].as_str().unwrap_or(""),
                        p[1].as_str().unwrap_or("")
                    ));
                }
                Err(e) => return e,
            },
        }
        ToolResult::text(truncate(text))
    }

    /// A required string argument.
    fn str_arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, ToolResult> {
        args.get(name)
            .and_then(Value::as_str)
            .ok_or_else(|| invalid(name, "string"))
    }

    /// A required element ref argument.
    fn ref_arg(args: &Value) -> Result<&str, ToolResult> {
        match args.get("ref").and_then(Value::as_str) {
            Some(r) if is_ref(r) => Ok(r),
            _ => Err(invalid("ref", "string like \"e12\" from browser_snapshot")),
        }
    }

    fn click(&mut self, args: &Value) -> ToolResult {
        match Self::ref_arg(args) {
            Ok(r) => self.act("click", json!({ "ref": r })),
            Err(e) => e,
        }
    }

    fn fill(&mut self, args: &Value) -> ToolResult {
        let (r, v) = match (Self::ref_arg(args), Self::str_arg(args, "value")) {
            (Ok(r), Ok(v)) => (r, v),
            (Err(e), _) | (_, Err(e)) => return e,
        };
        self.act("fill", json!({ "ref": r, "value": v }))
    }

    fn type_text(&mut self, args: &Value) -> ToolResult {
        let (r, t) = match (Self::ref_arg(args), Self::str_arg(args, "text")) {
            (Ok(r), Ok(t)) => (r, t),
            (Err(e), _) | (_, Err(e)) => return e,
        };
        let submit = match args.get("submit") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return invalid("submit", "boolean"),
        };
        self.act("type", json!({ "ref": r, "text": t, "submit": submit }))
    }

    fn press_key(&mut self, args: &Value) -> ToolResult {
        let k = match Self::str_arg(args, "key") {
            Ok(k) if !k.is_empty() && k.chars().count() <= 20 => k,
            Ok(_) => return invalid("key", "a key name like Enter, Tab or a single character"),
            Err(e) => return e,
        };
        match args.get("ref") {
            None | Some(Value::Null) => self.act("press", json!({ "key": k })),
            Some(_) => match Self::ref_arg(args) {
                Ok(r) => self.act("press", json!({ "key": k, "ref": r })),
                Err(e) => e,
            },
        }
    }

    fn select_option(&mut self, args: &Value) -> ToolResult {
        let r = match Self::ref_arg(args) {
            Ok(r) => r,
            Err(e) => return e,
        };
        let values: Option<Vec<&str>> = args
            .get("values")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty() && a.len() <= 50)
            .and_then(|a| a.iter().map(Value::as_str).collect());
        let Some(values) = values else {
            return invalid("values", "non-empty array of strings");
        };
        self.act("select", json!({ "ref": r, "values": values }))
    }

    fn wait_for(&mut self, args: &Value) -> ToolResult {
        let mut a = serde_json::Map::new();
        for name in ["text", "textGone"] {
            match args.get(name) {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) if !s.is_empty() => {
                    a.insert(name.to_owned(), json!(s));
                }
                Some(_) => return invalid(name, "non-empty string"),
            }
        }
        for name in ["time", "timeout"] {
            match args.get(name) {
                None | Some(Value::Null) => {}
                Some(v) => match v.as_f64() {
                    Some(n) if (0.0..=30.0).contains(&n) => {
                        let key = if name == "time" { "seconds" } else { name };
                        a.insert(key.to_owned(), json!(n));
                    }
                    _ => return invalid(name, "number of seconds between 0 and 30"),
                },
            }
        }
        if !a.contains_key("text") && !a.contains_key("textGone") && !a.contains_key("seconds") {
            return invalid("text, textGone or time", "one of them");
        }
        self.act("wait", Value::Object(a))
    }

    fn evaluate(&mut self, args: &Value) -> ToolResult {
        let Some(expr) = args.get("expression").and_then(Value::as_str) else {
            return invalid("expression", "string");
        };
        match self.eval_value(expr) {
            Ok(r) => ToolResult::text(truncate(describe(&r))),
            Err(e) => e,
        }
    }

    /// Evaluate `expr` in the page and return the by-value result object.
    fn eval_value(&mut self, expr: &str) -> Result<Value, ToolResult> {
        let no_page = || {
            ToolResult::error(
                "no_page",
                "no page is loaded",
                "call browser_navigate first",
            )
        };
        if self.url.is_none() {
            return Err(no_page());
        }
        let Some(w) = self.worker.as_ref() else {
            return Err(no_page());
        };
        let params = json!({
            "expression": expr,
            "returnByValue": true,
            "awaitPromise": true,
        });
        let out = match self.rt.block_on(w.runtime("Runtime.evaluate", params)) {
            Ok(v) => v,
            Err(e) => return Err(self.lost(&e, "evaluation")),
        };
        if let Some(e) = out.get("__error") {
            let m = e["message"].as_str().unwrap_or("evaluation failed");
            return Err(ToolResult::error(
                "evaluation_failed",
                m,
                "fix the expression and retry",
            ));
        }
        if let Some(d) = out.get("exceptionDetails") {
            let ex = &d["exception"];
            let m = ex["description"]
                .as_str()
                .or_else(|| ex["value"].as_str())
                .or_else(|| d["text"].as_str())
                .unwrap_or("uncaught exception");
            return Err(ToolResult::error(
                "evaluation_failed",
                m.lines().next().unwrap_or(m),
                "the page threw; check the expression",
            ));
        }
        Ok(out["result"].clone())
    }

    fn screenshot(&mut self, args: &Value) -> ToolResult {
        let full = args
            .get("fullPage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let r = match self.eval_value(eleven_cdp::SNAPSHOT_FULL_JS) {
            Ok(r) => r,
            Err(e) => return e,
        };
        let Some(snap) = r["value"].as_str().map(str::to_owned) else {
            return ToolResult::error(
                "screenshot_failed",
                "the page returned no snapshot",
                "navigate again and retry",
            );
        };
        match eleven_cdp::png_from_snapshot(&snap, full) {
            Ok(png) => {
                let mut out = ToolResult::text(format!("screenshot: {} bytes of PNG", png.len()));
                out.png = Some(eleven_cdp::to_base64(&png));
                out
            }
            Err(m) => ToolResult::error(
                "needs_render",
                &m,
                "use browser_snapshot for page text and elements",
            ),
        }
    }

    fn pdf(&mut self) -> ToolResult {
        let r = match self.eval_value(eleven_cdp::SNAPSHOT_FULL_JS) {
            Ok(r) => r,
            Err(e) => return e,
        };
        let Some(snap) = r["value"].as_str().map(str::to_owned) else {
            return ToolResult::error(
                "pdf_failed",
                "the page returned no snapshot",
                "navigate again and retry",
            );
        };
        match eleven_cdp::pdf_from_snapshot(&snap) {
            Ok(pdf) => {
                let mut out = ToolResult::text(format!("pdf: {} bytes", pdf.len()));
                out.pdf = Some(eleven_cdp::to_base64(&pdf));
                out
            }
            Err(m) => ToolResult::error(
                "needs_render",
                &m,
                "use browser_snapshot for page text and elements",
            ),
        }
    }

    fn snapshot(&mut self, args: &Value) -> ToolResult {
        let scope = match args.get("ref") {
            None | Some(Value::Null) => None,
            Some(Value::String(r)) if is_ref(r) => Some(r.clone()),
            Some(_) => return invalid("ref", "string like \"e12\""),
        };
        let a = json!({
            "start": self.ref_counter,
            "ref": scope,
            "maxText": MAX_SNAPSHOT_TEXT,
            "maxElements": MAX_SNAPSHOT_ELEMENTS,
        });
        let expr = format!("({SNAPSHOT_JS})({a})");
        let r = match self.eval_value(&expr) {
            Ok(r) => r,
            Err(e) => return e,
        };
        let v = &r["value"];
        if v["stale"] == true {
            return stale_ref(scope.as_deref().unwrap_or(""));
        }
        let Some(last) = v["last"].as_u64() else {
            return ToolResult::error(
                "snapshot_failed",
                "the page returned no snapshot",
                "navigate again and retry",
            );
        };
        self.ref_counter = self.ref_counter.max(last);
        ToolResult::text(truncate(format_snapshot(v, scope.as_deref())))
    }

    fn close(&mut self) -> ToolResult {
        let had = self.worker.is_some();
        self.console.clear();
        self.network.clear();
        // Dropping the worker ends its thread; the cookie jar goes with it.
        self.lose();
        ToolResult::text(if had {
            "Browser closed"
        } else {
            "Nothing was open"
        })
    }
}

fn ref_prop() -> Value {
    json!({ "type": "string", "pattern": "^e[0-9]+$", "description": "Element ref from browser_snapshot, like e12" })
}

fn def(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolDef {
    ToolDef {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
    }
}

impl Tools for BrowserTools {
    fn list(&self) -> Vec<ToolDef> {
        vec![
            def(
                "browser_navigate",
                "Load a URL (http or https) in the browser and wait for the page to settle. Returns the final URL, status and title.",
                json!({ "url": { "type": "string", "description": "Absolute http(s) URL" } }),
                &["url"],
            ),
            def(
                "browser_snapshot",
                "Describe the current page: URL, title, readable text and the interactive elements, each with a ref like e12 that other tools use. Pass ref to snapshot only that element's subtree. Refs go stale when the element leaves the page or the page navigates.",
                json!({ "ref": { "type": "string", "pattern": "^e[0-9]+$", "description": "Optional element ref to scope the snapshot" } }),
                &[],
            ),
            def(
                "browser_evaluate",
                "Evaluate a JavaScript expression in the current page. Promises are awaited. The result is returned as JSON.",
                json!({ "expression": { "type": "string", "description": "JavaScript expression" } }),
                &["expression"],
            ),
            def(
                "browser_click",
                "Click an element by ref from browser_snapshot. Links are followed and submit buttons submit their form; the result reports the page you end up on.",
                json!({ "ref": ref_prop() }),
                &["ref"],
            ),
            def(
                "browser_fill",
                "Replace the value of a text field, textarea or editable element. Use browser_select_option for selects and browser_click for checkboxes.",
                json!({ "ref": ref_prop(), "value": { "type": "string", "description": "New value" } }),
                &["ref", "value"],
            ),
            def(
                "browser_type",
                "Type text into a field key by key, appending to its value, firing key and input events. Set submit to press Enter afterwards.",
                json!({
                    "ref": ref_prop(),
                    "text": { "type": "string", "description": "Text to type" },
                    "submit": { "type": "boolean", "description": "Press Enter after typing" }
                }),
                &["ref", "text"],
            ),
            def(
                "browser_press_key",
                "Press a key (Enter, Tab, Escape, Backspace, Space or a single character) on an element, or on the focused element when ref is omitted. Enter in a form field submits the form.",
                json!({
                    "key": { "type": "string", "description": "Key name, e.g. Enter" },
                    "ref": ref_prop()
                }),
                &["key"],
            ),
            def(
                "browser_select_option",
                "Choose option(s) of a select by value or visible text.",
                json!({
                    "ref": ref_prop(),
                    "values": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": 50 }
                }),
                &["ref", "values"],
            ),
            def(
                "browser_wait_for",
                "Wait until text appears (text) or disappears (textGone) on the page, or for a number of seconds (time). Timers run on a virtual clock, so waits cost little real time.",
                json!({
                    "text": { "type": "string", "description": "Text that must be present" },
                    "textGone": { "type": "string", "description": "Text that must be absent" },
                    "time": { "type": "number", "minimum": 0, "maximum": 30, "description": "Seconds to wait" },
                    "timeout": { "type": "number", "minimum": 0, "maximum": 30, "description": "Give up after this many seconds (default 10)" }
                }),
                &[],
            ),
            def(
                "browser_console_messages",
                "Console output (console.*) and uncaught page errors since the browser opened, oldest first (last 1000 kept).",
                json!({
                    "level": { "type": "string", "enum": ["log", "info", "warn", "error", "debug"] },
                    "clear": { "type": "boolean", "description": "Empty the buffer after reading" }
                }),
                &[],
            ),
            def(
                "browser_network_requests",
                "Network requests the page made (each redirect hop counts), with status or failure reason (last 1000 kept).",
                json!({
                    "filter": { "type": "string", "description": "Only URLs containing this text" },
                    "failedOnly": { "type": "boolean", "description": "Only failures and 4xx/5xx" },
                    "clear": { "type": "boolean", "description": "Empty the buffer after reading" }
                }),
                &[],
            ),
            def(
                "browser_screenshot",
                "Render the page to a PNG image (returned as image content). Linked stylesheets and PNG images are fetched and drawn; @import, CSS url() and non-PNG images are not.",
                json!({
                    "fullPage": { "type": "boolean", "description": "Capture the whole document height instead of the viewport" }
                }),
                &[],
            ),
            def(
                "browser_pdf",
                "Render the page to a raster PDF (US Letter pages, returned as an embedded resource). Text is not selectable; linked stylesheets are not drawn yet.",
                json!({}),
                &[],
            ),
            def(
                "browser_close",
                "Close the page and discard cookies and state. The next browser_navigate starts fresh.",
                json!({}),
                &[],
            ),
        ]
    }

    fn call(&mut self, name: &str, args: &Value) -> Option<ToolResult> {
        let out = match name {
            "browser_console_messages" => return Some(self.console_messages(args)),
            "browser_network_requests" => return Some(self.network_requests(args)),
            "browser_navigate" => self.navigate(args),
            "browser_snapshot" => self.snapshot(args),
            "browser_evaluate" => self.evaluate(args),
            "browser_click" => self.click(args),
            "browser_fill" => self.fill(args),
            "browser_type" => self.type_text(args),
            "browser_press_key" => self.press_key(args),
            "browser_select_option" => self.select_option(args),
            "browser_wait_for" => self.wait_for(args),
            "browser_screenshot" => self.screenshot(args),
            "browser_pdf" => self.pdf(),
            "browser_close" => return Some(self.close()),
            _ => return None,
        };
        // Keep what the page logged before the next call can replace it.
        self.collect();
        Some(out)
    }
}
