# Moving persistent GC with direct offsets

Follow-up: [relocation during unfinished E tracing](2026-11-10-moving-during-e-tracing.md)
adds an explicit checkpoint/rebind step and moving control schema 7. The source
commits and frozen results below describe the preceding schema-6 implementation.

`transaction-gc-offset-moving` now selects an exclusive moving collector for
native transactional offset references. It implies `transaction-address-offset`.
Without the moving feature, offset GC retains its nonmoving GCIP1 strategy.
The object-table configuration retains its existing collector.

```sh
cargo build --offline --locked -p wasmtime --features transaction-gc-offset-moving
```

The implementation is in commit `8bfbbbff37`; the qualification runner is in
`f3879cc25c`. The model and its frozen evidence are in `ddc2239757`.

## What happens during collection

1. The common collector completes retained-E tracing and cleanup. Store
   attachment remains frozen across the handoff to moving collection.
2. With no active transaction, guest frame, or MVCC snapshot, reserve fresh
   locations for the complete current survivor graph. Copy records sequentially,
   rewriting every persistent edge through a temporary physical relocation map.
   Cycles and aliases keep their identities; scalars remain unchanged.
3. Append the complete replacement physical-root descriptors and transformation
   evidence to the main control log. One final main seal selects the graph and
   roots together. No ordinary root publication precedes that seal.
4. Verify the selected authority, install prepared RAM metadata and live roots,
   then retire old storage. A crash before the seal recovers the old graph; a
   crash after it recovers the new graph. Later checkpoints carry the provenance
   needed after original records and evidence have been reclaimed.

GC preserves logical IDs, application record versions, durable root publication
versions, and application commit counts. Ordinary application updates can advance
those versions. The native tests caught and fixed a shared-runtime bug in that
path: field-only COW updates must republish roots from the runtime's committed
root map, rather than a stale or empty Store-local mirror.

References remain generation-qualified storage offsets. Live payload reads use
those offsets directly. RAM object/directory metadata still supports identity,
permissions, concurrency control, and installation; it is not the address
resolver. The temporary relocation map disappears after collection. No persistent
address directory or forwarding chain is introduced.

## Model and runtime verification

The [expanded TLA+ model](../../experiments/transaction-components/direct-offsets/moving-epoch/README.md)
matched **18 expected outcomes**: both safe configurations exhausted their
queues, at 208 and 442 distinct states; all 16 intentional faults produced their
specified counterexamples. The historical-pin configuration exercises a broader
protocol than the implemented no-active-snapshot admission. This is finite model
evidence, not a proof of the Rust implementation or storage hardware.

All **13 qualification runs passed**, with unchanged frozen source inputs.
The moving rows are selected supported suites; the table rows are complete
library suites.

| Configuration/check | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| default-full-library | 2,073 | 0 | 17 |
| table-mvcc-full-library | 2,213 | 0 | 18 |
| offset-qualified-library | 103 | 0 | 1 |
| offset-mvcc-qualified-library | 108 | 0 | 1 |
| offset-native-file | 2 | 0 | 0 |
| offset-mvcc-native-file | 2 | 0 | 0 |
| environ-native-stack-maps | 3 | 0 | 0 |
| environ-offset-stack-maps | 7 | 0 | 0 |
| cranelift-offset-stack-maps | 3 | 0 | 0 |
| moving-sv-qualified-library | 162 | 0 | 2 |
| moving-sv-native-file | 2 | 0 | 0 |
| moving-mvcc-qualified-library | 169 | 0 | 2 |
| moving-mvcc-native-file | 2 | 0 | 0 |

Exact commands, input manifests, compressed logs, and development failures are
in the [evidence index](component-evidence/2026-11-10-moving-offset-gc/README.md).

Native moving tests cover cyclic structs and arrays, aliases and host table
slots, volatile-only incoming references, application COW between collections,
consecutive collections without application commits, two cold reopens, actual
retired-block reuse at a higher generation, and rejection of corrupted scalar
and edge records. Twelve subprocess crash cases cover before-seal, after-seal,
after-RAM-install, and retirement boundaries across first, later, and volatile-root
collections. The ignored child entry is invoked explicitly by the crash matrix.

Compiled-frame root adapters are tested separately. The public persistent-GC API
continues to require quiescent guest execution; this change does not enable
moving collection from inside an active Wasm frame.

Astra reviewed the finite model and the publication, recovery, and RAM-install
paths. The review identified an incorrect reliance on `Arc` wrapper identity;
preparation now authenticates the complete physical backing range while retaining
resident wrappers for installation. Native tests also exposed a preparation
batch blocking its own exclusion transfer; the batch now holds an authenticated
preparation pin instead of weakening the general exclusion check. The bounded
re-review found no outstanding blocker for the exclusive profile.

## Limits

The moving phase requires one checked native region and one attached Store. It
runs after retained-E readers are discharged; transactions do not interleave
with offset GC. It works with either single-version transactions or MVCC, with
MVCC rebased under its GC barrier before movement.

The final full-graph move is synchronous, uses graph-sized buffers, and falls
outside `max_slices`. No bounded pause or bounded-memory guarantee is claimed.
An uncertain publication or cleanup failure blocks execution until storage is
reopened. Moving builds use control schema 6, with no backward-compatibility
reader for older control formats. Native WasmGC algorithms are unchanged.

The full historical offset-suite failure ledger remains in the
[earlier integration report](2026-11-10-offset-addressing-integration.md#historical-offset-failure-ledger).
The selected offset/moving qualification does not claim that complete suite or
every logging/concurrency-policy combination passes.

## Item E: ParallelSnapshot under offset-moving

*Added 2026-11-20 (branch `feat/parallel-offset-moving-2026-11-20`). This
section lives here, not in the in-place MVCC design, because it concerns only
the Zero/offset moving epoch: in-place homes need object-table addressing and
never run the epoch (compatibility rule 2).*

### Why ParallelSnapshot was excluded

`ParallelSnapshot::AVAILABLE` was `cfg!(all(transaction-gc-parallel,
not(transaction-gc-offset-moving)))`, and its parallel tests were gated the
same way. There is no `compile_error!` or Cargo-level exclusion; the build
compiled the collector and refused it at `validate` ("persistent collector
ParallelSnapshot is unavailable in this build"). The exclusion predates any
analysis: the moving epoch was written for the retained collector before the
parallel collector existed, and the Store entry ran the epoch only on the
`RETAINED_GRAPH_ENTRY` path.

Reading the code shows that the moving epoch never consumes a collector's marks:

- Its control authority is bootstrapped before E capture
  (`bootstrap_direct_moving_control`), independent of the marker.
- At completion it copies the current survivor directory left by the shared
  closing, resident cleanup and reclamation (`prepare_direct_moving_collection`
  iterates `next_persistent_directory_candidate`), which both concurrent
  collectors share. The cycle (`paged_gc`, including the parallel trace and its
  joined workers) is dropped before the epoch's admission (`paged_gc.is_none()`).
- Without `transaction-gc-offset-moving`, `collect_retained_graph` is exactly
  `collect_paged_cycle`; `RETAINED_GRAPH_ENTRY` had no other effect.

So the completion epoch already works for any collector whose cycle finishes
through the shared closing. The real difference is the explicit unfinished-trace
relocation (`transaction_persistent_gc_relocate`, `TraceRebind`). The retained
marker's frontier is durable and stops between calls. The parallel marker's
frontier is volatile, and its worker threads keep reading E between calls
through cloned `RetainedGraphView`s. Those views hold the old physical E inventory.
A rebind that retires the old backing while a worker still reads it reads
retired, possibly reused, storage. That is the one new interleaving.

### Design

The moving epoch stays one shared path, statically dispatched over the
collector's facts. No ParallelSnapshot-specific branch in shared code:

1. **Store entry by fact.** `PersistentCollector::RETAINED_GRAPH_ENTRY` is
   removed. A provided fact `PersistentCollector::MOVING_EPOCH =
   AVAILABLE && OFFSET_RELOCATION && Addressing::GC_MOVING_EPOCH` selects the
   moving wrapper: relocation guard, pending-move resume, bootstrap before
   marking, then `collect_paged_cycle`, then the epoch on completion. Every
   other build calls `collect_paged_cycle` directly, which is what it did
   before.
2. **Volatile marker hand-off as a trait hook.** `CollectorTrace` (the
   state-module extension of `PersistentCollector`) gains a provided hook
   `quiesce_for_relocation(cycle) -> Result<()>`, empty by default. The shared
   relocation step calls it through `dispatch_collector!` before it takes
   moving admission, for both the completion epoch (no cycle is left, so it
   does nothing) and the unfinished-trace rebind. ParallelSnapshot's
   implementation joins the coordinator and its workers and keeps the completed
   mark set. Marks are logical object IDs; the rebind preserves IDs, versions
   and the logical E graph, so the joined marks stay valid on the replacement
   backing. No re-marking pass and no extra full-graph pass follow, and
   importing continues where it stopped (import is idempotent: a seen identity
   is not counted twice, and `finish_completed_import` checks
   `discovered == |marks|`). A worker error fails the relocation before any
   write. After the join, no clone of the old view exists. The rebind installs
   the replacement `retained_view` for any later trace.
3. **Durable rebind binding by fact.** `DirectTraceRebind::validate_shape`
   accepted only the retained collector's context marker. It now accepts a
   context whose collector marker names a collector with `OFFSET_RELOCATION`,
   with the other context bytes as strict as before. The carrier format
   (`GCTR0002`) is unchanged, and recovery still checks the carrier against
   the actual collector (`validate_collector`).
4. **Facts stated honestly.**
   - `ParallelSnapshot::AVAILABLE = cfg!(transaction-gc-parallel)`.
   - `ParallelSnapshot::OFFSET_RELOCATION = true`.
   - `MOVING` becomes a provided fact, `AVAILABLE && (object table ||
     (OFFSET_RELOCATION && GC_MOVING_EPOCH))`. It reproduces the old per-impl
     values for Reference and RetainedGraph, and makes ParallelSnapshot moving
     under offset-moving.
   - Manifest recovery format: ParallelSnapshot with relocating offsets gets
     the new code **8**. Codes 1-7 are unchanged; the old (ParallelSnapshot,
     offsets, relocation) tuple mapped to 5 but was never creatable. A store
     that may hold moving controls must not open in a non-moving offset build.
     RetainedGraph's 2/3 split works the same way.
5. **Rule 5.** `validate_reclamation` already reads `OFFSET_RELOCATION` and
   `GC_MOVING_EPOCH`. With the new fact, ParallelSnapshot is rejected for
   `NonMoving` under offset-moving exactly like RetainedGraph: its moving
   control is bootstrapped before marking, so no cycle can skip the epoch.
   The rule itself is unchanged.

### Interleavings

- *Workers still marking when relocation starts:* `quiesce_for_relocation`
  joins them before admission, checkpoint, copy, seal and retirement. Modelled
  with negative controls (below).
- *Mutator commits during parallel marking under offsets:* unchanged from the
  non-moving offset build. Workers read immutable E records. Commits append
  new physical versions and are captured by the shared F closing. The explicit
  rebind requires a non-interleaved cycle. The completion epoch requires no
  cycle and takes the MVCC GC barrier, so no commit overlaps any physical move.
- *Crash during the new step:* the hook writes nothing durable. Crash cuts of
  the rebind and epoch are the existing ones (before-seal, after-seal,
  after-RAM, during-retire). The ParallelSnapshot manifest of an unfinished
  cycle stays in the `Roots` phase with an unstarted cursor, which recovery
  already requires of completed-import collectors.

### Model

[`tests/transaction_gc_tla/parallel_offset_move`](../../tests/transaction_gc_tla/parallel_offset_move/README.md)
models a coordinator job whose workers read a physical backing generation,
idempotent import of logical marks, a crash that drops all volatile state, and
the copy, seal and retire steps of a move, both as an unfinished-trace rebind
and as the completion epoch with interleaved commits. TLC 2.19 (run locally)
matched **11 of 11 expected outcomes**. Three safe configurations exhausted
their state spaces (1,083, 2,029 and 649 distinct states). Five negative
controls produced their named violations: relocation without joining the
workers (`NoRetiredRead`); a restart on the pre-move view (`NoRetiredRead`);
importing a cancelled partial frontier (`MarksExact`); a commit between copy
and seal (`PublishedBacked`); and an F closing that drops objects published
during marking (`SurvivorsCoverLive`). Three reachability witnesses show that
kept marks finish their import on the new backing, that a restart after a
crash reads the new backing, and that an interleaved cycle ends in a
completion move.

### Runtime verification

Library suites (Genoa, tmpfs) after the change:

| Build | Passed | Failed | Note |
| --- | ---: | ---: | --- |
| default | 2,441 | 0 | |
| `transaction-mvcc` | 2,590 | 0 | |
| `transaction-address-offset` | 2,686 | 0 | |
| offsets + MVCC | 2,861 | 0 | |
| `transaction-gc-parallel` | 2,445 | 0 | |
| `transaction-logging-undo` + parallel | 2,449 | 0 | |
| `transaction-gc-offset-moving` | 2,718 | 4 | same 4 as base `c5d3538062` |
| offset-moving + parallel | 2,736 | 1 | base: 2,719 passed, same 1 failed |
| offset-moving + parallel + MVCC | 2,905 | 1 | same failure |

The failures that remain also fail at base:
`automatic_gc_pinned_source_defers_reclamation_then_completes` in every
offset-moving build, and three `cxl_failure_*` tests (`commit_previous_event19_reproducer`,
`production_commit_cold_recovery`, `production_gc_retirement_cold_recovery`)
in the moving build without the parallel feature (those three are compiled out
when `transaction-gc-parallel` is on). They are resolved in
[Offset-moving suite failures](#offset-moving-suite-failures-2026-11-20) below.

The new tests with ParallelSnapshot bound:

- The completed-cycle moving suite: graph, alias and host-table rewriting
  across two reopens; consecutive moves; retirement and reuse of the old
  chunks; a child reachable only through a volatile owner; the 12-cut crash
  matrix; and rejection of a corrupted record or edge.
- A rebind that waits for a held marker and keeps its marks. The relocation
  returns only after the marker is released. The marks survive the move,
  E is copied, and no re-marking pass follows.
- Refusal of a rebind on an interleaved trace, with no storage change.
- A rebind crash matrix (before-seal, after-seal, after-RAM, during-retire).
  Each cut recovers the same logical graph, then completes with the moving
  epoch.
- Rule 5 rejecting `NonMoving`.
- The interleaved held-worker tests, ungated and checked for the completion
  move.

The offset integration tests (`transaction_offset_forward_chain`,
`transaction_offset_mutator`, `-p wasmtime transaction_offset_refs`) pass
under offset-moving with and without `transaction-gc-parallel`. The parallel
forward-chain GC test, previously excluded, now runs. With MVCC added,
`native_wasm_cyclic_direct_graph_survives_updates_and_cold_recovery` fails
the same way at base.

### Performance

Measured with the gc-comparison driver on Genoa, on a real NVMe filesystem,
under concurrent load from other agents. Medians in ms (min-max). Raw rows and
scripts are in the
[evidence directory](component-evidence/2026-11-20-parallel-offset-moving/README.md).

Exclusive full cycle, N = 16,384 distinct nodes, 5 trials:

| Build / collector | GC API total | Mark (trace/import) | Moving epoch |
| --- | ---: | ---: | ---: |
| offset-moving, RetainedGraph (base) | 31,002 (27,872-31,745) | 22,129 | 4,997 |
| offset-moving, RetainedGraph (new) | 31,568 (27,852-47,984) | 23,555 | 4,763 |
| **offset-moving, ParallelSnapshot (new)** | **7,572 (7,440-8,378)** | **189** | **4,781** |
| offsets, ParallelSnapshot (new; reference) | 2,626 (1,866-4,324) | 157 | 0 |
| offsets, ParallelSnapshot, 10-trial A/B: base | 1,909 (1,539-2,959) | 144 | 0 |
| offsets, ParallelSnapshot, 10-trial A/B: new | 1,656 (1,542-5,694) | 148 | 0 |
| offsets, RetainedGraph base / new | 22,788 / 22,463 | 21,204 / 20,863 | 0 |
| table, ParallelSnapshot base / new | 35,289 / 36,009 | 93 / 90 | 0 |
| table, RetainedGraph base / new | 56,645 / 57,415 | 22,098 / 21,288 | 0 |

Under offset-moving, ParallelSnapshot completes a cycle 4.2x faster than
RetainedGraph. Its marking stays parallel (0.19 s against 23.6 s), and
marking is not serialized behind the relocation. The moving epoch is the
same shared step for both collectors (about 4.8 s for 16,385 objects). Over
plain offsets, the only added cost is the epoch plus its bootstrap, not a
second marking pass. The non-moving offset and object-table paths match base
within noise. Their code path is unchanged: `MOVING_EPOCH` is false, so the
Store calls `collect_paged_cycle` as before.

Interleaved (`natural`, mutating), N = 4,096, 5 trials:

| Build / collector | GC API total | Moving epoch | Commits during GC | Max unavailable window |
| --- | ---: | ---: | ---: | ---: |
| offset-moving, RetainedGraph (base / new) | 2,695 / 2,675 | 1,794 / 1,786 | 64 / 64 | 2,240 / 2,240 |
| offset-moving, ParallelSnapshot (new) | 2,171 | 1,375 | 38 | 1,878 |
| offsets, ParallelSnapshot (base / new) | 484 / 553 | 0 | 39 / 38 | 476 / 536 |

Commits overlap parallel marking under offset-moving as they do without
movement (38 of 64). The longest application-unavailable window is the
synchronous moving epoch, which falls outside `max_slices`. That limit is
unchanged.

### Limits

All limits of the moving epoch above still hold: one native region, one
attached Store, a synchronous full-graph move outside `max_slices`, and no
active transaction or MVCC snapshot during the move. An explicit rebind of a
ParallelSnapshot trace waits for the running markers to finish (it does not
cancel them), so that call's latency includes the rest of the parallel mark.

## Offset-moving suite failures (2026-11-20)

*Branch `fix/offset-moving-suite-2026-11-20`, from `41118b7ea4`.* The
`transaction-gc-offset-moving` builds were never in the routine suite rows.
Four library tests failed in them, all failing at base `c5d3538062` as well.
Bisect points were built on Genoa from `git archive` of each commit, with the
four tests filtered:

| Commit | Pinned-source test | Three `cxl_failure_*` tests |
| --- | --- | --- |
| `b85d8fd381` (Nov 11) | pass | not yet present |
| `258c3cbcd9`, `659b76fab4`, `41c7db80d1` | pass | not yet present |
| `15aac94081` (Nov 13, adds the cxl tests) | fail | fail |
| `0b95aeabba` (Nov 14), `41118b7ea4` | fail | fail (same messages) |

Tmpfs and a disk directory give the same results, so the cxl tests do not
depend on tmpfs.

### 1. Commit cut before the first log entry (runtime bug)

`cxl_failure_production_commit_cold_recovery` (cut 14 After) and
`cxl_failure_commit_previous_event19_reproducer` failed in the reopened
Store's collection with "checkpoint changes a physical direct member", raised
in `prepare_normalized_checkpoint`, called from the moving publication.

Event 19 is the flush of the descriptor of the commit's first log block. The
update's object bodies are durable, its log has no entry. Recovery registers
the publication as Aborted (stream 536870913, txid 10001, one member). The
moving bundle then abandons the dead stream. Its endpoint's transaction floor
counts only logged transactions (`next_txid = 1`), so
`checkpoint_covers_publication` reports the publication as uncovered. Its
data floor (`next_object_data_sequence = 1`) does cover the bodies. The
nonmoving checkpoint keeps uncovered members, which is required: an aborted
member can still route old aliases (`chunk_has_live_direct_member`). The
normalized checkpoint changes the physical topology, so exact preservation
fails, and it used to accept the fresh registry only with no uncovered
publication at all. Every later moving collection failed the same way, so a
store that recovered from such a cut could never be collected again.

Fix (`4dc0e70282`): the normalized checkpoint also accepts uncovered
publications that are Aborted and discharged by the selected bundle. The
discharge predicate is supplied by the region runtime: the bundle abandons the
publication's stream (`checkpoint_abandons_stream`). An abandoned stream has no
writer, its data floors come from its complete physical inventory, and the
move's retirement retires every body below them. After normalization every
alias names a copy, so nothing names the dropped publication. Pending,
committed or undischarged aborted publications still refuse the move. The
nonmoving checkpoint is unchanged. The check runs once per moving checkpoint,
not on any commit or read path.

### 2. Pinned-source test (test assumption)

`automatic_gc_pinned_source_defers_reclamation_then_completes` exceeded its
productive maintenance limit in phase `reclaim` with no pending move
completion. `b85d8fd381` made the moving build count a pinned hold only while
the moving epoch's retirement is pending. `15aac94081` then changed the
offset fixture from `write` (same identity) to `replace_root` (detached
graph), to give the nonmoving offset build a retirement candidate. With a dead
old chunk, the cycle's own control retirement retires it, so the lease blocks
that step before any move, and the moving condition never holds. The runtime
behaves correctly in both stages.

Fix (`67954b38ee`): the moving build keeps `write`. The old record is then a
forwarding anchor, which the cycle's reclamation keeps and only the moving
epoch retires after rewriting every alias. The lease therefore holds the
epoch's retirement, the moving-only path.

### 3. GC cut profile (test assumption)

`cxl_failure_production_gc_retirement_cold_recovery` failed at cut 1 with
"cannot restore with live mapped aliases". The in-process profile claims only
cuts that leave no mapping alive after the Store drops. A cut inside a capture
preparation leaves the preparation unresolved, and `NativeExclusion` keeps a
strong registry pin to its mapping by design. The test already excludes these
middle cuts. It assumes the first two and last two events fall outside a
capture. Under offset-moving, a store's first collection bootstraps the moving
control (`bootstrap_direct_moving_control`), a capture, before marking. A
sweep of all 202 x 2 cuts on the unchanged fixture:

| Events (phase) | Cuts | Outcome |
| --- | ---: | --- |
| 1-28, bootstrap capture | 56 | alias kept |
| paged marking | 52 | claimable |
| post-mark (capture, finalize, retire) | 96 / 32 | alias kept / claimable |
| moving publication | 96 / 44 | alias kept / claimable |
| final retirement | 8 | claimable |

Fix (`bf8a79fd93`): under offset-moving the seeding Store runs one collection
before the prune that creates the garbage. The profiled collection is then a
steady-state cycle (206 events) that still retires real chunks and then runs
the moving epoch. Cuts inside the bootstrap belong to the same
process-isolated class as the middle cuts. The test now takes about 6 minutes
on Genoa, because each of its nine runs also moves the seeded graph once.

### Limits

- The dropped aborted publication is tested through completed retirement and
  two cold reopens. A crash between the moving seal and the retirement of
  that stream's bodies is not in the in-process profile. Recovery then reads
  the bodies under a bundle that abandons their stream.
- Cuts inside capture preparations, including the moving bootstrap, are still
  claimed only by process-isolated tests.

### Integration test under MVCC

`transaction_offset_refs::native_wasm_cyclic_direct_graph_survives_updates_and_cold_recovery`
failed under every MVCC offset row ("live operand was not rewritten at
commit", left `0x20001e`, right `0x30001e`), the same failure and words as
fixed on `fix/freeze-fixes-3-2026-11-20` in `2f55c8040d` (a test that encoded
a single-version alias property). That commit is cherry-picked here, not
duplicated.

### Verification

Genoa, tmpfs, final tree (`-j 32` per row, rows run concurrently):

| Build | Library suite | Root offset tests | `-p wasmtime` offset tests |
| --- | --- | --- | --- |
| default | 2,447 / 0 | - | - |
| `transaction-address-offset` | 2,693 / 0 | 8+4 / 0 | 2+36 / 0 |
| offsets + MVCC | 2,868 / 0 | 10+5 / 0 | 2+39 / 0 |
| `transaction-gc-offset-moving` | 2,729 / 0 | 8+4 / 0 | 2+36 / 0 |
| offset-moving + MVCC | not run | 10+5 / 0 | 2+39 / 0 |
| offset-moving + parallel | 2,744 / 0 | 9+4 / 0 | 2+36 / 0 |
| offset-moving + parallel + MVCC | 2,913 / 0 | 11+5 / 0 | 2+39 / 0 |

Passed / failed. Root tests are `transaction_offset_forward_chain` +
`transaction_offset_mutator`; `-p wasmtime` tests are
`transaction_offset_refs` + `transaction_persistence`. The library warning
count of the offset-moving build is unchanged (70 before and after), and no
warning points into the changed code.
