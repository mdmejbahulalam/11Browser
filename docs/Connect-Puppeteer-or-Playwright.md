# Connect Puppeteer or Playwright

```powershell
11browser serve --port 9222
```
```js
// Puppeteer
const browser = await puppeteer.connect({ browserURL: "http://127.0.0.1:9222" });
const page = await browser.newPage();
await page.goto("https://example.com");
console.log(await page.evaluate(() => document.title));
```
```js
// Playwright
const browser = await chromium.connectOverCDP("http://127.0.0.1:9222");
```
With a token (`CDP_TOKEN` set on the server), send `Authorization: Bearer <token>` on the discovery request and the WebSocket upgrade. Browser pages need their origin listed with `--allow-origin`; Node clients without an Origin header are always allowed.

Compatibility checks live in `tests/puppeteer` (puppeteer-core 25.19.0) and `tests/playwright` (playwright-core 1.65.1, no browser binaries): `npm ci`, then `node compat.mjs path\to\11browser.exe`. Set `ELEVEN_CDP_TRACE=1` on the server to see failing commands.

Known limits: CDP mouse events do not run click default actions yet (use `element.click()`), there are no iframes, and geometry ignores linked stylesheets.
