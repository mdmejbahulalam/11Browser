# CLI reference

Global options (before the subcommand): `--proxy <url>` (env `ELEVEN_PROXY`), `--allow-private-network`, `--user-agent <ua>`, `--obey-robots` (fetch and scrape refuse top-level URLs that robots.txt forbids for `11browser` or `*`; a missing robots.txt allows, a 5xx forbids), `--font-dir <dir>` (env `ELEVEN_FONT_DIR`; extra ttf/otf/ttc fonts for rendering, which makes text depend on those files). Stealth builds add `--stealth`, `--stealth-seed`, `--tracker-list` (see Configure-stealth-and-proxies).

## fetch `<URL>`
`--dump html|text|links|markdown|original|cookies`, `--timeout <s>` (30), `-o/--output`, `-q/--quiet`, `--js`, `--eval <js>`, `--wait-until domcontentloaded|load|networkidle`, `--screenshot <png>` (800x600, render builds), `--full-page`.

## serve
Chrome DevTools Protocol server. `--host` (127.0.0.1; anything else needs `CDP_TOKEN`), `--port` (9222, 0 = free port), `--allow-origin` (repeatable or `*`), `--ready-file <path>`, `--workers N` with `--worker-max-connections`, `--worker-max-age <s>`, `--worker-max-rss <MiB>`, `--worker-drain-timeout <s>` (30).

## scrape `<URLS...>`
`--concurrency` (4, max 64), `--js`, `--eval`, `--format json|text`, `--timeout`. Results keep input order; exit code 1 if any URL failed.

## mcp
MCP over stdio, or `--http` (`--host`, `--port` 8931, `--allow-origin`; non-loopback needs `MCP_TOKEN`).

Script budgets: 30 s per load phase, 3 s per script (see Environment-variables).
