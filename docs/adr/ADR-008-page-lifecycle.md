# ADR-008: Page lifecycle and script loading

Status: accepted (M2)

## Decision

- The whole document is parsed first, then scripts run (`Page::load` in `eleven-js`). Order: classic and inline scripts, deferred scripts and modules, `DOMContentLoaded`, async scripts, `load`. `document.write` is not supported.
- Modules run as side modules because deno_core allows one main module per runtime. Resolution goes through a custom `ModuleLoader` that applies import maps (`imports`, `scopes`) and fetches through the SSRF-checked client.
- Budgets: 30 s for the load phase (checked between scripts), 3 s per script or module (V8 watchdog). `ELEVEN_PHASE_BUDGET_MS` and `ELEVEN_SCRIPT_BUDGET_MS` override them. A script error is recorded and never aborts the load.
- `WaitUntil`: `domcontentloaded`, `load`, `networkidle`. Network idle advances timers on the virtual clock (30 s cap) so endless intervals cannot hang it.
- After init a lockdown script removes `Deno` so page scripts cannot call ops. Host hooks named `__eleven_*` stay reachable but only affect page state.
- Parser nesting is capped: flatten at depth 511, drop input after 4096 flattened elements, because html5ever's open-element scans are quadratic.

## Consequences

Scripts see a complete DOM earlier than in browsers. Pages relying on parser-inserted partial DOM states differ. The CLI runs the page on a plain thread under a hard deadline.
