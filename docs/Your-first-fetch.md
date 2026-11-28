# Your first fetch

```powershell
11browser fetch https://example.com --dump text
```
The status line goes to stderr; the page goes to stdout. `-q` hides the status line and `-o file` writes to a file.

`--dump` formats: `html` (default, re-serialized), `text`, `links`, `markdown`, `original` (exact bytes), `cookies` (jar as JSON).

By default no scripts run. Add `--js` to execute the page's scripts and dump the resulting DOM, or `--eval "document.title"` to print a script result instead (strings raw, everything else JSON). `--wait-until domcontentloaded|load|networkidle` chooses when the page counts as loaded.

```powershell
11browser fetch https://example.com --js --dump markdown
11browser fetch https://example.com --wait-until networkidle --eval "document.links.length"
11browser fetch https://example.com --screenshot page.png --full-page   # render builds
```
Loopback and private addresses are refused unless you pass `--allow-private-network`.
