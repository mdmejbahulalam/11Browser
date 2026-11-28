# ADR-001: JavaScript engine

Status: Proposed

## Decision
Use V8 through `deno_core` (which wraps the prebuilt `v8` crate).

## Why
- Puppeteer and Playwright pages are written against modern V8 behavior. QuickJS and Boa lag on ES modules edge cases, Intl, and performance, and every gap becomes a site-compat bug we own.
- `deno_core` gives ops (Rust functions callable from JS), module loading, import maps hooks, and isolate termination for the watchdog.
- The `v8` crate ships prebuilt static libraries for Windows MSVC, so no C++ toolchain build of V8 is needed.

## Costs
- Binary size is large (tens of MiB). Memory floor is higher than QuickJS.
- One V8 isolate per process in tests, so we use `cargo nextest`.
- Tied to the `deno_core`/`v8` release cadence. Pin versions and upgrade deliberately.

## Alternatives rejected
- QuickJS (`rquickjs`): small and fast to start, weaker compat and no JIT. Revisit as an optional `lite` feature later.
- Boa: pure Rust, but compat and speed are not yet adequate for real sites.

## Exit gate
A spike in M2 must run a classic script and an ES module and be terminated by the watchdog on Windows before the crate API is frozen.
