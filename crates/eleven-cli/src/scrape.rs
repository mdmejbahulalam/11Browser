//! `scrape`: many URLs with bounded concurrency, results in input order.
//!
//! Every URL is one job on its own thread with its own client (no shared
//! cookies) and its own hard deadline, so one hung or failing page never
//! blocks or fails the others.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use clap::ValueEnum;
use eleven_net::{Client, Policy};
use serde_json::{json, Value};

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// One JSON array, one object per URL.
    Json,
    /// A header line and the text (or `--eval` result) per URL.
    Text,
}

#[derive(clap::Args)]
pub struct ScrapeArgs {
    /// URLs to fetch (http or https).
    #[arg(required = true)]
    urls: Vec<String>,

    /// Pages processed at the same time.
    #[arg(long, default_value_t = 4)]
    concurrency: usize,

    /// Run the page's scripts; text is taken from the DOM afterwards.
    #[arg(long)]
    js: bool,

    /// Run this JavaScript after load (implies --js); its result is returned.
    #[arg(long)]
    eval: Option<String>,

    /// Output format.
    #[arg(long, value_enum, default_value = "json")]
    format: Format,

    /// Per-request timeout in seconds.
    #[arg(long, default_value_t = 30)]
    timeout: u64,
}

/// Settings every job needs, taken from the global flags.
#[derive(Clone)]
pub struct Env {
    pub allow_private_network: bool,
    pub proxy: Option<String>,
    pub user_agent: Option<String>,
    pub obey_robots: bool,
}

const MAX_CONCURRENCY: usize = 64;
const MAX_URLS: usize = 10_000;

/// Run the command; the exit code is non-zero when any URL failed.
pub fn run(args: ScrapeArgs, env: Env) -> Result<bool> {
    if args.urls.len() > MAX_URLS {
        bail!("at most {MAX_URLS} URLs per run");
    }
    let workers = args
        .concurrency
        .clamp(1, MAX_CONCURRENCY)
        .min(args.urls.len());
    let phase = eleven_js::PageOptions::from_env().phase_budget;
    let hard = Duration::from_secs(args.timeout.saturating_mul(2).saturating_add(5))
        .saturating_add(if args.js || args.eval.is_some() {
            phase
        } else {
            Duration::ZERO
        });
    let args = Arc::new(args);
    let results: Arc<Vec<Mutex<Option<Value>>>> =
        Arc::new((0..args.urls.len()).map(|_| Mutex::new(None)).collect());
    let next = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..workers {
        let (args, results, next, env) = (args.clone(), results.clone(), next.clone(), env.clone());
        handles.push(std::thread::spawn(move || loop {
            let i = next.fetch_add(1, Ordering::SeqCst);
            let Some(url) = args.urls.get(i) else { break };
            let value = run_job(url, &args, &env, hard);
            if let Some(slot) = results.get(i) {
                if let Ok(mut s) = slot.lock() {
                    *s = Some(value);
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let values: Vec<Value> = results
        .iter()
        .zip(args.urls.iter())
        .map(|(slot, url)| {
            slot.lock()
                .ok()
                .and_then(|mut s| s.take())
                .unwrap_or_else(|| json!({ "url": url, "error": "no result" }))
        })
        .collect();
    let failed = values.iter().any(|v| v.get("error").is_some());
    let out = match args.format {
        Format::Json => {
            let mut s = serde_json::to_string_pretty(&values)?;
            s.push('\n');
            s
        }
        Format::Text => {
            let mut s = String::new();
            for v in &values {
                let url = v["url"].as_str().unwrap_or("");
                match v.get("error").and_then(Value::as_str) {
                    Some(e) => s.push_str(&format!("== {url} ==\nerror: {e}\n\n")),
                    None => {
                        let body = match v.get("result") {
                            Some(Value::String(r)) => r.clone(),
                            Some(r) => r.to_string(),
                            None => v["text"].as_str().unwrap_or("").to_owned(),
                        };
                        s.push_str(&format!("== {url} ({}) ==\n{body}\n\n", v["status"]));
                    }
                }
            }
            s
        }
    };
    crate::emit(None, out.as_bytes())?;
    Ok(!failed)
}

/// One job on its own thread, abandoned (not joined) at the hard deadline.
fn run_job(url: &str, args: &Arc<ScrapeArgs>, env: &Env, hard: Duration) -> Value {
    let (tx, rx) = std::sync::mpsc::channel();
    let (u, a, e) = (url.to_owned(), args.clone(), env.clone());
    std::thread::spawn(move || {
        let _ = tx.send(job(&u, &a, &e));
    });
    match rx.recv_timeout(hard) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => json!({ "url": url, "error": format!("{e:#}") }),
        Err(_) => {
            json!({ "url": url, "error": format!("hard deadline of {}s exceeded", hard.as_secs()) })
        }
    }
}

fn job(url: &str, args: &ScrapeArgs, env: &Env) -> Result<Value> {
    let policy = if env.allow_private_network {
        Policy::permissive()
    } else {
        Policy::default()
    };
    let mut b = Client::builder()
        .policy(policy)
        .timeout(Duration::from_secs(args.timeout));
    if let Some(ua) = env.user_agent.clone() {
        b = b.user_agent(ua);
    }
    if let Some(p) = env.proxy.clone() {
        b = b.proxy(p);
    }
    let client = b.build()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    if env.obey_robots {
        rt.block_on(crate::robots::check(&client, url))?;
    }
    let resp = rt.block_on(client.get(url))?;
    drop(rt);
    let mut out = json!({
        "url": url,
        "finalUrl": resp.url.as_str(),
        "status": resp.status,
    });
    if args.js || args.eval.is_some() {
        let mut opts = eleven_js::PageOptions::from_env();
        opts.client = Some(Arc::new(client));
        opts.user_agent = env.user_agent.clone();
        let mut page = eleven_js::Page::load(&resp.text(), resp.url.as_str(), opts)
            .map_err(|e| anyhow::anyhow!("page load failed: {e}"))?;
        if let Some(code) = &args.eval {
            let v = page
                .engine()
                .eval("eval", code, Duration::from_secs(10))
                .map_err(|e| anyhow::anyhow!("--eval failed: {e}"))?;
            out["result"] = v;
        }
        out["text"] = json!(page
            .with_dom(|d| d.readable_text(d.document()))
            .unwrap_or_default());
    } else {
        let dom = eleven_dom::parse_html(&resp.text());
        out["text"] = json!(dom.readable_text(dom.document()));
    }
    Ok(out)
}
