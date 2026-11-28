# Watch agent sessions live

Use CDP screencast: `Page.startScreencast` sends one `Page.screencastFrame` (PNG), and each `Page.screencastFrameAck` re-snapshots the page and sends the next frame only if it changed. There is no push loop, so a viewer must ack to poll; `Page.stopScreencast` ends it. Needs a `render` build.

`tools/live-view.mjs` is a ready viewer (Node 22+): `node tools/live-view.mjs --cdp http://127.0.0.1:9222 --url https://example.com` opens that page on its own connection and serves the latest frame at `http://127.0.0.1:9333/`. Targets belong to the connection that created them, so it cannot attach to another client's page. A minimal viewer connects to `serve`, attaches to the agent's target, starts the screencast, draws each frame and acks it. For one-off checks, `fetch --screenshot out.png` or the MCP screenshot tool is simpler.
