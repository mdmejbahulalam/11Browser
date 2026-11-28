# ADR-005: TLS and HTTP stack

Status: Proposed

## Decision
`reqwest` with `rustls` by default. An optional `stealth` feature swaps in a BoringSSL-based client (`wreq`) to present a consistent Chrome-like TLS/HTTP2 profile.

## Why
- rustls builds on Windows with no extra toolchain. BoringSSL needs CMake and NASM, so it must stay optional.
- The stealth feature only presents a normal, internally consistent browser identity. No CAPTCHA bypass or abuse tooling.

## Rules
- All connections pass through `eleven-ssrf`, checked at DNS resolution, on redirects, and on interceptor URL rewrites.
- Own cookie jar implementation so CDP Network/Storage can read and write it.
