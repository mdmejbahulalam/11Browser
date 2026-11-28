---
name: 11browser
description: Fetch, scrape and drive web pages with the 11Browser headless engine (CLI, MCP, CDP). Use when you need page text, links, Markdown, a DOM after scripts, or to automate a page without a full Chrome.
---

# 11Browser

- Read a page: `11browser fetch <url> --dump text|markdown|links` (add `--js` for script-built pages, `--wait-until networkidle` for late content).
- Many pages: `11browser scrape <urls...> --concurrency 8 --format json`.
- Interactive tasks: run `11browser mcp`, call `browser_navigate`, then `browser_snapshot`, and act on the returned refs with `browser_click` / `browser_fill`.
- Puppeteer or Playwright: `11browser serve`, then connect over CDP at `http://127.0.0.1:9222`.
- Local or private hosts are blocked unless `--allow-private-network` is given; only use it on targets you control.
- A multi-statement `--eval` that starts with `const` returns null: wrap it in an IIFE.
- Not supported yet: iframes, `getComputedStyle`, JPEG/GIF/WebP images in screenshots.
