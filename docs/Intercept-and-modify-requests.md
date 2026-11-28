# Intercept and modify requests

Over CDP use the `Fetch` domain: `Fetch.enable` (with patterns), then answer each `Fetch.requestPaused` with `Fetch.continueRequest` (optionally rewriting url, method, headers, body), `Fetch.fulfillRequest` or `Fetch.failRequest`. Puppeteer's `page.setRequestInterception(true)` works.

Rules:
- `Fetch.*` is answered immediately by `FetchHub`, so a navigation waiting on a paused request cannot deadlock the connection.
- A paused document request is announced with `Network.requestWillBeSent` first.
- Rewritten URLs are re-checked by the SSRF policy; interception cannot reach a private address unless `--allow-private-network` is set.

Other tools: `Network.setUserAgentOverride`, extra headers, and (MCP) `browser_network_requests` for a capture of what the page requested.
