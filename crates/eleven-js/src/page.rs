//! Page lifecycle: script loading and execution order, import maps,
//! `DOMContentLoaded` and `load`.
//!
//! Deviation from browsers: the whole document is parsed before the first
//! script runs, so a script sees the complete DOM rather than a partial one.
//! `document.write` is not supported.

use std::sync::Arc;
use std::time::{Duration, Instant};

use deno_core::PollEventLoopOptions;
use url::Url;

use crate::loader::{ImportMap, ModuleState};
use crate::ops::{DomState, NetState};
use crate::{Engine, EvalError};

/// How long to let pending network I/O run between scripts.
const BETWEEN_SCRIPTS_WAIT: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptKind {
    Classic,
    Module,
    ImportMap,
}

#[derive(Debug, Clone)]
pub(crate) struct ScriptInfo {
    node: (u32, u32),
    kind: ScriptKind,
    src: Option<Result<Url, String>>,
    text: String,
    defer: bool,
    is_async: bool,
}

const JS_TYPES: &[&str] = &[
    "",
    "text/javascript",
    "application/javascript",
    "application/x-javascript",
    "text/ecmascript",
    "application/ecmascript",
    "text/jscript",
    "text/livescript",
];

impl Engine {
    /// Scripts in the document that have not been started yet, in document
    /// order. They are marked started as they are returned.
    pub(crate) fn pending_scripts(&mut self) -> Vec<ScriptInfo> {
        let Some(doc_url) = self.doc_url.clone() else {
            return Vec::new();
        };
        let state = self.rt.op_state();
        let mut state = state.borrow_mut();
        let Some(DomState(dom, started)) = state.try_borrow_mut::<DomState>() else {
            return Vec::new();
        };
        let base = dom.base_url(&doc_url);
        let mut out = Vec::new();
        for id in dom
            .query_selector_all(dom.document(), "script")
            .unwrap_or_default()
        {
            let Some(r) = dom.node_ref(id) else { continue };
            if started.contains(&r) {
                continue;
            }
            let Some(el) = dom.element(id) else { continue };
            let src_attr = el.attr("src").map(str::trim).filter(|s| !s.is_empty());
            let text = dom.text_content(id);
            if src_attr.is_none() && text.trim().is_empty() {
                continue; // may still receive text later
            }
            let ty = el.attr("type").unwrap_or("").trim().to_ascii_lowercase();
            let kind = if JS_TYPES.contains(&ty.as_str()) {
                ScriptKind::Classic
            } else if ty == "module" {
                ScriptKind::Module
            } else if ty == "importmap" {
                ScriptKind::ImportMap
            } else {
                continue; // data blocks and unknown types never execute
            };
            started.insert(r);
            if kind == ScriptKind::Classic && el.attr("nomodule").is_some() {
                continue;
            }
            out.push(ScriptInfo {
                node: r.parts(),
                kind,
                src: src_attr.map(|s| base.join(s).map_err(|e| format!("bad script url {s}: {e}"))),
                text,
                defer: el.attr("defer").is_some(),
                is_async: el.attr("async").is_some(),
            });
        }
        out
    }

    /// Download a script synchronously through the page's HTTP client.
    pub(crate) fn fetch_text(&mut self, url: &Url) -> Result<String, String> {
        let client = {
            let state = self.rt.op_state();
            let mut state = state.borrow_mut();
            let net = state
                .try_borrow_mut::<NetState>()
                .ok_or("network unavailable")?;
            net.client().map_err(|e| e.to_string())?
        };
        let resp = self
            .tokio
            .block_on(client.send(eleven_net::Request::get(url.clone())))
            .map_err(|e| e.to_string())?;
        if !(200..300).contains(&resp.status) {
            return Err(format!("HTTP {} for {url}", resp.status));
        }
        Ok(resp.text())
    }

    /// Register an import map (relative URLs resolve against the document).
    pub(crate) fn add_import_map(&mut self, json: &str) -> Result<(), String> {
        let base = self.doc_url.clone().ok_or("no document url")?;
        let map = ImportMap::parse(json, &base)?;
        let state = self.rt.op_state();
        let mut state = state.borrow_mut();
        if let Some(m) = state.try_borrow_mut::<ModuleState>() {
            m.import_map.merge(map);
        }
        Ok(())
    }

    /// Load (from `code`, or through the module loader when `None`) and
    /// evaluate an ES module as a side module, waiting for its top-level
    /// await. Any number of modules can be run on one engine.
    pub(crate) fn run_side_module(
        &mut self,
        specifier: &str,
        code: Option<&str>,
        budget: Duration,
    ) -> Result<(), EvalError> {
        let spec = deno_core::resolve_url(specifier).map_err(|e| EvalError::Js(e.to_string()))?;
        let guard = self.arm(budget);
        let Self { rt, tokio, .. } = self;
        let result = tokio.block_on(async {
            tokio::time::timeout(budget, async {
                let id = match code {
                    Some(c) => {
                        rt.load_side_es_module_from_code(&spec, c.to_owned())
                            .await?
                    }
                    None => rt.load_side_es_module(&spec).await?,
                };
                let eval = Box::pin(rt.mod_evaluate(id));
                rt.with_event_loop_promise(eval, PollEventLoopOptions::default())
                    .await
            })
            .await
        });
        match (self.finish(guard, budget), result) {
            (Some(e), _) => Err(e),
            (None, Err(_elapsed)) => Err(EvalError::Timeout(budget)),
            (None, Ok(Err(e))) => Err(EvalError::Js(e.to_string())),
            (None, Ok(Ok(()))) => Ok(()),
        }
    }

    /// Run `f` on the document's DOM, if one is loaded.
    pub fn with_dom<R>(&self, f: impl FnOnce(&eleven_dom::Dom) -> R) -> Option<R> {
        let state = self.rt.op_state();
        let state = state.borrow();
        state.try_borrow::<DomState>().map(|d| f(&d.0))
    }

    fn fire(&mut self, target: &str, event: &str, bubbles: bool) -> Result<(), EvalError> {
        let code = format!("__eleven_fire({target}, {event:?}, {bubbles})");
        self.eval_named("ext:eleven/fire".into(), &code, Duration::from_secs(5))
            .map(|_| ())
    }
}

/// When [`Page::load`] and [`Page::settle`] consider the page ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WaitUntil {
    /// Stop after `DOMContentLoaded` (async scripts and `load` do not run).
    DomContentLoaded,
    /// Run the full lifecycle through `load` (default).
    #[default]
    Load,
    /// After `load`, keep running timers (virtual clock), network and
    /// injected scripts until nothing is pending or the budget is used.
    NetworkIdle,
}

impl std::str::FromStr for WaitUntil {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "domcontentloaded" => Ok(Self::DomContentLoaded),
            "load" => Ok(Self::Load),
            "networkidle" => Ok(Self::NetworkIdle),
            other => Err(format!(
                "unknown wait condition {other:?} (domcontentloaded, load, networkidle)"
            )),
        }
    }
}

fn env_ms(name: &str) -> Option<Duration> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
}

/// Options for [`Page::load`].
#[derive(Clone)]
pub struct PageOptions {
    /// Wall-clock budget for the whole load phase. Scripts that would start
    /// after it is used up are skipped and reported in [`Page::errors`].
    pub phase_budget: Duration,
    pub wait_until: WaitUntil,
    /// HTTP client for scripts, modules, `fetch` and XHR. `None` builds a
    /// default client with the SSRF guard on.
    pub client: Option<Arc<eleven_net::Client>>,
    pub user_agent: Option<String>,
    /// Watchdog budget for each script and module.
    pub script_budget: Duration,
    /// Run page scripts at all. `false` gives a parsed, inert document.
    pub run_scripts: bool,
    /// Scripts run in the global scope after the document exists and before
    /// any page script (CDP `Page.addScriptToEvaluateOnNewDocument`). Errors
    /// are reported in [`Page::errors`].
    pub init_scripts: Vec<String>,
    /// Computes layout for geometry APIs (`getBoundingClientRect`, hit testing).
    pub layout_hook: Option<crate::ops::LayoutHook>,
    /// Viewport size reported to scripts and used for layout.
    pub viewport: (f32, f32),
}

impl Default for PageOptions {
    fn default() -> Self {
        Self {
            phase_budget: Duration::from_secs(30),
            wait_until: WaitUntil::Load,
            client: None,
            user_agent: None,
            script_budget: Duration::from_secs(3),
            run_scripts: true,
            init_scripts: Vec::new(),
            layout_hook: None,
            viewport: (800.0, 600.0),
        }
    }
}

impl PageOptions {
    /// Defaults with `ELEVEN_PHASE_BUDGET_MS` and `ELEVEN_SCRIPT_BUDGET_MS`
    /// applied when set to a number of milliseconds.
    pub fn from_env() -> Self {
        let mut o = Self::default();
        if let Some(d) = env_ms("ELEVEN_PHASE_BUDGET_MS") {
            o.phase_budget = d;
        }
        if let Some(d) = env_ms("ELEVEN_SCRIPT_BUDGET_MS") {
            o.script_budget = d;
        }
        o
    }
}

/// A loaded page: a DOM plus a JavaScript engine that has run its scripts.
pub struct Page {
    engine: Engine,
    opts: PageOptions,
    errors: Vec<String>,
    scripts_run: usize,
    module_seq: usize,
    deadline: Instant,
}

impl Page {
    /// Parse `html` as the document at `url` and run the page lifecycle:
    /// parser-blocking scripts, deferred scripts and modules,
    /// `DOMContentLoaded`, async scripts, then `load`.
    pub fn load(html: &str, url: &str, opts: PageOptions) -> Result<Page, EvalError> {
        let mut engine = Engine::new()?;
        if let Some(c) = opts.client.clone() {
            engine.set_client(c);
        }
        if let Some(ua) = &opts.user_agent {
            engine.set_user_agent(ua)?;
        }
        // After the user agent, so the stealth identity wins and stays consistent.
        #[cfg(feature = "stealth")]
        if let Some(id) = eleven_net::stealth::active() {
            engine.set_user_agent(&id.user_agent)?;
            engine.apply_identity(&id.page_json())?;
        }
        engine.set_layout_hook(opts.layout_hook.clone(), opts.viewport);
        engine.load_html_with_url(html, url)?;
        let opts_budget = opts.phase_budget;
        let mut page = Page {
            engine,
            opts,
            errors: Vec::new(),
            scripts_run: 0,
            module_seq: 0,
            deadline: Instant::now() + opts_budget,
        };
        for src in page.opts.init_scripts.clone() {
            let budget = page.opts.script_budget;
            if let Err(e) = page.engine.eval("ext:eleven/init-script", &src, budget) {
                page.errors.push(format!("init script: {e}"));
            }
        }
        if page.opts.run_scripts {
            page.lifecycle()?;
            if page.opts.wait_until == WaitUntil::NetworkIdle {
                page.settle()?;
            }
        } else {
            page.engine.eval(
                "ext:eleven/ready",
                "__eleven_set_ready_state('complete')",
                Duration::from_secs(5),
            )?;
        }
        Ok(page)
    }

    pub fn engine(&mut self) -> &mut Engine {
        &mut self.engine
    }

    /// Read the current DOM (after scripts have run).
    pub fn with_dom<R>(&self, f: impl FnOnce(&eleven_dom::Dom) -> R) -> Option<R> {
        self.engine.with_dom(f)
    }

    /// Keep the page running until it is idle: timers advance on the virtual
    /// clock, pending network I/O completes and injected scripts run. Returns
    /// `true` if the page went idle, `false` if the phase budget or the
    /// virtual-time cap (30 s, for pages with endless intervals) ended it.
    pub fn settle(&mut self) -> Result<bool, EvalError> {
        const STEP_MS: u64 = 1000;
        const MAX_VIRTUAL_MS: u64 = 30_000;
        let budget = self.opts.script_budget;
        let mut virtual_ms = 0;
        loop {
            if Instant::now() >= self.deadline {
                self.errors.push("settle: phase budget exceeded".into());
                return Ok(false);
            }
            let injected = self.run_new_scripts()?;
            let timers = match self.engine.run_timers(STEP_MS, 10_000, budget) {
                Ok(t) => t,
                Err(e) => {
                    self.record("timers", e)?;
                    return Ok(false);
                }
            };
            self.errors.extend(timers.errors.iter().cloned());
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            let net_idle = match self
                .engine
                .run_pending_for(budget, remaining.min(Duration::from_millis(500)))
            {
                Ok(()) => true,
                Err(EvalError::Timeout(_)) => false,
                Err(e) => {
                    self.record("pending", e)?;
                    true
                }
            };
            if injected == 0 && !timers.pending && net_idle {
                return Ok(true);
            }
            virtual_ms += STEP_MS;
            if virtual_ms >= MAX_VIRTUAL_MS && !net_idle {
                return Ok(false);
            }
            if virtual_ms >= MAX_VIRTUAL_MS && timers.pending {
                return Ok(false);
            }
        }
    }

    /// Script and module errors collected so far (does not include errors
    /// thrown in listeners and timers; see [`Engine::take_js_errors`]).
    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    /// Number of scripts and modules that were executed.
    pub fn scripts_run(&self) -> usize {
        self.scripts_run
    }

    /// Run scripts added to the document since the last call (for example
    /// by `appendChild`), repeating until none are left. Call after timers
    /// or network activity that may have injected scripts.
    pub fn run_new_scripts(&mut self) -> Result<usize, EvalError> {
        let before = self.scripts_run;
        loop {
            let batch = self.engine.pending_scripts();
            if batch.is_empty() {
                break;
            }
            for s in batch {
                self.run_script(s)?;
            }
        }
        Ok(self.scripts_run - before)
    }

    fn set_ready(&mut self, state: &str) -> Result<(), EvalError> {
        self.engine.eval_named(
            "ext:eleven/ready".into(),
            &format!("__eleven_set_ready_state({state:?})"),
            Duration::from_secs(5),
        )?;
        self.engine.fire("\"document\"", "readystatechange", false)
    }

    fn lifecycle(&mut self) -> Result<(), EvalError> {
        let mut deferred = Vec::new();
        let mut asyncs = Vec::new();
        loop {
            let batch = self.engine.pending_scripts();
            if batch.is_empty() {
                break;
            }
            for s in batch {
                match s.kind {
                    ScriptKind::ImportMap => self.run_script(s)?,
                    ScriptKind::Classic if s.src.is_none() => self.run_script(s)?,
                    ScriptKind::Classic if s.is_async => asyncs.push(s),
                    ScriptKind::Classic if s.defer => deferred.push(s),
                    ScriptKind::Classic => self.run_script(s)?,
                    ScriptKind::Module if s.is_async => asyncs.push(s),
                    ScriptKind::Module => deferred.push(s),
                }
            }
        }
        for s in deferred {
            self.run_script(s)?;
        }
        self.run_new_scripts()?;
        self.set_ready("interactive")?;
        // Start loading <iframe src> documents; the page waits for them like any fetch.
        let _ = self.engine.eval(
            "ext:eleven/frames",
            "__elevenLoadFrames()",
            std::time::Duration::from_secs(1),
        );
        self.engine.fire("\"document\"", "DOMContentLoaded", true)?;
        if self.opts.wait_until == WaitUntil::DomContentLoaded {
            return Ok(());
        }
        for s in asyncs {
            self.run_script(s)?;
        }
        self.run_new_scripts()?;
        self.set_ready("complete")?;
        self.engine.fire("null", "load", false)?;
        self.run_new_scripts()?;
        Ok(())
    }

    fn record(&mut self, what: &str, e: EvalError) -> Result<(), EvalError> {
        match e {
            EvalError::Js(m) => self.errors.push(format!("{what}: {m}")),
            EvalError::Timeout(_) | EvalError::OutOfMemory => {
                self.errors.push(format!("{what}: {e}"));
            }
            other => return Err(other),
        }
        Ok(())
    }

    fn element_event(&mut self, node: (u32, u32), event: &str) -> Result<(), EvalError> {
        self.engine
            .fire(&format!("[{},{}]", node.0, node.1), event, false)
    }

    fn run_script(&mut self, s: ScriptInfo) -> Result<(), EvalError> {
        if Instant::now() >= self.deadline {
            self.errors
                .push("phase budget exceeded: script skipped".into());
            return Ok(());
        }
        let budget = self
            .opts
            .script_budget
            .min(self.deadline.saturating_duration_since(Instant::now()));
        if s.kind == ScriptKind::ImportMap {
            if let Err(m) = self.engine.add_import_map(&s.text) {
                self.errors.push(format!("import map: {m}"));
            }
            return Ok(());
        }
        let src = match s.src.clone() {
            Some(Ok(u)) => Some(u),
            Some(Err(m)) => {
                self.errors.push(m);
                return self.element_event(s.node, "error");
            }
            None => None,
        };
        self.scripts_run += 1;
        let name = src
            .as_ref()
            .map_or_else(|| "inline script".to_owned(), ToString::to_string);
        match s.kind {
            ScriptKind::Classic => {
                let code = match &src {
                    Some(u) => match self.engine.fetch_text(u) {
                        Ok(t) => t,
                        Err(m) => {
                            self.errors.push(format!("{name}: {m}"));
                            return self.element_event(s.node, "error");
                        }
                    },
                    None => s.text.clone(),
                };
                self.engine.eval_named(
                    "ext:eleven/current".into(),
                    &format!("__eleven_set_current_script([{},{}])", s.node.0, s.node.1),
                    Duration::from_secs(5),
                )?;
                let result = self.engine.eval_named(name.clone(), &code, budget);
                self.engine.eval_named(
                    "ext:eleven/current".into(),
                    "__eleven_set_current_script(null)",
                    Duration::from_secs(5),
                )?;
                if let Err(e) = result {
                    self.record(&name, e)?;
                } else if src.is_some() {
                    self.element_event(s.node, "load")?;
                }
            }
            ScriptKind::Module => {
                let (spec, code) = match &src {
                    Some(u) => (u.to_string(), None),
                    None => {
                        self.module_seq += 1;
                        let base = self
                            .engine
                            .doc_url
                            .clone()
                            .map_or_else(|| "about:blank".to_owned(), |u| u.to_string());
                        (
                            format!(
                                "{}#inline-module-{}",
                                base.split('#').next().unwrap_or(""),
                                self.module_seq
                            ),
                            Some(s.text.clone()),
                        )
                    }
                };
                match self.engine.run_side_module(&spec, code.as_deref(), budget) {
                    Ok(()) => {
                        if src.is_some() {
                            self.element_event(s.node, "load")?;
                        }
                    }
                    Err(e) => {
                        self.record(&name, e)?;
                        if src.is_some() {
                            self.element_event(s.node, "error")?;
                        }
                    }
                }
            }
            ScriptKind::ImportMap => {}
        }
        // Let promise jobs and quick network replies run before the next script.
        match self.engine.run_pending_for(budget, BETWEEN_SCRIPTS_WAIT) {
            Ok(()) | Err(EvalError::Timeout(_)) => {}
            Err(e) => self.record(&name, e)?,
        }
        Ok(())
    }
}
