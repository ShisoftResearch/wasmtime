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

(see the commit list in section 6)

## 5. Evidence

(pending)

## 6. Status

(pending)
