# Testing and debugging

- Always nextest, one process per test (one V8 isolate per process): `cargo nextest run -p <crate> --release`; full: `cargo nextest run --release --features render --no-fail-fast`. Never `cargo test` for engine crates.
- Lint and format: `cargo clippy --all-targets --release -- -D warnings`, `cargo fmt --all --check`. Test all variants: default, `--features stealth`, `--no-default-features`.
- Obstacle course: `cargo nextest run -p eleven-cli --release --test course` (offline, deterministic, must stay 100%).
- Render fixtures: `render-repros/checks.json` lists every repro; the test fails if a `.html` is unlisted.
- Real clients: `tests/puppeteer` and `tests/playwright` (`npm ci`, `node compat.mjs <exe>`).
- Performance: `scripts\ci\perf_smoke.ps1 -Old old.exe -New new.exe` (interleaved runs, min/median/p90, peak RSS, 10% noise floor, parser depth 4/32/128/300).
- Debugging: `ELEVEN_CDP_TRACE=1` logs failing CDP commands; `fetch --eval` prints script errors; remember a multi-statement `--eval` starting with `const` returns `null` (wrap it in an IIFE).
