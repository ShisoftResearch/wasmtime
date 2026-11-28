# Sharded MVCC domains: bounded protocol check

Run `python3 check.py` here (Java and `tla2tools.jar`; `TLA_JAR` overrides
`~/.local/lib/tla2tools.jar`). The safe case must finish exhaustively with no
error, deadlock checking on. Each control must fail the way `check.py` names:
an invariant (exit 12) or a deadlock (exit 11). Logs, state counts, the Java
version, the jar hash and the source hashes go to `evidence/`.

Code: `crates/wasmtime/src/runtime/transaction/mvcc/domains.rs` (shards,
`MvccPrepareGuard`, reads, certification lookup), `gc.rs` (prune, full
rebase), `in_place.rs` (collapsed-chain release), `recovered_install.rs`.
Design and attribution: `docs/shisoft/2026-11-28-mvcc-domains.md`.

Scope: four keys in two shards (`a`, `d` in shard 1; `b`, `c` in shard 2),
three writers, one snapshot reader, one pruner, one full rebase.

- `w1` writes `a, b`; `w2` writes `c, d` (disjoint, each spans both shards,
  in opposite key order); `w3` writes `b` (conflicts with `w1`).
- A writer: begins a snapshot; certifies (exclusive permits on its keys,
  first-committer-wins against each key's newest committed stamp, else the
  baseline); registers a pending commit; locks its shard set **in ascending
  order, one shard per step**; appends a pending version to every key under
  them (a key without a chain gets a baseline entry holding the current
  record, stamped at the baseline); unlocks; installs its values into the
  current records; then publishes (stamp = visible + 1), or aborts once:
  abort the record, restore the current records, remove its versions one
  shard at a time.
- The reader: snapshot at the visible timestamp; per read it locks the key's
  shard; a chain answers under the lock; with no chain it reads the current
  record in a second step, still under the lock, then unlocks.
- The pruner: captures the horizon (oldest active snapshot, else visible),
  then prunes one shard under its lock (`prune_for_horizon`).
- The rebase: GC barrier (no snapshot, no pending commit; blocks new ones),
  locks every shard in ascending order, validates every current record
  against the newest committed value (a mismatch fails the rebase), clears
  every chain and sets the baseline to the visible timestamp.

Invariants (all four on every case but the witnesses):

- `SnapshotReads`: a read returns exactly the value committed at its snapshot.
- `FirstCommitterWins`: no committed writer overwrote a version committed
  after its snapshot.
- `CurrentIsNewest`: the current record is the newest committed value once
  no writer of that key is between install and publication or rollback.
- `LocksConsistent`: shard ownership matches each writer's held set.

| Case | Change | Expected |
| --- | --- | --- |
| `safe` | none | no error, no deadlock |
| `bad_lazy_order` | lock each key's shard as it is appended (append order) | deadlock (`w1` holds 1 waits 2, `w2` holds 2 waits 1) |
| `bad_missing_shard` | the shard set leaves out the last key's shard | `SnapshotReads` (reader finds no chain for `b`, the writer appends and installs, the reader reads the uncommitted current record) |
| `bad_prune_ignores_snapshots` | prune at the visible timestamp | `SnapshotReads` |
| `witness_parallel_prepare` | none | `NoParallelPrepare` violated: two disjoint prepares hold different shards at once |
| `witness_spanning_prepare` | none | `NoSpanningPrepare` violated: one prepare holds both shards |

## Abstractions and non-claims

- Safety only; no fairness. Deadlock freedom is TLC's deadlock check over the
  finite system (a `Finished` stutter once every process is done).
- Reads equal writes (read-modify-write); certification and publication are
  atomic steps (the certification permits and the coordinator mutex are
  checked elsewhere: `certification_shards`, `mvcc_snapshot_gc`).
- The home version store (in-place Undo/Redo) is not modelled here. Every
  store interaction that relies on the domains lock is per object
  (`InPlaceStore::select`, `read_home_version`, `register_in_place_homes`,
  the collapsed-chain release), and the `inplace_version_store` models check
  those as atomic steps on one object; with sharding each stays atomic under
  that object's shard. The collapsed-chain release holds one domains shard
  at a time and then store shard locks, the order every other path uses.
- Values are writer ids; one aborted commit at most; two reads, two prunes,
  one rebase.
