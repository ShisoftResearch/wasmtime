# Native offset forwarding-chain regressions

These are executable native Wasm tests using Wasmtime transaction instructions,
actual commit/abort paths, checked file storage, region recovery, and persistent
collection. They do not reproduce the TLA protocol in a Rust simulation.

Implemented against the public API and existing `_internal::transaction_persistence`
exports at `ae4cd0b884`. Runtime files in this shared worktree are being edited
independently. Only the new test target and this helper directory belong to this
test change.

## Fixtures and assertions

`graph.wat` creates exactly 131 live objects: 128 tagged parents sharing one child,
a 128-slot parent array, and an eight-element mutable i32 array. The child points
to itself. Four persistent globals hold the parent array, child, value array, and
an initially null garbage root. Initialization is explicit and runs only on
creation, so recovery cannot conceal root loss by rebuilding the fixture.

- `child_cow_preserves_unchanged_serialized_parent_records` compares actual
  owning-runtime selected serialized object bytes and versions by identity before
  and after changing only the child. Exactly one selected record may change.
  Eager graph closure rewrites incoming offsets in unchanged parents and the
  parent array, so this is intended to be RED on the eager-copy baseline.
  Stable logical root IDs are checked separately.
- `old_host_aliases_arrays_and_cycle_survive_updates_and_abort` captures owned
  host roots before four updates. It reads the old child, first/last parents,
  and value-array aliases after each update and abort, checks all 128 incoming
  edges and the self-cycle, then commits once more after the final abort.
  The write function checks struct/array read-your-writes inside its transaction.
- `repeated_file_reopen_preserves_aliases_and_later_commits` drops each Store
  and Engine, reopens the same checked file storage three times, verifies the
  durable graph, aborts, and commits a new pair. A fourth reopen checks the last
  acknowledged pair. This is in-process recovery with fresh mappings, not a
  process-kill or power-loss test.
- `unsealed_durable_bodies_do_not_hide_later_commit_after_recovery` uses the
  existing pre-LP failure injection, after actual durable body append. It
  discards the failed Store, recovers the previous committed graph, commits a
  successor, and reopens again. Unlike guest `tfail`, this reaches unsealed
  durable body handling. It does not assert a particular aborted-body encoding.
- Three separately named GC tests select `Reference`, `RetainedGraph`, and
  `ParallelSnapshot` through `configure_transaction_components`. Each runs
  three create/reopen rounds with two completed GC cycles per round. Owned
  aliases stay live across updates and GC; durable incoming edges carry the
  graph across recovery. Eight separately committed 65,536-element i32 arrays
  (256 KiB payload each) per round produce dead source chunks; their root is
  cleared before GC. The tests require at least one reported physical chunk
  retirement across these cycles, check the live graph and old host aliases
  after collection, then update/collect/clear and recover empty roots.
- With `transaction-mvcc`, `snapshots.rs` runs `snapshots.wat` in two Stores
  sharing a real file-backed runtime through existing test exports. An imported
  callback commits values 20 and 30 in the writer while the reader remains
  inside its native transaction with captured struct and array references.
  That reader must return `(10,10,10,10)`; a subsequent reader must return
  `(30,30)`. Both writer commits check read-your-writes. The callback waits for a scoped writer thread, so the two Stores use
  separate transaction TLS while the reader snapshot stays active. There are
  no sleeps or timing-dependent races. This runtime-sharing fixture is
  distinct from the checked, one-Store recovery fixture.

The snapshot harness also holds the original struct/array aliases across 64
writer commits. It must retain value 10 for the active old reader, then expose
the final committed pair to a fresh transaction. This exercises a long immutable
history while forward links may be shortened.

Both visibility profiles run the same checked GC/recovery tests. GC is always
quiescent: no active or suspended transaction or old MVCC reader is present
during collection/movement. With `transaction-gc-offset-moving`, `ParallelSnapshot`
runs the same moving epoch as `RetainedGraph` (item E, 2026-11-20); before that
it was excluded there.
Only checked file storage is covered; no DAX or transactional-linear-memory
durability claim is made. The ordinary Wasm collector is Copying; these tests
vary the three *persistent* collectors.

## Physical observation and remaining limits

`offset_forward_chain_publications_for_test(&mut Store<T>)` is exported through
`wasmtime::_internal::transaction_persistence`. Its implementation lives in
`runtime/transaction/chain_test_api.rs`. It holds the existing runtime's
quiescent observation interlock and reads its mapped durable log. It never
reopens a path, acquires another execution owner, installs recovery state,
repairs cells, or grants mutation authority.

The hook returns owned current object records with exact physical words,
canonical publication keys, application bytes and decoded stored references.
It also returns selected ordinary root body coordinates, versions, exact bytes,
and stored physical words. Both COW tests observe the same live Store before
and after updates. The physical test performs three child updates and verifies
that every unchanged parent/array and ordinary root keeps those exact facts.
It then reads all 128 incoming edges, the self-cycle, and old host aliases.

The hook deliberately rejects selected GC control: carried root facts do not
necessarily retain ordinary root-body coordinates. It does not inventory LP
log-slot identities, prove post-GC topology-checkpoint membership, identify a
retired forwarding intermediate, or force an old snapshot to start from a
new physical alias. GC/recovery semantics remain covered by the separate
collector tests and require the parent's native runs.

## Parent integration and proposed commands

The current root manifest has automatic integration-test discovery enabled;
no manifest change is necessary. If the parent disables discovery, the minimal
explicit target declaration is:

```toml
[[test]]
name = "transaction_offset_forward_chain"
path = "tests/transaction_offset_forward_chain.rs"
required-features = ["transaction-address-offset", "cranelift", "wat", "gc-copying"]
```

Enable at least one persistent collector when running the target. To cover all
three selected collectors in both visibility profiles, run these **only after
the parent allocates its local Cargo directory/build slot** (no Cargo was run
while authoring these tests):

```sh
CARGO_TARGET_DIR="$OFFSET_CHAIN_CARGO_TARGET" CARGO_BUILD_JOBS=1 \
cargo test --test transaction_offset_forward_chain --no-default-features \
  --features transaction-address-offset,cranelift,wat,gc-copying,transaction-gc-reference,transaction-gc-retained,transaction-gc-parallel \
  -- --test-threads=1

CARGO_TARGET_DIR="$OFFSET_CHAIN_CARGO_TARGET" CARGO_BUILD_JOBS=1 \
cargo test --test transaction_offset_forward_chain --no-default-features \
  --features transaction-address-offset,transaction-mvcc,cranelift,wat,gc-copying,transaction-gc-reference,transaction-gc-retained,transaction-gc-parallel \
  -- --test-threads=1
```

For the eager-copy RED check, append the exact test-name filter
`child_cow_preserves_unchanged_serialized_parent_records` before `--` to the
first command. An optional retained moving run adds
`transaction-gc-offset-moving` and selects the retained GC test; repeat with MVCC.
Adding `transaction-gc-parallel` also runs the parallel GC test under movement.

## Validation recorded during authoring

- No Cargo invocation, remote job, upstream message, or manifest edit was
  performed by the test author. The later observation hook adds a hidden
  read-only API and offset-gated module/re-export declarations.
- `rustfmt --edition 2024 --check` parsed both new Rust files successfully.
  This is formatting/syntax validation, **not Rust type checking**.
- Existing local binary
  `/home/shisoft/Dropbox/Code/Research/wasmtime/target/release/wasmtime`
  reports `49.0.0-dev (aec3e5725 2026-09-02)`.
- That binary ran `run --invoke initialize graph.wat` successfully and ran
  `run --invoke fixture_smoke graph.wat`, returning three values `22`, `22`,
  `1`. The smoke entry executes initialization, a pair update, an abort, a
  later pair update, and a graph read in separate native transaction blocks.
  This CLI execution uses volatile storage and does not establish persistence.
- It also compiled/instantiated `snapshots.wat` and executed `initialize`, with
  a no-op `host.advance` supplied by a tiny preloaded module. This validates
  guest instructions/types, not the overlapping Store/MVCC scenario.
- **Native no-cascade RED is not recorded by the test author.** The parent
  compiled the first COW target; its run stopped on an execution-owner error
  before a passing COW assertion was established. The parent subsequently
  reported native v4 with five passing tests, including the new physical
  publication assertion, and three remaining GC failures. These are parent-run
  results; the test author did not invoke Cargo. The overlapping snapshot and
  full collector matrix still require their own recorded runs. Passing the CLI smoke does not
  qualify forwarding chains or imply that any new runtime feature works.
