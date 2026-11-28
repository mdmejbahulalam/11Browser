# ADR-006: Concurrency

Status: Proposed

## Decision
Thread per CDP connection. Each connection runs page work on its own OS thread with a current-thread Tokio runtime and a per-connection V8 lock; socket I/O on a separate thread. Scale out with a multi-process worker pool behind a balancer.

## Why
- V8 isolates are thread-affine. This model isolates a hung page to one connection.
- Process-level workers give crash isolation and RSS-based recycling.

## Robustness invariants
- V8 termination watchdog on a separate thread (Tokio timeouts cannot interrupt a JS loop).
- Process-level hard deadline in the CLI.
- `panic = "unwind"` in release; ops are `catch_unwind` wrapped.
- Max-connections cap; 503 when no worker is ready.
- Large native stack reserve for recursive layout (virtual, committed on demand).
