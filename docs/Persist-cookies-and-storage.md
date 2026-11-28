# Persist cookies and storage

- Cookies live in one jar per connection (CDP) or per `Browser` (library). Inspect it with `fetch --dump cookies` or `Network.getCookies`; set with `Network.setCookie` / `document.cookie`.
- `localStorage` and `sessionStorage` exist in memory only (session storage is reset when the document URL is set); nothing is written to disk.
- There is no on-disk profile yet. To persist a session, export cookies as JSON (`--dump cookies`) and restore them with `Network.setCookies` on the next run.
- Pool workers (`serve --workers`) do not share a jar: each connection keeps its own.
