# Architecture overview

```
eleven-cli ─ serve (CDP) / mcp / fetch / scrape
   ├─ eleven-cdp ── Worker (one thread per page) ── eleven-js (V8 via deno_core, bootstrap.js, fetch.js, canvas.js)
   ├─ eleven-mcp                                         └─ eleven-dom (html5ever parse, arena tree, selectors)
   ├─ eleven-render (style, Taffy layout, cosmic-text, tiny-skia paint, PDF)
   ├─ eleven-net (HTTP client, cookies, interception rules, stealth identity)
   └─ eleven-ssrf (every outbound address check)
eleven-browser / eleven: embeddable synchronous API over the Worker
```
Request spine: navigate -> `eleven-net` fetch (SSRF-checked at DNS resolution and on redirects) -> parse into `eleven-dom` -> `eleven-js` runs scripts against Rust ops -> lifecycle events -> CDP events on the same socket.

Invariants: one V8 isolate per process-thread engine with a termination watchdog; a hard deadline in the CLI; `panic = "unwind"` with `catch_unwind` around every op called from JS; layout and paint never fetch synchronously; no hostname-specific code. Decisions are in `docs/adr/`.
