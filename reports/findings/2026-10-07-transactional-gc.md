# Transactional GC implementation and verification

Checkpoint: 2026-10-07. Scope: native transactional object reclamation on the
existing working transaction branch, preserving unrelated changes.

## Result

Unreachable nonpersistent native structs and arrays can now be reclaimed before
Store destruction. `Store::transaction_gc()` returns collection statistics;
`Store::gc(None)` also attempts native collection. The implementation reuses
transactional GC admission and MVCC maintenance rather than allocating these
objects in ordinary WasmGC.

The collector removes unreachable object-table entries and obsolete backing
records, replaces the volatile RAM record allocator, and retains stable live
handles for survivors. A compact retired-handle interval index prevents stale
identities from referring to replacement objects. Persistent mapped descriptors
are retained without modifying their durable file records.

## Root ownership and safety

Native host references now have scoped roots. Use `OwnedTransactionAnyRef` to
retain a value beyond a Caller or RootScope; clones share a pin until the last
clone drops. Dynamic and typed callback capture tests use this explicit
ownership without weakening their abort or stale-identity assertions.

The `textern.convert_tany` wrapper owns a native pin in its ordinary GC-managed
host data. Testing found that retaining only the wrapper otherwise let native
collection reclaim its target, causing a cast failure. Wrapper ownership now
keeps the native graph alive and releases the pin when WasmGC destroys the
wrapper. The wrapper-lifetime regression verifies both directions.

Root enumeration includes host roots, native global/table/element references,
persistent root identities, all loaded persistent slots, and registered
ordinary-GC bridge objects. Native typed graph traversal handles aliases,
cycles, and committed versus aborted changes to reachability.

No native frame rewrite or general machine-stack root walker is introduced.
Collection defers with live Wasm frames, active/suspended local transactions,
pending local finalization, allocated continuations, or concurrent-enabled
component instances. Shared admission and MVCC barriers prevent compaction
while foreign snapshots or pending shared commits require historical versions.
Those admission failures return errors without sweeping.

## Verification ledger

Release tests run offline with the `transaction` and
`transaction,transaction-mvcc` CLI feature profiles. Native graph tests cover
both Copying and DeferredReferenceCounting ordinary collectors.

| Suite | Default | MVCC | Result |
| --- | ---: | ---: | --- |
| Wasmtime transaction unit tests | 603 | 691 | Passed |
| GC, reference boundaries, lifetime stress, call frames, meeting contracts, checked reopen | 41 | 41 | Passed |
| Compiled Kotlin toolset | 14 | 14 | Passed |
| Existing ordinary GC integration regressions | 114 | 114 | Passed |
| Concurrency harness, development and production guests | 12 | 12 | Passed |
| BankDispatch reclamation, development and production guests | 2 | 2 | Passed |
| Value ABI size and ordinary rooting-size unit checks | 2 | Not separately rerun | Passed |

The ledger covers 1,662 successful test executions, excluding repeated focused
reruns. The focused new core GC tests also pass separately: four in default,
five in MVCC. Valid no-default-feature builds pass without transaction support
and with each tested transaction profile plus its required concurrency policy.
Rustfmt checks for the selected implementation/test files and `git diff --check`
pass. Existing compiler and Kotlin warnings remain.

### Native collection regressions

The ten cases in `tests/transaction_gc.rs` verify:

- Scoped cycle/array graphs and duplicate aliases survive compaction, then die
  when their last root expires.
- Owned-root clones keep objects alive until their last independent pin drops.
- WasmGC externalized wrappers keep native targets alive and permit later
  reclamation after the wrapper dies.
- Aborted detaches preserve children; committed detaches reclaim unreachable
  cyclic subgraphs while keeping a host-owned parent alive.
- Expired scopes and wrong-Store values cannot resurrect collected identities.
- Ordinary globals keep volatile targets alive without making them durable.
- Repeated escaping allocations release actual record storage: 100 rounds of
  100 objects per collector, ending each round with zero records, serialized
  volatile bytes, or RAM capacity, and at most one retired-handle interval.
- A thousand committed updates compact to one current record without changing
  the live object's identity or its final value.
- Reentrant collection defers with live guest frames and transaction authority;
  an explicitly owned callback capture survives a successful commit.
- A cyclic volatile graph can be promoted, repeatedly updated, compacted, and
  reopened with correct durable state and no volatile record allocator.

Core tests additionally verify fail-closed dangling graph detection, bounded
root metadata, interval tombstones and forced handle-counter rewind, refusal
to sweep active/suspended transactions, and MVCC snapshot/commit pinning.

### BankDispatch storage bounds

Each runtime profile and guest mode performs 201 successful calls with each
ordinary collector: 1,608 transfers across eight configurations. Each collection
reclaims at least the three per-call source, destination, and payment objects.
Every post-call check requires the exact same surviving object count, current
record count, serialized RAM bytes, and allocator capacity as its warm baseline.

| Guest mode | Surviving objects and records | Volatile record bytes | RAM allocator capacity |
| --- | ---: | ---: | ---: |
| Development | 1,309 | 220,724 | 2,097,152 bytes |
| Production | 392 | 68,016 | 2,097,152 bytes |

Both runtime profiles and both collectors have these same per-mode bounds.
The baseline includes runtime/global-rooted objects; it is not expected to be
an empty heap. Per-transfer garbage no longer accumulates indefinitely.

### Concurrency

The four runtime-profile/guest-mode combinations run eight Kotlin scenarios
each, including both collectors: 32 passed scenarios. Each configuration uses
10,000 source stress rounds and verifies real overlapping calls, shared root
handoff, forced read/write conflicts, terminal user aborts, and final shared
values. Together they validate 320,744 committed transactions, including
320,000 stress updates, and 80 expected user aborts. Conflict attempts are
expected retries, not failures. Native shared-root, cold-child/GC, and
record-install-before-release regressions also pass.

## Reproduction

```sh
cargo test --offline --release -p wasmtime --features transaction --lib runtime::transaction::tests
cargo test --offline --release --features transaction --test transaction_gc --test transaction_reference_boundaries --test transaction_lifetime_stress --test transaction_call_frames --test transaction_reopen --test transaction_meeting_contract
cargo test --offline --release --features transaction --test all gc::
```

Repeat with `transaction,transaction-mvcc`. Compiled Kotlin toolset checks use
`JAVA_HOME=/tmp/transaction-jdk/usr/lib/jvm/java-25-openjdk-amd64`,
`GRADLE_USER_HOME=/tmp/transaction-gradle-home`, and the Gradle 9.5.1 executable
under `/tmp/transaction-gradle/gradle-9.5.1/bin` on PATH.

For the ignored BankDispatch test, set `TWASM_DEUCE_PILOT_WASM` to the
development or production pilot artifact and run
`--test transaction_deuce_pilot deuce_bank_dispatch_gc -- --ignored --nocapture`.
For concurrency, set `TWASM_DEUCE_CONCURRENCY_WASM` to the corresponding
concurrency guest, `TWASM_DEUCE_CONCURRENCY_ROUNDS=10000`, and
`TWASM_DEUCE_RESULTS` to a result-file destination, then run
`--test transaction_deuce_concurrency -- --include-ignored --nocapture`.

Raw logs and concurrency JSON for this run are under
`/tmp/transaction-gc-*.log` and `/tmp/transaction-gc-concurrency-*.json`.
These temporary files are not permanent repository artifacts.

## Remaining limits

- This is quiescent, host-triggered native collection, not allocation-triggered
  collection during an arbitrarily long guest call.
- Loaded persistent objects and registered ordinary-GC bridge objects remain
  conservatively pinned. This pass does not reclaim their durable file records.
- A wrapper destroyed during ordinary `Store::gc` work can release a native pin
  after that call's native pass; a subsequent native pass reclaims the target.
- Roots created directly in the outer Store scope persist until Store destruction;
  temporary host values need bounded RootScopes to be collectible.
- Live-frame, continuation, concurrent component, and general mixed-heap tracing
  are not certified by these tests. Existing unsupported ordinary native-reference
  table and checked durable-table cases are not implemented by this change.
- This pass reruns BankDispatch and concurrency, not the entire Deuce serial
  translation ledger. Earlier unrelated unsupported/design-mismatch cases are
  not claimed fixed by native reclamation.

See [identity and lifetime design](../../docs/shisoft/transaction-object-identity-and-lifetimes.md#reclaiming-volatile-transactional-objects).
