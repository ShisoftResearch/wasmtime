# Retained-view GC implementation results

November 4, 2026. Worktree: `.worktrees/gc-interleaving`, branch
`gc/interleaving-2026-11-04`. This records the runtime implementation following
the [25-outcome TLA+ iteration](gc-evidence/2026-11-04-retained-view/iteration-ledger.json).
The model artifacts are unchanged historical evidence, not a proof of this Rust
implementation. The [meeting checklist](2026-11-02-persistent-gc-next-phase-plan.md)
continues to track remaining work.

## Result

The collector now supports explicit one-Store MVCC transactions between marking
increments. It traces a fixed committed starting graph, E, while application
transactions read and publish current versions. At the final cut, F, it keeps
E-marked objects plus every object newly published or changed since E, using
their latest F contents. This deliberately retains some floating garbage until
the next cycle.

The default mode remains exclusive. Both modes use scan recovery, full RAM
object tables, stable ObjectIds and the existing main log. No persistent object
address directory, spill subsystem, default memory cap, or stack rewriting was
introduced. The original Wasmtime/WasmGC collector algorithms were not changed.

## Implemented pieces

| Piece | Implementation and effect |
| --- | --- |
| Exact E cut | [recovery/retained.rs](../../crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/retained.rs): certified control baseline C or genesis, storage incarnations and closed final-LP boundaries per scoped stream; explicit empty suffixes. Aggregate commit counts do not select historical records. |
| Complete inventories | [object_metadata.rs](../../crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/object_metadata.rs) and [relocations.rs](../../crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/relocations.rs): canonical committed winners before root/liveness filtering, including unrooted publications. |
| Historical reader | [retained_view.rs](../../crates/wasmtime/src/runtime/transaction/retained_view.rs): immutable E sources independent of ordinary RAM MVCC chains; explicit source validation/preparation before bounded slot reads. Recovery reconstructs the reader and validates sources again. |
| Admission and retention | [region_runtime.rs](../../crates/wasmtime/src/runtime/transaction/region_runtime.rs): separate application-admission and physical-retirement permissions. Open marking permits ordinary transactions, source leases and stream binding while preventing legacy compaction, control capture and physical source retirement. |
| Final survivor authority | [retained_closing.rs](../../crates/wasmtime/src/runtime/transaction/state/retained_closing.rs): derive PostE from committed record-version differences, reconcile all Keep records into RAM, check current roots/volatile bridges, add PostE to the completed mark tree, and publish F cut/frontier with the union. |
| Integration/recovery | [state.rs](../../crates/wasmtime/src/runtime/transaction/state.rs): persist cuts in main-log context trees, resume E cursors, and prevent cleanup until the interleaved F publication is acknowledged. Normal reopen after a final seal may defer unfinished physical cleanup to a fresh cycle. Uncertain in-process physical maintenance reloads all Keep IDs. |

The runtime context is now `RGC6` (340 bytes), with references to E roots,
application frontier, E cut, mode, and optional F cut. Cut blobs contain
publication boundaries, not object-address maps. There is no reader for the old
prototype runtime context format.

Intermediate final-union checkpoints have no F reference and grant no cleanup
permission. Only a committed complete union with its F descriptor can discharge
the closing stage. In particular, `collector.complete()` alone is insufficient.
Physical maintenance still needs the existing checked relocation/control
authority before dependency retirement or storage reuse.

Cold recovery filters the resident table by current roots. That can omit an
E-only floating descendant which this cycle conservatively keeps. Closing
therefore reinstalls **every** Keep object's current-F record before later
control-copy enumeration. The crash tests exercise this case directly.

## API

Build with `transaction-mvcc` and start a cycle with:

```rust
let config = TransactionPersistentGcConfig {
    interleave_transactions: true,
    max_slices: Some(8),
    ..Default::default()
};
loop {
    let progress = store.transaction_persistent_gc(config)?;
    if progress.complete {
        break;
    }
    if progress.transactions_allowed {
        // Run ordinary application calls here.
    }
}
```

The selected mode is durable for that cycle. `complete == false` does not itself
permit transactions; inspect `transactions_allowed`. Capture, recovery, closing
and physical cleanup keep admission closed. Every GC call requires a quiescent
host boundary and exactly one attached Store. It does not suspend live frames
or block nested transaction begins inside a running guest call.

Slice limits are work budgets, not hard pause limits. Handle enumeration, scan
recovery, E/F metadata construction and ordinary MVCC rebasing have synchronous
costs. F reconciliation can validate a complete kept record in one step. The
optional mark-buffer budget excludes the E/current inventories, closing sets,
resident table and recovery workspace. Source preparation requires at least a
56-byte slice; prepared reference reads consume one 20-byte slot/work unit.

## Verification

Final serial offline library runs, four build/test workers:

| Build | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| Default | 1,979 | 0 | 15 |
| `transaction-mvcc` | 2,128 | 0 | 16 |

Ignored entries include opt-in measurements and subprocess entrypoints. Parent
tests explicitly launch the relevant crash children; ignoring their standalone
entrypoints does not omit those crash scenarios.

Both builds also passed the opt-in **quiescent** interruption harness with the
new context encoding: chains, shared cycles and arrays; 8 nodes, 64 array slots,
one marking exit, one failed-batch exit, one recovery-error exit and one reuse
round per interrupted case. Each 267-row ledger passed the read-only audit with
both optional cuts required. The finite scenarios observed reused block keys.
These smoke runs used ext4 storage; they do not replace larger interleaved
retention measurements or establish power-loss behavior.

The seven new interleaved integration tests cover:

- Changed scalars, moved edges, replacement arrays, current aliases, trapped
  aborts, promotion of an existing ID **below E's allocation frontier**, and a
  newly published then unrooted object retained until the next cycle.
- A typed host handoff after E, persistent-root removal and eventual collection
  after dropping the host root; the recorded mode survives a changed config.
- Three actual process exits during open marking, with new committed writes
  after every reopen and a rebuilt E reader.
- Process exits before F sealing and after its publication, before cleanup.
- An E-only descendant missing from the current root-filtered resident table,
  retained through final control publication and collected by a later cycle.
- Actual mapping-fence errors before and after final-manifest publication. The
  test finds the committed case from recovered F evidence rather than assuming
  a fixed fence ordinal. User calls remain blocked after the error; retry and
  cold reopen preserve the latest values and aliases.
- Two actual mapped regions, authenticated source placements in both, a
  compacted C baseline and cold reopen before E, current writes between
  increments, final latest values, reopen and next-cycle floating-object reclaim.

Additional tests cover retained-cut encoding/provenance, accepted final-LP
selection, carried baselines, unfiltered publication inventory, source/edge
budgets, immutable array reads after commits and reopen, final-union capacity
retry/poisoning, and four admission/retirement guard states. The existing
identity, lifetime, GC, relocation and publication regressions also pass.

The source audit found no safe arbitrary-ObjectId resurrection path. The
closed-reference contract still depends on registered typed host/global/table
roots and volatile bridges; unsafe embedding APIs retain their caller
obligations. This is source review plus tests, not a machine-checked proof of
all runtime API paths.

## Finite observations and remaining work

One debug correctness run performed 53 application write calls between 578 GC
calls after opening E. It sampled 4 occupied payload blocks at E, a peak of 131,
and 9 after F and after the next cycle. It reported 156,768 GC metadata payload
bytes after E opened, and 63,963,136 bytes retired under control authority.
Those retirement bytes include log/history storage, not just object contents.
The floating PostE object disappeared from the complete inventory next cycle;
unchanged occupied-block counts reflect coarse allocation, not failed logical
reclamation.

In that run the longest marking call was 3.75 ms, the longest exclusive call
8.73 ms, and the sum of exclusive call times 69.15 ms. Host idle/orchestration
time between exclusive calls is excluded. These are sampled finite debug
observations on `/tmp` tmpfs, with initial capture excluded, not device-write,
power-loss, total-memory or hard-pause guarantees. Raw measurements and source
bindings are in the [runtime evidence](gc-evidence/2026-11-04-retained-view-runtime/runs.json).

Automatic scheduling remains separate: applications currently drive GC calls.
Next work is host-boundary scheduling and space-pressure behavior, then broader
retained-history/recovery-cost measurements. Exact obsolete/staged bytes and
replayed-work counters remain unavailable. Final-stage scans and record
validation remain candidates for later latency work. Eliot-facing design
polishing stays deferred until the protocol stabilizes, as requested.
