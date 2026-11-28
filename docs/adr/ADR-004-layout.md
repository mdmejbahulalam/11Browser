# ADR-004: Layout and rendering

Status: Proposed

## Decision
Taffy for block, flex and grid. Custom code for inline formatting (with `cosmic-text`), floats, tables and positioning. Paint with `tiny-skia` on CPU. Feature-gated behind `render`.

## Why
- Taffy is maintained and covers the hard modern layout modes. Custom inline/float/table code is unavoidable for fidelity.
- CPU raster keeps the binary portable and deterministic, which suits screenshot tests.

## Rules
- Layout and paint never fetch synchronously; missing resources load through the page transport.
- The same retained layout feeds JS geometry APIs and paint.
- Render is optional so the no-render build stays small.
