//! JavaScript engine for 11Browser (V8 through `deno_core`).
//!
//! Robustness invariants enforced here:
//! - every evaluation runs under a watchdog thread that terminates V8 when the
//!   time budget is exhausted (Tokio timeouts cannot interrupt a JS loop);
//! - the V8 heap has a hard limit and a near-limit callback that terminates
//!   execution instead of letting V8 abort the process;
//! - after a termination the runtime is reset and stays usable.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use deno_core::{serde_v8, v8, Extension, JsRuntime, PollEventLoopOptions, RuntimeOptions};

pub mod loader;
pub mod ops;
mod page;

pub use ops::{GeoLayout, LayoutHook};
pub use page::{Page, PageOptions, ScriptKind, WaitUntil};

/// Default V8 heap ceiling.
pub const DEFAULT_HEAP_LIMIT: usize = 256 * 1024 * 1024;
/// Extra headroom granted once so V8 can unwind after the limit is hit.
const OOM_HEADROOM: usize = 32 * 1024 * 1024;

/// DOM core shim, executed once per engine.
/// Runs last: removes the engine's own globals so page scripts cannot call
/// ops directly. The shims captured what they need in closures.
const LOCKDOWN: &str = include_str!("lockdown.js");
const BOOTSTRAP: &str = include_str!("bootstrap.js");
/// Browser API shims (console, URL, location, storage, ...), run after the DOM core.
const BROWSER: &str = include_str!("browser.js");
const CANVAS: &str = include_str!("canvas.js");
/// Network shims (fetch, XMLHttpRequest, Headers, ...), run last.
const FETCH: &str = include_str!("fetch.js");
const RESET_BUDGET: Duration = Duration::from_secs(5);

const REASON_NONE: u8 = 0;
const REASON_TIMEOUT: u8 = 1;
const REASON_OOM: u8 = 2;

#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    #[error("script exceeded its time budget of {0:?}")]
    Timeout(Duration),
    #[error("script exceeded the memory limit")]
    OutOfMemory,
    #[error("javascript error: {0}")]
    Js(String),
    #[error("value could not be converted: {0}")]
    Convert(String),
    #[error("engine initialization failed: {0}")]
    Init(String),
}

/// One `console.*` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleEntry {
    pub level: String,
    pub text: String,
}

/// A navigation requested by page script; the host decides whether to follow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Navigation {
    pub url: String,
    pub replace: bool,
    /// `POST` for a form submission with that method, else `GET`.
    pub method: String,
    /// Encoded form body of a `POST`, with its `Content-Type`.
    pub body: Option<String>,
    pub content_type: Option<String>,
}

/// Outcome of [`Engine::run_timers`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TimerReport {
    /// Timer callbacks that ran (or were aborted by the watchdog).
    pub ran: usize,
    /// True if timers remain scheduled after the advance.
    pub pending: bool,
    /// Uncaught errors from callbacks and listeners, in order.
    pub errors: Vec<String>,
}

/// One V8 isolate plus the single-threaded Tokio runtime it requires.
///
/// V8 posts delayed tasks (garbage collection, for example); `deno_core`
/// aborts the process if the isolate was created outside a Tokio context.
/// The engine therefore owns a current-thread runtime, creates the isolate
/// inside it, and drives it from its synchronous methods. Call them from a
/// dedicated OS thread (not from inside another async runtime).
pub struct Engine {
    // Field order matters: the isolate must drop before its runtime.
    pub(crate) rt: JsRuntime,
    reason: Arc<AtomicU8>,
    pub(crate) tokio: tokio::runtime::Runtime,
    /// URL of the loaded document, used to resolve script and module URLs.
    pub(crate) doc_url: Option<url::Url>,
}

impl Engine {
    pub fn new() -> Result<Self, EvalError> {
        Self::with_heap_limit(DEFAULT_HEAP_LIMIT)
    }

    pub fn with_heap_limit(max_heap: usize) -> Result<Self, EvalError> {
        Self::with_extensions(max_heap, Vec::new())
    }

    /// Build an engine with extra extensions (ops) beside the built-in ones.
    pub fn with_extensions(
        max_heap: usize,
        mut extensions: Vec<Extension>,
    ) -> Result<Self, EvalError> {
        extensions.insert(0, ops::eleven_core::init());
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| EvalError::Init(e.to_string()))?;
        let _enter = tokio.enter();
        let params = v8::CreateParams::default().heap_limits(0, max_heap);
        let loader = loader::PageLoader::new();
        let mut rt = JsRuntime::new(RuntimeOptions {
            create_params: Some(params),
            extensions,
            module_loader: Some(loader.clone()),
            ..Default::default()
        });
        loader.attach(rt.op_state());
        let reason = Arc::new(AtomicU8::new(REASON_NONE));
        let handle = rt.v8_isolate().thread_safe_handle();
        let r = reason.clone();
        rt.add_near_heap_limit_callback(move |current, _initial| {
            r.store(REASON_OOM, Ordering::SeqCst);
            handle.terminate_execution();
            current + OOM_HEADROOM
        });
        rt.op_state()
            .borrow_mut()
            .put(ops::DomState::new(eleven_dom::Dom::new()));
        rt.op_state()
            .borrow_mut()
            .put(loader::ModuleState::default());
        rt.execute_script("ext:eleven/bootstrap.js", BOOTSTRAP)
            .map_err(|e| EvalError::Init(e.to_string()))?;
        rt.op_state().borrow_mut().put(ops::NetState::default());
        rt.execute_script("ext:eleven/browser.js", BROWSER)
            .map_err(|e| EvalError::Init(e.to_string()))?;
        rt.execute_script("ext:eleven/fetch.js", FETCH)
            .map_err(|e| EvalError::Init(e.to_string()))?;
        rt.execute_script("ext:eleven/canvas.js", CANVAS)
            .map_err(|e| EvalError::Init(e.to_string()))?;
        // Unit tests of the op layer still need the raw handle.
        #[cfg(test)]
        rt.execute_script(
            "ext:eleven/test-core",
            "globalThis.__test_core = Deno.core;",
        )
        .map_err(|e| EvalError::Init(e.to_string()))?;
        rt.execute_script("ext:eleven/lockdown.js", LOCKDOWN)
            .map_err(|e| EvalError::Init(e.to_string()))?;
        drop(_enter);
        Ok(Self {
            rt,
            reason,
            tokio,
            doc_url: None,
        })
    }

    /// Set the document URL (resets history and session storage).
    pub fn set_location(&mut self, url: &str) -> Result<(), EvalError> {
        let arg = serde_json::to_string(url).map_err(|e| EvalError::Convert(e.to_string()))?;
        self.doc_url = url::Url::parse(url).ok();
        if let Some(m) = self
            .rt
            .op_state()
            .borrow_mut()
            .try_borrow_mut::<loader::ModuleState>()
        {
            m.base = self.doc_url.clone();
        }
        self.eval(
            "ext:eleven/location",
            &format!("__eleven_set_location({arg})"),
            RESET_BUDGET,
        )
        .map(|_| ())
    }

    /// Load HTML as the page at `url`.
    pub fn load_html_with_url(&mut self, html: &str, url: &str) -> Result<(), EvalError> {
        self.set_location(url)?;
        self.load_html(html)
    }

    /// Set `navigator.userAgent`.
    pub fn set_user_agent(&mut self, ua: &str) -> Result<(), EvalError> {
        if let Some(net) = self
            .rt
            .op_state()
            .borrow_mut()
            .try_borrow_mut::<ops::NetState>()
        {
            net.user_agent = Some(ua.to_owned());
        }
        let arg = serde_json::to_string(ua).map_err(|e| EvalError::Convert(e.to_string()))?;
        self.eval(
            "ext:eleven/ua",
            &format!("__eleven_set_user_agent({arg})"),
            RESET_BUDGET,
        )
        .map(|_| ())
    }

    /// Apply a consistent identity (JSON from `eleven_net::stealth::Identity::page_json`).
    pub fn apply_identity(&mut self, json: &str) -> Result<(), EvalError> {
        let arg = serde_json::to_string(json).map_err(|e| EvalError::Convert(e.to_string()))?;
        self.eval(
            "ext:eleven/identity",
            &format!("__eleven_apply_identity({arg})"),
            RESET_BUDGET,
        )
        .map(|_| ())
    }

    /// Console output since the last call.
    pub fn take_console(&mut self) -> Result<Vec<ConsoleEntry>, EvalError> {
        let v = self.eval(
            "ext:eleven/console",
            "__eleven_take_console()",
            RESET_BUDGET,
        )?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .map(|e| ConsoleEntry {
                        level: e["level"].as_str().unwrap_or("log").to_owned(),
                        text: e["text"].as_str().unwrap_or("").to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Navigations the page requested (`location.href = ...`, `reload()`,
    /// link clicks and form submissions).
    pub fn take_navigations(&mut self) -> Result<Vec<Navigation>, EvalError> {
        let v = self.eval("ext:eleven/nav", "__eleven_take_navigation()", RESET_BUDGET)?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .map(|e| Navigation {
                        url: e["url"].as_str().unwrap_or("").to_owned(),
                        replace: e["replace"] == true,
                        method: e["method"].as_str().unwrap_or("GET").to_owned(),
                        body: e["body"].as_str().map(str::to_owned),
                        content_type: e["contentType"].as_str().map(str::to_owned),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Install the layout hook that feeds `getBoundingClientRect` and friends.
    pub fn set_layout_hook(&mut self, hook: Option<ops::LayoutHook>, viewport: (f32, f32)) {
        let st = self.rt.op_state();
        let mut st = st.borrow_mut();
        let mut geo = st.try_take::<ops::Geo>().unwrap_or_default();
        geo.hook = hook;
        geo.viewport = viewport;
        geo.rev = geo.rev.wrapping_add(1);
        st.put(geo);
    }

    /// Replace the page DOM with a parsed HTML document.
    pub fn load_html(&mut self, html: &str) -> Result<(), EvalError> {
        let dom = eleven_dom::parse_html(html);
        {
            let st = self.rt.op_state();
            let mut st = st.borrow_mut();
            st.put(ops::DomState::new(dom));
            let mut geo = st.try_take::<ops::Geo>().unwrap_or_default();
            geo.rev = geo.rev.wrapping_add(1);
            st.put(geo);
        }
        self.eval(
            "ext:eleven/reset",
            "globalThis.__eleven_reset()",
            RESET_BUDGET,
        )
        .map(|_| ())
    }

    /// Run queued promise jobs and other pending runtime work, under a budget.
    pub fn run_pending(&mut self, budget: Duration) -> Result<(), EvalError> {
        self.run_pending_for(budget, budget)
    }

    /// Like [`Engine::run_pending`] with separate limits: `budget` bounds JS
    /// execution (watchdog), `wait` bounds how long to wait on network I/O.
    pub fn run_pending_for(&mut self, budget: Duration, wait: Duration) -> Result<(), EvalError> {
        let guard = self.arm(budget);
        let Self { rt, tokio, .. } = self;
        // The watchdog only interrupts running JS; a pending network op needs
        // the Tokio timeout to bound the wait.
        let result = tokio.block_on(async {
            tokio::time::timeout(wait, rt.run_event_loop(PollEventLoopOptions::default())).await
        });
        match (self.finish(guard, budget), result) {
            (Some(e), _) => Err(e),
            (None, Err(_elapsed)) => Err(EvalError::Timeout(wait)),
            (None, Ok(Err(e))) => Err(EvalError::Js(e.to_string())),
            (None, Ok(Ok(()))) => Ok(()),
        }
    }

    /// Use `client` for page network requests (SSRF policy, cookies, proxy).
    /// Without this a default client with the SSRF guard on is built lazily.
    pub fn set_client(&mut self, client: std::sync::Arc<eleven_net::Client>) {
        let state = self.rt.op_state();
        let mut state = state.borrow_mut();
        if let Some(net) = state.try_borrow_mut::<ops::NetState>() {
            net.install(client);
        }
    }

    /// Advance the virtual clock by `advance_ms`, running every timer that
    /// falls due (at most `max_callbacks`). No real time passes. Each callback
    /// gets its own watchdog `budget`; a callback that times out or runs out
    /// of memory is recorded in the report and the loop continues.
    pub fn run_timers(
        &mut self,
        advance_ms: u64,
        max_callbacks: usize,
        budget: Duration,
    ) -> Result<TimerReport, EvalError> {
        let now = self
            .eval("ext:eleven/now", "__eleven_now()", RESET_BUDGET)?
            .as_f64()
            .unwrap_or(0.0);
        let limit = now + advance_ms as f64;
        let mut report = TimerReport::default();
        while report.ran < max_callbacks {
            let code = format!("__eleven_next({limit})");
            let step = match self.eval("ext:eleven/timer", &code, budget) {
                Ok(v) => v,
                Err(e @ (EvalError::Timeout(_) | EvalError::OutOfMemory)) => {
                    report.errors.push(e.to_string());
                    report.ran += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if step["ran"] != true {
                break;
            }
            report.ran += 1;
            match self.run_pending(budget) {
                Ok(()) => {}
                Err(e @ (EvalError::Timeout(_) | EvalError::OutOfMemory)) => {
                    report.errors.push(e.to_string());
                }
                Err(EvalError::Js(m)) => report.errors.push(m),
                Err(e) => return Err(e),
            }
        }
        self.eval(
            "ext:eleven/advance",
            &format!("__eleven_advance({limit})"),
            RESET_BUDGET,
        )?;
        let tail = self.eval(
            "ext:eleven/pending",
            "__eleven_next(-1).pending",
            RESET_BUDGET,
        )?;
        report.pending = tail == true;
        report.errors.extend(self.take_js_errors()?);
        Ok(report)
    }

    /// Errors thrown by listeners, timer callbacks and `reportError`.
    pub fn take_js_errors(&mut self) -> Result<Vec<String>, EvalError> {
        let v = self.eval("ext:eleven/errors", "__eleven_take_errors()", RESET_BUDGET)?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Let tasks V8 has queued on the Tokio runtime (GC and similar) run.
    fn pump(&self) {
        self.tokio.block_on(tokio::task::yield_now());
    }

    /// Run a classic script and return its completion value as JSON.
    ///
    /// This intentionally executes untrusted page JavaScript: that is the
    /// purpose of this crate. It is only safe because the code runs inside
    /// V8 with no ambient authority beyond the DOM ops, under the watchdog
    /// time budget and the heap limit.
    pub fn eval(
        &mut self,
        name: &'static str,
        code: &str,
        budget: Duration,
    ) -> Result<serde_json::Value, EvalError> {
        self.eval_named(name.to_owned(), code, budget)
    }

    /// Like [`Engine::eval`] with a script name chosen at run time (a URL).
    pub fn eval_named(
        &mut self,
        name: String,
        code: &str,
        budget: Duration,
    ) -> Result<serde_json::Value, EvalError> {
        // Async ops started by this script are spawned on the Tokio runtime,
        // so it must be the current context while the script runs.
        let handle = self.tokio.handle().clone();
        let _enter = handle.enter();
        let guard = self.arm(budget);
        let result = self.rt.execute_script(name, code.to_owned());
        let outcome = self.finish(guard, budget);
        self.pump();
        let global = match (outcome, result) {
            (Some(e), _) => return Err(e),
            (None, Err(e)) => return Err(EvalError::Js(e.to_string())),
            (None, Ok(g)) => g,
        };
        deno_core::scope!(scope, &mut self.rt);
        let local = v8::Local::new(scope, global);
        serde_v8::from_v8::<serde_json::Value>(scope, local)
            .map_err(|e| EvalError::Convert(e.to_string()))
    }

    /// Load, instantiate and evaluate an ES module (and drain the event loop).
    ///
    /// A runtime accepts one "main" module; use a new `Engine` per page.
    pub fn run_module(
        &mut self,
        specifier: &str,
        code: &str,
        budget: Duration,
    ) -> Result<(), EvalError> {
        let spec = deno_core::resolve_url(specifier).map_err(|e| EvalError::Js(e.to_string()))?;
        let guard = self.arm(budget);
        let Self { rt, tokio, .. } = self;
        let result = tokio.block_on(async {
            let id = rt
                .load_main_es_module_from_code(&spec, code.to_owned())
                .await?;
            let eval = rt.mod_evaluate(id);
            rt.run_event_loop(PollEventLoopOptions::default()).await?;
            eval.await
        });
        match (self.finish(guard, budget), result) {
            (Some(e), _) => Err(e),
            (None, Err(e)) => Err(EvalError::Js(e.to_string())),
            (None, Ok(())) => Ok(()),
        }
    }

    fn arm(&mut self, budget: Duration) -> Watchdog {
        self.reason.store(REASON_NONE, Ordering::SeqCst);
        Watchdog::arm(
            self.rt.v8_isolate().thread_safe_handle(),
            self.reason.clone(),
            budget,
        )
    }

    /// Disarm the watchdog; if V8 was terminated, clear the termination so
    /// the runtime can be reused and report why.
    fn finish(&mut self, guard: Watchdog, budget: Duration) -> Option<EvalError> {
        drop(guard);
        let reason = self.reason.swap(REASON_NONE, Ordering::SeqCst);
        if reason == REASON_NONE {
            return None;
        }
        self.rt.v8_isolate().cancel_terminate_execution();
        Some(if reason == REASON_OOM {
            EvalError::OutOfMemory
        } else {
            EvalError::Timeout(budget)
        })
    }
}

/// Terminates V8 when the budget elapses. Dropping it disarms it.
struct Watchdog {
    cancel: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Watchdog {
    fn arm(handle: v8::IsolateHandle, reason: Arc<AtomicU8>, budget: Duration) -> Self {
        let cancel = Arc::new((Mutex::new(false), Condvar::new()));
        let c = cancel.clone();
        let thread = std::thread::spawn(move || {
            let (lock, cv) = &*c;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let (cancelled, _) = cv
                .wait_timeout_while(guard, budget, |cancelled| !*cancelled)
                .unwrap_or_else(|e| e.into_inner());
            if !*cancelled {
                // Do not overwrite an OOM verdict that was set first.
                let _ = reason.compare_exchange(
                    REASON_NONE,
                    REASON_TIMEOUT,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
                handle.terminate_execution();
            }
        });
        Self {
            cancel,
            thread: Some(thread),
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        let (lock, cv) = &*self.cancel;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
        if let Some(t) = self.thread.take() {
            // The watchdog thread never panics; ignore a join error anyway.
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const B: Duration = Duration::from_secs(5);

    fn engine() -> Engine {
        Engine::new().unwrap()
    }

    #[test]
    fn classic_script_returns_values() {
        let mut e = engine();
        assert_eq!(e.eval("t", "1 + 2", B).unwrap(), serde_json::json!(3));
        assert_eq!(
            e.eval("t", "({a: [1, 'x', null], b: true})", B).unwrap(),
            serde_json::json!({"a": [1, "x", null], "b": true})
        );
    }

    #[test]
    fn state_persists_between_evals() {
        let mut e = engine();
        e.eval(
            "t",
            "var counter = 10; function inc() { return ++counter; }",
            B,
        )
        .unwrap();
        assert_eq!(
            e.eval("t", "inc(); inc()", B).unwrap(),
            serde_json::json!(12)
        );
    }

    #[test]
    fn js_errors_are_reported_not_fatal() {
        let mut e = engine();
        let err = e.eval("t", "throw new Error('boom')", B).unwrap_err();
        assert!(
            matches!(&err, EvalError::Js(m) if m.contains("boom")),
            "{err}"
        );
        let err = e.eval("t", "let = = ;", B).unwrap_err();
        assert!(matches!(err, EvalError::Js(_)));
        assert_eq!(e.eval("t", "7", B).unwrap(), serde_json::json!(7));
    }

    #[test]
    fn es_module_runs_with_top_level_await() {
        let mut e = engine();
        let code = "const v = await Promise.resolve(40); globalThis.answer = v + 2;";
        e.run_module("file:///main.mjs", code, B).unwrap();
        assert_eq!(e.eval("t", "answer", B).unwrap(), serde_json::json!(42));
    }

    #[test]
    fn module_import_without_loader_fails_gracefully() {
        let mut e = engine();
        let err = e
            .run_module("file:///main.mjs", "import './other.mjs';", B)
            .unwrap_err();
        assert!(matches!(err, EvalError::Js(_)), "{err}");
        assert_eq!(e.eval("t", "1", B).unwrap(), serde_json::json!(1));
    }

    #[test]
    fn watchdog_terminates_infinite_loop_and_runtime_is_reusable() {
        let mut e = engine();
        let start = Instant::now();
        let err = e
            .eval("t", "while (true) {}", Duration::from_millis(200))
            .unwrap_err();
        let took = start.elapsed();
        assert!(matches!(err, EvalError::Timeout(_)), "{err}");
        assert!(took < Duration::from_secs(3), "took {took:?}");
        // The same engine still works afterwards.
        assert_eq!(e.eval("t", "40 + 2", B).unwrap(), serde_json::json!(42));
    }

    #[test]
    fn try_catch_cannot_swallow_termination() {
        let mut e = engine();
        let err = e
            .eval(
                "t",
                "while (true) { try { for (;;) {} } catch (e) {} finally {} }",
                Duration::from_millis(200),
            )
            .unwrap_err();
        assert!(matches!(err, EvalError::Timeout(_)), "{err}");
    }

    #[test]
    fn infinite_loop_in_module_is_terminated() {
        let mut e = engine();
        let err = e
            .run_module("file:///a.mjs", "for (;;) {}", Duration::from_millis(200))
            .unwrap_err();
        assert!(matches!(err, EvalError::Timeout(_)), "{err}");
        assert_eq!(e.eval("t", "5", B).unwrap(), serde_json::json!(5));
    }

    #[test]
    fn infinite_loop_in_microtask_is_terminated() {
        let mut e = engine();
        let err = e
            .run_module(
                "file:///b.mjs",
                "await Promise.resolve().then(() => { for (;;) {} });",
                Duration::from_millis(200),
            )
            .unwrap_err();
        assert!(matches!(err, EvalError::Timeout(_)), "{err}");
        assert_eq!(e.eval("t", "5", B).unwrap(), serde_json::json!(5));
    }

    #[test]
    fn runaway_allocation_hits_heap_limit_without_aborting_the_process() {
        let mut e = Engine::with_heap_limit(64 * 1024 * 1024).unwrap();
        let err = e
            .eval(
                "t",
                "const a = []; for (;;) a.push({x: a.length});",
                Duration::from_secs(20),
            )
            .unwrap_err();
        assert!(matches!(err, EvalError::OutOfMemory), "{err}");
        // Process is alive and the engine can be used again.
        assert_eq!(e.eval("t", "1 + 1", B).unwrap(), serde_json::json!(2));
    }

    #[test]
    fn many_short_evals_do_not_leak_watchdog_threads() {
        let mut e = engine();
        for i in 0..200 {
            assert_eq!(
                e.eval("t", &format!("{i}"), B).unwrap(),
                serde_json::json!(i)
            );
        }
    }
}

#[cfg(test)]
mod op_tests {
    use std::time::Duration;

    use deno_core::op2;
    use deno_error::JsErrorBox;

    use super::*;

    #[op2(fast)]
    fn op_test_panic() -> Result<(), JsErrorBox> {
        ops::guard(|| -> Result<(), JsErrorBox> { panic!("boom from rust") })
    }

    #[op2]
    #[string]
    fn op_test_error() -> Result<String, JsErrorBox> {
        ops::guard(|| -> Result<String, JsErrorBox> { Err(JsErrorBox::generic("plain error")) })
    }

    deno_core::extension!(test_ops, ops = [op_test_panic, op_test_error]);

    const B: Duration = Duration::from_secs(5);

    fn engine_with_test_ops() -> Engine {
        Engine::with_extensions(DEFAULT_HEAP_LIMIT, vec![test_ops::init()]).unwrap()
    }

    #[test]
    fn builtin_op_is_callable() {
        let mut e = Engine::new().unwrap();
        let v = e
            .eval("t", "__test_core.ops.op_eleven_ping('x')", B)
            .unwrap();
        assert_eq!(v, serde_json::json!("pong:x"));
    }

    #[test]
    fn panicking_op_becomes_js_exception_and_process_survives() {
        let mut e = engine_with_test_ops();
        let v = e
            .eval(
                "t",
                "try { __test_core.ops.op_test_panic(); 'no' } catch (err) { String(err.message) }",
                B,
            )
            .unwrap();
        let s = v.as_str().unwrap();
        assert!(s.contains("panic") && s.contains("boom from rust"), "{s}");
        let err = e
            .eval("t", "__test_core.ops.op_test_panic()", B)
            .unwrap_err();
        assert!(
            matches!(&err, EvalError::Js(m) if m.contains("boom from rust")),
            "{err}"
        );
        assert_eq!(e.eval("t", "1 + 1", B).unwrap(), serde_json::json!(2));
    }

    #[test]
    fn error_result_becomes_js_exception() {
        let mut e = engine_with_test_ops();
        let err = e
            .eval("t", "__test_core.ops.op_test_error()", B)
            .unwrap_err();
        assert!(
            matches!(&err, EvalError::Js(m) if m.contains("plain error")),
            "{err}"
        );
    }
}

#[cfg(test)]
mod dom_tests {
    use std::time::Duration;

    use super::*;

    const B: Duration = Duration::from_secs(5);
    const PAGE: &str = "<!DOCTYPE html><html><head><title> Hi </title></head>\
        <body><div id='a' class='x y'><p>one</p><p>two <b>bold</b></p></div></body></html>";

    fn page() -> Engine {
        let mut e = Engine::new().unwrap();
        e.load_html(PAGE).unwrap();
        e
    }

    fn js(e: &mut Engine, code: &str) -> serde_json::Value {
        e.eval("t", code, B).unwrap()
    }

    #[test]
    fn reads_the_parsed_document() {
        let mut e = page();
        assert_eq!(js(&mut e, "document.title"), "Hi");
        assert_eq!(js(&mut e, "document.body.tagName"), "BODY");
        assert_eq!(js(&mut e, "document.getElementById('a').className"), "x y");
        assert_eq!(js(&mut e, "document.querySelectorAll('p').length"), 2);
        assert_eq!(
            js(&mut e, "document.querySelector('div').textContent"),
            "onetwo bold"
        );
        assert_eq!(js(&mut e, "document.documentElement.nodeName"), "HTML");
    }

    #[test]
    fn wrapper_identity_is_stable() {
        let mut e = page();
        assert_eq!(
            js(
                &mut e,
                "document.getElementById('a') === document.querySelector('div')"
            ),
            true
        );
        assert_eq!(
            js(
                &mut e,
                "document.body.firstElementChild.parentNode === document.body"
            ),
            true
        );
    }

    #[test]
    fn mutation_is_visible_in_serialized_html() {
        let mut e = page();
        js(
            &mut e,
            "const d = document.getElementById('a');\
             const s = document.createElement('span');\
             s.textContent = 'new <&>'; s.setAttribute('data-k', 'v');\
             d.appendChild(s); d.removeChild(d.firstElementChild);\
             d.setAttribute('class', 'z'); 0",
        );
        let html = js(&mut e, "document.getElementById('a').outerHTML");
        assert_eq!(
            html,
            "<div id=\"a\" class=\"z\"><p>two <b>bold</b></p><span data-k=\"v\">new &lt;&amp;&gt;</span></div>"
        );
    }

    #[test]
    fn inner_html_setter_parses_fragments() {
        let mut e = page();
        js(
            &mut e,
            "document.getElementById('a').innerHTML = '<i>x</i><u>y</u>'; 0",
        );
        assert_eq!(
            js(&mut e, "document.getElementById('a').children.length"),
            2
        );
        assert_eq!(js(&mut e, "document.querySelector('i').textContent"), "x");
        assert_eq!(js(&mut e, "document.querySelectorAll('p').length"), 0);
    }

    #[test]
    fn fragments_move_their_children() {
        let mut e = page();
        js(
            &mut e,
            "const f = document.createDocumentFragment();\
             f.appendChild(document.createElement('em')); f.appendChild(document.createElement('em'));\
             document.body.appendChild(f); 0",
        );
        assert_eq!(js(&mut e, "document.querySelectorAll('em').length"), 2);
    }

    #[test]
    fn cyclic_reparent_is_rejected_not_fatal() {
        let mut e = page();
        let v = js(
            &mut e,
            "const d = document.getElementById('a'); const p = d.firstElementChild;\
             try { p.appendChild(d); 'inserted' } catch (err) { String(err.message) }",
        );
        assert!(v.as_str().unwrap().contains("descendant"), "{v}");
        assert_eq!(
            js(&mut e, "document.getElementById('a').parentNode.tagName"),
            "BODY"
        );
    }

    #[test]
    fn bad_selector_and_foreign_arguments_throw() {
        let mut e = page();
        let v = js(
            &mut e,
            "try { document.querySelector('[['); 'ok' } catch (err) { 'threw' }",
        );
        assert_eq!(v, "threw");
        let v = js(
            &mut e,
            "try { document.body.appendChild({}); 'ok' } catch (err) { 'threw' }",
        );
        assert_eq!(v, "threw");
    }

    #[test]
    fn reloading_replaces_the_document() {
        let mut e = page();
        js(&mut e, "globalThis.old = document.getElementById('a'); 0");
        e.load_html("<p id='n'>fresh</p>").unwrap();
        assert_eq!(
            js(&mut e, "document.getElementById('a')"),
            serde_json::Value::Null
        );
        assert_eq!(
            js(&mut e, "document.getElementById('n').textContent"),
            "fresh"
        );
    }
}

#[cfg(test)]
mod event_tests {
    use std::time::Duration;

    use super::*;

    const B: Duration = Duration::from_secs(5);

    fn page() -> Engine {
        let mut e = Engine::new().unwrap();
        e.load_html("<body><div id='o'><p id='i'>x</p></div></body>")
            .unwrap();
        e
    }

    fn js(e: &mut Engine, code: &str) -> serde_json::Value {
        e.eval("t", code, B).unwrap()
    }

    #[test]
    fn events_capture_target_bubble_in_order() {
        let mut e = page();
        let v = js(
            &mut e,
            "const log = []; const o = document.getElementById('o'), i = document.getElementById('i');\
             window.addEventListener('go', () => log.push('win-cap'), true);\
             document.addEventListener('go', () => log.push('doc-bub'));\
             o.addEventListener('go', () => log.push('o-cap'), true);\
             o.addEventListener('go', () => log.push('o-bub'));\
             i.addEventListener('go', (ev) => log.push('i-' + ev.eventPhase));\
             i.dispatchEvent(new Event('go', { bubbles: true })); log.join(',')",
        );
        assert_eq!(v, "win-cap,o-cap,i-2,o-bub,doc-bub");
    }

    #[test]
    fn non_bubbling_stop_once_and_default_prevented() {
        let mut e = page();
        let v = js(
            &mut e,
            "const log = []; const o = document.getElementById('o'), i = document.getElementById('i');\
             o.addEventListener('a', () => log.push('o'));\
             i.dispatchEvent(new Event('a'));\
             i.addEventListener('b', (ev) => { log.push('i1'); ev.stopImmediatePropagation(); });\
             i.addEventListener('b', () => log.push('i2'));\
             i.dispatchEvent(new Event('b', { bubbles: true }));\
             let n = 0; i.addEventListener('c', () => n++, { once: true });\
             i.dispatchEvent(new Event('c')); i.dispatchEvent(new Event('c'));\
             i.addEventListener('d', (ev) => ev.preventDefault());\
             const r1 = i.dispatchEvent(new Event('d', { cancelable: true }));\
             const r2 = i.dispatchEvent(new Event('d'));\
             log.join(',') + '|' + n + '|' + r1 + r2",
        );
        assert_eq!(v, "i1|1|falsetrue");
    }

    #[test]
    fn listener_errors_are_collected_not_thrown() {
        let mut e = page();
        js(
            &mut e,
            "const i = document.getElementById('i');\
             i.addEventListener('x', () => { throw new Error('bad listener'); });\
             i.addEventListener('x', () => { globalThis.second = true; });\
             i.dispatchEvent(new Event('x')); 0",
        );
        assert_eq!(js(&mut e, "second"), true);
        let errs = e.take_js_errors().unwrap();
        assert!(
            errs.len() == 1 && errs[0].contains("bad listener"),
            "{errs:?}"
        );
    }

    #[test]
    fn custom_event_detail_and_handle_event_objects() {
        let mut e = page();
        let v = js(
            &mut e,
            "let got; const i = document.getElementById('i');\
             i.addEventListener('k', { handleEvent(ev) { got = ev.detail.n; } });\
             i.dispatchEvent(new CustomEvent('k', { detail: { n: 7 } })); got",
        );
        assert_eq!(v, 7);
    }

    #[test]
    fn timers_run_in_virtual_time_order() {
        let mut e = page();
        js(
            &mut e,
            "globalThis.log = [];\
             setTimeout(() => log.push('b100'), 100);\
             setTimeout(() => log.push('a50'), 50);\
             setTimeout((x) => log.push('c50-' + x), 50, 'arg');\
             const id = setTimeout(() => log.push('never'), 60); clearTimeout(id);\
             let k = 0; const iv = setInterval(() => { log.push('i' + (++k)); if (k === 3) clearInterval(iv); }, 40);\
             0",
        );
        let start = std::time::Instant::now();
        let r = e.run_timers(10_000, 100, B).unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "virtual time must not sleep"
        );
        assert_eq!(js(&mut e, "log.join(',')"), "i1,a50,c50-arg,i2,b100,i3");
        assert_eq!(r.ran, 6);
        assert!(!r.pending && r.errors.is_empty(), "{r:?}");
    }

    #[test]
    fn timers_beyond_the_window_stay_pending() {
        let mut e = page();
        js(&mut e, "globalThis.n = 0; setTimeout(() => n++, 500); 0");
        let r = e.run_timers(100, 10, B).unwrap();
        assert!(r.pending && r.ran == 0);
        assert_eq!(js(&mut e, "n"), 0);
        let r = e.run_timers(400, 10, B).unwrap();
        assert!(!r.pending && r.ran == 1);
        assert_eq!(js(&mut e, "n"), 1);
    }

    #[test]
    fn runaway_interval_is_bounded_by_callback_cap() {
        let mut e = page();
        js(&mut e, "globalThis.n = 0; setInterval(() => n++, 0); 0");
        let r = e.run_timers(1_000_000, 50, B).unwrap();
        assert_eq!(r.ran, 50);
        assert!(r.pending);
        assert_eq!(js(&mut e, "n"), 50);
    }

    #[test]
    fn infinite_loop_in_a_timer_is_contained() {
        let mut e = page();
        js(
            &mut e,
            "globalThis.after = 0; setTimeout(() => { for (;;) {} }, 10); setTimeout(() => after++, 20); 0",
        );
        let r = e.run_timers(100, 10, Duration::from_millis(200)).unwrap();
        assert_eq!(r.ran, 2);
        assert_eq!(r.errors.len(), 1, "{r:?}");
        assert_eq!(js(&mut e, "after"), 1);
    }

    #[test]
    fn timer_errors_and_microtasks() {
        let mut e = page();
        js(
            &mut e,
            "globalThis.log = [];\
             setTimeout(() => { throw new Error('timer boom'); }, 5);\
             setTimeout(() => { Promise.resolve().then(() => log.push('micro')); queueMicrotask(() => log.push('qm')); log.push('sync'); }, 10);\
             setTimeout(() => log.push('next'), 10); 0",
        );
        let r = e.run_timers(50, 10, B).unwrap();
        assert!(r.errors.iter().any(|m| m.contains("timer boom")), "{r:?}");
        assert_eq!(js(&mut e, "log.join(',')"), "sync,micro,qm,next");
    }

    #[test]
    fn request_animation_frame_fires_on_frame_boundaries() {
        let mut e = page();
        js(
            &mut e,
            "globalThis.ts = []; requestAnimationFrame((t) => ts.push(t)); 0",
        );
        e.run_timers(100, 10, B).unwrap();
        assert_eq!(js(&mut e, "ts.length"), 1);
        assert_eq!(js(&mut e, "ts[0]"), 16);
    }
}

#[cfg(test)]
mod browser_tests {
    use std::time::Duration;

    use super::*;

    const B: Duration = Duration::from_secs(5);

    fn page() -> Engine {
        let mut e = Engine::new().unwrap();
        e.load_html_with_url("<body><p>x</p></body>", "https://example.test/a/b?q=1#top")
            .unwrap();
        e
    }

    fn js(e: &mut Engine, code: &str) -> serde_json::Value {
        e.eval("t", code, B).unwrap()
    }

    #[test]
    fn console_is_captured_with_formatting() {
        let mut e = page();
        js(
            &mut e,
            "console.log('a', 1, {k: [1]}); console.warn('w %s=%d', 'n', 5);\
             console.error(new Error('bad').message); console.group('g'); console.info('in'); console.groupEnd(); 0",
        );
        let c = e.take_console().unwrap();
        let got: Vec<(&str, &str)> = c
            .iter()
            .map(|x| (x.level.as_str(), x.text.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("log", "a 1 {\"k\":[1]}"),
                ("warn", "w n=5"),
                ("error", "bad"),
                ("log", "g"),
                ("info", "  in"),
            ]
        );
        assert!(e.take_console().unwrap().is_empty());
    }

    #[test]
    fn url_and_search_params() {
        let mut e = page();
        assert_eq!(
            js(&mut e, "new URL('../x?y=1#h', 'https://a.test/p/q/r').href"),
            "https://a.test/p/x?y=1#h"
        );
        assert_eq!(
            js(
                &mut e,
                "const u = new URL('https://u:p@a.test:8080/p?a=1&a=2&b=x%20y#f');\
                 [u.origin, u.host, u.port, u.username, u.search, u.hash, u.searchParams.getAll('a').join('|'), u.searchParams.get('b')].join(' ')"
            ),
            "https://a.test:8080 a.test:8080 8080 u ?a=1&a=2&b=x%20y #f 1|2 x y"
        );
        assert_eq!(
            js(
                &mut e,
                "const w = new URL('https://a.test/p'); w.searchParams.set('q', 'a b&c'); w.pathname = '/z'; w.hash = 'k'; w.href"
            ),
            "https://a.test/z?q=a+b%26c#k"
        );
        assert_eq!(js(&mut e, "URL.canParse('nope')"), false);
        assert_eq!(
            js(
                &mut e,
                "try { new URL('::bad'); 'no' } catch (e) { e instanceof TypeError }"
            ),
            true
        );
        assert_eq!(
            js(
                &mut e,
                "new URLSearchParams({a: '1', b: '2'}).toString() + '|' + [...new URLSearchParams('x=1&y=2')].length"
            ),
            "a=1&b=2|2"
        );
    }

    #[test]
    fn location_reflects_the_page_url_and_records_navigation() {
        let mut e = page();
        assert_eq!(
            js(
                &mut e,
                "[location.pathname, location.search, location.hash, location.origin, document.URL].join(' ')"
            ),
            "/a/b ?q=1 #top https://example.test https://example.test/a/b?q=1#top"
        );
        js(&mut e, "location.href = '/other'; 0");
        js(&mut e, "location.hash = '#next'; 0");
        e.run_timers(10, 10, B).unwrap();
        assert_eq!(js(&mut e, "location.hash"), "#next");
        let nav = e.take_navigations().unwrap();
        assert_eq!(
            nav,
            [Navigation {
                url: "https://example.test/other".into(),
                replace: false,
                method: "GET".into(),
                body: None,
                content_type: None,
            }]
        );
    }

    #[test]
    fn forms_submit_through_click_and_record_the_request() {
        let mut e = page();
        e.load_html(
            "<form id='f' method='post' action='/login'>\
               <input name='u' value='a b'><input name='skip' disabled value='x'>\
               <input type='checkbox' name='on' checked><input type='checkbox' name='off'>\
               <select name='s'><option value='1'>one</option><option value='2' selected>two</option></select>\
               <button name='go' value='y'>Go</button></form>\
             <form id='g' action='/s'><input name='q' value='x&y'><input type='submit' value='Find'></form>",
        )
        .unwrap();
        js(&mut e, "document.querySelector('#f button').click(); 0");
        js(
            &mut e,
            "document.querySelector('#g input[type=submit]').click(); 0",
        );
        let nav = e.take_navigations().unwrap();
        assert_eq!(nav.len(), 2);
        assert_eq!(nav[0].method, "POST");
        assert_eq!(nav[0].url, "https://example.test/login");
        assert_eq!(nav[0].body.as_deref(), Some("u=a+b&on=on&s=2&go=y"));
        assert_eq!(
            nav[0].content_type.as_deref(),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(nav[1].method, "GET");
        assert_eq!(nav[1].url, "https://example.test/s?q=x%26y");

        // A prevented submit event records nothing.
        js(
            &mut e,
            "document.getElementById('g').addEventListener('submit', e => e.preventDefault());\
             document.getElementById('g').requestSubmit(); 0",
        );
        assert!(e.take_navigations().unwrap().is_empty());
    }

    #[test]
    fn history_push_replace_and_popstate() {
        let mut e = page();
        js(
            &mut e,
            "globalThis.pops = [];\
             addEventListener('popstate', (ev) => pops.push(JSON.stringify(ev.state)));\
             history.pushState({n: 1}, '', '/one'); history.pushState({n: 2}, '', '/two?x=1');\
             history.replaceState({n: 22}, '', '/two'); 0",
        );
        assert_eq!(
            js(
                &mut e,
                "[location.pathname, history.length, history.state.n].join()"
            ),
            "/two,3,22"
        );
        js(&mut e, "history.back(); 0");
        e.run_timers(10, 10, B).unwrap();
        assert_eq!(
            js(&mut e, "[location.pathname, pops.join(';')].join(' ')"),
            "/one {\"n\":1}"
        );
        let v = js(
            &mut e,
            "try { history.pushState(null, '', 'https://evil.test/'); 'ok' } catch (e) { e.name }",
        );
        assert_eq!(v, "SecurityError");
    }

    #[test]
    fn storage_behaves_like_web_storage() {
        let mut e = page();
        assert_eq!(
            js(
                &mut e,
                "localStorage.setItem('a', 1); localStorage.b = 'two'; delete localStorage.nothing;\
                 [localStorage.getItem('a'), localStorage.b, localStorage.length, localStorage.key(1), 'b' in localStorage, Object.keys(localStorage).join()].join('|')"
            ),
            "1|two|2|b|true|a,b"
        );
        js(
            &mut e,
            "localStorage.removeItem('a'); sessionStorage.setItem('s', 'v'); 0",
        );
        assert_eq!(
            js(
                &mut e,
                "localStorage.length + ':' + sessionStorage.getItem('s')"
            ),
            "1:v"
        );
        let v = js(
            &mut e,
            "try { localStorage.setItem('big', 'x'.repeat(6000000)); 'ok' } catch (e) { e.name + ':' + e.code }",
        );
        assert_eq!(v, "QuotaExceededError:22");
        e.set_location("https://example.test/next").unwrap();
        assert_eq!(
            js(&mut e, "localStorage.length + ':' + sessionStorage.length"),
            "1:0"
        );
    }

    #[test]
    fn encoding_base64_and_clone() {
        let mut e = page();
        assert_eq!(
            js(
                &mut e,
                "[...new TextEncoder().encode('h\\u00e9\\u{1f600}')].join()"
            ),
            "104,195,169,240,159,152,128"
        );
        assert_eq!(
            js(
                &mut e,
                "new TextDecoder().decode(new TextEncoder().encode('h\\u00e9\\u{1f600}')) === 'h\\u00e9\\u{1f600}'"
            ),
            true
        );
        assert_eq!(
            js(&mut e, "btoa('Hello, 11Browser!')"),
            "SGVsbG8sIDExQnJvd3NlciE="
        );
        assert_eq!(
            js(&mut e, "atob('SGVsbG8sIDExQnJvd3NlciE=')"),
            "Hello, 11Browser!"
        );
        assert_eq!(
            js(&mut e, "btoa('ab') + btoa('a') + atob(btoa('xyz'))"),
            "YWI=YQ==xyz"
        );
        assert_eq!(
            js(&mut e, "try { btoa('\\u20ac'); 'ok' } catch (e) { e.name }"),
            "InvalidCharacterError"
        );
        assert_eq!(
            js(
                &mut e,
                "const a = {x: [1, {y: 2}], d: new Date(0)}; const b = structuredClone(a); [b !== a, b.x[1].y, b.d instanceof Date].join()"
            ),
            "true,2,true"
        );
        assert_eq!(
            js(
                &mut e,
                "try { new TextDecoder('latin1'); 'ok' } catch (e) { e instanceof RangeError }"
            ),
            true
        );
    }

    #[test]
    fn crypto_random_and_uuid() {
        let mut e = page();
        assert_eq!(
            js(
                &mut e,
                "const a = new Uint32Array(8); crypto.getRandomValues(a); a.some((x) => x !== 0)"
            ),
            true
        );
        assert_eq!(
            js(
                &mut e,
                "/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(crypto.randomUUID())"
            ),
            true
        );
        assert_eq!(
            js(&mut e, "crypto.randomUUID() !== crypto.randomUUID()"),
            true
        );
        assert_eq!(
            js(
                &mut e,
                "try { crypto.getRandomValues(new Uint8Array(70000)); 'ok' } catch (e) { e.name }"
            ),
            "QuotaExceededError"
        );
    }

    #[test]
    fn abort_controller_and_timeout_signal() {
        let mut e = page();
        assert_eq!(
            js(
                &mut e,
                "const c = new AbortController(); let n = 0; c.signal.addEventListener('abort', () => n++);\
                 c.abort(); c.abort(); [c.signal.aborted, n, c.signal.reason.name].join()"
            ),
            "true,1,AbortError"
        );
        js(&mut e, "globalThis.s = AbortSignal.timeout(50); 0");
        assert_eq!(js(&mut e, "s.aborted"), false);
        e.run_timers(100, 10, B).unwrap();
        assert_eq!(
            js(&mut e, "s.aborted + ':' + s.reason.name"),
            "true:TimeoutError"
        );
    }

    #[test]
    fn navigator_performance_and_user_agent() {
        let mut e = page();
        e.set_user_agent("TestAgent/1.0").unwrap();
        assert_eq!(js(&mut e, "navigator.userAgent"), "TestAgent/1.0");
        assert_eq!(js(&mut e, "typeof performance.now()"), "number");
        e.run_timers(250, 1, B).unwrap();
        assert_eq!(js(&mut e, "performance.now()"), 250);
        assert_eq!(js(&mut e, "document.readyState"), "loading");
    }
}
