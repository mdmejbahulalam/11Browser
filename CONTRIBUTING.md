# Contributing

1. Read `AGENTS.md` (Windows setup, commands, hard invariants).
2. Test with `cargo nextest run --release --features render --no-fail-fast`; never `cargo test` for engine crates.
3. `cargo clippy --all-targets --release -- -D warnings` and `cargo fmt --all --check` must pass.
4. The obstacle course (`crates/eleven-cli/tests/course.rs`) must stay at 100%.
5. Write the failing test first. Keep commit messages short and factual.
6. Independent implementation: do not copy source from other browser engines.
