# ADR-007: Windows toolchain

Status: Proposed

## Decision
- Target `x86_64-pc-windows-msvc` with the stable Rust toolchain (pinned in `rust-toolchain.toml`).
- Use the prebuilt V8 static library from the `v8` crate. Do not build V8 from source.
- The default variant needs no CMake, NASM, or Clang. Only the optional `stealth` (BoringSSL) variant needs CMake and NASM, and it is built later.
- Enable long paths and keep `CARGO_TARGET_DIR` on a drive with enough space.
- Install `cargo-nextest` for tests.

## Environment found on this machine (2026-11-28)
| Item | State |
|---|---|
| rustc / cargo | 1.99.1, stable-x86_64-pc-windows-msvc |
| MSVC Build Tools | 14.44.35207 at `F:\elevenconnect-target\vs\install` |
| cargo-nextest | missing |
| cmake | missing (only needed for `stealth`) |
| Windows SDK libs | not found in the default Program Files path, to be confirmed by a first link |
| Free disk | C: 10.4 GB, D: 9.5 GB, F: 25.1 GB (use F: for `CARGO_TARGET_DIR`) |
| CARGO_HOME | `F:\elevenconnect-target\cargo` (shared with another project) |

## Risks
- **Disk space.** The `v8` prebuilt `.lib` is several hundred MB, and debug builds of a V8 workspace commonly need several GB. Put `CARGO_TARGET_DIR` on F: (25 GB free) and clean it periodically.
- **Shared CARGO_HOME** means shared registry cache. Harmless, but set a project `CARGO_TARGET_DIR` so build output stays separate.
- **Package names** cannot start with a digit. Crates use the `eleven-` prefix; the binary is `11browser` via `[[bin]]`. Verify in M0.

## Needed from you (nothing installed without approval)
1. `cargo install cargo-nextest --locked`
2. Confirm a Windows 10/11 SDK is installed (the first `cargo build` will show).
3. CMake only when we start M7 (`stealth`).
