# MVCC domains sharding (2026-11-28)

Branch `fix/mvcc-domains-2026-11-28` from `9dbf63673c` (main line of
`research/interface-consolidation-2026-11-19`). The previous round
(`docs/shisoft/obj-scaling-2026-11-28/README.md`) left MVCC object commits on
table addressing at 2.8x (Zero) and 3.3x (Undo) from 1 to 16 workers, against
6-7x for single-version, with the MVCC domains mutex the largest wait: at 16
workers an MVCC Zero commit waited 39 µs per commit on it, about 10 µs at each
of four acquisitions.

## 1. Attribution: what the four acquisitions protect

`MvccDomains` held every version chain of the region (six typed tables:
memory granules, memory sizes, globals, table granules, table sizes, objects)
behind one `Mutex<MvccDomainState>`. The four acquisitions of a one-object
read-modify-write commit, with their wait sites:

| site | operation | what the lock protects | needs region-wide? |
|---|---|---|---|
| `domains.rs:507` | `read_object_request` (snapshot read) | the chain lookup **and**, when the object has no chain, the read of the current record (`current()`), as one step: a commit appends its chain before it changes the current record, so a reader that saw no chain cannot read a newer uncommitted record. In-place builds: `InPlaceStore::select` reads the domains chain and the home store under the same lock, and every registration happens under it. | no: one object |
| `domains.rs:931` | `latest_committed_timestamp` (certification lookup, once per read/write granule) | a consistent newest-committed stamp of one chain. Cross-granule consistency comes from the certification permits (exclusive on writes, shared on reads, `optimistic_certification.rs`), held from certification to publication; each granule was already looked up under a separate acquisition. | no: one granule |
| `domains.rs:338` | `begin_prepare` + `append_prepared_values` + `register_in_place_homes` | the pending appends of the commit's keys and the in-place registrations of its objects, in one window: no reader of any of those keys sees a partial state (chain created but the store not registered, or the reverse). The predecessor and baseline stamp of a new chain (`object_baseline`, the store's newest stamp, the coordinator baseline captured before the lock; the baseline only changes under the GC barrier, which excludes pending commits). | no: the commit's own keys, all at once |
| `gc.rs:149` | `prune_versions` at every snapshot finish (up to 8 chains) | the pruned chains (horizon captured from the coordinator before the lock; a snapshot that begins later is at or above it) and the rotation cursors. | no: one shard at a time |

The other holders: abort cleanup (`remove_aborted_commit_versions`, the
record is aborted so its versions are invisible: per chain), the collapsed
in-place chain release (G4 path: candidates under store read locks, then the
domains lock to decide `!domains.contains(object)` under the store shard
write lock: per object), `forget_collected_object` (per object),
`read_home_version` / `read_object_history` / `select_object_for_table` (per
object), `history_versions` (a counter), `owned_extern_bridges` (all globals
and tables at the visible timestamp, under the coordinator's quiescent
observation), the full rebase (validate all, then clear all, under the GC
barrier) and the recovered install (replace all, exclusive recovery).

Only the last three need more than one key at once, and they run with no
pending commit and (rebase, recovery) no snapshot. Nothing needs a single
lock across *unrelated* keys: snapshot visibility is the commit record's
atomic state (`CommitRecord`, flipped by the coordinator at publication), the
horizon is the coordinator's, certification is the permits', and chain
release is per object. The region-wide mutex was a convenience, not an
invariant.

## 2. Design

`MvccDomains` holds 64 shards (`DOMAIN_SHARDS`), each a
`Mutex<MvccDomainState>` (the same six tables, per-shard prune rotation) plus a
lock-free chain-count hint, on its own 128-byte-aligned slot. A key's shard is
the top 6 bits of `concurrency::granule_hash`, the hash the certification
latches use; an object lives in the shard of its `GranuleId::Object`, so the
lookup by granule (certification) and by id (reads, prepare) agree (test
`object_and_its_granule_share_a_shard`).

- **Single-key operations** lock that key's shard: every read, the
  certification lookup, `read_home_version`, `select_object_for_table`,
  `forget_collected_object`.
- **Prepare** (`MvccRuntime::begin_prepare_in(commit, DomainShardSet)`): the
  commit driver computes the shard set of every key it will append
  (`DomainShardSet::of_values`) and every object it registers in the home
  store (`MvccInPlaceHomes::add_domain_shards`), and the guard locks those
  shards **in ascending order** and holds all of them until `into_values`, as
  the single mutex was held. A key whose shard the guard does not hold is
  refused (`held_shard`: "MVCC prepare does not hold domains shard"), and
  everything the commit appended or registered is discarded. A commit with no
  domain keys (e.g. offsets with every object in the native chain) locks
  nothing. `begin_prepare(commit)` (all shards) remains for tests and the
  exclusive recovered install.
- **Prune** rotates over the shards: a call continues the current shard's
  pass (its six-table rotation and key cursors, unchanged), moves to the next
  shard when every chain the shard held at the pass start was visited, visits
  each chain at most once per call, spends the same budget (8 chains per
  snapshot finish), skips shards whose hint is 0, and **skips a shard another
  thread holds** (`try_lock`): pruning is opportunistic, and waiting would put
  every finishing transaction behind other keys' committers again.
- **Abort cleanup, `history_versions`, test counters**: one shard at a time.
- **Full rebase, recovered install, extern-bridge scan**: every shard, ascending,
  after the coordinator (the rebase holds them until the coordinator has
  advanced the baseline, as before).
- **Collapsed-chain release (Redo G4 path)**: candidates under the store
  shard read locks as before, then grouped by domains shard: for each group,
  that domains shard, then the store shard write locks with the same
  predicate (`stamp <= horizon && !domains.contains(object)`). One domains
  shard at a time.

Lock order: coordinator -> domains shards (ascending) -> home store shards ->
GC pin registry. Multi-shard holders take shards ascending and nothing holding
a store shard or a domains shard waits for a lower domains shard. The
coordinator's reservation and publication path is unchanged: the offset
timestamp reservation (`stage_native_commit_history`) is taken before
`begin_prepare_in`, and publication after the guard is dropped, so no domains
shard is held while waiting for a reservation.

**Deadlock argument beyond the model.** A wait-for cycle in the sharded
system either uses only domains shards (impossible: multi-shard holders
acquire ascending, single-shard holders wait for nothing else in the domains)
or passes through some other lock L. Every edge "holds domains shard X, waits
for L" (a reader's `current()` closure reading storage) and "holds L, waits
for domains shard Y" exists with the single mutex too, where X = Y = the
mutex, so such a cycle was already a deadlock before; the main line has none.

**Per-key equivalence.** For any key k, every operation that touches k's
chain (or, in-place builds, k's store registration under the domains lock)
holds shard(k) for the same window as it held the single mutex; operations on
keys of other shards touch none of k's state. So every history of operations
on k is one the single mutex allowed, and the per-object atomic steps the
`inplace_version_store` models assume still hold.

## 3. Model

`tests/transaction_gc_tla/mvcc_domain_shards/` (`MvccDomainShards.tla`,
README, `check.py`, evidence): four keys in two shards, two disjoint writers
that each span both shards in opposite key order, a third conflicting
writer, a snapshot reader (shard lock across lookup and current-record read),
a pruner (captured horizon, one shard), an abort with rollback and per-shard
removal, and a full rebase (all shards ascending, validation, clear, baseline).
Invariants: `SnapshotReads`, `FirstCommitterWins`, `CurrentIsNewest`,
`LocksConsistent`; TLC's deadlock check.

| case | expected | result | distinct states |
|---|---|---|---|
| `safe` | no error, no deadlock | pass | 1,182,086 |
| `bad_lazy_order` (lock each key's shard in append order) | deadlock | deadlock (`w1` holds 1 waits 2, `w2` holds 2 waits 1) | - |
| `bad_missing_shard` (shard set omits a key) | `SnapshotReads` | violated: the reader sees no chain, the writer appends and installs, the reader reads the uncommitted record | - |
| `bad_prune_ignores_snapshots` | `SnapshotReads` | violated | - |
| `witness_parallel_prepare` | `NoParallelPrepare` violated | violated: disjoint prepares hold different shards at once | - |
| `witness_spanning_prepare` | `NoSpanningPrepare` violated | violated | - |

6/6 as expected (TLC 2.19, local). The `inplace_version_store` suite was
re-run unchanged (section 5).

## 4. Implementation

Commit `9b895b5810` (c1):

- `mvcc/domains.rs`: `MvccDomains` = 64 `DomainShard`s (mutex + chain-count
  hint, 128-byte aligned) and the prune cursor; `DomainShardGuard` (derefs to
  the shard state, republishes the hint on unlock); `lock_shard`,
  `try_lock_shard`, `lock_granule`, `lock_object`, `lock_set` (ascending),
  `lock_all`, `for_each_shard`; `DomainShardSet` (a `u64` bit set,
  `of_values`, `insert_granule`, `insert_object`, `ALL`);
  `MvccRuntime::begin_prepare_in`; `MvccPrepareGuard` holds
  `Vec<(shard, guard)>` and finds a key's shard with `held_shard` (refusing a
  key outside the set); every single-key path locks its key's shard.
- `mvcc/gc.rs`: shard-rotating prune with per-shard passes, `try_lock`, and
  the old six-table rotation per shard (`prune_shard_at_horizon`); rebase
  validation and clearing over all shards (expected objects listed shard by
  shard); `history_versions` and test counters one shard at a time.
- `mvcc/in_place.rs`: the collapsed-chain release grouped by domains shard.
- `mvcc/recovered_install.rs`: every shard held, every state displaced.
- `vm/libcalls/mvcc_commit.rs`, `state/benchmark_mvcc.rs`: compute the shard
  set (values, plus `MvccInPlaceHomes::add_domain_shards`) and call
  `begin_prepare_in`.
- Tests added (4, `mvcc::domains::tests`):
  `object_and_its_granule_share_a_shard`,
  `prepare_holds_only_its_shards_and_excludes_their_readers` (a key of
  another shard is read and prepared while a guard is held; a reader of the
  held key waits for it), `prepare_refuses_a_key_outside_its_shards_and_keeps_nothing`
  (the `bad_missing_shard` counterpart), `crossing_multi_shard_prepares_do_not_deadlock`
  (two threads append to the same two shards in opposite orders, 500 rounds
  each; the `bad_lazy_order` counterpart). Changed:
  `mvcc_gc_budget_is_bounded_and_round_robin_visits_all_six_tables_then_wraps`
  asserts that six budget-1 calls visit each table once and the seventh wraps
  to the first, instead of the order 0..5 (the rotation is now shard-major).

No new cfg combination: the shards are the only implementation, in every
MVCC build. No test-only code in release paths (the new test helper
`shard_state_for_test` is `cfg(test)`). The coordinator, `version_chain.rs`
and `commit_record.rs` are unchanged.

## 5. Evidence

Selene (Xeon Platinum 8276M), timing on NUMA node 0 under `timing-guard.sh`,
data on Optane fsdax; builds and functional tests on node 1. Release
`cargo test --lib` binaries with `transaction-storage-optane`, one per cell
(`base` = `9dbf63673c`, `c1` = `9b895b5810`), running
`logging_cost_object_commit_profile` (one region, one Store per worker,
disjoint object read-modify-writes, 2000 measured commits per worker after
200 warmup). Scripts in `mvcc-domains-2026-11-28/scripts/`, summaries next to
them; raw logs stay on Selene in
`/mnt/nvme-scratch/shisoft/mvcc-domains-20261128/evidence/`.

### Correctness

Debug lib suites of every MVCC row of `2026-11-27-final-matrix.md`
(`cargo test -p wasmtime --lib -j 24 --test-threads 24`, node 1), c1 run
against the main line's `--list` (`suite-summary.txt`; the three CC-policy
rows build with `--no-default-features` plus every default but
`transaction-cc-lockbased`, the policy features being exclusive; their first
attempt, rc=101 after 4 s, enabled both policies and is superseded):

| row | c1 passed / ignored | main-line list (ignored) | list difference |
|---|---|---|---|
| mvcc | 2665 / 24 | 2685 (24) | +4 added |
| offset + mvcc | 2935 / 24 | 2955 (24) | +4 added |
| offset + undo + mvcc | 2969 / 60 | 3025 (60) | +4 added |
| offset + redo + mvcc | 2968 / 60 | 3024 (60) | +4 added |
| gcmoving + redo + mvcc | 3005 / 63 | 3064 (63) | +4 added |
| parallel + undo + mvcc | 2693 / 61 | 2750 (61) | +4 added |
| parallel + mvcc | 2670 / 26 | 2692 (26) | +4 added |
| nowait-abort + mvcc | 2639 / 24 | 2659 (24) | +4 added |
| wound-wait + mvcc | 2650 / 24 | 2670 (24) | +4 added |
| timestamp-ordering + mvcc + offset + redo | 2943 / 60 | 2999 (60) | +4 added |

0 failed in every row; the only list difference in each is the four tests
of section 4. Compiler warnings are identical to the main line's in every
row (same count, same files: 97-118 each).

Release lib suites of the six timing binaries (`transaction-storage-optane`):
mvcc.table.zero 2680 / 31 (main line 2707), mvcc.table.undo 2699 / 66 (2761),
mvcc.table.redo 2693 / 66 (2755), mvcc.offset.zero 2950 / 31 (2977),
mvcc.offset.undo 2984 / 67 (3047), mvcc.offset.redo 2983 / 67 (3046); 0
failed, passed + ignored = main line + 4 each.

TLA+: `mvcc_domain_shards` 6/6 as expected; `inplace_version_store` 68/68 as
expected, re-run on this tree (`tla-inplace-version-store.jsonl`).

Not run: the real-PMEM `--ignored` rows (`optane_home`, `dax_pmem_fsdax`);
they exercise the home store and recovery on fsdax, not the domains, whose
recovery path (`prepare_recovered_install`) is covered by the lib suites'
recovered-install tests.

### Worker sweep (5 alternating reps, probe and timers off)

Throughput = workers x commits / slowest worker's wall time; latency = mean
commit latency. Paired % = geometric mean over reps of c1/base of the same
rep (adjacent runs, order flipped per rep and cell), 95% bootstrap CI over
reps. Scaling = median throughput at the top worker count / at 1 worker, 95%
bootstrap CI. `sweep.txt`, `sweep.json`.

| cell | W | base commits/s | c1 commits/s | base µs | c1 µs | paired throughput [95% CI] |
|---|---|---|---|---|---|---|
| mvcc.table.zero | 1 | 33020 | 34059 | 27.1 | 26.2 | +16.0% [-0.3, +40.7] |
| mvcc.table.zero | 2 | 55799 | 59259 | 31.6 | 29.6 | +5.6% [+3.1, +8.9] |
| mvcc.table.zero | 4 | 101453 | 110966 | 33.8 | 31.0 | +11.8% [+1.2, +24.5] |
| mvcc.table.zero | 8 | 121836 | 179969 | 48.4 | 37.4 | +32.7% [+22.5, +45.9] |
| mvcc.table.zero | 16 | 88436 | 182757 | 131.2 | 67.1 | +111.7% [+89.4, +139.7] |
| mvcc.table.undo | 1 | 21085 | 20846 | 43.5 | 43.8 | -0.7% [-3.5, +2.0] |
| mvcc.table.undo | 2 | 36518 | 35845 | 50.2 | 50.7 | -2.9% [-9.4, +1.7] |
| mvcc.table.undo | 4 | 66354 | 65576 | 53.3 | 52.3 | +1.0% [-5.4, +6.2] |
| mvcc.table.undo | 8 | 100064 | 100095 | 65.8 | 62.0 | -0.4% [-8.6, +8.4] |
| mvcc.table.undo | 16 | 69174 | 136902 | 170.1 | 89.2 | +96.5% [+74.5, +124.4] |
| mvcc.table.redo | 1 | 19859 | 20044 | 46.2 | 45.7 | +0.3% [-1.5, +1.5] |
| mvcc.table.redo | 2 | 32755 | 32645 | 56.3 | 56.3 | -0.8% [-4.1, +2.2] |
| mvcc.table.redo | 4 | 54754 | 55870 | 66.5 | 64.5 | +2.7% [-13.1, +21.2] |
| mvcc.table.redo | 8 | 64726 | 90869 | 89.1 | 80.6 | +22.4% [+2.8, +40.1] |
| mvcc.table.redo | 16 | 60672 | 77975 | 211.4 | 157.5 | +23.1% [+8.5, +37.8] |
| mvcc.offset.undo | 1 | 16908 | 17707 | 54.9 | 52.4 | +23.3% [+0.4, +51.5] |
| mvcc.offset.undo | 2 | 30724 | 30738 | 59.5 | 59.2 | +1.3% [+0.4, +2.1] |
| mvcc.offset.undo | 4 | 54560 | 54578 | 65.6 | 63.6 | -4.9% [-14.5, +2.8] |
| mvcc.offset.undo | 8 | 76954 | 86927 | 86.8 | 76.8 | +13.9% [+0.9, +30.3] |
| mvcc.offset.undo | 16 | 33786 | 92412 | 362.6 | 124.7 | +176.6% [+160.4, +198.0] |
| mvcc.offset.redo | 1 | 16678 | 16965 | 55.7 | 55.0 | +4.1% [+1.2, +9.8] |
| mvcc.offset.redo | 2 | 27511 | 27848 | 67.2 | 66.1 | +1.3% [-1.0, +3.6] |
| mvcc.offset.redo | 4 | 46505 | 48606 | 79.4 | 77.1 | -1.4% [-17.6, +10.3] |
| mvcc.offset.redo | 8 | 70086 | 71809 | 104.4 | 99.6 | +7.4% [-5.6, +23.1] |
| mvcc.offset.redo | 16 | 44569 | 79150 | 293.8 | 171.6 | +75.2% [+67.9, +84.8] |
| mvcc.offset.zero | 1 | 12279 | 12344 | 77.3 | 77.1 | +0.8% [-0.4, +2.3] |
| mvcc.offset.zero | 2 | 8551 | 5266 | 227.4 | 369.1 | -13.6% [-48.4, +44.7] |
| mvcc.offset.zero | 4 | 3588 | 3636 | 1088.9 | 1078.1 | +0.6% [-1.1, +1.9] |
| mvcc.offset.zero | 8 | 3482 | 3466 | 2195.4 | 1942.7 | +4.8% [-0.8, +15.2] |

| cell | base 1→16 [95% CI] | c1 1→16 [95% CI] | c1, relative to 1 worker |
|---|---|---|---|
| mvcc.table.zero | 2.68x [2.12, 4.27] | 5.37x [5.23, 5.71] | 1:1.00 2:1.74 4:3.26 8:5.28 16:5.37 |
| mvcc.table.undo | 3.28x [2.79, 3.61] | 6.57x [5.52, 6.88] | 1:1.00 2:1.72 4:3.15 8:4.80 16:6.57 |
| mvcc.table.redo | 3.06x [2.77, 3.78] | 3.89x [3.62, 4.33] | 1:1.00 2:1.63 4:2.79 8:4.53 16:3.89 |
| mvcc.offset.undo | 2.00x [1.88, 3.41] | 5.22x [5.04, 5.91] | 1:1.00 2:1.74 4:3.08 8:4.91 16:5.22 |
| mvcc.offset.redo | 2.67x [2.53, 3.18] | 4.67x [4.12, 4.89] | 1:1.00 2:1.64 4:2.87 8:4.23 16:4.67 |
| mvcc.offset.zero | 0.28x (1→8) | 0.28x (1→8) | limited by the direct-chain gate, see below |

Every point at 16 workers improves, with CIs well clear of 0: the base
throughput fell from 8 to 16 workers in every cell (convoys on the one
mutex), c1's keeps rising except under Redo. Points at 1-8 workers are within
noise or better; the 1-worker MVCC points are bimodal from run to run in both
builds, as the previous round found (`obj-scaling-2026-11-28/README.md`), so
the +16%/+23% there (CIs touching 0) are not attributed to this change. The
single-version cells are not affected by this change (they have no domains)
and were not re-measured. `mvcc.offset.zero` at 16 workers failed in every
rep of both builds (10 runs, `bad runs` in `sweep.txt`); see below.

### Wait profile (timers and probe on)

MVCC domains wait per commit (sum over all `w_mvcc_domains` sites), µs, and
the coordinator mutex for comparison (`waits.txt` has every list):

| cell | W | base domains | c1 domains | base coordinator | c1 coordinator | base thr/s | c1 thr/s |
|---|---|---|---|---|---|---|---|
| mvcc.table.zero | 8 | 6.43 | 0.20 | 0.98 | 0.99 | 91,258 | 113,114 |
| mvcc.table.zero | 16 | 40.01 | 0.26 | 1.65 | 2.04 | 103,665 | 132,382 |
| mvcc.table.undo | 8 | 5.20 | 0.16 | 0.80 | 0.73 | 62,261 | 64,809 |
| mvcc.table.undo | 16 | 40.17 | 0.23 | 1.29 | 1.55 | 81,319 | 92,660 |
| mvcc.table.redo | 8 | 6.86 | 0.50 | 0.95 | 0.96 | 36,591 | 37,493 |
| mvcc.table.redo | 16 | 50.36 | 1.91 | 1.40 | 1.74 | 51,001 | 55,042 |
| mvcc.offset.undo | 8 | 5.96 | 0.17 | 0.70 | 0.58 | 43,268 | 49,137 |
| mvcc.offset.undo | 16 | 51.75 | 0.22 | 0.92 | 0.90 | 55,525 | 68,057 |
| mvcc.offset.redo | 8 | 8.06 | 0.54 | 0.87 | 0.79 | 31,731 | 31,406 |
| mvcc.offset.redo | 16 | 46.88 | 3.19 | 1.20 | 1.19 | 39,174 | 44,879 |
| mvcc.offset.zero | 8 | 0.66 | 0.42 | 1.25 | 1.25 | 1,015 | 990 |

`mvcc.offset.zero` at 16 workers fails in both builds ("direct publication
requires storage recovery", `P-*-mvcc.offset.zero-w16.log`), and at 8 workers
it waits 6.3 ms per commit on `w_direct_chain_gate`: the offset direct-chain
publication gate, which the per-object gate work
(`feat/zero-offset-gate-2026-11-28`) replaces. Not changed here.

What c1 waits on at 16 workers instead (largest, µs/commit):

- table Zero: `w_rt_metadata` 16.9 (3 calls), `w_rt_objdir` 13.1, `io_flush` 5.4
  (region-runtime metadata and object directory locks).
- table Undo: `io_flush` 18.8, `w_rt_objdir` 8.3, `w_dirty_take` 7.8.
- table Redo: home version store shard read locks, `home_versions.rs:1914`
  (`advance_all_inner`, a read-lock sweep of all 64 store shards per call)
  24.7 and `:2817` (`collapsed_chain_candidates`, the release candidate scan,
  another 64-shard sweep) 18.2, 63.6 acquisitions each per commit; `io_flush`
  23.2; probe step `lp.image_chunk_cleanup` 99 µs.
- offset Undo/Redo: `w_map_bytes_slice`, `w_arena`, `w_stripe`, and under Redo
  the same two store sweeps (43.2 and 31.0).

The two store sweeps are the next MVCC Redo hot spot: per drain, every
committer read-locks all 64 store shards twice, even when one object changed.
A per-shard "has candidates" bit set (set at registration, cleared by the
sweep) would let both skip clean shards. It is in the home version store's
retention and install path, next to the image retirement work of
`fix/logging-fairness-2026-11-28`, so it is left for a separate change.

### Zero A/B (offset-read-cost, 14 cases)

Protocol of `2026-11-23-small-correctness-fixes.md`: release harness per
variant (offset = Zero offset, mvcc = Zero offset + MVCC, table = Zero object
table), CPU 14 (node 0), Optane fsdax data, 6 rounds in two guarded batches,
tree order alternating per round. ns per call, c1 vs base: geometric mean of
per-round paired ratios, 95% bootstrap CI over rounds (`ab.txt`; positive =
slower).

| variant | case | base ns | c1 ns | delta [95% CI] |
|---|---|---|---|---|
| mvcc | alias | 1239763 | 1254671 | +0.8% [-0.3, +1.9] |
| mvcc | array_scalar | 524724 | 519798 | -1.7% [-3.2, -0.2] |
| mvcc | cold_transactions | 5592 | 5421 | -2.6% [-3.6, -1.4] |
| mvcc | round_robin | 927178 | 929573 | -0.9% [-2.8, +0.7] |
| mvcc | scalar_cast | 484517 | 488398 | -0.1% [-2.8, +2.5] |
| mvcc | scalar_precast | 85586 | 87061 | +2.7% [+1.0, +4.5] |
| offset | alias | 2037891 | 1964388 | -3.4% [-5.5, -1.4] |
| offset | array_scalar | 824770 | 818012 | -0.3% [-1.5, +1.1] |
| offset | cold_transactions | 6962 | 6864 | -1.8% [-2.9, -0.8] |
| offset | round_robin | 1469742 | 1435181 | -2.7% [-3.6, -1.6] |
| offset | scalar_cast | 815669 | 796463 | -1.6% [-3.0, -0.0] |
| offset | scalar_precast | 83722 | 84247 | +1.4% [-1.8, +5.4] |
| table | cold_transactions | 4813 | 4695 | -2.0% [-3.5, -0.1] |
| table | scalar_cast | 1040724 | 1032375 | +0.4% [-0.8, +1.8] |

Every point estimate is within 3% (worst +2.7%, mvcc scalar_precast, a
snapshot read of one precast scalar: it now locks one shard instead of the
mutex, the same work). The offset and table variants compile no MVCC code,
so their moves (-3.4% to +1.4%) are layout of the shared codegen units; the
previous round's instrumentation-only build moved single cases by up to
+5.9% the same way.

## 6. Status

Implemented and verified on `fix/mvcc-domains-2026-11-28`:

- `9b895b5810` perf(mvcc): shard the MVCC domains by key with an ordered
  multi-shard prepare (code, tests, model).
- the docs/evidence commits after it.

Removes the domains mutex as the MVCC commit serialisation point: at 16
workers the domains wait per commit fell from 40-52 µs to 0.2-3.2 µs, MVCC
throughput at 16 workers rose +23% (table Redo) to +177% (offset Undo), and
1→16 scaling went from 2.7x/3.3x/3.1x to 5.4x/6.6x/3.9x (table
Zero/Undo/Redo). The coordinator's timestamp reservation and publication
are untouched (`feat/zero-offset-gate-2026-11-28` owns them).

Not done, for the user to decide:

1. MVCC Redo still scales 3.9x (table) and 4.7x (offset): every drain
   read-locks all 64 home store shards twice (`advance_all_inner`,
   `collapsed_chain_candidates`), 18-43 µs per commit at 16 workers. A
   dirty-shard bit set in the home version store would let both sweeps skip
   clean shards; it touches the store's retention/install path next to
   `fix/logging-fairness-2026-11-28`.
2. MVCC table Zero's next waits are the region runtime's `w_rt_metadata`
   and `w_rt_objdir` (17 and 13 µs per commit at 16 workers).
3. `mvcc.offset.zero` fails at 16 workers on the main line and here
   ("direct publication requires storage recovery") and waits 6.3 ms per
   commit on the direct-chain gate at 8: the per-object gate work.
