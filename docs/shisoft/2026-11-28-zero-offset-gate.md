# Zero on offsets: per-object publication gates

Date: 2026-11-28. Branch `feat/zero-offset-gate-2026-11-28`, worktree
`.worktrees/zero-offset-gate-2026-11-28`, started from the main line
`9dbf63673c` and rebased onto `783d4572e9` (sharded MVCC domains and the
Undo/Redo fairness changes in between); the final measurements compare
against `783d4572e9`. The user decided (2026-11-28) to
implement the per-object publication gate that
`2026-11-28-offset-scaling.md` section 5 modelled, before the code freeze,
correctness first.

Paths are relative to `crates/wasmtime/src/runtime/` unless they start with
`crates/` or `docs/`.

## 1. Summary

- **Gate.** The direct-chain publication gate is now a reader-writer pair.
  A `NativeGraph` commit that only appends versions to existing objects'
  chains takes it *shared* plus one gate per written object (sharded table,
  ascending object order); commits on disjoint objects publish in parallel.
  Every other chain publication (a birth, a relocation of local handles, a
  root/global/table change) takes it *exclusively*, as before. Both forms keep
  a user region permit, so persistent GC, moving GC, checkpoint and recovery
  installation still exclude every holder.
- **Timestamps.** Single-version chain timestamps come from a reserving clock
  (`DirectChain::reserve_timestamp`) instead of `floor + 1`. The MVCC
  coordinator keeps a set of outstanding reservations instead of one;
  reservations no longer wait for each other, publications wait for every
  smaller outstanding reservation and set the record and the visible
  timestamp together, so a snapshot sees exactly a decided prefix. Aborted
  values are burned. Recovery restarts both clocks at the greatest durable
  committed timestamp.
- **Reference tails.** The word a new record stores for an object it does not
  write stops before the first pending member of that object's chain
  (`DirectAddressSpace::tail_before_pending`).
- **Model.** `WriteSetChain.tla` (15 configurations, rerun, all as before) and
  a new `GateProtocol.tla` (17 configurations, all as expected) for what the
  first model left out: the exclusive parent and births, the object
  directory, ordered publication as implemented, recovery of the clock from
  the durable floor with rule B, and retention/moving GC with exclusive
  maintenance admission. One mutant per new invariant.
- **Numbers** (section 6, against `783d4572e9`): single-version Zero at 8
  workers 51,147 against 3,968 commits/s (4.17x the 1-worker throughput,
  base 0.32x); MVCC Zero 41,109 against 3,719 (4.04x, base 0.32x); Undo/Redo
  unchanged. The first A/B failed the 3 % bar on the 6 MVCC cases (+3.5 to
  +11.4 %), traced to codegen partitioning and addressed; the final A/B had
  not finished (section 8).
- **Also fixed:** the 16-worker failure (section 4b: a failed batch
  reservation quarantined the region) and matrix finding F1 (a log block
  per Zero offset commit, section 8).
- **Open:** matrix finding F3 (MVCC offset Zero audits see one side of a
  transfer; on the main line too; section 8).
- **Tests:** section 7.

## 2. What the global gate protected, and how each is kept

Read from `state/direct_refs.rs`, `region_runtime.rs`, `direct_chain.rs`,
`persist/direct_address.rs`, `mvcc/coordinator.rs`,
`region_runtime/recovered_install.rs`, `region_runtime/control_authority.rs`,
`region_runtime/direct_chain_install.rs`, `vm/libcalls/mvcc_commit.rs`.

| # | Protected by the global gate | Kept under per-object gates by |
| --- | --- | --- |
| 1 | Physical tail of a written object and its forward-cell install (`prepare_direct_chain_plan`, `install_direct_chain_members`: `previous.successor() == 0`) | The written object's gate, held from admission to the end of the commit; the tail is chosen under it (`prepare_direct_chain_plan` refuses a written object outside the gated set). The registry still rechecks the predecessor against the object's tail ordinal under its mutex (`register_object_members`). |
| 2 | Chain timestamps: single-version `floor + 1` (not reserved); MVCC one outstanding reservation | Reserving clocks (section 3.2); reserved under the written objects' gates, so writers of one object reserve in chain order. |
| 3 | Registry births and ordinals (`register_object_members`, `forget_aborted_births`) | Births take the exclusive gate (no chain base: `direct_commit_gate_objects` is `None`). Ordinals are per object and checked under the registry mutex; `merge_object` sees the previous writer's outcome decided, because a writer releases its object gate only after its decision (the guard lives to the end of the commit, past `after_commit_lp`/`publish` or `abort_outcome`). |
| 4 | Reference tails (`plan.existing`) always decided | `tail_before_pending` for every object the batch does not write (section 3.3). |
| 5 | Local-handle relocation (`begin_direct_reference_relocation`: exactly one attached Store, one relocation at a time, errors instead of waiting) | Relocating commits take the exclusive gate (`rewrites_local_handles` ⇒ no per-object set). |
| 6 | Roots, globals, tables (`prepare_direct_workspace_roots`, root delta) | Commits with a root delta or staged globals/table elements take the exclusive gate; `validate` refuses a per-object commit that gained a root, global or table publication before any durable effect. |
| 7 | GC barriers: persistent GC (`begin_persistent_gc`), moving GC, checkpoint install (`commit_with_native`), recovery install (`commit_with_local`, `quarantine_direct_chain_recovery`) all require `user_commits() == 0` | Every per-object holder keeps its `UserTransactionRegionPermit` in the guard, exactly as the exclusive guard does. Recovery installation additionally requires no shared holder (`direct_chain_shared_holders == 0`). |
| 8 | Quarantine: an uncertain owner keeps the gate closed until recovery (`retain_quarantined_direct_commit_admission`) | The retained guard keeps its object gates and shared hold; `quarantine_direct_chain_publications` sets the recovery latch under the GC-state mutex and in the gate table's mirror, waking every exclusive, shared-entry and object-gate waiter with an error; user admission closes. |
| 9 | Recovery ordering of chain timestamps | Recovery rebuilds the registry and both clocks from the durable floor (section 4). |
| 10 | Retention (GC keeps what aliases and snapshots need) | GC runs with no holder (row 7); reference tails name only decided members (row 4), which the GC capture and recovery both know. |

Not protected by the gate before, and unchanged: readers (never gated),
in-place and no-graph commits (no gate since `2026-11-28-offset-scaling.md`
fix 1), storage allocation of direct record batches (the commit handle,
offset-scaling fix 4), byte access (stripes).

## 3. Design

### 3.1 Gates (`region_runtime/direct_object_gates.rs`)

- `DirectObjectGates`: 64 shards (Fibonacci hash of the object index), each a
  mutex over the held objects and a condition variable; a recovery mirror flag.
- Shared entry (`begin_direct_object_publication`): user permit; under the
  GC-state mutex wait while the exclusive gate is held or an exclusive owner
  waits (writer preference: exclusive owners are not starved), then count a
  shared holder; release the mutex; take each object gate in ascending order.
  A failure after the shared entry releases what was taken (the guard is
  built first).
- Exclusive (`begin_direct_chain_publication`): register as waiting, wait
  until neither an exclusive owner nor any shared holder remains.
- `DirectChainPublicationGuard { objects: Option<Vec<ObjectId>> }`: `None` is
  exclusive. Drop releases the object gates, then the shared hold (waking
  exclusive waiters at zero).
- Classification (`PreparedDirectCommit::gate_objects`,
  `TransactionState::direct_commit_gate_objects`): `NativeGraph`, not
  rewriting local handles, every staged object has a chain base (an existing
  committed record: an append, never a birth), no transaction-local, escaped
  or promoted object, no root delta, no staged global or table element.
  Rechecked in `validate_pending` (same set) and `validate` (no root, global
  or table publication; every object publication gated) before any durable
  effect; `prepare_direct_chain_plan` refuses a written object outside the
  set.

Lock order: GC-state mutex (released before the shards), then shards in
ascending object order. A holder takes all its gates before certification and
timestamp reservation and never waits for a gate again; gate waits are a
subset of the old global-gate waits plus ordered gate-gate waits, so no cycle
forms.

### 3.2 Timestamps

Single-version (`direct_chain.rs`): `ChainState::issued`, the last reserved
timestamp; `reserve_timestamp` returns `max(issued, floor) + 1` and records it.
`observe_timestamp` (the floor) stays a max over committed timestamps, so
out-of-order commits keep the greatest. A live checkpoint install keeps the
greater clock; a recovered install restarts it (the prepared state's clock is
0, so the next value is `floor + 1`).

MVCC (`mvcc/coordinator.rs`): `CoordinatorState { issued, reserved: BTreeSet }`
replace `reserved_timestamp: Option`.

- `reserve_timestamp`: admission check, `issued + 1`, insert. No wait.
- `publish`: with no reservation and none outstanding, the next timestamp at
  once (the object table's only case, unchanged in effect); otherwise reserve
  if needed and wait until no smaller reservation is outstanding; then commit
  the record and set `visible_timestamp` under the coordinator mutex, remove
  the reservation and wake waiters.
- `abort`/drop: remove the reservation (burned) and wake waiters.
- Invariant: every outstanding reservation is above `visible_timestamp`
  (reserved values are `issued + 1 > visible`; a publication sets `visible`
  to the smallest outstanding value). So `visible` passes only decided
  prefixes, and a snapshot at `visible` never changes.
- Waiting for smaller reservations cannot deadlock: every reservation is taken
  after commit admission and certification, so its owner waits for nothing a
  later publisher holds (gates of other objects, certification permits of
  other granules). Quarantine wakes every waiter with an error and keeps the
  uncertain owner's reservation.

### 3.3 Reference tails (`persist/direct_address.rs`)

`tail_before_pending` walks like `tail` and stops before the first member
whose publication is registered and pending. A member is registered before
its forward cell is installed, so a reachable member always has an outcome.
A pending member decided right after the check is merely skipped (the stop
point is a decided member; readers walk on). It is a separate cold walk and
does not shorten forward cells (an optimization `tail` keeps); `tail` itself
is unchanged byte for byte (section 6, the A/B).

## 4. Recovery

Nothing durable changed: records carry their chain timestamp and predecessor
word as before, and the commit LP decides. What changed is RAM only, so
recovery must not trust the old process's clocks:

- Single-version: recovery builds a fresh registry
  (`prepare_recovered_state(floor)`, floor = the greatest durable committed
  member timestamp); its clock starts at 0, so the next reservation is
  `floor + 1`, above every committed timestamp.
- MVCC: `PreparedRecoveredCoordinatorInstall::install` sets
  `visible = baseline = issued = floor`; `restore_timestamp_floor` raises
  `issued` with `visible`. Both refuse while a reservation is outstanding.
- Out-of-order durable decisions are possible now (a larger timestamp's LP
  durable while a smaller reservation is undecided). Recovery decides each by
  its LP; the smaller one is aborted if its LP is missing; no snapshot of the
  old process saw the larger one (ordered publication), and the recovered
  watermark is the durable floor.
- Aborted durable bodies may carry a timestamp a later commit reuses after
  recovery (values above the floor are reissued). As before this change,
  identity is the publication key, aborted members are never visible, and
  `UniqueStamps` concerns committed members only.

Every-cut test: `zero_offset_gate_tests::chain_timestamps_restart_above_the_durable_floor_under_every_cut`.

## 4b. The 16-worker failure (fixed here; not caused by the gate)

Reported by the MVCC-domains round: on the main line `mvcc.offset.zero`
object commits failed at 16 workers with "direct publication requires
storage recovery". Reproduced on Optane with the profile harness at 16
workers and 2,000 commits per worker, base and fix alike
(`evidence/repro16/`): "transactional DAX PMEM block region is out of
contiguous chunks; durable publication outcome requires recovery, rollback
not attempted". The profile runs no persistent GC on a fixed log (4,096
blocks by default) and Zero appends a fresh chunk per commit, so 16 workers
fill the log; 8 workers do not.

Cause: `settle_direct_publication` quarantined the publication on **any**
error of a direct record batch. That is right once a record body may have
reached storage: its predecessor word names the object's current tail, and
a retry would write a second body with the same predecessor, a fork that
recovery rejects. But a failed *reservation* (`prepare_direct_records`)
writes no record (an abandoned reservation leaves only empty framed chunks,
which consume their stream sequences), so nothing can fork. The quarantine
then closed the region: other workers' commits failed at admission, and
even durably committed ones failed completion ("MVCC publication recovery
required").

Fix (`persist.rs`, `state/direct_refs.rs`): the reservation error carries the
context `DirectBatchNotWritten`; `settle_direct_publication` lets such a
commit abort like any commit that failed before its durable step (the chain
plan registered nothing; the abort releases the timestamp reservation, and
under MVCC the coordinator reservation). Any later batch failure still
quarantines. The per-object gate did not cause this and does not remove it
(the fix tree failed the same way before this change).

Regression test `zero_offset_gate_tests::sixteen_workers_never_push_the_region_into_recovery`
(every offset build): 16 workers commit on disjoint objects until a
2,048-block file-backed log is full. With the fix (SV and MVCC): about
2,000 commits acknowledged, 534 failed with "no record of the direct batch
was written: ... out of contiguous chunks", none required recovery; after a
persistent GC every acknowledged count is visible and survives a reopen.
Without the fix (the same tree, the abort arm removed, `suites-fixrn/`):
297 begins refused with "durable publication outcome requires recovery", 7
durably committed transactions failed completion, test failed.

## 5. Model mapping

Models: `docs/shisoft/offset-forward-chain-model/write-set/WriteSetChain.tla`
(`run_write_set.py`) and `GateProtocol.tla` (`run_gate_protocol.py`, configs
`gp_*.cfg`). TLC 2.19, run locally.

| Model | Code |
| --- | --- |
| `Stage` | transaction execution and staging; `observed` is the footprint the concurrency policy certifies |
| `Prepare`: take gates | `PreparedDirectCommit::acquire` → `begin_direct_object_publication` (per object, shared parent) or `begin_direct_chain_publication` (`Exclusive(t)`: `direct_commit_gate_objects` = `None`) |
| `Prepare`: footprint validation | certification (`acquire_mvcc_certification`: `latest_object_timestamp ≤ snapshot`; single-version locks or optimistic validation) |
| `Prepare`: `src[o]`, tails | chain bases from the directory (`prepare_direct_commit`); `prepare_direct_chain_plan`: `tail` for written objects, `tail_before_pending` (`RefTail`) for referenced ones |
| `Prepare`: `Reserve` | `DirectChain::reserve_timestamp` (single-version), `PendingCommitRegistration::reserve_timestamp` (MVCC, `stage_native_commit_history`) |
| `Reject` | conflict abort; "unpublished direct edge target" |
| `PersistBody` | the direct record batch (`StreamPublisher::with_direct_chain`) |
| `Install` | `install_direct_chain_members`: `register_object_members`, then `install_successor` |
| `Seal` | the commit LP (`publish_transaction_commit_authority`) |
| `Publish` (GateProtocol: ordered) | single-version `commit_owned_direct_chain_after_lp` + `finish_direct_chain_outcome` (`observe_timestamp`); MVCC `PendingCommitRegistration::publish` (`lock_for_publication`); directory update after the decision (`install_committed_mapped_object_publications`); `Release` = guard drop |
| `Abort` | `abort_direct_chain_outcome`: coordinator abort (burns the reservation), `forget_aborted_births` (rule B in process) |
| `Advance` (WriteSetChain) | folded into the ordered `publish` |
| `Collect` | persistent GC, moving GC, checkpoint install, all with `user_commits() == 0`; normalization rewrites aliases (`prepare_normalized_checkpoint`) |
| `Crash`/`Recover` | reopen: `direct_chain_recovery`, `prepare_recovered_state(floor)` with rule B, coordinator recovered install |

| Invariant | Mutant (config) | Implementation | Tests |
| --- | --- | --- | --- |
| `GateExclusive` | — | `DirectObjectGates` | `direct_object_gate_tests::an_overlapping_write_set_waits_for_the_shared_object`, `overlapping_write_sets_never_share_a_gate_or_deadlock` |
| `NoFork`, `Ancestry` | `bad_fork` (tail before the gate) | tail under the gate; written ⊆ gated | recovery's fork check on every reopen of the stress tests |
| `UniqueStamps` | `bad_floor_plus_one` | reserving clocks | `reserved_chain_timestamps_are_unique_before_any_commit`, `concurrent_chain_reservations_are_unique`, `several_reservations_are_outstanding_and_distinct`, `an_aborted_reservation_is_never_reissued`, stress tests |
| `ChainOrder` | — | reservation under the gate | stress tests (`assert_chain_timestamps`) |
| `ReadAgreement`, `SnapshotStable` | `bad_watermark_max`, `gp_bad_unordered_publish` | ordered `publish` | `publication_waits_for_every_smaller_reservation`, `snapshots_see_only_decided_prefixes_under_concurrent_publication`, `competing_reservations_coexist_and_publish_in_order` |
| `RefDecided` | `bad_ref_pending` | `tail_before_pending` | `collective::tests::a_reference_tail_stops_before_a_pending_member`, `a_reference_tail_of_a_decided_chain_is_its_tail` |
| `ExclusiveAlone`, `BirthAlone` (new) | `gp_bad_birth_shared` | exclusive parent | `the_exclusive_gate_excludes_per_object_holders_both_ways`, `in_place_offset_tests::a_home_only_commit_takes_no_publication_gate` (a promotion waits) |
| `PendingAboveWatermark` (new) | `gp_bad_clock_from_visible` | recovered clock = durable floor | `chain_timestamps_restart_above_the_durable_floor_under_every_cut`, `the_chain_clock_restarts_at_the_recovered_floor_and_survives_checkpoints`, coordinator recovery tests |
| `RefResolvable` (new) | `gp_bad_collect_with_holders`, `gp_bad_dir_pending` | GC needs `user_commits() == 0`; directory updated after decision | `quarantine_cancels_object_gate_waiters_and_retains_the_owner`; existing GC admission tests |

Findings of the new model:

- With the directory updated only after a decision, a concurrent commit can
  never reference a pending birth, so births need no exclusive gate for the
  chain invariants (`gp_safe_birth_shared_chain`,
  `gp_safe_birth_free_shared_chain`: `ChainSafety` holds with shared births).
  The exclusive gate for births is kept for what the model does not cover:
  local-handle relocation (one relocation slot, one attached Store) and root
  changes. If the directory named a birth before its decision, a reference to
  it would dangle after rule B (`gp_bad_dir_pending`).
- Restarting the clock from the old RAM watermark instead of the durable
  floor hands out a value at or below the recovered watermark
  (`gp_bad_clock_from_visible`).
- A GC that ran beside gate holders would leave a holder's reference tail
  naming a collected member (`gp_bad_collect_with_holders`).
- Ordered publication makes every snapshot a decided prefix; without the wait
  a later-committing smaller timestamp changes a passed snapshot
  (`gp_bad_unordered_publish`).

## 6. Numbers

Evidence on Selene: `/mnt/nvme-scratch/shisoft/zero-gate-20261128/evidence/`
(`COMMIT`). Final runs: fix `79ca630744` (tree `fixq`) against the main line
`783d4572e9` (tree `baseq`), both verified file by file against git
(`fixq-head.check`, `baseq.sha256`). Scripts copied from the offset agent
with paths renamed (`zg-*.sh`, `zg-sweep-an.py`, `zg-summ.py`,
`zg-ab-*.{sh,py}`; local copies in `~/.cache/wasmtime-zero-gate-20261128/`).
The branch was rebased twice while the evidence ran (main line `9dbf63673c`
→ `ec24bbd4c6`, the sharded MVCC domains → `783d4572e9`, the Undo/Redo
fairness changes); the first full sweep and wait profile (fix `d4fbdfb81c`
against `9dbf63673c`, `evidence/sweep/`, `sweep.txt`, `diag/`) agree with
the final ones within their CIs and are kept as evidence only.

### Worker sweeps

`logging_cost_object_commit_profile` (one object per commit, disjoint
objects, 400 commits after 100 warm-up per worker), release lib test
binaries of base and fix (`zg-build.sh`), Optane fsdax, node 0, probe and wait
timers off. 5 repetitions, each one timing-guard batch; within a repetition
each (cell, workers) pair runs base and fix back to back, order alternating
with the repetition, cells rotated (`zg-sweep.sh`, `evidence/sweep-q/`,
`sweep-q.txt`; 300 runs, all rc=0). Latency: median over repetitions of the
mean over workers of the per-commit mean. Paired %: median over repetitions
of fix/base, bootstrap 95 % CI. Throughput: sum over workers of 1/wall-time
per commit; scaling: its median at *w* workers over its median at 1 worker,
bootstrap 95 % CI.

| cell | workers | base µs | fix µs | paired % [95% CI] | base commits/s | fix commits/s | base scaling [CI] | fix scaling [CI] |
| --- | ---: | ---: | ---: | --- | ---: | ---: | --- | --- |
| sv.offset.zero | 1 | 77.3 | 77.8 | +1.5 [-36.2, +6.2] | 12360 | 12260 | 1.00 [0.66, 1.53] | 1.00 [0.92, 1.09] |
| sv.offset.zero | 2 | 201.3 | 90.4 | -55.1 [-69.5, -52.0] | 9678 | 21178 | 0.78 [0.56, 1.19] | 1.73 [1.48, 1.87] |
| sv.offset.zero | 4 | 1004.4 | 100.4 | -90.0 [-90.1, -88.7] | 3930 | 38260 | 0.32 [0.31, 0.49] | 3.12 [2.90, 3.36] |
| sv.offset.zero | 8 | 2003.8 | 152.7 | -92.4 [-92.6, -92.2] | 3968 | 51147 | 0.32 [0.32, 0.49] | 4.17 [3.94, 4.49] |
| sv.offset.zero | 16 | 3980.8 | 337.4 | -91.5 [-91.8, -91.0] | 4076 | 46830 | 0.33 [0.32, 0.50] | 3.82 [3.65, 4.11] |
| mvcc.offset.zero | 1 | 82.1 | 93.2 | +13.6 [-6.0, +56.0] | 11577 | 10188 | 1.00 [0.92, 1.08] | 1.00 [0.73, 1.37] |
| mvcc.offset.zero | 2 | 239.4 | 102.3 | -57.8 [-66.2, -43.7] | 8116 | 18601 | 0.70 [0.55, 0.80] | 1.83 [1.59, 2.50] |
| mvcc.offset.zero | 4 | 1067.7 | 118.9 | -88.9 [-89.5, -88.0] | 3692 | 32186 | 0.32 [0.32, 0.35] | 3.16 [2.81, 4.33] |
| mvcc.offset.zero | 8 | 2136.6 | 187.5 | -91.2 [-91.6, -90.6] | 3719 | 41109 | 0.32 [0.32, 0.35] | 4.04 [3.58, 5.53] |
| mvcc.offset.zero | 16 | 4344.9 | 479.4 | -88.9 [-91.2, -86.6] | 3686 | 32382 | 0.32 [0.31, 0.39] | 3.18 [2.82, 4.36] |
| sv.offset.undo | 1 | 44.8 | 44.2 | +13.1 [-15.9, +33.0] | 20209 | 20482 | 1.00 [0.85, 1.18] | 1.00 [0.87, 1.15] |
| sv.offset.undo | 2 | 53.9 | 44.1 | -2.8 [-25.5, +12.4] | 34283 | 41007 | 1.70 [1.41, 2.04] | 2.00 [1.55, 2.30] |
| sv.offset.undo | 4 | 61.4 | 49.4 | -14.1 [-25.0, +23.0] | 62870 | 75172 | 3.11 [2.62, 3.88] | 3.67 [3.30, 4.34] |
| sv.offset.undo | 8 | 55.9 | 56.7 | -0.1 [-5.4, +1.6] | 128249 | 126705 | 6.35 [5.31, 7.23] | 6.19 [6.00, 7.26] |
| sv.offset.undo | 16 | 101.4 | 98.4 | +0.4 [-5.4, +6.3] | 145446 | 149386 | 7.20 [6.09, 8.20] | 7.29 [6.61, 8.50] |
| sv.offset.redo | 1 | 52.0 | 39.9 | -19.8 [-26.2, +4.1] | 17454 | 22721 | 1.00 [0.75, 1.33] | 1.00 [0.95, 1.05] |
| sv.offset.redo | 2 | 47.0 | 45.3 | -4.1 [-6.7, +23.1] | 38631 | 39936 | 2.21 [1.68, 2.30] | 1.76 [1.48, 1.85] |
| sv.offset.redo | 4 | 63.7 | 58.2 | -8.2 [-23.8, +4.3] | 61038 | 62196 | 3.50 [2.65, 3.73] | 2.74 [2.65, 3.27] |
| sv.offset.redo | 8 | 57.0 | 59.0 | +3.1 [-1.6, +9.7] | 127370 | 121695 | 7.30 [5.33, 7.49] | 5.36 [5.10, 5.62] |
| sv.offset.redo | 16 | 95.7 | 98.5 | +2.3 [-0.2, +5.0] | 152467 | 148340 | 8.74 [6.63, 8.94] | 6.53 [6.33, 6.83] |
| mvcc.offset.undo | 1 | 49.4 | 48.0 | -2.0 [-23.5, +34.2] | 18324 | 18798 | 1.00 [0.75, 1.33] | 1.00 [0.77, 1.30] |
| mvcc.offset.undo | 2 | 65.5 | 54.9 | -1.0 [-23.3, +2.4] | 28310 | 32988 | 1.54 [1.44, 2.31] | 1.75 [1.54, 2.28] |
| mvcc.offset.undo | 4 | 70.3 | 64.5 | +0.4 [-22.5, +4.3] | 53904 | 54754 | 2.94 [2.73, 3.87] | 2.91 [2.80, 3.79] |
| mvcc.offset.undo | 8 | 69.4 | 70.9 | +2.1 [-4.6, +8.9] | 103761 | 101372 | 5.66 [5.24, 7.34] | 5.39 [5.16, 7.01] |
| mvcc.offset.undo | 16 | 107.8 | 108.6 | +0.5 [-4.0, +5.9] | 133484 | 132485 | 7.28 [6.85, 9.27] | 7.05 [6.68, 9.16] |
| mvcc.offset.redo | 1 | 68.7 | 68.3 | -1.4 [-3.1, +17.7] | 13626 | 13666 | 1.00 [0.83, 1.21] | 1.00 [0.84, 1.20] |
| mvcc.offset.redo | 2 | 90.2 | 83.3 | -5.7 [-15.2, +5.9] | 20965 | 22546 | 1.54 [1.45, 1.86] | 1.65 [1.46, 1.98] |
| mvcc.offset.redo | 4 | 94.9 | 99.1 | +1.7 [-14.5, +23.6] | 39751 | 38154 | 2.92 [2.45, 3.53] | 2.79 [2.48, 3.36] |
| mvcc.offset.redo | 8 | 129.2 | 121.0 | -3.0 [-18.5, +9.6] | 61067 | 64737 | 4.48 [4.19, 5.42] | 4.74 [4.13, 5.72] |
| mvcc.offset.redo | 16 | 236.3 | 208.1 | -5.6 [-23.5, +25.5] | 68386 | 72287 | 5.02 [4.76, 6.17] | 5.29 [5.04, 6.54] |

Reading the table:

- **Zero now scales.** Single-version Zero: 51 thousand commits/s at 8
  workers against 4.0 thousand (latency -92 %), 4.17x the 1-worker
  throughput where base fell to 0.32x; 3.82x at 16. MVCC Zero: 41 thousand
  against 3.7 thousand, 4.04x where base fell to 0.32x; 3.18x at 16.
- **MVCC Zero flattens from 8 to 16 workers** (4.04x to 3.18x): the
  ordered publication waits for smaller reservations (16 µs per commit at 8
  workers, wait profile below), plus each commit's own durable work.
- **1 worker.** Single-version Zero +1.5 % [-36.2, +6.2], MVCC Zero +13.6 %
  [-6.0, +56.0]: both CIs include 0; the 1-worker MVCC points are bimodal
  from run to run in both builds (also seen by the MVCC-domains round). In
  the first sweep against `9dbf63673c` MVCC Zero at 1 worker was +3.2 %
  [+2.6, +7.3], which is the best estimate of the per-commit cost of the
  shared entry, the object gate and the reservation set.
- **Undo/Redo** take no gate (in-place commits): no significant change at any
  worker count (every CI includes 0). Their MVCC publications reserve only
  when another reservation is outstanding, which never happens in these
  cells.
- **Undo/Redo promotions** could not be swept: a promotion relocates local
  handles, which requires exactly one attached Store
  (`begin_direct_reference_relocation`), so the multi-Store profile cannot
  run promotions concurrently, before or after this change. Promotions keep
  the exclusive gate (section 3.1) and are covered by the lib suites of every
  Undo/Redo row (section 7).

### Wait profile at 8 workers

`evidence/diag-q/` (`zg-diag.sh`, both trees, probe and wait timers on,
node 0, 300 commits after 100 warm-up; the timers add cost),
`summary.txt`. Per commit:

| cell | base mean | fix mean | largest steps (fix) | largest waits (fix) |
| --- | ---: | ---: | --- | --- |
| sv Zero | 5,762 µs (`w_direct_chain_gate` 4,946) | 259 µs | `sv.publish_records` 78, `pa.prepare_records` 38, `pr.chain_plan` 33 | byte access 31, flush 19, write 18; no gate wait in the top 10 |
| MVCC Zero | 6,507 µs (`w_direct_chain_gate` 5,611) | 309 µs | `mv.publish_records` 86, `pa.prepare_records` 41, `pr.chain_plan` 36, `mv.record_stamp` 18 | byte access 32, flush 20, write 19, `w_mvcc_coordinator_publish` 16 (ordered publication) |
| sv Undo / Redo | 116 / 121 µs | 110 / 121 µs | unchanged | unchanged |
| MVCC Undo / Redo | 134 / 247 µs | 136 / 241 µs | unchanged | unchanged |

The gate is gone from Zero's profile; what remains is the commit's own
durable work and, under MVCC, about 16 µs of waiting for smaller
reservations to publish.

### Zero A/B (14 cases)

Protocol of `2026-11-23-small-correctness-fixes.md` (offset-read-cost
harness, release, CGU 16, CPU 14, cold 3 x 20 and warm 3 x 6, table warm
3 x 6, pooled, `aabase` the A/A byte copy; `zg-ab-all.sh`).

- **First run** (fix `d4fbdfb81c` against `9dbf63673c`, `evidence/ab-final/`,
  1,134 runs, all rc=0): the 6 offset and 2 table cases within 3 % (-4.4 to
  +0.6 %), but every MVCC case slower: alias +5.3, array_scalar +9.4,
  cold_transactions +4.6, round_robin +5.6, scalar_cast +11.4,
  scalar_precast +3.5 % (A/A worst +1.3 %). **Failed the bar.**
- **Diagnosis** (`evidence/ab-probe-coord/`, `ab-probe2/`, 6 rounds of the
  three worst cases): these are read-only transactions and no per-read
  code changed. With `codegen-units=1` fix was no slower than base (-3.2,
  -1.2, +0.3 %), so the gap was codegen partitioning. Swapping trees: the
  coordinator alone +0.7 to +3.6 %, the rest +5.5 to +5.9 %. A symbol diff of
  the two binaries found `DirectUserAddressSpace::revalidate_collective`,
  called at every stopped-mutator poll of a read loop, emitted out of line in
  fix and inlined in base; restoring `tail` byte for byte (a separate cold
  `tail_before_pending`) alone recovered about half. Commit `79ca630744`
  (`perf(transaction): keep read-path codegen ...`) does both and marks
  `revalidate_collective` `#[inline]`.
- **Final run** (fix `79ca630744` against `783d4572e9`, `evidence/ab-final-q/`,
  under `timing-guard2.sh`): queued behind the lib suites when this report
  was written; see section 8.

## 7. Tests

Added (all offset-only modules, so object-table builds gain none):

- `mvcc::coordinator::tests::offset_reservations` (+4, 2 renamed):
  `several_reservations_are_outstanding_and_distinct`,
  `publication_waits_for_every_smaller_reservation`,
  `an_aborted_reservation_is_never_reissued`,
  `snapshots_see_only_decided_prefixes_under_concurrent_publication`;
  renamed for the new semantics `quarantine_wakes_waiting_publications_with_owner_retained`
  (was `..._reservations_and_publications_...`) and
  `competing_reservations_coexist_and_publish_in_order` (was
  `competing_reservations_wait_then_seal_before_publication`).
- `direct_chain::shortening_tests` (+5): the single-version clock.
- `region_runtime::direct_object_gates::tests` (+5): the gates.
- `persist::direct_address::user_read::collective::tests` (+2): the
  reference tail.
- `zero_offset_gate_tests` (+6, 1 ignored): disjoint and overlapping
  stress, the every-cut chain-timestamp test, the 16-worker regression, the
  F1 regression, and the ignored F3 regression (section 8).

Results:

- Every code commit, rebased on `783d4572e9`, passes `cargo check --lib
  --tests` for offset, offset+MVCC, offset+Undo and MVCC (table) with base's
  warning counts (58/61/61/50; `evidence/commit-check-q/`); the two commits
  after that run (F1, the error text) by the targeted run below.
- The 15 lib suites (10 offset rows + 5 MVCC rows of the final matrix) at
  `79ca630744` (`evidence/suites-fixq*/`): all tests pass in the 5 MVCC
  table rows checked so far; in all 10 offset rows exactly two tests failed,
  both caused by this branch's `DirectBatchNotWritten` context replacing an
  error message they check (`fixture_never_admits_an_unbound_native_publisher`,
  `publication_binding_prepare_fixes_actual_file_destination_before_first_data`),
  fixed in `990309cfb0`. A full rerun at the tip and the base test lists
  (`suites-baseq*`) were still running or not started when this was
  written: section 8.
- Earlier, at `d4fbdfb81c` on `9dbf63673c`, 13 of the 15 suites passed with
  0 failures (`suites-fix*/`; the run was stopped for the rebase).

## 8. Matrix findings F1 and F3, and what is left

**F1 (fixed, `6d82958447`).** Every Zero offset commit reserved its direct
record batch in a fresh chunk: one log block per commit (and a link write
plus a fence), so a 4,096-block log held about 4,090 commits without GC. A
batch now appends its leading records at the stream's current chunk tail
when they fit, as ordinary data appends do. Crash consistency is the fresh
chunk's: records past the header's published tail are not part of the
chunk; the bodies are flushed and fenced before the tail moves; an
abandoned reservation leaves the tail unchanged, and the next batch
overwrites those bytes before publishing past them. Tests: the every-cut
chain-timestamp test cuts inside such an append (SV and MVCC, 50 cuts each,
pass); `zero_offset_commits_share_the_current_chunk` (2,000 commits in 256
blocks); the 16-worker test commits 160/160 per worker in 2,048 blocks.
Not yet measured: the F1 commit came after the sweeps and the A/B.

**F3 (open).** MVCC + offsets + Zero: a committed read-only audit sees one
side of a committed transfer. Regression test
`bank_audits_see_one_snapshot_of_concurrent_transfers` (host-side reads, as
the matrix harness does): about 10 of 319 committed audits off by one in
every MVCC offset build, 0 in single-version builds; it fails the same
way without this branch's changes to the coordinator (so it is on the main
line, as the coordinator reported). Found so far: a host read of a durable
offset object under MVCC falls back to the object table's current record
(`read_canonical_object_request` → `current_read_snapshot`), the newest
installed chain member, which a commit installs before its timestamp is
published; the snapshot is applied only on the Wasm read path
(`direct_mutator`). Selecting the member visible at the snapshot in that
fallback (walking predecessor words when the current record is pending or
newer than the snapshot) was implemented and tested: it did **not** remove
the failures (9-10 wrong sums with and without it), so it was reverted and
the cause is elsewhere (candidates: the audit's snapshot timestamp versus
the coordinator's published prefix on host-begun transactions, or the
write side). The test is `#[ignore]`d with this reason.

**What is left**

1. F3: find the cause (above), fix it, un-ignore the test.
2. Measure F1 (sweep and A/B at the tip; it changes the commit path's
   flushes and fences).
3. Rerun the 15 lib suites at the tip `990309cfb0` with the base lists at
   `783d4572e9` and compare name sets (`zg-listdiff.py`), and finish the
   final A/B (`ab-final-q`); then the Undo/Redo and MVCC offset rows the
   fairness and domains merges touch.
4. MVCC Zero flattens from 8 to 16 workers (ordered publication waits).
5. Undo/Redo promotions cannot run concurrently in the multi-Store profile
   (relocation needs exactly one attached Store), before or after this
   change.
6. The interface reference page should be regenerated after the merge
   (`interface-reference-page` rule); not done here.
