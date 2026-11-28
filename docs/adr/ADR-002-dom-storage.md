# ADR-002: DOM storage

Status: Proposed

## Decision
Arena-allocated tree with integer node ids (`NodeId(u32)`), stored in a `Vec` of node records with parent, first/last child, prev/next sibling indices.

## Why
- CDP `nodeId`/`objectId` and JS-side handles map directly to integers. No lifetimes cross the V8 boundary.
- Cheap to clone ids, cache-friendly, trivial to snapshot for DOMSnapshot.
- Cycle guards live in one place (`append_child`/`insert_before` reject inserting an ancestor into its descendant), plus a cap on `descendants()`.

## Costs
- Freed slots need a free list; stale ids need a generation counter to avoid use-after-remove bugs.
- No automatic drop of detached subtrees. Provide explicit `remove_subtree`.

## Alternatives rejected
- `Rc<RefCell<Node>>` graph: reference cycles leak, borrow panics at runtime, awkward across FFI.
