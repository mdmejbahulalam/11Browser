# ADR-009: CDP server design and stand-ins

Status: accepted (M3)

## Decision

- One worker thread per target owns that target's `Page` and `Engine` (neither is `Send`). Commands reach it over a channel and replies come back on oneshots. A client-side shim (`cdp.js`) is installed into every page after load and serves Runtime, DOM and Input calls.
- Commands on one connection run in order. The websocket loop keeps reading while one runs. `Fetch.*` commands are answered at once by `FetchHub` because a running navigation may be parked on a paused request. A navigation therefore blocks other commands until it finishes or times out; there is no per-target parallelism yet.
- Interception: `eleven_net::Client::send` asks an `Interceptor` per hop. Order per hop is SSRF URL check, blocked URL globs, interceptor, then a re-check of any rewritten URL. A paused request waits at most 30 s (then fails with `TimedOut`), at most 256 may be paused, and they are released on `Fetch.disable`, detach or close.
- With Network enabled, a paused document request is announced with `Network.requestWillBeSent` before `Fetch.requestPaused`, using the same id. The navigation reuses that id for its response events and does not announce again. Without this, clients that pair the two events wait forever.
- Execution context ids come from one counter shared by the main context and isolated worlds. The target remembers the main context id separately. Console and exception events carry the main id. Isolated worlds named by `addScriptToEvaluateOnNewDocument{worldName}` are announced again after every navigation.
- Page-visible additions defined by the shim, not by the DOM crate: `getBoundingClientRect`, `getClientRects`, `scrollIntoView`, `clientWidth`/`clientHeight`, an always-intersecting `IntersectionObserver`.
- DOM additions in `eleven-js`: `isConnected`, `namespaceURI`, `focus`/`blur`/`activeElement`, `Node` type constants, `SVGElement`, and inline `on<event>` attribute handlers (compiled lazily, global scope).

## Synthetic layout (fallback)

There is no layout engine yet. Each element, in document order, gets a 780 by 16 box at x = 10, y = index * 20, inside an 800 wide viewport. `DOM.getContentQuads`, `getBoxModel`, `Page.getLayoutMetrics`, the rect shims and coordinate hit-testing all use this one model, so a click at the center of a reported quad lands on that element. It is a stand-in for tools that only need geometry to be self-consistent. Screenshots and real positions need the `render` feature and replace it.

## Accepted and ignored (no-op stubs)

Methods that clients send during setup and that need no effect here return `{}`: `Log.*`, `Inspector.enable`, `Runtime.addBinding`/`removeBinding`, `Emulation.set*` (focus, device metrics, touch, media), `Target.setAutoAttach` and similar. The list lives in `dispatch_session` in `eleven-cdp/src/rpc.rs`. A method not in it and not implemented returns `-32601`.

## Known gaps

Console arguments are sent as strings, not remote objects. `exceptionThrown` has no line or column. The Fetch response stage and `getResponseBody` are unsupported. Resource type is `Document` or `Other`. `navigator.userAgent` is not changed by the override. `value` and `checked` are script properties, not live DOM properties.

## Playwright support

Page-visible shims added for Playwright's injected script (all in `cdp.js`, none in the DOM crate): `getComputedStyle` (defaults plus inline style only, no stylesheets), `checkVisibility` (inline `display:none`), `elementFromPoint`/`elementsFromPoint` (synthetic layout), `innerWidth`/`innerHeight`, `input.type`, no-op `select`/`setSelectionRange`, and an inert `MutationObserver` that never reports records. `Element.attributes` is a snapshot array in the DOM. `Target.getTargetInfo` without a `targetId` returns the browser target, and `Browser.setDownloadBehavior` and the permission methods are accepted and ignored. Because there is no CSS engine, visibility checks only see inline styles.

## Verification

`tests/puppeteer/compat.mjs` drives real puppeteer-core 25.19.0 against the binary (16 steps: navigation, evaluate, selectors, click, type, console events, cookies, request interception, close, version). It is opt-in: `npm ci` in that folder, then `node compat.mjs <path to 11browser.exe>`. `tests/playwright/compat.mjs` does the same with playwright-core 1.65.1 over `connectOverCDP` (14 steps, including locator, click, fill, `route.fulfill`). Same opt-in use: `npm ci`, then `node compat.mjs <exe>`. Rust tests in `crates/eleven-cdp/tests` cover each piece without Node.

## Real geometry (M5)
With the `render` feature, the page thread installs a layout hook (`eleven_cdp::layout_hook`, `eleven_js::LayoutHook`). `getBoundingClientRect`, `getClientRects`, `offset*`, `client*`, `scroll*`, `elementFromPoint`/`elementsFromPoint`, `DOM.getContentQuads`, `DOM.getBoxModel` and `Page.getLayoutMetrics` then read `eleven-render` layout of the live DOM at an 800x600 viewport, recomputed lazily after any DOM mutation (a revision counter in `eleven_js::ops::Geo`; every `op_eleven_dom` method not in its read-only list bumps it). Without the feature the synthetic slots above remain. Caveats: linked stylesheets are not applied to geometry (only `<style>` and `style` attributes), the box model reports the border box for content, padding, border and margin, there is no scrolling (page and client coordinates are equal), and each layout pass recomputes styles for the whole document.
