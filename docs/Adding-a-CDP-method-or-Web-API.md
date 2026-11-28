# Adding a CDP method or Web API

## A CDP method
1. Write a failing integration test first (`crates/eleven-cdp/tests/`), driving the method over a real WebSocket.
2. Add the handler in `eleven-cdp/src/rpc.rs` (domain dispatch). Commands on one connection run in order; do not move `Fetch.*` into `Connection::handle` (it is answered at once by `FetchHub`).
3. Keep invariants: every `TargetInfo` has `canAccessOpener`; session ids are `{targetId}-session`; targets belong to the connection that created them; use `Target.main_context` for execution context ids.
4. Run the puppeteer and playwright checks in `tests/` for regressions.

## A Web API
1. Add a test in `eleven-js/tests` or an obstacle-course stage in `crates/eleven-cli/tests/course.rs`.
2. Implement in JS (`bootstrap.js`, `browser.js`, `fetch.js`) when possible; use a Rust op (`#[op2]` in `ops.rs`) when you need the DOM or network. `#[serde]` ops need `serde_json::Value` fully qualified; async ops use `#[op2(async(lazy))]`.
3. A new `op_eleven_dom` method that only reads must be added to `READ_ONLY` in `ops.rs`, or the layout cache is invalidated on every call.
4. New `DomError` variants need a row in the `DOM_ERRORS` map in `bootstrap.js`.
5. Update `AGENTS.md` with any gotcha you found.
