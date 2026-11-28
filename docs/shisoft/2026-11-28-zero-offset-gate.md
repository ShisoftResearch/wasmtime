# Zero on offsets: per-object publication gates

Date: 2026-11-28. Branch `feat/zero-offset-gate-2026-11-28`, worktree
`.worktrees/zero-offset-gate-2026-11-28`, from the main line `9dbf63673c`
(every measurement compares against it). The user decided (2026-11-28) to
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
- **Numbers, tests:** sections 6 and 7.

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
point is a decided member; readers walk on). The shortening CAS is only
attempted when the stop point is strictly after the anchor.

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
(`COMMIT`: fix `d4fbdfb81c` for every timing binary, base `9dbf63673c`; the
later `a543c637bd` only gates a test module). Scripts copied from the offset
agent with paths renamed (`zg-*.sh`, `zg-sweep-an.py`, `zg-summ.py`,
`zg-ab-*.{sh,py}`; local copies in `~/.cache/wasmtime-zero-gate-20261128/`).

### Worker sweeps

`logging_cost_object_commit_profile` (one object per commit, disjoint
objects, 400 commits after 100 warm-up per worker), release lib test
binaries of base and fix (`zg-build.sh`), Optane fsdax, node 0, probe and wait
timers off. 5 repetitions, each one `timing-guard.sh` batch; within a
repetition each (cell, workers) pair runs base and fix back to back, order
alternating with the repetition, cells rotated (`zg-sweep.sh`,
`evidence/sweep/`, `sweep.txt`; 300 runs, all rc=0). Latency: median over
repetitions of the mean over workers of the per-commit mean. Paired %: median
over repetitions of fix/base, bootstrap 95 % CI. Throughput: sum over workers
of 1/wall-time per commit; scaling: its median at *w* workers over its median
at 1 worker, bootstrap 95 % CI.

| cell | workers | base µs | fix µs | paired % [95% CI] | base commits/s | fix commits/s | base scaling [CI] | fix scaling [CI] |
| --- | ---: | ---: | ---: | --- | ---: | ---: | --- | --- |
| sv.offset.zero | 1 | 82.8 | 90.7 | +9.6 [-9.3, +42.5] | 11514 | 10505 | 1.00 [0.78, 1.28] | 1.00 [0.72, 1.39] |
| sv.offset.zero | 2 | 196.2 | 101.3 | -54.4 [-65.0, -43.9] | 9930 | 19234 | 0.86 [0.62, 1.10] | 1.83 [1.44, 2.50] |
| sv.offset.zero | 4 | 968.6 | 100.9 | -89.7 [-89.8, -75.5] | 4073 | 38078 | 0.35 [0.32, 0.83] | 3.62 [3.09, 4.71] |
| sv.offset.zero | 8 | 1959.1 | 149.4 | -92.4 [-92.7, -91.4] | 4064 | 52208 | 0.35 [0.32, 0.45] | 4.97 [4.22, 6.46] |
| sv.offset.zero | 16 | 3725.0 | 327.8 | -91.1 [-92.1, -90.8] | 4306 | 48152 | 0.37 [0.32, 0.48] | 4.58 [3.89, 5.96] |
| mvcc.offset.zero | 1 | 82.0 | 85.0 | +3.2 [+2.6, +7.3] | 11597 | 11165 | 1.00 [0.98, 1.02] | 1.00 [0.97, 1.04] |
| mvcc.offset.zero | 2 | 226.9 | 107.4 | -55.6 [-62.5, -51.1] | 8568 | 17706 | 0.74 [0.57, 0.78] | 1.59 [1.55, 1.69] |
| mvcc.offset.zero | 4 | 1075.0 | 118.2 | -88.9 [-89.5, -87.7] | 3667 | 32193 | 0.32 [0.31, 0.32] | 2.88 [2.57, 3.02] |
| mvcc.offset.zero | 8 | 2146.8 | 194.1 | -91.0 [-91.3, -90.0] | 3701 | 39039 | 0.32 [0.31, 0.36] | 3.50 [3.42, 3.65] |
| mvcc.offset.zero | 16 | 4386.5 | 637.4 | -85.4 [-88.0, -84.3] | 3645 | 23384 | 0.31 [0.30, 0.32] | 2.09 [1.93, 2.59] |
| sv.offset.undo | 1 | 57.8 | 66.0 | +10.8 [-13.5, +25.0] | 16082 | 14131 | 1.00 [0.79, 1.27] | 1.00 [0.92, 1.09] |
| sv.offset.undo | 2 | 70.1 | 66.3 | -10.4 [-18.9, +9.5] | 27026 | 28397 | 1.68 [1.50, 2.13] | 2.01 [1.84, 2.23] |
| sv.offset.undo | 4 | 65.7 | 74.7 | +17.9 [-17.3, +28.1] | 56732 | 51642 | 3.53 [3.21, 4.47] | 3.65 [3.19, 4.37] |
| sv.offset.undo | 8 | 83.1 | 72.2 | -3.7 [-24.4, +10.7] | 93776 | 102037 | 5.83 [5.49, 7.39] | 7.22 [6.11, 7.66] |
| sv.offset.undo | 16 | 123.6 | 126.0 | -0.3 [-5.0, +14.5] | 125882 | 123635 | 7.83 [7.19, 9.93] | 8.75 [7.89, 9.34] |
| sv.offset.redo | 1 | 57.6 | 66.1 | +4.0 [-9.7, +37.8] | 16194 | 14078 | 1.00 [0.79, 1.27] | 1.00 [0.83, 1.20] |
| sv.offset.redo | 2 | 67.1 | 71.0 | +7.3 [+5.3, +14.3] | 28224 | 26558 | 1.74 [1.57, 2.23] | 1.89 [1.59, 2.26] |
| sv.offset.redo | 4 | 71.4 | 77.2 | +9.5 [-1.4, +41.7] | 53423 | 49496 | 3.30 [3.18, 4.19] | 3.52 [2.95, 4.22] |
| sv.offset.redo | 8 | 83.7 | 81.8 | -2.2 [-23.7, +15.3] | 93979 | 92900 | 5.80 [5.26, 7.38] | 6.60 [5.89, 7.92] |
| sv.offset.redo | 16 | 132.3 | 126.9 | +4.8 [-10.2, +10.7] | 121078 | 122560 | 7.48 [6.90, 9.51] | 8.71 [7.34, 10.57] |
| mvcc.offset.undo | 1 | 68.6 | 65.4 | -6.6 [-21.2, +39.7] | 13523 | 14211 | 1.00 [0.85, 1.17] | 1.00 [0.72, 1.44] |
| mvcc.offset.undo | 2 | 85.1 | 79.6 | -6.7 [-10.1, +8.9] | 22033 | 23513 | 1.63 [1.45, 1.95] | 1.65 [1.48, 2.31] |
| mvcc.offset.undo | 4 | 88.3 | 86.2 | -4.1 [-5.5, +8.3] | 42847 | 43795 | 3.17 [2.83, 3.72] | 3.08 [2.93, 4.31] |
| mvcc.offset.undo | 8 | 109.1 | 104.4 | -2.9 [-14.8, +16.5] | 67939 | 70790 | 5.02 [4.45, 5.90] | 4.98 [4.47, 6.97] |
| mvcc.offset.undo | 16 | 239.5 | 216.1 | -20.3 [-28.7, +10.3] | 57217 | 65002 | 4.23 [3.54, 4.97] | 4.57 [4.04, 6.40] |
| mvcc.offset.redo | 1 | 67.8 | 71.0 | -0.6 [-26.6, +44.6] | 13740 | 13166 | 1.00 [0.70, 1.43] | 1.00 [0.69, 1.46] |
| mvcc.offset.redo | 2 | 85.3 | 88.1 | +1.6 [-3.6, +14.8] | 21845 | 21926 | 1.59 [1.50, 2.27] | 1.67 [1.43, 2.34] |
| mvcc.offset.redo | 4 | 98.3 | 96.0 | -0.4 [-27.5, +13.0] | 37936 | 38839 | 2.76 [2.19, 3.94] | 2.95 [2.63, 4.12] |
| mvcc.offset.redo | 8 | 116.9 | 124.1 | +5.0 [-20.4, +32.1] | 62890 | 59426 | 4.58 [3.74, 6.53] | 4.51 [3.81, 6.51] |
| mvcc.offset.redo | 16 | 257.9 | 251.4 | -5.1 [-15.6, +25.0] | 56713 | 56202 | 4.13 [3.65, 5.88] | 4.27 [3.98, 6.22] |

Reading the table:

- **Zero now scales.** Single-version Zero: 52 thousand commits/s at 8
  workers against 4 thousand (latency -92 %), 4.97x the 1-worker throughput
  where base fell to 0.35x. MVCC Zero: 39 thousand against 3.7 thousand,
  3.50x where base fell to 0.32x.
- **MVCC Zero flattens at 16 workers** (2.09x, below its 8-worker 3.50x): the
  ordered publication waits for smaller reservations (wait profile below),
  and the per-commit work of section 7 of the offset-scaling doc remains.
- **1 worker.** MVCC Zero +3.2 % [+2.6, +7.3] (82.0 to 85.0 µs): the
  reservation set (one `BTreeSet` insert and removal per commit) and the
  shared entry and object gate. Single-version Zero +9.6 % with a CI that
  includes 0 ([-9.3, +42.5]); the Undo/Redo cells, which take no gate and
  whose code did not change on this path, move by as much (+4 to +11 % at 1
  worker, CIs including 0), so the 1-worker single-version cells are noisy
  here.
- **Undo/Redo** take no gate (in-place commits, offset-scaling fix 1): no
  significant change at any worker count except sv.offset.redo at 2 workers
  (+7.3 % [+5.3, +14.3]), an unchanged path; the MVCC Undo/Redo
  publications now reserve only when another reservation is outstanding,
  which never happens in these cells.
- **Undo/Redo promotions** could not be swept: a promotion relocates local
  handles, which requires exactly one attached Store
  (`begin_direct_reference_relocation`), so the multi-Store profile cannot
  promote concurrently at all, before or after this change. Promotions keep
  the exclusive gate (section 3.1).

### Wait profile at 8 workers

`evidence/diag/` (`zg-diag.sh`, both trees, probe and wait timers on, node 0,
300 commits after 100 warm-up; the timers add cost), `summary.txt`. Per commit:

| cell | base mean | fix mean | largest steps (fix) | largest waits (fix) |
| --- | ---: | ---: | --- | --- |
| sv Zero | 5,658 µs (`w_direct_chain_gate` 4,833) | 242 µs | `sv.publish_records` 73, `pa.prepare_records` 35, `pr.chain_plan` 31 | byte access 30, flush 18, write 17; no gate wait in the top 10 |
| MVCC Zero | 6,577 µs (`w_direct_chain_gate` 5,649) | 333 µs | `mv.publish_records` 87, `pa.prepare_records` 44, `pr.chain_plan` 37, `mv.record_stamp` 24 | byte access 34, `w_mvcc_coordinator_publish` 22 (ordered publication), flush 20, write 19 |
| sv Undo / Redo | 159 / 162 µs | 153 / 168 µs | `sv.object_images` 55-62 | flush 23, byte access 16 |
| MVCC Undo / Redo | 206 / 263 µs | 189 / 244 µs | `mv.home_images_and_writes` 71, `lp.image_chunk_cleanup` (Redo) 77 | flush 23, byte access 14-16 |

The gate is gone from Zero's profile; what remains is the commit's own
durable work and, under MVCC, about 22 µs of waiting for smaller
reservations to publish.

### Zero A/B (14 cases)

(Filled in when the run finishes.)

## 7. Tests

(Filled in below.)

## 8. What is left

(Filled in below.)
