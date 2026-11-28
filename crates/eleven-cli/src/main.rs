//! `11browser` command line.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use eleven_net::{now_unix, Client, Policy, Response};

mod pool;
mod robots;
mod scrape;

#[derive(Parser)]
#[command(
    name = "11browser",
    version,
    about = "The tiny, fast, agent-first headless browser"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// HTTP(S) or SOCKS5 proxy URL (give the proxy as an IP address).
    #[arg(long, global = true, env = "ELEVEN_PROXY")]
    proxy: Option<String>,

    /// Allow requests to loopback, private and link-local addresses.
    #[arg(long, global = true)]
    allow_private_network: bool,

    /// Override the User-Agent header.
    #[arg(long, global = true)]
    user_agent: Option<String>,

    /// Refuse top-level URLs that robots.txt forbids for `11browser` or `*` (fetch and scrape).
    #[arg(long, global = true)]
    obey_robots: bool,

    /// Load extra fonts (ttf, otf, ttc) from this directory for rendering. Text then depends on those files.
    #[arg(long, global = true, env = "ELEVEN_FONT_DIR")]
    font_dir: Option<PathBuf>,

    /// Present one consistent Chrome-like identity (User-Agent, client
    /// hints, navigator, screen) and hide `navigator.webdriver`.
    #[cfg(feature = "stealth")]
    #[arg(long, global = true)]
    stealth: bool,

    /// Seed that picks the identity (default: random per run).
    #[cfg(feature = "stealth")]
    #[arg(long, global = true, requires = "stealth")]
    stealth_seed: Option<u64>,

    /// File of host suffixes to refuse, one per line (needs --stealth).
    #[cfg(feature = "stealth")]
    #[arg(long, global = true, requires = "stealth")]
    tracker_list: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Fetch a URL and print the page in the chosen format.
    Fetch(FetchArgs),
    /// Start the Chrome DevTools Protocol server (WebSocket).
    Serve(ServeArgs),
    /// Fetch many URLs in parallel; results come back in input order.
    Scrape(scrape::ScrapeArgs),
    /// Start the MCP server on stdin/stdout, or over HTTP with --http.
    Mcp(McpArgs),
}

#[derive(clap::Args)]
struct McpArgs {
    /// Serve MCP over HTTP (POST /mcp) instead of stdio.
    #[arg(long)]
    http: bool,

    /// Address to bind with --http. Anything but loopback requires MCP_TOKEN.
    #[arg(long, default_value = "127.0.0.1")]
    host: std::net::IpAddr,

    /// Port to listen on with --http (0 picks a free port).
    #[arg(long, default_value_t = 8931)]
    port: u16,

    /// Browser origin allowed to call the HTTP endpoint (repeatable, or `*`).
    #[arg(long = "allow-origin")]
    allow_origin: Vec<String>,
}

fn run_mcp(args: McpArgs, allow_private_network: bool, user_agent: Option<String>) -> Result<()> {
    let token = std::env::var("MCP_TOKEN").ok().filter(|t| !t.is_empty());
    if args.http && !args.host.is_loopback() && token.is_none() {
        anyhow::bail!("binding {} needs MCP_TOKEN to be set", args.host);
    }
    // The tools block on their own runtime, so run on a plain thread rather
    // than inside the runtime that drives `run`.
    let handle = std::thread::Builder::new()
        .name("mcp".into())
        .spawn(move || -> Result<()> {
            let tools = eleven_mcp::BrowserTools::new(eleven_mcp::BrowserConfig {
                allow_private_network,
                user_agent,
                ..eleven_mcp::BrowserConfig::default()
            })
            .context("starting the browser")?;
            let mut server = eleven_mcp::Server::new(tools);
            if args.http {
                let cfg = eleven_mcp::HttpConfig {
                    addr: std::net::SocketAddr::new(args.host, args.port),
                    token,
                    allowed_origins: args.allow_origin,
                };
                return eleven_mcp::serve_http(server, cfg, |a| {
                    eprintln!("MCP listening on http://{a}/mcp");
                })
                .context("mcp http");
            }
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            eleven_mcp::run_stdio(&mut server, stdin.lock(), stdout.lock()).context("mcp stdio")
        })
        .context("spawning the mcp thread")?;
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("the mcp thread panicked"))?
}

#[derive(clap::Args)]
struct ServeArgs {
    /// Address to bind. Anything but loopback requires CDP_TOKEN.
    #[arg(long, default_value = "127.0.0.1")]
    host: std::net::IpAddr,

    /// Port to listen on (0 picks a free port).
    #[arg(long, default_value_t = 9222)]
    port: u16,

    /// Origin allowed to open a WebSocket (repeatable, or `*`). Clients
    /// without an Origin header (Node, Puppeteer) are always allowed.
    #[arg(long = "allow-origin")]
    allow_origin: Vec<String>,

    /// Write `{"pid","port"}` here once the server accepts connections.
    #[arg(long)]
    ready_file: Option<PathBuf>,

    #[command(flatten)]
    pool: pool::PoolArgs,
}

async fn serve_cdp(
    args: ServeArgs,
    allow_private_network: bool,
    forward: Vec<String>,
) -> Result<()> {
    let mut config = eleven_cdp::ServerConfig::from_env();
    config.allow_private_network = allow_private_network;
    config.addr = std::net::SocketAddr::new(args.host, args.port);
    config.allowed_origins = args.allow_origin.clone();
    if !args.host.is_loopback() && config.token.is_none() {
        bail!("refusing to listen on {} without CDP_TOKEN set", args.host);
    }
    if args.pool.workers > 0 {
        let mut forward = forward;
        for o in &args.allow_origin {
            forward.push("--allow-origin".to_owned());
            forward.push(o.clone());
        }
        return pool::run(pool::Settings {
            addr: config.addr,
            pool: args.pool,
            ready_file: args.ready_file,
            forward,
        })
        .await;
    }
    if std::env::var_os("ELEVEN_WORKER").is_some() {
        // A pool worker lives only as long as its master holds our stdin.
        std::thread::spawn(|| {
            let mut buf = [0u8; 64];
            while std::io::Read::read(&mut std::io::stdin(), &mut buf).is_ok_and(|n| n > 0) {}
            std::process::exit(0);
        });
    }
    let auth = if config.token.is_some() {
        "token required"
    } else {
        "no token"
    };
    let server = eleven_cdp::serve(config).await?;
    eprintln!("CDP listening: {} ({auth})", server.ws_url());
    if let Some(path) = &args.ready_file {
        let tmp = path.with_extension("tmp");
        let body = format!(
            "{{\"pid\":{},\"port\":{}}}\n",
            std::process::id(),
            server.local_addr().port()
        );
        std::fs::write(&tmp, body)
            .and_then(|()| std::fs::rename(&tmp, path))
            .with_context(|| format!("writing {}", path.display()))?;
    }
    tokio::signal::ctrl_c()
        .await
        .context("waiting for ctrl-c")?;
    if let Some(path) = &args.ready_file {
        let _ = std::fs::remove_file(path);
    }
    server.shutdown();
    Ok(())
}

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum Dump {
    /// Parsed and re-serialized HTML.
    Html,
    /// Readable text (scripts and styles removed).
    Text,
    /// Absolute http(s) links, one per line, first occurrence only.
    Links,
    /// Markdown.
    Markdown,
    /// The response body exactly as received (binary-safe).
    Original,
    /// The cookie jar as JSON.
    Cookies,
}

#[derive(clap::Args)]
struct FetchArgs {
    /// URL to fetch (http or https).
    url: String,

    /// What to print.
    #[arg(long, value_enum, default_value = "html")]
    dump: Dump,

    /// Request timeout in seconds.
    #[arg(long, default_value_t = 30)]
    timeout: u64,

    /// Write output to this file instead of stdout.
    #[arg(long, short)]
    output: Option<PathBuf>,

    /// Do not print the status line to stderr.
    #[arg(long, short)]
    quiet: bool,

    /// Run the page's scripts; html/text/links/markdown dumps then show the
    /// DOM after scripts ran.
    #[arg(long)]
    js: bool,

    /// Run this JavaScript after the page loaded (implies --js) and print
    /// its result instead of a dump: strings raw, everything else as JSON.
    #[arg(long)]
    eval: Option<String>,

    /// When the page counts as loaded (with --js or --eval).
    #[arg(long, value_enum, default_value = "load")]
    wait_until: Wait,

    /// Render the page (after scripts ran) to this PNG file; implies --js.
    /// Needs a build with the `render` feature. Viewport is 800x600.
    #[arg(long)]
    screenshot: Option<PathBuf>,

    /// With --screenshot: capture the whole document height.
    #[arg(long)]
    full_page: bool,
}

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum Wait {
    Domcontentloaded,
    Load,
    Networkidle,
}

impl From<Wait> for eleven_js::WaitUntil {
    fn from(w: Wait) -> Self {
        match w {
            Wait::Domcontentloaded => Self::DomContentLoaded,
            Wait::Load => Self::Load,
            Wait::Networkidle => Self::NetworkIdle,
        }
    }
}

// Linked so the `render` variant builds the renderer; screenshots use it from
// M5 slice 5 on.
#[cfg(feature = "render")]
use eleven_render as _;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Fetch, run page scripts and render, all on a plain thread (the JS engine
/// owns its own runtime and must not be driven from inside another one).
/// The caller enforces the hard deadline.
fn fetch_with_js(
    client: Client,
    args: FetchArgs,
    user_agent: Option<String>,
    hard: Duration,
) -> Result<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(js_job(client, &args, user_agent));
    });
    match rx.recv_timeout(hard) {
        Ok(result) => {
            let (status_line, out, output, quiet) = result?;
            if !quiet {
                eprintln!("{status_line}");
            }
            emit(output.as_deref(), &out)
        }
        Err(_) => bail!("hard deadline of {}s exceeded", hard.as_secs()),
    }
}

type JsOutcome = (String, Vec<u8>, Option<PathBuf>, bool);

fn js_job(client: Client, args: &FetchArgs, user_agent: Option<String>) -> Result<JsOutcome> {
    let fetch_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let resp = fetch_rt.block_on(client.get(&args.url))?;
    drop(fetch_rt);
    let status_line = format!(
        "HTTP {} {} ({} redirects, {} bytes)",
        resp.status,
        resp.url,
        resp.redirects.len(),
        resp.body.len()
    );
    let mut opts = eleven_js::PageOptions::from_env();
    opts.layout_hook = eleven_cdp::layout_hook();
    let client = std::sync::Arc::new(client);
    opts.client = Some(client.clone());
    opts.user_agent = user_agent;
    opts.wait_until = args.wait_until.into();
    let mut page = eleven_js::Page::load(&resp.text(), resp.url.as_str(), opts)
        .map_err(|e| anyhow::anyhow!("page load failed: {e}"))?;
    if !args.quiet {
        for e in page.errors() {
            eprintln!("script error: {e}");
        }
    }
    let out = if let Some(path) = &args.screenshot {
        // Start the async snapshot (it fetches linked CSS and images through
        // the page), let the network settle, then read the result back.
        let start = format!(
            "globalThis.__shot = undefined; {}.then((v) => {{ globalThis.__shot = v; }}, () => {{ globalThis.__shot = null; }}); 0",
            eleven_cdp::SNAPSHOT_FULL_JS
        );
        page.engine()
            .eval("screenshot", &start, Duration::from_secs(10))
            .map_err(|e| anyhow::anyhow!("--screenshot failed: {e}"))?;
        page.engine()
            .run_pending(Duration::from_secs(15))
            .map_err(|e| anyhow::anyhow!("--screenshot failed: {e}"))?;
        let v = page
            .engine()
            .eval("screenshot", "globalThis.__shot", Duration::from_secs(10))
            .map_err(|e| anyhow::anyhow!("--screenshot failed: {e}"))?;
        let snap = v
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("--screenshot failed: the page returned no snapshot"))?;
        let png = eleven_cdp::png_from_snapshot(snap, args.full_page)
            .map_err(|e| anyhow::anyhow!("--screenshot failed: {e}"))?;
        std::fs::write(path, &png).with_context(|| format!("writing {}", path.display()))?;
        format!(
            "wrote {} ({} bytes)
",
            path.display(),
            png.len()
        )
        .into_bytes()
    } else if let Some(code) = &args.eval {
        let v = page
            .engine()
            .eval("eval", code, Duration::from_secs(10))
            .map_err(|e| anyhow::anyhow!("--eval failed: {e}"))?;
        let mut s = match v {
            serde_json::Value::String(s) => s,
            other => other.to_string(),
        };
        s.push('\n');
        s.into_bytes()
    } else {
        let url = resp.url.clone();
        let dump = args.dump;
        let text = page
            .with_dom(|dom| match dump {
                Dump::Html => Some(dom.outer_html(dom.document())),
                Dump::Text => Some(dom.readable_text(dom.document())),
                Dump::Links => Some(
                    dom.extract_links(&url)
                        .iter()
                        .map(|l| l.url.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                Dump::Markdown => Some(dom.to_markdown(dom.document(), &dom.base_url(&url))),
                Dump::Original | Dump::Cookies => None,
            })
            .flatten();
        match (dump, text) {
            (Dump::Original, _) => resp.body.clone(),
            (Dump::Cookies, _) => with_newline(client.cookie_jar().to_json(now_unix())),
            (_, Some(t)) => with_newline(t),
            (_, None) => bail!("no document to dump"),
        }
    };
    Ok((status_line, out, args.output.clone(), args.quiet))
}

fn with_newline(mut s: String) -> Vec<u8> {
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s.into_bytes()
}

async fn run(cli: Cli) -> Result<()> {
    // Flags a pool master hands on to its workers.
    #[cfg_attr(not(feature = "stealth"), allow(unused_mut))]
    let mut stealth_forward: Vec<String> = Vec::new();
    #[cfg(feature = "stealth")]
    if cli.stealth {
        let seed = cli
            .stealth_seed
            .unwrap_or_else(eleven_net::stealth::random_seed);
        let hosts = match &cli.tracker_list {
            Some(p) => eleven_net::stealth::parse_host_list(
                &std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?,
            ),
            None => Vec::new(),
        };
        if cli.user_agent.is_some() {
            eprintln!("warning: --user-agent is ignored with --stealth (the identity sets it)");
        }
        eleven_net::stealth::activate(seed, hosts);
        stealth_forward = vec![
            "--stealth".to_owned(),
            "--stealth-seed".to_owned(),
            seed.to_string(),
        ];
        if let Some(p) = &cli.tracker_list {
            stealth_forward.extend(["--tracker-list".to_owned(), p.display().to_string()]);
        }
    }
    #[cfg(feature = "render")]
    if let Some(d) = &cli.font_dir {
        eleven_render::set_font_dir(d.clone());
    }
    #[cfg(not(feature = "render"))]
    if cli.font_dir.is_some() {
        eprintln!("warning: --font-dir has no effect in a build without the render feature");
    }
    let policy = if cli.allow_private_network {
        Policy::permissive()
    } else {
        Policy::default()
    };
    match cli.command {
        Command::Serve(args) => {
            // Global flags a pool master hands on to its workers.
            let mut forward = stealth_forward;
            if cli.allow_private_network {
                forward.push("--allow-private-network".to_owned());
            }
            if let Some(p) = &cli.proxy {
                forward.extend(["--proxy".to_owned(), p.clone()]);
            }
            if let Some(ua) = &cli.user_agent {
                forward.extend(["--user-agent".to_owned(), ua.clone()]);
            }
            if let Some(d) = &cli.font_dir {
                forward.extend(["--font-dir".to_owned(), d.display().to_string()]);
            }
            serve_cdp(args, cli.allow_private_network, forward).await
        }
        Command::Scrape(args) => {
            let env = scrape::Env {
                allow_private_network: cli.allow_private_network,
                proxy: cli.proxy.clone(),
                user_agent: cli.user_agent.clone(),
                obey_robots: cli.obey_robots,
            };
            // Jobs run on their own threads; a hung page is abandoned, so
            // leave through exit rather than waiting for it.
            let ok = scrape::run(args, env)?;
            std::process::exit(if ok { 0 } else { 1 });
        }
        Command::Mcp(args) => run_mcp(args, cli.allow_private_network, cli.user_agent.clone()),
        Command::Fetch(args) => {
            let mut b = Client::builder()
                .policy(policy)
                .timeout(Duration::from_secs(args.timeout));
            if let Some(ua) = cli.user_agent.clone() {
                b = b.user_agent(ua);
            }
            if let Some(p) = cli.proxy {
                b = b.proxy(p);
            }
            let client = b.build()?;
            if cli.obey_robots {
                robots::check(&client, &args.url).await?;
            }
            // Hard deadline: the per-request timeout covers one hop, this
            // covers the whole command (redirects, body reads).
            let mut hard = Duration::from_secs(args.timeout.saturating_mul(2).saturating_add(5));
            if args.js || args.eval.is_some() || args.screenshot.is_some() {
                // Plus the page phase budget, which the engine enforces itself.
                let phase = eleven_js::PageOptions::from_env().phase_budget;
                hard = hard.saturating_add(phase);
                return fetch_with_js(client, args, cli.user_agent, hard);
            }
            tokio::time::timeout(hard, fetch(&client, &args))
                .await
                .map_err(|_| anyhow::anyhow!("hard deadline of {}s exceeded", hard.as_secs()))?
        }
    }
}

async fn fetch(client: &Client, args: &FetchArgs) -> Result<()> {
    let resp = client.get(&args.url).await?;
    if !args.quiet {
        eprintln!(
            "HTTP {} {} ({} redirects, {} bytes)",
            resp.status,
            resp.url,
            resp.redirects.len(),
            resp.body.len()
        );
    }
    let out = render(client, &resp, args.dump)?;
    emit(args.output.as_deref(), &out)
}

fn render(client: &Client, resp: &Response, dump: Dump) -> Result<Vec<u8>> {
    let mut text = match dump {
        Dump::Original => return Ok(resp.body.clone()),
        Dump::Cookies => client.cookie_jar().to_json(now_unix()),
        Dump::Html | Dump::Text | Dump::Links | Dump::Markdown => {
            let dom = eleven_dom::parse_html(&resp.text());
            match dump {
                Dump::Html => dom.outer_html(dom.document()),
                Dump::Text => dom.readable_text(dom.document()),
                Dump::Links => dom
                    .extract_links(&resp.url)
                    .iter()
                    .map(|l| l.url.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                Dump::Markdown => dom.to_markdown(dom.document(), &dom.base_url(&resp.url)),
                Dump::Original | Dump::Cookies => bail!("unreachable dump mode"),
            }
        }
    };
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text.into_bytes())
}

fn emit(path: Option<&std::path::Path>, bytes: &[u8]) -> Result<()> {
    match path {
        Some(p) => std::fs::write(p, bytes).with_context(|| format!("writing {}", p.display())),
        None => {
            let mut stdout = std::io::stdout().lock();
            match stdout.write_all(bytes).and_then(|()| stdout.flush()) {
                // A closed pipe (`| head`) is not an error.
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                other => other.context("writing stdout"),
            }
        }
    }
}
