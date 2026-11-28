# Using 11Browser over MCP

## Claude Desktop (stdio)

Add the entry from [claude_desktop_config.json](claude_desktop_config.json) to
`%APPDATA%\Claude\claude_desktop_config.json`. If `11browser.exe` is not on
PATH, use its full path as `command` (escape backslashes in JSON).

Pages on loopback and private addresses are blocked by default. To allow
them, put `--allow-private-network` before `mcp` in `args`:
`["--allow-private-network", "mcp"]`.

The test `documented_claude_desktop_config_launches_a_working_server`
launches the server from this file's command and args and completes the
handshake. Claude Desktop itself has not been run against it.

## HTTP

```powershell
$env:MCP_TOKEN = "choose-a-secret"   # optional on loopback, required elsewhere
11browser mcp --http --port 8931
```

Clients POST JSON-RPC messages to `http://127.0.0.1:8931/mcp` with
`Authorization: Bearer <token>` when a token is set. Browser origins must be
listed with `--allow-origin`. One server is one browser and one session.

## Tools

`browser_navigate`, `browser_snapshot`, `browser_evaluate`, `browser_click`,
`browser_fill`, `browser_type`, `browser_press_key`, `browser_select_option`,
`browser_wait_for`, `browser_console_messages`, `browser_network_requests`,
`browser_close`. Take a snapshot first: other tools address elements by the
refs (`e12`) it returns. Errors come back as `isError` results with a JSON
`{code, message, hint}` text.
