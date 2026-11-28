# 11Browser

The tiny, fast, agent-first headless browser. Early work in progress: fetch, JavaScript pages, CDP server, MCP server, rendering (M5), scale (M6), stealth identity (M7) and release packaging (M8) are in; see the status table and known limits.

An independent implementation; design inspired by the public description of Obscura (Apache-2.0).

## Status

| Piece | State |
|---|---|
| `eleven-ssrf` private-network guard | done, tested |
| `eleven-dom` parse, serialize, selectors, text/links/Markdown | done, tested |
| `eleven-net` HTTP client, cookie jar, charset | done, tested |
| `eleven-js` V8 engine, DOM, events, timers, fetch/XHR, cookies, modules, import maps, page lifecycle | done, tested (React 18 mounts and updates) |
| `11browser fetch` (`--js`, `--eval`, `--wait-until`) | working |
| `eleven-cdp` CDP server (`11browser serve`): targets, Page, Runtime, DOM, Input, Network, Fetch interception, cookies | done; real puppeteer-core (16 steps) and playwright-core `connectOverCDP` (14 steps) pass |
| `eleven-mcp` MCP server (`11browser mcp`, stdio or `--http`): navigate, snapshot with refs, click/fill/type/press/select/wait, console and network capture; forms POST, redirects and cookies | done; tested through real processes over stdio and HTTP; Claude Desktop itself not run |
| `scrape`, `serve --workers`, `--obey-robots`, `--font-dir` (M6) | done; pool tests cover killed workers, 503, recycling, a hanging page |
| `--stealth` identity: UA, client hints, navigator, screen, UTC time zone, tracker list (M7) | done for the identity; no Chrome TLS/HTTP2 fingerprint profile, on purpose (evasion is out of scope) |
| Release: `release-dist` profile, Windows zip, Scoop manifest, Dockerfile, release workflow, `eleven-browser` / `eleven` library crates, 16 guides in `docs/` | files written; workflow, Docker and non-Windows builds not run |
| Rendering (M5 slices 1 to 8): cascade, layout (block, flex, grid, tables, left floats, insets, inline-blocks), text, paint (borders, radius, shadow, overflow clip, PNG images, inline SVG, canvas 2D recording), `fetch --screenshot`, `Page.captureScreenshot`, `Page.printToPDF` and `browser_pdf` (raster). Linked CSS and PNG images are fetched through the page for screenshots and PDF. Geometry APIs and CDP quads use the real layout (`render` builds). Screencast is poll-on-ack. JPEG, GIF (first frame) and WebP images decode. Open: @import and CSS url() | in progress |

## Build (Windows)

```powershell
. .\scripts\dev-env.ps1          # loads the MSVC environment
cargo build -p eleven-cli --release
cargo nextest run --workspace --release
```

## Use

```powershell
11browser fetch https://example.com --dump text
11browser fetch https://example.com --dump links
11browser fetch https://example.com --dump markdown
11browser fetch https://example.com --dump original -o page.html
11browser fetch https://example.com --js --dump html
11browser fetch https://example.com --wait-until networkidle --eval "document.title"
```

```powershell
11browser mcp                          # MCP over stdio, for Claude Desktop and other clients
11browser mcp --http --port 8931      # MCP over HTTP at /mcp (set MCP_TOKEN for a bearer token)
```

Setup and the tool list are in `docs/mcp/README.md`.

Private, loopback and link-local addresses are blocked by default; pass `--allow-private-network` to opt in.

Script budgets: 30 s for the whole load phase and 3 s per script or module. Override with `ELEVEN_PHASE_BUDGET_MS` and `ELEVEN_SCRIPT_BUDGET_MS`.

## Known limits

- The document is fully parsed before scripts run; `document.write` is unsupported.
- `getComputedStyle` is a script-level cascade (`<style>` rules, inline style, inheritance); no `@media`, `var()`, pseudo-classes or linked sheets. Iframes (`srcdoc`, and `src` loaded through the page's fetch) are parsed documents without scripts or their own window.
- The puppeteer and playwright checks in `tests/` are opt-in (`npm ci`, then `node compat.mjs <exe>`), not part of nextest or CI.
- Nesting deeper than 511 levels is flattened; after 4096 flattened elements the rest of the input is dropped.
- No streams (`res.body` is null), no CORS enforcement, no `createElementNS`, no Vue fixture yet. Sync XHR is rejected on purpose.

See `AGENTS.md` for contributor notes and `docs/adr/` for design decisions.
