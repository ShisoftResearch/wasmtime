# Relocating E before tracing finishes

The offset moving collector now supports an explicit relocation step while its
incremental E trace is unfinished. Call
`Store::transaction_persistent_gc_relocate()` between bounded
`transaction_persistent_gc` calls, after E capture has reached tracing. The
method returns an incomplete report with `transactions_allowed = false`.
Continue normal collection afterward.

The API is selected by `transaction-gc-offset-moving`. At an unfinished
tracing checkpoint:

```rust
let moved = store.transaction_persistent_gc_relocate()?;
assert!(!moved.complete && !moved.transactions_allowed);
```

The ordinary GC method retains its existing scheduling: its automatic moving
phase follows completed tracing. The new method lets a caller choose an earlier
physical relocation point.

## Protocol

1. Pause tracing and commit all pending marks and cursors. Preserve the tracing
   epoch, original E cut, runtime context, root set, and logical frontier.
2. Require the complete E inventory to equal the current physical source
   inventory. Copy every object, including unmarked objects, preserving IDs,
   versions, layouts, scalar values, and edge order. Reserve destinations before
   rewriting physical references.
3. A single main seal selects the replacement graph, physical roots, and a
   `TraceRebind` carrier. The carrier binds the exact original cut digest,
   tracing epoch/context, acknowledged progress manifest, and logical inventory
   digest to this selected capture. It introduces no independent E journal or
   persistent address directory.
4. Keep the existing PGC replay boundary and its page dependencies. Later
   acknowledged checkpoints win over the moving seal's older anchor. Validate
   the complete committed mark tree using the collector's own decoders.
5. Reconstruct E on the selected replacement backing, install mappings and RAM
   roots, clear physical preparation caches, then retire old storage. Retain the
   same logical marks and edge cursors, and keep application admission closed.

Recovery selects the old backing before the moving seal and the replacement
backing afterward. Original E bytes and prior control records can disappear;
the selected carrier authorizes only the matching original cut and current
physical cohort. Repeated moves retain that same logical E identity. Physical
moving epochs and the tracing-cycle epoch are separate.

The first GC call bootstraps control authority before capturing E when storage
has no selected head. A process-local scheduling hint avoids revalidating the
whole head on every small tracing increment; actual moves always validate fresh
authority. Uncertain failures require reopening storage.

## Verification

The [TLA+ model and evidence](../../experiments/transaction-components/direct-offsets/moving-epoch/overlap-e/README.md)
matched all **17 expected outcomes**. Both safe configurations exhaust their
queues: 2,022 distinct states without crashes and 52,625 with up to two crashes
and two moves. Fourteen broken variants produce the required counterexamples.
A separate coverage witness performs relocation with a nonzero cursor while E
is still unfinished. The safe design was checked before runtime coding; final
fault and coverage witnesses were subsequently strengthened.

All **13 frozen-source qualification runs passed**.

| Configuration/check | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| default-full-library | 2,079 | 0 | 17 |
| table-mvcc-full-library | 2,219 | 0 | 18 |
| offset-qualified-library | 103 | 0 | 1 |
| offset-mvcc-qualified-library | 108 | 0 | 1 |
| offset-native-file | 2 | 0 | 0 |
| offset-mvcc-native-file | 2 | 0 | 0 |
| environ-native-stack-maps | 3 | 0 | 0 |
| environ-offset-stack-maps | 7 | 0 | 0 |
| cranelift-offset-stack-maps | 3 | 0 | 0 |
| moving-sv-qualified-library | 176 | 0 | 3 |
| moving-sv-native-file | 2 | 0 | 0 |
| moving-mvcc-qualified-library | 183 | 0 | 3 |
| moving-mvcc-native-file | 2 | 0 | 0 |

The moving/offset rows are explicit supported selections, rather than their
entire library suites. Exact commands, source hashes, archived logs and the
first failed qualification are in the [evidence index](component-evidence/2026-11-10-moving-during-e-tracing/README.md).

Native tests relocate all 20 E records, including unmarked objects, twice during
partial tracing and once more immediately after a cold reopen. They preserve
acknowledged marks and array cursors, discard prepared and partially prepared
physical caches, and keep application calls blocked. Eight new process-crash
cases cover first and later moves around the seal, RAM installation, and
retirement. Additional tests reject absent E and active transactions before
writes, and reject incomplete or physically mismatched E inventories.

Six component tests validate complete partial checkpoints, including non-pending
branches, dirty overlays, missing pages, corrupted cursors/flags/checksums,
coverage and summary errors, foreign epochs, cycles, and unpublished or poisoned
collectors. Astra reviewed the model, coordinator, source binding, and component
validation within this exclusive profile.

## Scope

This supports relocation before E finishes, with the tracer paused during the
relocation step. It does not allow simultaneous tracing and movement or admit
application transactions during the offset GC cycle. One checked native region,
one Store, no active snapshots, and quiescent guest execution are required.

Relocation remains synchronous and outside tracing slice budgets. It copies
the complete inventory before liveness is known, so it can copy garbage and
require substantial temporary storage and RAM. It makes no bounded-pause claim.
Moving builds select control schema 7, without readers for previous moving
formats. Native WasmGC algorithms are unchanged.

Implementation: `8127905262`; in-place crash-fixture correction and final source
baseline: `f4c69c1277`; finite model/evidence: `639586679f`.
