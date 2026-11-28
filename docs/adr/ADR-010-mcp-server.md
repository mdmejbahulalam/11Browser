# ADR-010: MCP server design

Status: accepted (M4)

## Decision

- Hand-written MCP JSON-RPC in `eleven-mcp` (no SDK, no new dependencies). Protocol versions are negotiated from a short list. `tools/*` fail before `initialize`; notifications get no reply; batches and messages over 1 MiB are rejected.
- The tools reuse the CDP page worker (`eleven_cdp::Worker`), not a CDP client talking to our own server. SSRF policy, budgets, cookies and watchdogs therefore behave exactly as for CDP. `BrowserTools` blocks its calling thread on a private current-thread runtime, so it must run on a plain thread (the CLI spawns one).
- One server is one browser and one page. `browser_close` drops the worker and with it the cookie jar.
- Elements are addressed by refs (`e12`) issued by `browser_snapshot`. Refs live in a page-side registry, stay with their element across snapshots, and go stale when the element leaves the document or the page navigates. The ref counter only grows, so a number is never reissued. Stale or unknown refs return `stale_ref`.
- Errors are `isError: true` results whose text is JSON `{code, message, hint}`; the hint says what to do next.
- Actions (`click`, `fill`, `type`, `press_key`, `select_option`, `wait_for`) run an in-page script (`actions.js`) and then call `Worker::follow()`, which lets the page settle and loads the navigation it requested (link, form submit, `location`, up to 8 in a chain). Form submission and `Element.click()` default actions live in `eleven-js/browser.js` and only record a navigation (GET query or POST body); the host performs it through the SSRF-checked client, so redirects and cookies behave as for any document load.
- `wait_for` is a page promise driven by the worker's virtual clock (timeout at most 30 s), so waiting costs little real time.
- Capture: console output and uncaught errors are drained into a 1000-entry buffer after every tool call (before the page can be replaced). Request hops are logged by `eleven_net::RequestRules` (off by default, 1000 entries) at the client, so redirects, blocks and failures are all seen.
- Transports: stdio (default) and HTTP POST `/mcp` (`--http`). HTTP has no streaming; GET is 405. Guards match CDP: loopback bind by default, other binds need `MCP_TOKEN`, Host must be localhost or an IP literal, browser Origins must be allow-listed, bearer token compared in constant time. One session, requests handled one at a time, at most 16 connections.
- `browser_screenshot` and `browser_pdf` render through `eleven-render` (raster PDF, US Letter pages); a build without the `render` feature fails them with `needs_render`.

## Known gaps

No constraint validation (`required`) on submit; file inputs are skipped; CDP mouse clicks do not run click default actions; visibility is inline-style only; no TLS or SSE on the HTTP transport; request and response headers and bodies are not captured; Claude Desktop itself has only been checked through its config shape and the stdio handshake.
