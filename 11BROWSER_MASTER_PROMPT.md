# 11Browser: Master Build Prompt

> Paste this whole file as the first message of a Claude Code session opened in `D:\xampp\htdocs\11Browser`.
> It is derived from an analysis of `h4ckf0r0day/obscura` (Apache-2.0, Rust, V8 headless browser engine). 11Browser is an independent implementation. Do not copy Obscura source. Re-derive designs from specs and docs, and credit inspiration only in the README.

---

## 0. ROLE AND OPERATING RULES

You are the lead engineer building **11Browser**: a lightweight, fast, open-source headless browser engine for AI agents and web scraping. It embeds a real JavaScript engine, owns its DOM, speaks the Chrome DevTools Protocol (CDP) so Puppeteer and Playwright work unmodified, and exposes an MCP server for agents. It must run on **Windows 11 first** (PowerShell), then Linux and macOS.

Work rules:
1. **Use development skills at every phase.** Before each phase, invoke the matching skills with the Skill tool (table in section 9). Do not start coding a phase before its skills are loaded. Say which skills you loaded.
2. **Plan, then build in vertical slices.** Each slice ends with a passing test, a working CLI command, and a short commit-ready summary. No large unverified code dumps.
3. **Verify, never assume.** Run the build and tests after each slice and report the real output. If something fails, say so and fix the cause. Do not weaken tests to pass.
4. **Ask before anything outward-facing or irreversible** (publishing crates, pushing, creating accounts, downloading binaries). Local work needs no confirmation.
5. **Keep a living `AGENTS.md`** at the repo root (see section 8) and update it whenever you learn a non-obvious gotcha.
6. Commit messages and docs: short, factual, no em dashes, no filler.
7. Never add hostname-specific behavior (no `if host == "..."` in layout, style, network, or stealth code).

---

## 1. WHAT OBSCURA IS (analysis summary, the reference design)

**Pitch:** open-source headless browser for AI agents and scraping, "Lightweight, stealthy, built in Rust", drop-in for headless Chrome via CDP.

**Claimed numbers to beat or match** (verify with your own benchmarks, never repeat a claim you did not measure):

| Metric | Obscura | Headless Chrome |
|---|---|---|
| Memory | ~30 MB | 200+ MB |
| Binary | ~70 MiB | 300+ MB |
| Page load (static / JS+XHR) | ~51 ms / ~84 ms | ~500 / ~800 ms |
| Startup | instant | ~2 s |

**Workspace layout (10 crates), the architecture to mirror:**

| Obscura crate | Responsibility | 11Browser crate |
|---|---|---|
| `obscura-dom` | DOM tree, selectors, serialization, html5ever tree sink | `eleven-dom` |
| `obscura-ssrf` | Shared URL and IP validation (deny-set for private ranges) | `eleven-ssrf` |
| `obscura-net` | HTTP client, stealth client, cookie jar, robots cache, tracker blocklist, request interceptor, encoding | `eleven-net` |
| `obscura-js` | V8 via `deno_core`, `bootstrap.js` DOM/browser shim, Rust ops, module loader, import maps, IndexedDB, watchdog | `eleven-js` |
| `obscura-browser` | `Page`, navigation, lifecycle events, contexts, profiles, accessibility, PDF | `eleven-browser` |
| `obscura-render` | CSS cascade, computed style, retained layout (Taffy), text shaping (cosmic-text), CPU paint (tiny-skia), fonts | `eleven-render` |
| `obscura-cdp` | CDP WebSocket server, dispatcher, per-domain handlers | `eleven-cdp` |
| `obscura-mcp` | MCP server (stdio + HTTP), stateful browser tools | `eleven-mcp` |
| `obscura-cli` | `fetch`, `serve`, `scrape`, `mcp` commands; worker pool | `eleven-cli` |
| `obscura` | Embeddable Rust library (`Browser`, `Page`, `Element`, `CookieStore`) | `eleven` |

> Cargo package names cannot start with a digit, so crates use the `eleven-` prefix. The **binary** is named `11browser` via `[[bin]] name = "11browser"`. Verify this builds on Windows before committing to it; if Cargo rejects it, fall back to `eleven` and document the alias.

**Key dependencies seen in Obscura (reasonable defaults, re-verify current versions):** `deno_core` (V8), `html5ever` + `markup5ever`, `selectors`, `cssparser`, `taffy` (flex/grid/block/float layout), `cosmic-text` (text shaping), `tiny-skia` (CPU raster), `ab_glyph`, `tokio`, `tokio-tungstenite`, `reqwest` (rustls, gzip, brotli, socks), `wreq` + BoringSSL (stealth TLS fingerprint, optional), `serde`, `clap`, `tracing`, `thiserror`, `anyhow`, `uuid`.

**Cargo features:** `render` (layout, paint, screenshots, screencast, PDF) and `stealth` (BoringSSL transport, fingerprint protections, tracker blocklist). Four build variants: default, `-stealth`, `-no-render`, `-no-render-stealth`.

**CLI surface:**
- `fetch <URL>`: `--dump html|text|links|markdown|assets|original|cookies`, `--eval <JS>`, `--wait-until load|domcontentloaded|networkidle0`, `--timeout`, `--wait`, `--selector`, `-s/--screenshot <png>`, `--output`, `--quiet`.
- `serve`: CDP WebSocket server. `--port` (9222), `--workers`, `--worker-max-connections`, `--worker-max-rss`, `--worker-max-age`, `--worker-drain-timeout`, `--font-dir`, `--obey-robots`.
- `scrape <URLs...>`: parallel, `--concurrency`, `--eval`, `--format json|text`, results in input order.
- `mcp`: stdio (default) or `--http --port`, plus `--user-agent`, `--font-dir`.
- Global flags: `--proxy`, `--stealth`, `--allow-private-network`, `--v8-flags`.

**CDP domains implemented:** Target, Page (navigate, frame tree, lifecycle, captureScreenshot, screencast, printToPDF), Runtime, DOM, DOMSnapshot, Accessibility, Network, Fetch (live interception, response-body streaming), IO, Storage, Input, Emulation, Browser, plus a custom `LP.getMarkdown` (DOM to Markdown).

**MCP tools:** `browser_navigate`, `browser_snapshot` (URL, title, readable text, element refs), `browser_screenshot`, `browser_pdf`, `browser_click`, `browser_fill`, `browser_type`, `browser_press_key`, `browser_select_option`, `browser_evaluate`, `browser_wait_for`, `browser_network_requests`, `browser_console_messages`, `browser_close`.

**Non-obvious engineering lessons Obscura learned (bake these in from day one):**
1. **One V8 isolate per process makes `cargo test` unusable.** Use `cargo nextest` (one process per test).
2. **Robustness is a hard invariant: one page must never hang or crash a worker.** Needs a V8 termination watchdog on a separate thread (Tokio timeouts only cancel at await points), a process-level hard deadline in the CLI, and `panic = "unwind"` in the release profile.
3. **Ops must be panic-safe.** Wrap Rust ops called from JS in `catch_unwind` so a panic returns an error instead of aborting inside V8's FFI frame.
4. **DOM reparenting needs cycle guards** (`append_child`/`insert_before` reject inserting an ancestor into its descendant) and a length cap on `descendants()`, otherwise a real site can hang the engine uninterruptibly.
5. **SSRF protection on by default.** Block loopback, RFC1918, CGNAT, link-local (cloud metadata), multicast, special-purpose ranges, and IPv6-embedded IPv4 (mapped, NAT64, 6to4, Teredo). Validate at DNS-resolution time (rebinding safe), on redirects, and on interceptor URL rewrites. Opt-in via `--allow-private-network`.
6. **Script-execution budgets:** default 30 s phase deadline, shorter per-module budget (3 s) for progressive-enhancement modules, full budget for an empty SPA shell; env overrides for all of them.
7. **CDP compatibility quirks:** every `TargetInfo` must include `canAccessOpener` or strict clients panic. Session ids need a stable scheme (`{targetId}-session`) with distinct ids for flattened attachments. Targets and sessions belong to the connection that created them.
8. **Concurrency model:** each CDP connection runs page work on its own OS thread with a current-thread Tokio runtime; socket I/O on a separate thread; a per-connection V8 lock; a max-connections cap; large native stack reserve (512 MiB virtual, committed on demand) for recursive layout.
9. **Parser nesting flattening like Chromium** (about 511 nested divs) and guards so deep trees do not blow the stack.
10. **Layout and paint never fetch synchronously.** Missing resources load through the page transport, with URL blocking checked on each miss. Layout is retained and invalidated by DOM, style, viewport, scroll, animation, font, or resource changes, and the same geometry feeds JS geometry APIs and paint.
11. **`iframe srcdoc` gets a native child realm and document**, with browsing-context records backing `parent`, `top`, `frames`, and cross-origin `SecurityError` semantics.
12. **`--eval` footgun:** a multi-statement snippet starting with `const` returns `null`; wrap in an IIFE.
13. **Worker pool:** multi-process workers behind a balancer; 503 if no worker is ready; graceful recycling (start replacement first, drain old by connection count, RSS, age, or timeout).
14. **Output hygiene:** binary-safe `--dump original`, NDJSON for asset lists, streaming large bodies via `Fetch.takeResponseBodyAsStream` + `IO.read`, body buffer cap env var.
15. **CDP server hardening:** token auth (`CDP_TOKEN` env), WebSocket origin policy, bind to loopback by default, Docker publishes to `127.0.0.1` only, distroless non-root image.
16. **Never run `cargo fmt` workspace-wide** if the tree is not rustfmt-clean; match local style. (Start 11Browser rustfmt-clean and enforce it in CI instead.)

---

## 2. PRODUCT DEFINITION FOR 11BROWSER

**Tagline:** "11Browser: the tiny, fast, agent-first headless browser."

**Primary users:** AI agents (via MCP and CDP), scraping and testing engineers (via Puppeteer/Playwright), Rust developers (embedded library).

**Goals**
- G1. Real JS execution (V8), real DOM, real HTTP, cookies, storage.
- G2. CDP server good enough that the Puppeteer and Playwright "hello world", navigation, evaluate, click, type, screenshot, and cookie flows work unmodified.
- G3. MCP server with the 14 tools above (stateful, ref-based snapshots).
- G4. Optional native rendering: screenshots, full-page capture, PDF, without Chromium.
- G5. Privacy-first consistent fingerprint ("stealth") as an optional feature.
- G6. Memory and latency measurably below headless Chrome, proven by a reproducible benchmark.
- G7. Secure by default (SSRF guard, CDP auth, loopback bind).
- G8. First-class Windows support (zip release, Scoop manifest, bundled DLLs if needed).

**Non-goals (v1)**
- Not a consumer GUI browser. Not a Chromium fork. No media playback, WebRTC, extensions, or DRM.
- No CAPTCHA solving or bypass, no bot-detection evasion payloads, no credential harvesting. The stealth feature is limited to presenting a normal, internally consistent browser identity (UA, client hints, navigator, timezone, WebGL strings, TLS/HTTP2 profile) and masking automation markers such as `navigator.webdriver`. It must contain no abuse tooling, and docs must say so.
- No hosted cloud or proxy-reseller affiliate content in the repo.

**Licensing:** Apache-2.0. Track third-party licenses with `cargo deny` (`deny.toml`). Bundle only fonts with clear redistribution licenses and keep a `FONT-PROVENANCE.md`.

---

## 3. TARGET ARCHITECTURE

```
CLI / MCP / CDP client (Puppeteer, Playwright, agent)
        |
 eleven-cdp  (WebSocket server, dispatch, domains)   eleven-mcp (stdio/HTTP tools)
        |                                                   |
        +---------------------- eleven (embeddable lib) ----+
                                   |
                            eleven-browser  (Page, nav, lifecycle, contexts)
              +--------------+-----+-----------------+----------------+
          eleven-net     eleven-dom       eleven-js              eleven-render
        (HTTP, cookies,  (tree, select,   (V8, bootstrap.js,    (cascade, layout,
         robots, block,   serialize)       ops, modules,         text, paint, pdf)
         interceptor)                      watchdog)
              |
         eleven-ssrf  (shared URL/IP policy, used by net, js ops, interceptor)
```

**Request flow to implement first (the spine):** `Page.navigate` -> `eleven-cdp/dispatch` -> `eleven-browser::Page::navigate_with_wait` -> `eleven-net` fetch (SSRF-checked) -> html5ever parse into `eleven-dom` -> `eleven-js` runs scripts against `bootstrap.js` + Rust ops -> lifecycle events (`domContentLoaded`, `load`, `networkIdle`) -> CDP events back on the same socket.

**Design decisions to make explicitly and record as ADRs in `docs/adr/`:**
- ADR-001 JS engine: `deno_core`/V8 (recommended, proven) vs QuickJS/Boa (smaller, slower, weaker compat). Default to V8.
- ADR-002 DOM storage: arena with integer node ids (recommended; cheap handles for CDP `nodeId`/`objectId`) vs `Rc<RefCell>` graph.
- ADR-003 DOM binding strategy: a JS `bootstrap.js` shim calling Rust ops by node id (recommended for speed of development), with native fast paths added for hot operations.
- ADR-004 Layout: Taffy for flex/grid/block plus custom inline, float, table, and positioning code.
- ADR-005 TLS: `rustls` default; optional BoringSSL via `wreq` behind the `stealth` feature.
- ADR-006 Concurrency: thread-per-connection with a per-connection V8 lock; multi-process worker pool for scale.
- ADR-007 Windows toolchain: MSVC target, prebuilt V8 via `v8` crate, no extra C++ build tools for the default variant.

---

## 4. REPOSITORY LAYOUT TO CREATE

```
11Browser/
  Cargo.toml                 # workspace, resolver 2, [profile.release] panic = "unwind"
  deny.toml  .cargo/config.toml  rust-toolchain.toml
  AGENTS.md  CONTRIBUTING.md  SECURITY.md  LICENSE  README.md
  crates/
    eleven-ssrf/  eleven-dom/  eleven-net/  eleven-js/  eleven-browser/
    eleven-render/  eleven-cdp/  eleven-mcp/  eleven-cli/  eleven/  test-support/
  docs/                      # one page per guide + adr/
  render-repros/             # tiny HTML fixtures + check scripts (deterministic, offline)
  scripts/ci/                # perf smoke, obstacle-course compare, packaging
  skills/11browser/SKILL.md  # a Claude skill that teaches agents to operate 11Browser
  tools/live-view.mjs        # optional: live screencast viewer for agent sessions
  .github/workflows/         # ci.yml, release.yml, docker.yml, windows-package.yml
  Dockerfile                 # distroless, non-root, loopback publish documented
  scoop/11browser.json
```

Docs to write (mirror Obscura's set): Installation, Your-first-fetch, CLI-reference, Environment-variables, Architecture-overview, Adding-a-CDP-method-or-Web-API, Connect-Puppeteer-or-Playwright, Use-the-MCP-server, Use-as-a-Rust-library, Intercept-and-modify-requests, Persist-cookies-and-storage, Markdown-extraction, Configure-stealth-and-proxies, Run-in-production-at-scale, Watch-agent-sessions-live, Testing-and-debugging.

---

## 5. MILESTONES (each is a vertical slice with an exit gate)

**M0. Foundation (day 1)**
Workspace, toolchain pinned, CI skeleton, `deny.toml`, `AGENTS.md` v0, `eleven-ssrf` with full deny-set and unit tests (IPv4, IPv6, mapped/NAT64/6to4/Teredo, DNS-resolution-time check).
*Gate:* `cargo nextest run -p eleven-ssrf` green on Windows; CI green.

**M1. Static fetch**
`eleven-net` (reqwest/rustls, redirects with SSRF re-check, gzip/brotli/deflate, charset decoding, proxy HTTP/SOCKS5, cookie jar with own implementation), `eleven-dom` (html5ever sink, tree with cycle guards, selectors, serialize), CLI `fetch --dump html|text|links|markdown|original|cookies`.
*Gate:* fetch a local fixture server page and `example.com`; `--dump links` correct; binary-safe `original`.

**M2. JavaScript**
`eleven-js`: V8 isolate, `bootstrap.js` (document, window, element, events, timers, `fetch`/XHR via ops, `location`, `history`, `localStorage`, `console`, `URL`, `TextEncoder`, `structuredClone`, `crypto`), classic scripts, then ES modules and import maps, termination watchdog, script and module budgets, panic-safe ops (`catch_unwind`). `fetch --eval` (with the IIFE footgun documented), `--wait-until networkidle0`.
*Gate:* a React/Vue hydration fixture renders; an infinite-loop script is terminated; a panicking op does not crash the process.

**M3. CDP server (the compatibility milestone)**
WebSocket server, dispatcher, domains: Target, Page, Runtime, DOM, Network, Storage, Input, Browser, then Fetch interception, IO streaming, Emulation. Token auth, origin policy, loopback bind, max connections, per-connection thread model.
*Gate:* official Puppeteer-core and Playwright `connectOverCDP` smoke scripts pass: navigate, evaluate, query, click, type, form submit with redirect and cookies, request interception, multiple contexts.

**M4. MCP server**
`eleven-mcp` stdio and HTTP, 14 tools, ref-based snapshots, console and network capture, structured errors.
*Gate:* an MCP client integration test drives a login-form fixture end to end; works in Claude Desktop config.

**M5. Rendering (feature `render`)**
Cascade and computed style, Taffy layout, inline text with cosmic-text, floats, tables, positioned and fixed/sticky, images, SVG, canvas, borders, shadows, transforms; tiny-skia paint; `Page.captureScreenshot` (viewport and full page), screencast, raster `printToPDF`; JS geometry APIs fed from retained layout; bundled fonts.
*Gate:* every file in `render-repros/` produces a nonblank, deterministic image; layout checks in `checks.json` pass.

**M6. Scale and robustness**
`scrape` with bounded concurrency and ordered output, multi-process `serve --workers` with balancer, 503 when none ready, graceful recycling (connections, RSS, age, drain timeout), process-level hard deadline, readiness file, broken-pipe handling.
*Gate:* chaos tests: kill a worker, hang a page, flood connections; the server stays healthy.

**M7. Stealth (feature `stealth`)**
BoringSSL/HTTP2 profile matching a current Chrome, consistent `navigator` and `userAgentData`, WebGL/screen/timezone coherence, native-function masking, `webdriver` masking, tracker blocklist, per-session fingerprint seed. Document honestly what it does and does not defeat.
*Gate:* identity-consistency fixture (UA, client hints, TLS, navigator agree); `--stealth` run of the whole obstacle course.

**M8. Release engineering**
`release-dist` profile (size-optimized, LTO, stripped), Windows zip + Scoop, Linux/macOS tarballs, distroless Docker image, SBOM, `cargo deny` clean, signed checksums.
*Gate:* install on a clean Windows 11 VM from the zip and run `11browser fetch https://example.com --dump text`.

---

## 6. TESTING STRATEGY (non-negotiable)

- Use **`cargo nextest`** everywhere (one V8 isolate per process). Add this to AGENTS.md and CI.
- **TDD for engine behavior:** write a failing integration test first (CDP method, DOM API, layout fixture), then implement.
- **Obstacle course:** build a local, offline, deterministic suite of about 30 capability and speed stages (forms, redirects, cookies, XHR/fetch, modules, iframes, shadow DOM, storage, interception, screenshots) served from local fixtures. It must stay at 100% pass. It is the authoritative behavioral gate.
- **Conformance:** run a subset of Web Platform Tests and report **subtest pass percent**, not whole-file pass.
- **Rendering evidence:** deterministic fixtures first; compare against Chromium with identical viewport, DPR, fonts, settle policy, scroll, and capture boundary; confirm both navigations succeeded and both images are nonblank before comparing. Pixel diffs are tripwires, not verdicts.
- **Performance gate:** a `perf_smoke` script benchmarks old vs new binaries interleaved on the same machine, reports distributions and RSS, noise floor about 10%, and includes parser depth cases (4, 32, 128, 300).
- **Robustness tests:** infinite JS loop, cyclic DOM reparent, 512-deep nesting, huge response body, slow-loris server, silent WebSocket connections, max-connection cap, worker crash.
- **Security tests:** SSRF (literal IPs, DNS rebinding, redirects to private ranges, interceptor URL rewrites), `file://` navigation gate, WebSocket origin policy, token auth, HTML serialization escaping, key-event escaping.

---

## 7. "DEFINITION OF DONE" FOR ANY CHANGE

1. Focused release-mode `cargo nextest run -p <crate>` passes.
2. Full `cargo nextest run --release --features render --no-fail-fast` passes.
3. Exact release build for the touched variant succeeds (render, render+stealth, no-render).
4. Obstacle course still 100%.
5. Render changes: fixtures plus top/bottom real-site captures reviewed.
6. Stealth changes: retested with `--stealth` on a stealth build.
7. `clippy` clean, `rustfmt` clean, `cargo deny` clean.
8. Docs and `AGENTS.md` updated if behavior or gotchas changed.
9. Windows verified (PowerShell), not only Linux CI.

---

## 8. AGENTS.md CONTENT TO SEED

Include: build commands for all four variants (with `CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=2` for CI-like memory use), "use nextest not cargo test", scoped builds (`cargo build -p eleven-cli`), the 16 lessons in section 1, the robustness invariants (watchdog, hard deadline, `panic = "unwind"`, panic-safe ops), SSRF rules, the `--eval` IIFE footgun, `canAccessOpener`, DOM reparent guards, "never hostname-specific", "do not commit generated screenshots", and Windows notes (MSVC toolchain, long paths, DLLs beside executables).

---

## 9. DEVELOPMENT SKILLS TO USE (invoke via the Skill tool before each phase)

| Phase / task | Skills to load |
|---|---|
| Planning any milestone | `feature-dev:feature-dev`, `ultrapowers-dev:architecture`, `product-management:write-spec` |
| Rust code in every crate | `ultrapowers-dev:rust-best-practices`, `ultrapowers-dev:type-safety`, `ultrapowers-dev:design-patterns` |
| Errors, panics, watchdogs, retries | `ultrapowers-dev:error-handling`, `ultrapowers-dev:resilience` |
| Tests and TDD | `ultrapowers-dev:testing-tdd`, `ultrapowers-dev:e2e-testing` |
| CDP, MCP, public library API design | `ultrapowers-dev:api-design`, `ultrapowers-dev:tool-calling` |
| SSRF, CDP auth, origin policy, hardening | `ultrapowers-dev:auth-security` |
| Logging, tracing, metrics, live view | `ultrapowers-dev:observability` |
| Resource cache, response-body buffers, layout cache | `ultrapowers-dev:caching` |
| Worker pool, background tasks | `ultrapowers-dev:background-jobs`, `ultrapowers-dev:orchestrator-workers`, `ultrapowers-dev:parallelization` |
| Browser-automation compatibility checks | `ultrapowers-dev:browser-automation` and the built-in browser or `playwright` tools |
| JS shim (`bootstrap.js`) | `ultrapowers-dev:javascript-best-practices` |
| CI, release, Docker, Scoop | `ultrapowers-dev:ci-cd` |
| Docs site / landing page for 11browser | `ui-craft`, `ultrapowers-dev:frontend-design`, `web-a11y-perf`, `seo` |
| Test and live-view tools in Node | `ultrapowers-dev:typescript-best-practices` |
| Writing the 11Browser agent skill | `anthropic-skills:skill-creator` |
| Before declaring a milestone done | `code-review:code-review`, `simplify`, `pr-review-toolkit:review-pr` |
| Committing and PRs | `commit-commands:commit` (only when asked) |
| Updating project memory | `claude-md-management:revise-claude-md` |

For heavy, independent work (for example writing the 30 obstacle-course fixtures, or porting 20 DOM APIs), delegate to subagents in parallel and review their output before merging. Never let two writers touch the same files.

---

## 10. FIRST ACTIONS (do these now, in order)

1. Invoke `feature-dev:feature-dev` and `ultrapowers-dev:architecture`. Confirm the environment: run `rustc --version`, `cargo --version`, `cargo nextest --version`, `cmake --version`, and check the MSVC build tools on this Windows machine. Report anything missing and how to install it. Do not install system software without asking.
2. Write ADR-001 to ADR-007 (section 3) with a one-paragraph recommendation each. Pause and show me ADR-001 (JS engine) and ADR-007 (Windows toolchain) for approval.
3. Execute **M0** completely (workspace, CI skeleton, `eleven-ssrf` with tests, `AGENTS.md` v0). Show the real test output.
4. Propose the exact task breakdown for **M1** as a checklist, then wait for my go-ahead before starting it.

Report format after every slice: what changed (file links), what was run and its real result, what is not verified, and the next slice.
