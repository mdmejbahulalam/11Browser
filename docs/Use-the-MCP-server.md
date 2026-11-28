# Use the MCP server

Setup for Claude Desktop (stdio) and the HTTP mode are in [mcp/README.md](mcp/README.md).

Tools: `browser_navigate`, `browser_snapshot`, `browser_evaluate`, `browser_click`, `browser_fill`, `browser_type`, `browser_press_key`, `browser_select_option`, `browser_wait_for` (max 30 s, driven by the page's virtual clock), `browser_console_messages`, `browser_network_requests`, `browser_close`; render builds add screenshot and PDF tools.

Workflow: navigate, take a snapshot, then act on elements by the refs it returns (`e12`). Refs are valid until the next snapshot. Errors come back as `isError` results with `{code, message, hint}`. One server is one browser and one session.
