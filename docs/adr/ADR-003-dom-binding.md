# ADR-003: DOM binding strategy

Status: Proposed

## Decision
A JavaScript `bootstrap.js` shim defines `document`, `window`, `Element`, events and timers. It calls Rust ops by node id. Hot paths (`querySelector`, `getAttribute`, `textContent`, child iteration) get native fast paths later, driven by profiling.

## Why
- Fastest route to broad Web API coverage. JS classes are easy to extend and match spec naming.
- Ops are the only trust boundary, so SSRF and panic-safety (`catch_unwind`) are enforced there.

## Costs
- Each DOM call crosses the FFI boundary. Mitigate with batching and fast paths.
- Native-function masking (stealth) must be handled for shim-defined functions.

## Rule
Ops return errors instead of panicking. Every op body is wrapped in `catch_unwind`.
