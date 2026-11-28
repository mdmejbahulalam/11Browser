# Environment variables

| Variable | Effect |
|---|---|
| `ELEVEN_PROXY` | Same as `--proxy` (HTTP(S) or SOCKS5, give the proxy as an IP address). |
| `ELEVEN_FONT_DIR` | Same as `--font-dir`. |
| `CDP_TOKEN` | Bearer token for `serve`; required when binding anything but loopback. |
| `MCP_TOKEN` | Bearer token for `mcp --http`; required off loopback. |
| `ELEVEN_PHASE_BUDGET_MS` | Wall-clock budget for a page's load phase (default 30000). |
| `ELEVEN_SCRIPT_BUDGET_MS` | Budget for one script or module (default 3000). |
| `ELEVEN_CDP_TRACE` | Set to `1` to log failing CDP commands on the server. |
| `ELEVEN_BROWSER_ID` | Internal: 8-64 hex chars, shared browser id for pool workers. |
| `ELEVEN_WORKER` | Internal: set on pool workers; they exit when the master's stdin closes. |
