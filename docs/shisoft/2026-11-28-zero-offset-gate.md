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
  a new `GateProtocol.tla` (22 configurations since the directory-order
  follow-up of section 5.1, all as expected) for what the
  first model left out: the exclusive parent and births, the object
  directory, ordered publication as implemented, recovery of the clock from
  the durable floor with rule B, and retention/moving GC with exclusive
  maintenance admission. One mutant per new invariant.
- **Numbers** (section 8.2, tip against the main line `f0ab1d38fb`):
  single-version Zero at 8 workers 51.9 thousand against 4.0 thousand
  commits/s, MVCC Zero 43.3 against 3.8 thousand; Undo/Redo unchanged. The
  14-case Zero A/B: 13 cases within 3 % (the MVCC cases that failed the first
  A/B now within, worst +2.8 %); the object table's `cold_transactions` +8.5
  to +9.4 %, not removed by one placement attempt; its disassembly shows only
  inlining changes in unchanged functions (8.2). Section 6 keeps the earlier
  numbers against `783d4572e9`.
- **Also fixed:** the 16-worker failure (section 4b: a failed batch
  reservation quarantined the region) and matrix finding F1 (a log block
  per Zero offset commit, section 8).
- **F3 fixed** (section 8.1, `7d3e9d79c3`): under MVCC a read by identity
  of a durable offset object returned the newest installed chain member, not
  the one visible at the snapshot (59 of 319 audits in a trace read a
  version stamped above their snapshot). It now selects along the chain like
  a read of the object's word. On the main line too; not caused by the gate.
- **Follow-up** (section 8.4): the model takes the implemented directory
  order (one invariant was too strict, no code fault); MVCC Undo/Redo
  identity reads of born or promoted homes returned versions to snapshots
  older than the object (fixed, `graph_commit_read_tests`); the harness
  test's GC check no longer depends on timing.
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
| `DirInstall` (section 5.1) | MVCC: `force_complete_mvcc_commit` (`vm/libcalls/mvcc_commit.rs`), one `install_committed_mapped_object_publications` per durable publication (`durable_publications_installed`), after the LP and before `publish_mvcc_record_and_cleanup`; single-version installs them after its decision (`single_version_commit.rs`, after `after_commit_lp`), the earlier abstraction (`dir-at-publish`) |
| `Publish` (GateProtocol: ordered) | single-version `commit_owned_direct_chain_after_lp` + `finish_direct_chain_outcome` (`observe_timestamp`); MVCC `PendingCommitRegistration::publish` (`lock_for_publication`), after every `DirInstall` of the commit; `Release` = guard drop |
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
| `RefDecided` (a sealed member counts, 5.1), `RefSealedPublishesFirst` (new, 5.1) | `bad_ref_pending` | `tail_before_pending` | `collective::tests::a_reference_tail_stops_before_a_pending_member`, `a_reference_tail_of_a_decided_chain_is_its_tail` |
| `ExclusiveAlone`, `BirthAlone` (new) | `gp_bad_birth_shared` | exclusive parent | `the_exclusive_gate_excludes_per_object_holders_both_ways`, `in_place_offset_tests::a_home_only_commit_takes_no_publication_gate` (a promotion waits) |
| `PendingAboveWatermark` (new) | `gp_bad_clock_from_visible` | recovered clock = durable floor | `chain_timestamps_restart_above_the_durable_floor_under_every_cut`, `the_chain_clock_restarts_at_the_recovered_floor_and_survives_checkpoints`, coordinator recovery tests |
| `RefResolvable` (new) | `gp_bad_collect_with_holders`, `gp_bad_dir_pending` | GC needs `user_commits() == 0`; directory updated after decision | `quarantine_cancels_object_gate_waiters_and_retains_the_owner`; existing GC admission tests |
| `IdentityReadAgreement` (8.1) | `gp_bad_read_current`, `gp_bad_read_directory` (5.1) | `read_durable_object_at_snapshot` (Zero), home version store and domains (Undo/Redo) | `bank_audits_see_one_snapshot_of_concurrent_transfers`, `graph_commit_read_tests` (section 7) |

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

### 5.1 Directory order (follow-up, 2026-11-28)

Until this follow-up the model moved the directory at `Publish`. The MVCC
code installs each written object's directory entry after the commit point
and before it publishes its timestamp, one publication at a time, while the
commit still holds its gates (`force_complete_mvcc_commit`: the loop over
`terminal.durable_publications`, each
`install_committed_mapped_object_publications` →
`install_committed_transaction_object_directory_entries` for one
publication, then `publish_mvcc_record_and_cleanup` → `pending.publish()`).
The member's `CommitRecord` is the MVCC commit's record
(`stage_native_commit_history` registers it as the chain publication's
outcome), so it stays pending until that publish.

`GateProtocol.tla` now has `DirInstall(t, o)` (sealed, one object at a
time, `listed`), `Publish` requires every entry of the commit and no longer
touches the directory; `Fault = "dir-at-publish"` keeps the earlier
abstraction for comparison. Results (`receipt_gate_protocol.json`, 22
configurations, all as expected):

- Exactly one invariant failed in the safe configurations: `RefDecided`.
  A commit preparing between another commit's `DirInstall` and its
  `Publish` takes a reference tail that starts at that sealed, unpublished
  member: `tail_before_pending` (`persist/direct_address.rs`) checks the
  successors of its start, not the start itself (`gp_witness_ref_sealed`
  reaches it; `gp_safe_ref_sealed_absent_at_publish`: never under the
  earlier order). Real-code consequence, checked: none. The member's commit
  point is durable, so it cannot abort (the code force-completes or
  quarantines after the LP; in the model `Abort` needs "prepared") and
  recovery commits it (`Orphans` needs stamp 0); its reservation is smaller
  than the referencing commit's (it was sealed before that commit reserved),
  so ordered publication publishes it first, and GC runs with no holder.
  The model was too strict: `RefDecided` now accepts a sealed member, and
  the new `RefSealedPublishesFirst` checks the ordering that makes it safe.
- Every other invariant, including `IdentityReadAgreement` and
  `SnapshotStable`, holds unchanged in all seven safe configurations.
  `gp_safe_read_directory_at_publish` (the earlier order) explores exactly
  the old `gp_safe_disjoint` state space (19,032 states), as it should.
- New mutant `gp_bad_read_directory`: a read by identity that, at the
  newest snapshot, takes the directory entry as the visible version without
  selecting violates `IdentityReadAgreement` (7 states: t1 seals, installs
  its entry, the reader at watermark 0 returns t1). Under the earlier order
  the same reader passes every invariant
  (`gp_safe_read_directory_at_publish`): only the implemented order exposes
  such a shortcut, which is what the F3 fallback was.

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
- `zero_offset_gate_tests` (+6): disjoint and overlapping stress, the
  every-cut chain-timestamp test, the 16-worker regression, the F1
  regression and the F3 regression (section 8.1; ignored until `7d3e9d79c3`).
- `graph_commit_read_tests` (+2, every build, section 8.4):
  `snapshots_read_the_versions_of_born_and_promoted_objects_by_identity_and_word`,
  `audits_over_born_accounts_see_one_snapshot`.
- Changed in 8.4: `benchmark::object::tests::object_cells_run_and_check_their_invariants`
  (whole-cell GC accounting, no longer timing-dependent).
- Changed for F1 (section 8): `direct_append_dead_reservation_reopen_consumes_sequences`,
  `direct_append_interrupted_payload_leaves_empty_parseable_tail` (assert the
  append into the empty current chunk), `automatic_gc_pinned_source_defers_reclamation_then_completes`
  (fresh chunks, test only); for F3: `staged_persistent_object_publication_does_not_replace_live_mapped_record`
  (begins on the region).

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

**F1 measured** (tip `feca1940ea`, matrix harness `mx-*` release binaries,
Optane fsdax, node 0, under `timing-guard3.sh`; `evidence/f1/`). Object
disjoint writes, GC off, 1 s warm-up + 10 s:

| build | workers | default 4,096-block log | commits/s | commits in the run | 64-block log: commits until full | blocks per commit |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| sv-offset-zero-lockbased | 1 | ok | 16,814 | 168,145 | 148,822 | 0.00043 |
| sv-offset-zero-lockbased | 8 | ok | 57,798 | 579,249 | | |
| sv-offset-zero-lockbased | 16 | ok | 51,725 | 518,230 | 95,874 | 0.00067 |
| mvcc-offset-zero-lockbased | 1 | ok | 13,555 | 135,550 | not full after 10.2 s (136,836) | < 0.00047 |
| mvcc-offset-zero-lockbased | 8 | ok | 50,351 | 504,448 | | |
| mvcc-offset-zero-lockbased | 16 | ok | 47,753 | 478,603 | 95,408 | 0.00067 |

Before F1 a commit took one 512 KiB block (the default log held about 4,090
commits, harness finding F1); now about 1,500 (16 workers, each stream keeps
its own current chunk) to 2,300 (1 worker) commits share a block, and no
sustained run exhausts the default log. The "commits until full" counts
include setup and warm-up (64 blocks / commits). The F3 harness repro (bank,
4 workers, 50 and 95 % reads, lockbased and optimistic, 3 s) passes its
invariant in all four cells (`evidence/f1/bank.jsonl`).

**F1 follow-up (this round).** The full suites at the tip showed four tests
that relied on one chunk per commit, in every Zero offset row:

- `direct_append_dead_reservation_reopen_consumes_sequences` and
  `direct_append_interrupted_payload_leaves_empty_parseable_tail`: after a
  dead or interrupted reservation the stream's current chunk is empty (tail at
  the header), and the next batch now appends into it instead of taking the
  next sequence. The behaviour is the one F1 intends (the torn bytes past the
  tail are overwritten and published only after they persist); the tests now
  assert it.
- `direct_gc_interleaving_preserves_e_and_retires_old_physical_copies`: small
  records were packed after an oversized array in the array's own
  multi-block allocation, so the array's extent could no longer retire with
  the array. Fixed in the code: a batch appends only into a single-block
  current chunk; an oversized record keeps its allocation to itself, as the
  allocator's comment always said.
- `automatic_gc_pinned_source_defers_reclamation_then_completes`: its subject
  is a source chunk only a lease keeps alive, which needs the replaced root
  alone in its chunk; with packing the replacement shares it. The test now
  takes fresh chunks (`fresh_direct_chunks_on_this_thread_for_test`, test
  only, the layout before F1).

Space: with packing a chunk retires only when every record in it is dead
(non-moving GC keeps each object's anchor). Each retained chunk still holds
at least one live record, so the number of retained chunks is at most the
number of live records, the bound one chunk per commit had; packing never
retains more chunks than before.

**F3 (fixed, section 8.1).** MVCC + offsets + Zero: a committed read-only
audit saw one side of a committed transfer.

### 8.1 F3: cause and fix

**Instrumented run** (`evidence/f3-trace1.log`, the tree at `990309cfb0`
plus test-only probes, `zf-instrument.patch`; analysis `zf-an.py`): every
transfer logged its commit timestamp (set by `PendingCommitRegistration::publish`
on its thread), every audit its snapshot and, per account, the value read,
which branch of `MvccRuntime::read_object_request` answered and the record
version of the object table's current record. 319 committed audits, 131
committed transfers, 7 wrong sums (all above the total: +1, +2). Matching
each read against the accounts' histories by timestamp: **59 of the 319
audits read at least one version stamped above their snapshot**, mostly the
next one or two timestamps to publish (snapshot 54 read the values of
timestamp 55 for two accounts; snapshot 72 those of 73), all through branch
"no domains chain, `current()`". When both sides of the newer transfer were
read the sum happened to be right (52 audits); when only one was, it was off
by one (7). No read returned a version older than the snapshot's.

**Cause.** A durable MVCC commit on offsets keeps no RAM history of its
object versions: `stage_native_commit_history` drops them from the MVCC
domains because they live in the physical chain. A host read by identity
(`TransactionState::read_object_request` → `read_canonical_object_request`)
asks the visibility layer, which finds no chain and calls the fallback
`ObjectTable::current_read_snapshot`: the object's current record, i.e. the
newest *installed* member. An MVCC commit installs its directory entries
after its LP and before `pending.publish()`, one publication at a time
(`force_complete_mvcc_commit`), and every later commit replaces them again,
so the current record is regularly a member stamped above the reader's
snapshot, pending or already published. The snapshot was applied only on the
Wasm path (`direct_mutator`, `read_selected_direct_request`), which walks the
chain. Not a protocol gap: the protocol (select along the chain at the
snapshot) was right and modelled (`ReadAgreement`); the identity read did
not implement it. Single-version builds are unaffected (the current record is
what the CC policy admits), MVCC on the object table keeps its history in the
domains, and MVCC Undo/Redo in-place homes are answered by the home version
store (`in_place::select`) before the fallback, which is why those cells
passed. Undo/Redo graph commits (births, promotions) append chain members
exactly like Zero; whether a reader can reach such a member by identity at
an older snapshot is open (section 8, "What is left").

The previous attempt (snapshot selection inside the fallback, section 8 of
the earlier version of this report) is not in the tree; the trace shows the
fallback answering with newer versions, so whatever that attempt selected
was not reached or not effective. The fix below replaces the fallback for
durable offset objects instead of patching it.

**Fix** (`addressing.rs`, `addressing/offset.rs`, `state/table_mutator.rs`,
`state.rs`, `state/direct_chain_read.rs`). A new hook
`ObjectAccessAddressing::read_durable_object`, called by the canonical read
after the read permission and validation of a persistent object: the
object table returns `None` (inline, no code), single-version offsets and
the in-place schemes compile to `None` (`40e8372d6d`: Undo/Redo keep their
versions in the home version store, which the visibility layer selects at
the snapshot; taking the chain path there cost MVCC Undo 50 % at 16 workers,
8.2), MVCC offsets with Zero call
`TransactionState::read_durable_object_at_snapshot`, which takes the
object's word (`direct_persistent_reference_for_object`) and reads it
exactly as a Wasm read of that word does (`read_payload_from_direct_reference`,
`read_direct_array_len`, `read_direct_reference_value`:
`select_version_from`, then the home version store for in-place homes, then
the volatile-period domains history when no physical member is visible).
`None` keeps the old path: when the reading Store's own log does not map
the region (`has_native_direct_storage`: an in-memory observer of a shared
runtime in the fixtures, whose commits keep their history in the domains),
when the region's chain registry has no member of the object
(`DirectChain::has_object`: a persistent record published outside a chain),
or when the object has no persistent record yet. The first full suite run at
the fix (`suites-f3/offset-mvcc.log`) failed four fixture tests on exactly
these cases ("durable backend does not expose mapped GC readers"), which the
first two conditions now route to the old path; a fifth fixture,
`staged_persistent_object_publication_does_not_replace_live_mapped_record`,
began its second transaction with `TransactionState::begin` (the state's own
visibility, whose snapshot is 0) on a state attached to a region whose
coordinator stamps the chain; it now begins on the region
(`begin_with_region_runtime`), as every production entry does.

**Safety argument.** A reader at snapshot `s` must get, for every object,
the newest member committed at a timestamp `<= s`. (1) Every member stamped
`<= s` is decided when the snapshot is taken: ordered publication moves the
visible timestamp only past decided prefixes (`PendingAboveWatermark`), and
`s` is a visible timestamp. (2) Every such member is reachable from the word
of the current record: members are installed (forward cell) before their
decision, so `select_version_from` walks forward to the tail and backward by
predecessor words; the current record may be older than `s` (walk forward)
or newer (walk back). (3) Nothing the walk needs is collected: GC runs with
no user holder and keeps what a live snapshot selects (`RefResolvable`,
unchanged). (4) The selection stops at the first committed member `<= s`
walking back from the tail; chain timestamps increase along the chain
(`ChainOrder`), so it is the newest one. This is the Wasm read path's
argument; the host path now uses the same code.

**Model.** `GateProtocol.tla` gains `IdentityReadAgreement` (a read by
identity starts at the directory source and must equal `LatestAt` at every
retained snapshot) in `Safety`/`ChainSafety`, and the mutant
`gp_bad_read_current` (the read returns the newest installed member, as the
old fallback did), which violates it (TLC, 40 states). All 18 configurations
as expected (`receipt_gate_protocol.json`).

**Regression test.** `bank_audits_see_one_snapshot_of_concurrent_transfers`
is no longer ignored. Without the fix (`f3-trace1.log`, and the previous
agent's runs) 7 to 10 wrong sums per run in every MVCC offset build; with
the fix: see 8.2.

### 8.2 Final verification at the tip

Trees on Selene verified file by file against git (`zf-verify.sh`: blob
hashes of every tracked file outside `docs/` and `reports/`): `f3` =
`feca1940ea`, `f4` = `40e8372d6d`, `basem` = the main line `f0ab1d38fb`
(the harness merge on top of `783d4572e9`; it changes only test code and
scripts). Builds and suites under `build-guard.sh`/`build-guard2.sh`, timing
under `timing-guard2.sh`/`timing-guard3.sh` (the v3 protocol arrived during
the run). Evidence: `evidence/suites-f3*`, `suites-f4*`, `suites-basem*`,
`listdiff-tip.txt`, `sweep-tip*`, `ab-final-t`, `ab-final-p`, `f1`,
`diag-tip`, `f3/` (the F3 traces and probes).

**Lib suites** (the 10 offset rows and 5 MVCC rows of
`2026-11-27-final-matrix.md`, debug, node 1, `--test-threads 16`):

| row | passed | failed | ignored |
| --- | ---: | ---: | ---: |
| offset | 2,777 | 1 | 23 |
| offset-mvcc | 2,962 | 1 | 24 |
| offset-undo | 2,787 | 1 | 62 |
| offset-redo | 2,794 | 1 | 62 |
| offset-undo-mvcc | 2,999 (also at `40e8372d6d`: 2,999) | 1 | 60 |
| offset-redo-mvcc | 2,998 (at `40e8372d6d`: 2,998) | 1 | 60 |
| gcmoving | 2,813 | 1 | 25 |
| gcmoving-redo-mvcc | 3,035 (at `40e8372d6d`: 3,035) | 1 | 63 |
| ov-offset-undo | 2,765 | 1 | 62 |
| to-mvcc-offset-redo | 2,973 (at `40e8372d6d`: 2,973) | 1 | 60 |
| mvcc | 2,670 | 1 | 24 |
| parallel-mvcc | 2,676 | 0 | 26 |
| parallel-undo-mvcc | 2,701 | 1 | 61 |
| nowait-abort-mvcc | 2,644 | 1 | 24 |
| wound-wait-mvcc | 2,655 | 1 | 24 |

At `feca1940ea`; the four MVCC Undo/Redo offset rows, the only ones
`40e8372d6d` changes (the added condition is a constant everywhere else),
reran at `40e8372d6d` with the same counts. The one failure in every row is
the same test, below (parallel-mvcc passed it this time). Before the fixes of this round the first full run at
`7d3e9d79c3` (`suites-f3-old7d3e`) had 10 failures in offset-mvcc and 5 to 7
in the other offset rows: the F1 layout tests and F3 fixture tests above.


**Test names against the main line** (`zg-listdiff.py`, tip run logs
against `basem --list`): every offset row gains this branch's tests (18 in
single-version rows, 24 in MVCC rows: the clock, gate, reference-tail,
coordinator and `zero_offset_gate_tests` tests); the MVCC offset rows lose
the two renamed coordinator tests (section 7). Every row also "loses" its
`#[should_panic]` tests (7, 8 with `externalized_offset_cannot_cache_an_unrooted_word`),
which the run log prints as `test ... - should panic ... ok` and the
script's pattern does not match; they ran and passed. No other name differs.

**The one failing test**, in every row including the object-table MVCC
rows, is the harness's `benchmark::object::tests::object_cells_run_and_check_their_invariants`
(merged with `f0ab1d38fb`). It is not caused by this branch: it fails on the
main line too (`basem`, offset-MVCC, `suites-basem`: the write-skew cell
with GC on recorded 0 GC barriers). With GC on the cell calls a persistent
GC every 16 write commits but counts a call only inside its 100 ms window,
and one call takes 1.2 to 1.9 s in a debug build (printed with a test-only
probe, `zf-cellprint.py`), so a cell whose 16th write falls outside the
window has 0 barriers and the test's `barriers > 0` fails; under a loaded
suite it almost always does. Left to the harness's owner (a window long
enough for one call, or a barrier check only when the window saw 16
writes).

**Zero A/B, 14 cases** (`ab-final-t`, tip `feca1940ea` = `f3` against
`basem`, `aabasem` the A/A copy; protocol of `2026-11-23-small-correctness-fixes.md`,
CPU 14, cold 3 x 20, warm 3 x 6, table warm 3 x 6, pooled; under
`timing-guard3.sh`):

| case | A/A | tip |
| --- | ---: | ---: |
| mvcc alias | +0.8 % | +1.1 % [-1.1, +2.8] |
| mvcc array_scalar | -1.2 % | -3.8 % |
| mvcc cold_transactions | -0.3 % | +1.9 % |
| mvcc round_robin | +1.3 % | +0.0 % |
| mvcc scalar_cast | +0.3 % | -5.2 % [-7.2, -2.6] |
| mvcc scalar_precast | +0.3 % | +2.8 % |
| offset alias | +0.5 % | -4.0 % |
| offset array_scalar | -0.4 % | -4.3 % |
| offset cold_transactions | +0.8 % | -0.3 % |
| offset round_robin | -0.5 % | -5.8 % [-7.1, -4.4] |
| offset scalar_cast | -0.1 % | -4.3 % |
| offset scalar_precast | +2.0 % | -0.6 % |
| table cold_transactions | +0.3 % | **+9.4 % [+7.3, +10.9]** |
| table scalar_cast | -0.7 % | -1.5 % |

`40e8372d6d` changes no code of these Zero binaries (its condition is a
constant false under Zero), so this A/B stands for the tip. The six MVCC
cases that failed the first A/B (+3.5 to +11.4 %) are within
3 % now (worst +2.8 %): `79ca630744`'s inlining of `revalidate_collective`
is confirmed (the informational A/B of `79ca630744` against `783d4572e9`,
`ab-final-q`, agrees: MVCC worst +2.4 %). The F3 read path does not show in
these cases (their reads are Wasm reads of words). One case fails: the
object table's `cold_transactions` (+5.3 % already in `ab-final-q`). The
object-table build runs none of the changed code on that path (the gates,
the chain clock and the F3 read are offset code; the hook is an inline
`None` there); what it shares is the region runtime's layout:
`TransactionRegionRuntimeInner` gained the `direct_object_gates` field and
`GcCoordinationState` two counters, in the middle of both structs.
One placement attempt (`ab-final-p`, tree `f5` = `f4` with both moved to
the end of their structs, `placement-attempt.patch`; table cases only,
same protocol, `basem`, `aabasem`, `f3`, `f5` in one run): `cold_transactions`
`f3` +8.5 % [+6.6, +9.8] (reproduced), `f5` +7.4 % [+6.1, +8.4], step
`f5`/`f3` -1.0 % [-2.2, +0.7]; `scalar_cast` -1.1 % and -1.4 %. The
placement does not explain it, so it was not committed. **The table
`cold_transactions` case stays over the bar (+7 to +9 %), unexplained**;
it is a per-transaction begin/commit cost of an object-table build that
executes none of the changed functions, the same kind of effect as the first
A/B's MVCC cases (codegen partitioning), and was not chased further here.

**Disassembly of the failing case** (user rule of 2026-11-28: a regression
over 3 % must be shown to be layout, not abstraction cost).
`rh-discmp.py` (normalized `objdump -d`: addresses, immediates, padding and
symbol hashes erased) of the table harness binaries `basem-table` against
`f3-table` (`evidence/discmp/table.txt`): 162 of 8,382 `wasmtime` functions
differ. On the `cold_transactions` path (every transaction begins, stages
and commits an object; executed set read from the code, not measured with
coverage):

- `TransactionRegionRuntime::begin_user_transaction_region` (every begin):
  **lost inlining**. The tip calls the thread-local accessor
  `user_permits::thread_stripe::STRIPE::{closure#1}::call_once` out of line
  on the main path (`xor %edi,%edi; call ...`, twice), which the main line
  inlined; plus register-allocation changes (178 → 183 instructions, 16 → 20
  calls). `user_permits.rs` is unchanged by this branch.
- `ObjectHeap::prepare_record` and `ObjectHeap::commit_record`: **gained
  inlining**: the main line called `RecordCells::prepare` and
  `RecordCells::insert_prepared` out of line (both exist only in the base
  binary); the tip inlines them (104 → 235 and 32 → 170 instructions).
  `object_heap` is unchanged by this branch.
- The `region_runtime` functions that lock `gc_state` differ in register
  allocation (the struct gained fields); none gained a call on that path.

No function on the path gained code from this branch (no new branch, no
indirect call, no unfolded constant); the differences are inlining decisions
and register allocation in unchanged source, i.e. codegen partitioning. Whether
the lost `STRIPE` inlining alone accounts for the +8 % (about 400 ns per
transaction, more than one call costs) is not established; the layout-attribution
agent's protocol (coverage, `--shuffle-sections`) is the place to settle it.
`79ca630744`'s restored inlining is confirmed in the MVCC harness binaries
(`evidence/discmp/revalidate_collective.txt`): `revalidate_collective` has
its own symbol and one call site in `fix` (`d4fbdfb81c`), none in `fixq`
(`79ca630744`) or the tip; the main line (`783d4572e9`, `f0ab1d38fb`) calls it
out of line, which is why several MVCC cases are faster at the tip.

**Worker sweep** (`sweep-tip`: tip `feca1940ea` against `basem`, all six
cells; `sweep-tip2`: tip `40e8372d6d`, the three MVCC cells, after the
Undo/Redo fix below; protocol of section 6, 5 repetitions each, paired CIs,
all runs rc=0). Single-version rows from `sweep-tip`, MVCC rows from
`sweep-tip2`:

| cell | workers | main µs | tip µs | paired % [95% CI] | main commits/s | tip commits/s | main scaling [CI] | tip scaling [CI] |
| --- | ---: | ---: | ---: | --- | ---: | ---: | --- | --- |
| sv.offset.redo | 1 | 44.9 | 39.6 | -1.1 [-23.3, +17.7] | 20,104 | 22,885 | 1.00 [0.84, 1.19] | 1.00 [0.75, 1.34] |
| sv.offset.redo | 2 | 45.6 | 45.4 | +4.0 [-14.7, +28.3] | 39,769 | 40,024 | 1.98 [1.74, 2.30] | 1.75 [1.44, 2.34] |
| sv.offset.redo | 4 | 56.6 | 58.4 | +9.6 [-15.6, +22.0] | 69,563 | 66,583 | 3.46 [3.08, 4.19] | 2.91 [2.42, 4.29] |
| sv.offset.redo | 8 | 56.9 | 58.9 | +4.9 [-7.9, +8.8] | 126,324 | 122,565 | 6.28 [5.57, 7.34] | 5.36 [5.27, 7.25] |
| sv.offset.redo | 16 | 96.9 | 97.5 | +0.0 [-1.1, +1.0] | 150,516 | 149,786 | 7.49 [6.66, 8.57] | 6.55 [6.47, 8.83] |
| sv.offset.undo | 1 | 41.0 | 41.2 | -4.7 [-18.4, +5.6] | 22,080 | 21,829 | 1.00 [0.80, 1.25] | 1.00 [0.82, 1.22] |
| sv.offset.undo | 2 | 44.8 | 43.7 | +0.4 [-20.4, +21.8] | 40,491 | 41,371 | 1.83 [1.50, 2.33] | 1.90 [1.49, 2.31] |
| sv.offset.undo | 4 | 55.8 | 52.9 | -5.2 [-16.1, +22.8] | 63,678 | 71,097 | 2.88 [2.77, 4.26] | 3.26 [2.88, 3.97] |
| sv.offset.undo | 8 | 57.2 | 55.4 | -1.3 [-7.6, -0.6] | 126,284 | 130,039 | 5.72 [5.45, 7.15] | 5.96 [5.45, 7.26] |
| sv.offset.undo | 16 | 97.7 | 97.8 | +1.4 [-1.1, +5.3] | 150,448 | 149,960 | 6.81 [6.57, 8.40] | 6.87 [6.13, 8.37] |
| sv.offset.zero | 1 | 75.1 | 68.9 | -8.8 [-11.3, +29.4] | 12,714 | 13,726 | 1.00 [0.96, 1.04] | 1.00 [0.71, 1.41] |
| sv.offset.zero | 2 | 244.7 | 72.4 | -69.4 [-74.5, -66.3] | 7,961 | 26,231 | 0.63 [0.56, 0.73] | 1.91 [1.84, 2.69] |
| sv.offset.zero | 4 | 980.9 | 89.1 | -90.7 [-91.2, -89.0] | 4,023 | 42,843 | 0.32 [0.31, 0.39] | 3.12 [3.02, 4.39] |
| sv.offset.zero | 8 | 1983.8 | 150.3 | -92.3 [-92.5, -91.4] | 4,007 | 51,880 | 0.32 [0.31, 0.38] | 3.78 [3.66, 5.32] |
| sv.offset.zero | 16 | 3756.7 | 332.0 | -91.2 [-92.0, -90.7] | 4,280 | 47,546 | 0.34 [0.30, 0.36] | 3.46 [3.32, 4.87] |
| mvcc.offset.redo | 1 | 67.7 | 69.0 | -0.3 [-6.1, +5.2] | 13,789 | 13,524 | 1.00 [0.88, 1.13] | 1.00 [0.90, 1.11] |
| mvcc.offset.redo | 2 | 86.8 | 92.9 | +1.3 [-5.3, +16.9] | 21,613 | 20,203 | 1.57 [1.41, 1.78] | 1.49 [1.44, 1.66] |
| mvcc.offset.redo | 4 | 95.8 | 94.3 | +0.3 [-5.1, +10.5] | 39,606 | 40,423 | 2.87 [2.81, 3.25] | 2.99 [2.66, 3.32] |
| mvcc.offset.redo | 8 | 132.3 | 123.5 | -4.2 [-15.3, +8.5] | 58,998 | 61,744 | 4.28 [4.25, 4.98] | 4.57 [4.34, 5.14] |
| mvcc.offset.redo | 16 | 211.0 | 205.2 | +6.1 [-17.5, +16.3] | 73,348 | 76,138 | 5.32 [4.91, 6.31] | 5.63 [5.06, 6.26] |
| mvcc.offset.undo | 1 | 48.2 | 52.2 | +10.4 [-2.2, +24.9] | 18,810 | 17,257 | 1.00 [0.93, 1.07] | 1.00 [0.76, 1.32] |
| mvcc.offset.undo | 2 | 54.1 | 53.7 | -0.6 [-19.1, +4.6] | 33,399 | 33,664 | 1.78 [1.50, 1.89] | 1.95 [1.69, 2.34] |
| mvcc.offset.undo | 4 | 58.5 | 67.8 | +11.5 [-0.6, +27.6] | 61,756 | 55,500 | 3.28 [2.95, 3.50] | 3.22 [2.70, 3.90] |
| mvcc.offset.undo | 8 | 70.6 | 68.1 | -1.9 [-6.1, +1.1] | 102,235 | 105,391 | 5.44 [5.18, 5.81] | 6.11 [5.30, 7.29] |
| mvcc.offset.undo | 16 | 108.6 | 109.2 | -1.0 [-4.0, +3.1] | 132,485 | 131,577 | 7.04 [6.67, 7.51] | 7.62 [6.62, 9.06] |
| mvcc.offset.zero | 1 | 81.6 | 69.9 | -14.4 [-21.4, -14.1] | 11,648 | 12,807 | 1.00 [0.91, 1.10] | 1.00 [0.99, 1.01] |
| mvcc.offset.zero | 2 | 256.4 | 86.2 | -65.0 [-72.4, -52.9] | 7,579 | 20,788 | 0.65 [0.55, 0.78] | 1.62 [1.39, 1.73] |
| mvcc.offset.zero | 4 | 1078.6 | 99.0 | -90.8 [-91.1, -90.5] | 3,654 | 36,131 | 0.31 [0.31, 0.34] | 2.82 [2.77, 2.92] |
| mvcc.offset.zero | 8 | 2111.6 | 166.6 | -92.3 [-92.7, -87.7] | 3,768 | 43,280 | 0.32 [0.31, 0.47] | 3.38 [3.05, 3.51] |
| mvcc.offset.zero | 16 | 4084.3 | 471.3 | -89.0 [-90.0, -88.2] | 3,925 | 31,149 | 0.34 [0.30, 0.37] | 2.43 [2.34, 2.91] |

- Zero: single-version 51.9 thousand commits/s at 8 workers against 4.0
  thousand (latency -92 %), MVCC 43.3 thousand against 3.8 thousand
  (-92 %); at 1 worker both tip cells are faster (-9 %, -14 %, CIs wide for
  single-version). Scaling at 16: 3.46x and 2.43x (section 8.3).
- Undo/Redo: no significant change, except that `sweep-tip` at `feca1940ea`
  measured **MVCC Undo +50 % [+46, +52] at 16 workers** (throughput 134.9 to
  70.9 thousand/s; +4.6 % at 8) and MVCC Redo's throughput down at 8 and 16:
  the F3 chain read was taken for every MVCC offset read, including Undo/Redo
  homes, a leased source admission per host read (the profile reads each
  object before writing it). `40e8372d6d` restricts it to Zero (the
  in-place schemes' versions are in the home version store, which the
  visibility layer already selects at the snapshot); `sweep-tip2`: MVCC
  Undo -1.0 % [-4.0, +3.1] and Redo +6.1 % [-17.5, +16.3] at 16 (throughput
  131.6 and 76.1 thousand/s against 132.5 and 73.3).

### 8.3 Why MVCC Zero flattens from 8 to 16 workers (investigated, not changed)

Wait profile at the tip (`evidence/diag-tip/`, `zg-diag`-style runs of the
tip sweep binaries, probe and wait timers on, node 0, 300 commits after 100
warm-up, one object per commit; the timers add cost), per commit:

| cell | 8 workers | 16 workers | grows most (8 → 16) |
| --- | ---: | ---: | --- |
| sv Zero | 208 µs | 351 µs | `sv.publish_records` 73 → 139, `pr.chain_plan` 31 → 58, `w_map_bytes_slice` 25 → 36 |
| MVCC Zero | 227 µs | 494 µs | `mv.publish_records` 74 → 160, `pr.chain_plan` 31 → 65, `mv.record_stamp` 6 → 44 (`w_mvcc_coordinator_publish` 5 → 40), `w_rt_gc_state` (`acquire_source_lease`) 2 → 9 |

Two parts. (1) Shared with single-version: the commit's own durable work
(the direct record batch: write, flush, the chunk tail; the chain plan's
reads of mapped bytes) about doubles from 8 to 16 workers in both cells, the
Optane persistence ceiling already measured on Selene (raw persistence
scales about 1.2x from 1 to 8 threads); single-version Zero flattens too
(4.17x to 3.82x in the sweep, 57.8 to 51.7 thousand commits/s in the
harness). (2) MVCC only: ordered publication. A commit reserves its
timestamp at prepare (`stage_native_commit_history`), before that durable
work, and publishes only after every smaller reservation has published, so
at 16 workers each commit waits on average about 40 µs for slower
predecessors still writing (5 µs at 8): the convoy grows with the number of
commits in flight. Its cause is where the reservation is taken, not the
gates; a later reservation (after the record batch, before the LP) would
shorten the wait but needs the chain timestamp in the record body before
the batch is written, so it is a design change and not attempted here.

### 8.4 Follow-up before the merge: directory order, graph-commit reads, harness test

Commits `4e7c80ec9e` (model), `ff286b9c10` and `78d3c2bf8a` (harness
test), `e0eace8111` (read fix and tests). Evidence on Selene:
`evidence/suites-g5-pre-fix/`, `suites-g5-fix1/`, `suites-g5-fix2/`,
`suites-g5-targeted/` (targeted runs while the tests were written),
`suites-g5-full-ff286b/` (the first full run, stopped after the offset row
for the watchdog finding below), `suites-g5-full-78d3c2/` (stopped after
three rows, all passing, for the main-line merge), `suites-g5/` (the full
suites), tree `g5` = `e887f42e42`, the merge of the main line `cb4552884d`
(Redo retirement F2, home-store pending shards; no conflicts) into
`78d3c2bf8a` (`suites-g5.note`; `crates/` checked equal with
`rsync -rlcn`).

**Lib suites at `e887f42e42`** (the 10 offset rows and 5 MVCC rows of
`2026-11-27-final-matrix.md`, debug, node 1, `--test-threads 16`, under
`build-guard2.sh`; `suites-g5/`):

| row | passed | failed | ignored |
| --- | ---: | ---: | ---: |
| offset | 2,784 | 0 | 23 |
| offset-mvcc | 2,969 | 0 | 24 |
| offset-undo | 2,794 | 0 | 62 |
| offset-redo | 2,804 | 0 | 62 |
| offset-undo-mvcc | 3,006 | 0 | 60 |
| offset-redo-mvcc | 3,008 | 0 | 60 |
| gcmoving | 2,820 | 0 | 25 |
| gcmoving-redo-mvcc | 3,045 | 0 | 63 |
| ov-offset-undo | 2,772 | 0 | 62 |
| to-mvcc-offset-redo | 2,983 | 0 | 60 |
| mvcc | 2,677 | 0 | 24 |
| parallel-undo-mvcc | 2,708 | 0 | 61 |
| parallel-mvcc | 2,682 | 0 | 26 |
| nowait-abort-mvcc | 2,651 | 0 | 24 |
| wound-wait-mvcc | 2,662 | 0 | 24 |

Every row passes with 0 failures, including the harness test. Test names
(`scripts/zg5-listdiff/`, `suites-g5/listdiff.txt`): the tip's run-log names
(should-panic lines included) against the `--list` of `f0ab1d38fb`
(`suites-basem*`; `85afd4f89d` changed docs only), every added name is one
this branch adds (20 in single-version offset rows, 24 in MVCC offset rows,
2 in the object-table rows: `graph_commit_read_tests`) or one the main line
added up to `cb4552884d` (4 or 7 per row); the only removed names are the
two coordinator tests this branch renamed (section 7), in the MVCC offset
rows. Nothing else differs.

**Model** (section 5.1): the directory entries are installed one object at a
time after the commit point and before publication, as the code does. One
invariant, `RefDecided`, was too strict (a reference tail can start at a
sealed, unpublished member, which cannot abort); relaxed, with
`RefSealedPublishesFirst` added. Everything else, including
`IdentityReadAgreement` and `SnapshotStable`, holds. New mutant
`gp_bad_read_directory`. No code change was needed for the model.

**Graph-commit reads under MVCC Undo/Redo (bug, fixed).** New tests
`graph_commit_read_tests` (every build; section 7). On MVCC Undo offsets
the first one failed before the fix (`suites-g5-pre-fix`): a snapshot taken
before a birth read the born child by identity as 5 (the first pre-image of
its later in-place update, stamped with the coordinator baseline), and the
object promoted later as 10. Cause: an Undo/Redo identity read goes through
the visibility layer (`in_place::select`: home version store, domains, else
the home), which does not know when the home was born; a graph commit
writes the home as a chain record, which the domains drop. With no store
chain the home itself answered (a version of an object that did not exist
at the snapshot); with one, the baseline-stamped pre-image did. The Wasm
path (the object's word: `select_version_from` checks the birth member
first, `read_in_place_home`) was right. Fix (`addressing/offset.rs`,
`state/direct_chain_read.rs`): `read_durable_object` takes the word path
for in-place homes as well, but only where the visibility layer is wrong
(`in_place_identity_read_needs_word`): the region's chain registry stamps
the object above the snapshot (an in-place home's only chain member is its
birth, D1), or the domains hold a version visible at the snapshot (volatile
history from before a promotion would shadow the home). Every other read
keeps the cheaper path of `40e8372d6d`; the added cost is one registry
lookup (`latest_object_timestamp`, the registry mutex, which MVCC
certification already takes per written object) and one domains-shard
lookup per Undo/Redo MVCC host read. Not timed (no timing in this round).
After the fix the tests pass in every row they were run in (targeted, then
full suites below). Zero (the F3 path), the object table (domains keep every
version) and single-version builds were already right.

Found while writing the test, not fixed: a snapshot older than a promotion
finds no version of the promoted object by either path, although before
the promotion it read the volatile object (volatile objects are read as
they currently are; even a committed update of the volatile object is not
reachable at the snapshot once it is persistent). Same in Zero, Undo and
Redo; the test pins the behaviour. Also: an unlinked persistent object with
no snapshot left that sees it may lose its Store slot ("object table slot
is not live") in Zero and Redo but not in Undo; garbage, not part of the
contract, and the test no longer reads it.

**Harness test** (`ff286b9c10`): the cell counts every GC call (warm-up and
measurement, test only, `CellGcTotals`) and the test checks the exact
cadence over the whole cell (`calls == write_commits / gc_commit_interval`)
and at least one call; a cell with fewer than `gc_commit_interval` write
commits cannot have called GC yet and runs again with twice the window (at
most six runs). The measured barrier count is still recorded and must not
exceed the calls. Passed in all seven targeted rows; the first full offset
suite then failed it differently: `cell watchdog timed out` (hot-key, GC
on, 36 operations done). With GC on a cell overruns its phases by up to one
GC call, and under the loaded suite one call took longer than the timed
cell's 5 s grace. In this test the watchdog is only a hang guard, so
`78d3c2bf8a` gives the test's cells the stall guard's 300 s bound
(`CELL_GRACE_FOR_TEST`, test only); the invariant and GC checks are
unchanged.

**What is left**

1. Cleared: the object table's `cold_transactions` A/B case (+7 to +9 %
   at the tip, 8.2) is layout. The layout-attribution protocol
   (`tools/layout-attribution-2026-11-28`: coverage-executed set, JIT diff,
   10 shuffled link orders) gives -0.4 % [-3.2, +1.7]; no code change.
2. Done (8.4): the harness test's GC check.
3. Done (8.4): graph-commit reads under MVCC Undo/Redo were wrong for
   snapshots older than the graph commit; fixed and tested. Open: a
   snapshot older than a promotion finds no version of the promoted object
   (volatile objects carry no history a snapshot reaches after promotion),
   in every MVCC offset build; and the cost of the fix's two lookups per
   Undo/Redo MVCC host read is not measured.
4. MVCC Zero flattens from 8 to 16 workers (8.3): ordered publication waits
   for reservations taken before the durable batch; moving the reservation is
   a design change.
5. Done (5.1): `GateProtocol.tla` installs directory entries as the code
   does; `RefDecided` accepts sealed members, `RefSealedPublishesFirst`
   added, new mutant `gp_bad_read_directory`; no code fault.
6. Undo/Redo promotions cannot run concurrently in the multi-Store profile
   (relocation needs exactly one attached Store), before or after this
   change.
7. The interface reference page should be regenerated after the merge
   (`interface-reference-page` rule); not done here.
