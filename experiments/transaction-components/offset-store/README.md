# Direct offset addressing and GC relocation

This is a real file-backed collector harness with two compile-selected addressing
policies. Direct references contain storage offsets; live lookup reads that
location without an object table or scan. The object-table policy keeps stable
names and updates its RAM mappings during relocation. Both use the same tracing,
root-publication and extent-reclamation code.

The harness exercises the GC/addressing contract. It initializes immutable
objects, changes durable roots, retains E roots, registers live reference slots,
and relocates/reclaims their graphs. Application field-update transactions,
MVCC visibility and Wasmtime's raw-reference ABI are outside this harness. Its
single publication protocol is not the independent Zero/Redo/Undo policy package.
Production Wasmtime continues to use its existing object table and collector.

## Interfaces

[`Addressing`](src/addressing/mod.rs) associates a `GcRelocation` strategy. The
common collector invokes `prepare`, which returns copied records and optional
root changes. It does not require reference-rewrite methods on addressing types.

| Policy | Relocation strategy | Reference rewriting |
| --- | --- | --- |
| `ObjectTable` | Copy records unchanged; rebuild RAM mappings from the prepared copies | None; fields and roots retain stable names |
| `Offsets` | Copy records with rewritten fields; prepare durable, retained and live-root changes | Separate `DirectReferenceRewriter` extension, compiled only with offset addressing |

The object-table implementation has no dummy rewriting callback and does not
implement `DirectReferenceRewriter`. It can trace read-only external roots.
Offset relocation rejects read-only external roots before touching storage.
An embedding must provide every external root and writable access before moving
raw offsets; unknown roots cannot be made safe by guessing or scanning storage.

A `Root` is a registered, writable host slot. Clones share one slot;
`duplicate_root` creates independent aliases. Its `RootKind` records local,
operand-stack, register or host categories for the harness. These categories
exercise the root contract; they do not enumerate real Wasm machine frames.
The Wasmtime adapter still needs stack maps, safepoint admission, transactional
workspace roots, host-root registration and reference-layout integration before
raw offsets can be exposed to Wasm programs. Native WasmGC is unchanged.

## Durable copying and reclamation

The collector pauses access through its exclusive store borrow and writer lock.
It traces durable roots, every retained E root, live registered slots and declared
external roots. A temporary old-location-to-new-location map closes cycles and
preserves aliases. Offset mode uses this map only while preparing relocation;
it retains no per-object resolver after collection.

Copies are appended sequentially to fresh extent files and flushed. One complete,
checksummed checkpoint in the main journal publishes the whole replacement root
set, including E. Registered RAM slots are then installed while access remains
paused. Only afterward are obsolete extents deleted. The journal is compacted
through a flushed replacement file and directory rename. Failures quarantine the
store so partially installed RAM slots cannot be used.

Recovery selects the last complete checkpoint, scans/validates its selected
storage, and reconstructs the selected RAM policy. It validates a preceding graph before discarding an incomplete or torn final
append, flushes the selected journal prefix even when no truncation is needed,
and then removes obsolete or tentative extents. A crash before root
publication recovers the old graph; a crash after publication recovers the new
graph. Interrupted cleanup is repeatable. Interrupted copying currently restarts
from the selected graph rather than retaining partial-copy progress.

A reference is a 64-bit storage offset: its high word selects a fixed 4 GiB extent
and its low word selects the byte offset. Extent filenames are derived directly
from that address. Graphs can span multiple extents; there is no 4 GiB graph limit.
Extent numbers are not reused, and overflow is rejected before copying. Objects
contain stable identity metadata for comparisons, not a lookup map. The record
layout has a scalar and two reference fields. Temporary tracing/copy buffers are
unbounded, as requested for the exploration.

## Build and run

Default: direct offsets only. For stable names through an object table:

```sh
cargo test --manifest-path experiments/transaction-components/offset-store/Cargo.toml \
  --no-default-features --features address-object-table
```

For both implementations and the cross-policy tests:

```sh
cargo test --manifest-path experiments/transaction-components/offset-store/Cargo.toml \
  --no-default-features --features comparison
```

`comparison,small-test-extents` runs the same algorithms with 256-byte extents,
so tests exercise graph relocation across many physical files. This is an
explicit test layout recorded in the checkpoint; opening it with a different
extent layout is refused. Exactly one addressing feature is required outside
`comparison`; this package offers no scan-lookup policy.

A runnable example accepts a fresh storage directory:

```sh
cargo run --manifest-path experiments/transaction-components/offset-store/Cargo.toml \
  --example relocate -- /tmp/direct-offset-example
```

It shows offset changes, rewritten aliases, zero resident object entries and
recovery. Add `--no-default-features --features address-object-table` before `--`
to see stable references and zero rewritten slots.

## Verification

The tests cover aliases, cycles, every registered root category, E retention,
volatile root lifetimes, direct-read counters, read-only-root admission, writer
exclusion, multiple extents, incomplete checkpoints and refusal before cleanup
when committed data is invalid. Every collector mutation boundary is injected
with failure. Subprocesses exit abruptly during GC and repeatedly during recovery.
These tests exercise process crashes and ordered file operations, not a physical
power-cut device or filesystem durability benchmark.

The separate [TLA+ model](../direct-offsets/README.md) checks publication and root
rewrite ordering with deliberate counterexamples. Its finite model and the
file-backed tests complement each other; neither proves a production Wasmtime
implementation.

The recorded qualification has seven passing profiles (offset, table and
comparison, including the small-extent layout), two expected feature refusals,
and three compile checks for the optional rewrite contract. Comparison has
26 passing tests and one ignored subprocess entry point. Run the complete gate
with a fresh external directory:

```sh
python3 experiments/transaction-components/offset-store/verify.py \
  --output-dir /tmp/offset-store-verification
```
