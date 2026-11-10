# Moving the physical backing of an unfinished E trace

This [finite model](ETracingMove.tla) covers exclusive physical relocation at a
committed collector checkpoint **before retained-E tracing finishes**. E remains
the same logical captured graph: its original cut key, tracing epoch, context,
object identities, versions, and edges remain fixed. A move changes the physical
records through which that graph is read, while preserving acknowledged marks
and cursors.

The model passed before implementation work began. Its results establish the
configured finite safety checks and fault witnesses, not correctness of the
Rust runtime. Native test results and further implementation qualification are
reported separately in the
[runtime report](../../../../../docs/shisoft/2026-11-10-moving-during-e-tracing.md).

## Checkpoint, move, and resume

1. Incremental tracing records marks and per-object edge cursors. `Checkpoint`
   commits that progress. `Begin` requires an unfinished trace whose working
   marks and cursors equal the committed checkpoint. No tracing advances during
   copying, sealing, installation, or retirement; this models one exclusive
   Store moving between collector increments, not simultaneous scanning and
   movement.
2. Copy **all objects in the original E inventory**, including unmarked objects
   and their parents. Reserve destinations before rewriting references, retaining
   the complete physical closure. Marked objects alone are insufficient because
   later tracing must still read unvisited portions of the same E graph.
3. Make the copied records and control carriers durable. One main control seal
   jointly selects the replacement physical roots, the binding of the original
   logical E key to its replacement backing, and the retained paged-GC (PGC)
   checkpoint authority. These are one selected cohort, not independent root,
   E-binding, and progress decisions. The selected-capture reference denotes
   this selected control cohort without a self-referential seal hash.
4. Install the replacement backing and RAM references while execution remains
   stopped. Clear physical caches before retiring old generations; retain the
   logical marks, cursors, tracing epoch, and context. Then resume tracing the
   same E graph from its acknowledged frontier.
5. Carry the original E identity and binding through a second move and later
   control publications. A later PGC checkpoint can advance the frontier after
   a move. Recovery must select that newer acknowledged progress, rather than
   fall back to the older checkpoint anchored by the moving seal.

Moving this complete inventory does not identify garbage or prove that any
copied object is live. Unmarked objects are retained deliberately. Application
commits and concurrent mutators are excluded; relocation creates no new
application snapshot and changes no application object versions. The logical E
snapshot remains fixed even though its physical generation changes.

`StaleManifest` tests lost acknowledged checkpoint progress. The seal records
`anchorCursor`; tracing can subsequently advance and checkpoint. The fault
restores that older anchor on a crash. `ProgressRetained` requires the resumed
cursor to be at least the acknowledged cursor, detecting rollback even when
the PGC authority-present flag remains true. The final fault is enabled only
after a move (`selected > 0`). Its archived trace completes a move and retirement
with `selected = 1`, then traces and checkpoints cursor `<<1, 0, 0>>`. A crash
and recovery restore the moving seal's older zero anchor, violating
`ProgressRetained`. This witnesses loss of a newer PGC checkpoint after movement.
See the [archived stale-manifest trace](evidence/StaleManifest.tlc.log.gz).

## Explicit runtime boundary

Under `transaction-gc-offset-moving`, the explicit API is
[`Store::transaction_persistent_gc_relocate`](../../../../../crates/wasmtime/src/runtime/store/gc.rs).
Start an unfinished collection using `Store::transaction_persistent_gc` with a
slice limit, call the relocation API between bounded GC steps, then continue
with the usual GC API. Relocation first commits pending progress and performs
a synchronous move; it does not finish tracing or reopen application
transactions. The ordinary moving-GC path still moves after tracing completes.
The bounded slice limit does not bound the synchronous whole-inventory move.

The boundary requires quiescent checked native storage, one participating Store,
and no active transaction snapshots. It preserves the original logical E view
rather than recapturing current application state. The model's `Unfinished`
predicate expresses pending trace work; it does not independently verify a
runtime phase/completion flag or its decoder.

Relevant implementation points are the
[Store coordinator](../../../../../crates/wasmtime/src/runtime/store/transaction_direct_gc.rs),
[checkpoint and retained-trace state](../../../../../crates/wasmtime/src/runtime/transaction/state/direct_trace_rebind.rs),
and [durable trace binding](../../../../../crates/wasmtime/src/runtime/transaction/persist/direct_trace_rebind.rs).
The latter binds the original-cut digest, tracing view/epoch, exact context,
manifest anchor, and inventory digest. These links identify implementation
locations; the finite model is not evidence that all native recovery, decoder,
or integration tests pass. The [earlier whole-current-graph protocol](../README.md)
documents the separate completed-trace moving path.

## Frozen results

All **17 configured outcomes** matched in the final freeze: two safe cases,
14 intentional fault counterexamples, and one positive overlap-coverage witness.

| Safe configuration | Maximum crashes | Maximum moves | Distinct states |
| --- | ---: | ---: | ---: |
| [SafeNoCrashes](SafeNoCrashes.cfg) | 0 | 2 | 2,022 |
| [SafeCrashes2](SafeCrashes2.cfg) | 2 | 2 | 52,625 |

Both safe runs exhausted their queues and checked `TypeOK`, `EReadable`,
`GraphClosed`, `SemanticE`, `DurableBinding`, `ResumeInstalled`,
`ScalarPreserved`, `ProgressRetained`, and `PrefixSound`.

| Intentional fault | Expected violated invariant |
| --- | --- |
| `MarkedOnly` | `EReadable` |
| `ParentOmitted` | `GraphClosed` |
| `MissingBinding` | `DurableBinding` |
| `WrongEpoch` | `DurableBinding` |
| `DropCarry` | `DurableBinding` |
| `StaleCache` | `EReadable` |
| `EarlyRetire` | `EReadable` |
| `EarlyResume` | `ResumeInstalled` |
| `ChangedVersion` | `SemanticE` |
| `LostProgress` | `ProgressRetained` |
| `StaleManifest` | `ProgressRetained` |
| `WrongCursor` | `PrefixSound` |
| `ScalarRewrite` | `ScalarPreserved` |
| `EarlySeal` | `EReadable` |

All faults allow two moves; `StaleManifest` allows two crashes and the other
fault cases allow one. Exact configurations and expected outcomes are in
[checks.json](checks.json).

[CoverageOverlap](CoverageOverlap.cfg) uses `Fault = "None"` and intentionally
violates `NoOverlap`. Its final trace reaches `Seal` with cursor `<<1, 0, 0>>`,
marked set `{1, 2}`, and unfinished edge work. Thus movement seals **after
nonzero committed tracing progress and before tracing completion**. This is a
reachability witness, not a safe-case failure or a liveness guarantee. See the
[archived coverage trace](evidence/CoverageOverlap.tlc.log.gz).

The initial r3 run passed all 17 cases before Rust work began; its
[pre-runtime report](evidence/before-runtime/report.json),
[freeze manifest](evidence/before-runtime/freeze.json), compressed source inputs,
and logs are preserved separately under `evidence/before-runtime/`. The subsequent
r4/final freeze strengthened nonzero-progress overlap coverage and verified the
correct nested runner checkout boundary, `root.parents[4]`. Final-r2 further
restricts the stale-manifest fault to post-move states; this fault-witness
strengthening occurred after implementation began and does not change the safe
protocol or its state counts. The runner rejects output anywhere inside the
actual worktree before creating an evidence directory.

## Evidence and scope

The final run is `/tmp/wasmtime-overlap-e-model-final-r2`; durable source evidence is
archived here in [evidence/report.json](evidence/report.json),
[evidence/freeze.json](evidence/freeze.json), and one compressed TLC log per case.
The archive matches the final run's report and freeze. All 20 model/config/runner
input hashes match both the live source files and frozen inputs, the TLC jar
matches its recorded hash, and all 17 archived logs match their recorded SHA-256
hashes after decompression. The README is outside the frozen model input set.

The final model SHA-256 is
`09c419b1ab68cc581013d38c0199b6ce57ac76a206671171c29e183cda058446`;
the archived report SHA-256 is
`8ed0ac8512944059a0faf728f444e92992c13e6260bdf881027e52da9c15b118`.

The [runner](check.py) freezes inputs and the TLC jar, requires safe-case queue
exhaustion, and requires the exact expected invariant counterexample for each
negative/coverage case. For a fresh run, use an output directory outside the
checkout:

```sh
python3 experiments/transaction-components/direct-offsets/moving-epoch/overlap-e/check.py \
  --output-dir /absolute/path/outside-checkout/fresh-overlap-e-run \
  --jar /absolute/path/to/tla2tools.jar
```

The model has three logical objects, fixed cyclic edges, at most two move
attempts, and the configured finite crash bounds. Physical records and durable
selection are abstract; original-cut identity, context, and version semantics
are represented by fixed logical values and binding checks. There are no
application commits or active-snapshot interleavings. The model makes no
unbounded-state, eventual-completion, garbage-reclamation, pause-bound, media,
compiler, or Rust-correctness claim.
