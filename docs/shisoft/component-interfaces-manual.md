# Transactional Wasmtime: Component Interface Manual

This manual describes the component interfaces of the transactional,
persistent WebAssembly runtime in this fork of Wasmtime. It is written for two
readers: someone who wants to build, configure or extend a component, and the
thesis, which cites the interfaces and their guarantees.

Sections 1–5 describe the code at commit `51100ce5e6` (2026-11-18), the tested
base of the thesis freeze. Section 0.5 lists the changes landing before the
freeze tag and the sections they affect; each such passage is marked
**changing**. Paths are relative to the repository root unless they start with
a crate name. A `path:line` reference points into `51100ce5e6`.

## 0.1 Component map

The runtime is assembled from six component families. Each has one interface
and several implementations. All are chosen at build time: one Cargo feature
per family selects the implementation, and the runtime refuses at
initialization to substitute a different one
(`crates/wasmtime/src/runtime/transaction/components.rs`,
`TransactionBuildComponents::validate`).

| Family | Interface | Implementations | Selected by | Section |
| --- | --- | --- | --- | --- |
| Concurrency control | `TransactionConcurrencyControl` trait (`transaction/concurrency/mod.rs`) | lock-based, no-wait, optimistic validation, strict 2PL, timestamp ordering, wait-die, wound-wait | exactly one `transaction-cc-*` feature (default `transaction-cc-lockbased`) | 1 |
| Visibility | `TransactionVisibility` (`transaction/visibility.rs`) | single-version, MVCC | `transaction-mvcc` | 1 |
| Durability logging | `TransactionLoggingScheme` and the prepare / commit point / finish sequence driven by `TransactionState` | Zero (out-of-place versions), Undo, Redo (in-place homes) | `transaction-logging-undo`, `transaction-logging-redo`; neither means Zero | 2 |
| Persistent GC | `TransactionPersistentCollector`; `Store::transaction_persistent_gc` | Reference, RetainedGraph (default), ParallelSnapshot | `transaction-gc-reference`, `-retained`, `-parallel` | 3 |
| Storage backend and addressing | `DurableMappedBytes` → block-region backend → durable log; `TransactionAddressingMode` | volatile, file-backed, DAX PMEM (fsdax), Optane, CXL; object table or persistent offsets | `TransactionStorageConfig` at run time; `transaction-storage-optane`, `-cxl`, `transaction-address-offset` at build time | 4 |
| Guest interface | Wasm extensions (`tfunc`, `tglobal`, `pglobal`, `tmemory`, `tstruct`/`tarray`/`tref`, `tfail`), the `twasm_intrinsics` ABI, the host `Store` API | Rust SDK + `twasm-rust` rewriter; Kotlin SDK + `twasm-kotlin` | the guest's toolchain | 5 |

The interfaces are deliberately narrow. A policy, scheme or collector sees only
granule identities, versions, and the persistence primitives of the storage
layer. No component reaches into another's state; cross-component rules are
enforced in one place (0.3).

## 0.2 Selecting a build

A build is one point in the product of the families. Cargo features fix it:

```sh
# Default: lock-based CC, single-version, Zero logging, RetainedGraph GC,
# object-table addressing.
cargo build -p wasmtime

# MVCC with optimistic validation
cargo build -p wasmtime --no-default-features \
  --features "<default features>,transaction-gc-retained,transaction-cc-optimistic-validation,transaction-mvcc"

# Undo logging (in-place object homes)
cargo build -p wasmtime --features transaction-logging-undo
```

`scripts/transaction-cc-bench.py` holds the canonical default feature list
(`BASE_FEATURES`); `scripts/transaction-component-modules-check.py` builds all
14 concurrency-control × visibility profiles and checks from the compiler's
dependency info that only the selected policy and visibility modules are
linked.

Two mechanisms keep a build honest:

- `compile_error!` in `transaction/config.rs` rejects zero or two
  concurrency-control features.
- `TransactionBuildComponents::validate` rejects a configuration that asks for
  a component the build does not contain, instead of silently substituting
  the compiled one.

## 0.3 Combination rules

Not every point in the product is supported. The rules live in
`TransactionLoggingScheme::validate_components`
(`transaction/logging/mod.rs:109-151`) and the collector selection
(`transaction/collector.rs`). They are part of the design and should be stated
with any result:

| Rule | Reason |
| --- | --- |
| Undo/Redo require single-version visibility | MVCC readers need old versions, which an in-place write destroys. Using the undo log as a version store is future work. |
| Undo/Redo require object-table addressing | Direct offsets name physical versions; an in-place home has one location. |
| Undo/Redo require a lock-based policy (not optimistic validation or timestamp ordering) | Those policies read object bytes without excluding a committer and could observe a home mid-commit. Supporting them needs a per-home sequence word or latched reads. |
| Undo/Redo require the Reference collector | It never overlaps a transaction, so it never sees a home mid-update. |
| Offset-moving GC requires offset addressing and the retained collector | `transaction-gc-offset-moving` implies both. |
| Native Optane/CXL storage rejects transactional linear memory | Their recovery contract covers object roots only (`reopen.rs:85`). DAX linear memory is reachable through the internal tmemory configuration. |

## 0.4 Format identifiers

Durable images carry the identifiers recovery checks before it trusts
anything:

- `REGION_MAGIC` = `TRG5` (`vm/memory/tmemory/durable_log.rs`). TRG5 introduced
  the 8-byte atomic metadata gate; earlier images are rejected.
- The manifest byte records the logging scheme (bits 4–5: Zero 0, Undo 1, Redo
  2) and the collector's recovery format. A store created by one build is
  reopened only by a build with the same scheme.
- Redo record formats are accepted only by Redo builds.

## 0.5 Changes landing before the freeze

Each item is on its own branch, tested on its own, and merged before one final
test matrix. This manual will be updated for each one when it merges.

| Change | Branch | Affects | Interface impact |
| --- | --- | --- | --- |
| Crash-safe live growth of DAX linear memory (five fenced steps; commit point is the first payload block's `chunk_blocks` word; open trusts the header over a longer file) | `research/dax-live-growth-2026-11-18` | 4.2, 4.3 | none; on-disk format unchanged |
| Undo keeps its stream lease when commit cleanup already finished (`take_completed_cleanup`) | `research/undo-lease-hold-2026-11-18` | 2.5 | none (internal runtime query) |
| Object publication fences its log entries before the commit LP (was flush only; on DAX/CXL the commit bit could persist first) | same branch | 2.3 | none |
| Rust allocator chunk hint and SDK transaction depth kept in rewriter-provided `tglobal`s, so an abort rolls them back (fixes MVCC allocation starvation) | `research/rust-alloc-hint-2026-11-18` | 5.2, 5.3, 5.4 | **yes**: two new `twasm_intrinsics` imports, `__twasm_chunk_hint_get/set` |
| Mixed-chunk compaction for in-place homes (Undo/Redo), run once after the whole-dead pass under a single attached Store | `research/inplace-compaction-2026-11-18` | 3.4, 3.9 | none; new admission rule |

Kept as a design trade-off, not changed: commits that log only images (Rust
linear memory, pure in-place updates) take a fresh stream each, so their whole
log block can be retired once a newer stream commits. Keeping the stream would
need a new durable prefix-trim authority in recovery. The cost is one log
block allocation (about four fences) per such commit; at most two log blocks
per Store are live.

## 0.6 What writing this manual found

The section authors read the code against its documentation. Findings, and
what was done:

| Finding | Status |
| --- | --- |
| Object publication flushed its log entries without a fence before the commit bit (`persist.rs:4413`) | fixed (0.5) |
| SDK `TRANSACTION_DEPTH` lives in ordinary memory and is decremented only by a destructor, which an abort skips | fix in progress with the allocator change |
| `LockBased` and `WoundWait` make identical decisions (older wounds younger; younger aborts) | documented; see 1.4 |
| `WouldWait` never blocks: `TransactionState::handle_conflict_action` turns it into an abort of the requester, so wait-die behaves like no-wait apart from the error. Retries get a fresh transaction id, so the classic age-priority guarantee of wait-die and wound-wait does not hold across retries | documented; open design question for the thesis |
| Timestamp ordering never prunes `read_timestamps` / `write_timestamps` (volatile; grows by one entry per granule ever touched) | open: needs a low-watermark of issued-but-unreleased transaction ids |
| Module comment in `region_runtime/log_streams.rs` said every transaction leases a fresh stream | fixed |
| `docs/shisoft/2026-11-10-offset-addressing-integration.md` says interleaved marking is off in offset builds; the code allows it | doc to update |
| The 2026-11-04 GC design note says default builds use exclusive GC; the default schedule interleaves when the collector is incremental | doc to update |
| Ignored real-PMEM tests return early, and pass, when their environment variables are unset | listed in 4.8 with every variable |

Each section ends with its own open questions.

## 0.7 Reading order

- To build and run a transactional guest: 5, then 0.2.
- To add a concurrency-control policy: 1.2, 1.9, then 0.3.
- To reason about crash consistency: 2.3–2.4, 4.2, 3.5.
- To add a storage backend: 4.1, 4.7.


---

# 1. Concurrency control and visibility

Source: commit `51100ce5e6` (worktree `logging-schemes-2026-11-14`).
Paths without a prefix are relative to `crates/wasmtime/src/runtime/transaction/`.
Paths that start with `crates/`, `scripts/`, `tests/` or `docs/` are relative to the repository root.

This section covers two build-time components:

- **Concurrency control (CC).** It decides whether a transaction may read or write a granule. It also decides what happens on a conflict.
- **Visibility.** It decides which version of a granule a transaction reads. The choices are single-version and MVCC.

Both components are chosen by Cargo features. They are not runtime switches. A configuration can only *require* the compiled choice. It cannot change it.

---

## 1.1 Shared vocabulary

### `GranuleId` — the unit of conflict

`granule.rs:8-48`

```rust
pub(crate) enum GranuleId {
    TMemory { instance: Option<u32>, memory_index: u32, granule_index: u64 },
    TMemorySize { instance: Option<u32>, memory_index: u32 },
    TGlobal { volatile_owner: Option<u64>, instance: Option<u32>, global_index: u32 },
    TTable { instance: Option<u32>, table_index: u32, granule_index: u64 },
    TTableSize { instance: Option<u32>, table_index: u32 },
    TData { instance: Option<u32>, data_index: u32 },
    TElem { instance: Option<u32>, elem_index: u32 },
    Object { object_id: ObjectId },
    VolatileObject { object_table_domain: u64, object_id: ObjectId },
}
```

- A `TMemory` granule is 64 bytes (`TMEMORY_GRANULE_SHIFT = 6`, `granule.rs:315`).
- A `TTable` granule is 16 elements (`TTABLE_GRANULE_SIZE`, `granule.rs:318`).
- Persistent objects use one `Object` key for the whole object. The durable log still separates struct and array record domains (`granule.rs:60-62`).
- `Ord` is implemented by hand (`granule.rs:68`). Variants are ordered by `domain_order()` (`granule.rs:51`), then by their fields. All `BTreeMap`/`BTreeSet` policy state and the certification reservation order depend on this order.
- `granule_hash()` (`concurrency/mod.rs:43`) mixes the derived `Hash`. Both the lock authority (`region_runtime/lock_authority.rs:129`) and the certification authority (`concurrency/optimistic_certification.rs:71`) shard on its top 6 bits (64 shards).

### `TransactionId` as timestamp

`concurrency/mod.rs:133-145`

```rust
type TransactionTimestamp = TransactionId;
fn timestamp_for_transaction(transaction: TransactionId) -> TransactionTimestamp;
fn is_older(requester: TransactionId, owner: TransactionId) -> bool;   // requester < owner
fn is_younger(requester: TransactionId, owner: TransactionId) -> bool; // requester > owner
```

The transaction id *is* the timestamp. Ids come from a monotonic counter. In the shared region runtime the counter starts at 10 001 (`region_runtime.rs:815`, `allocate_transaction_id` at `region_runtime.rs:1128`). A smaller id is an older transaction.

### `TransactionConflictAction`

`concurrency/mod.rs:164-192`

```rust
pub(crate) enum TransactionConflictAction {
    Continue,
    AbortOther(TransactionId),
    WouldWait(TransactionId),
}
impl TransactionConflictAction {
    pub(crate) fn aborted_transaction(self) -> Option<TransactionId>;
    pub(crate) fn would_wait_owner(self) -> Option<TransactionId>;
}
```

| Variant | Meaning | What the runtime does |
| --- | --- | --- |
| `Continue` | Access granted. | Nothing more. |
| `AbortOther(t)` | Access granted. The policy has already released `t`'s policy state ("wounded" it). | Marks `t` conflict-aborted in every shard (`region_runtime.rs:3194-3236`). Refreshes the caller's read version (`state.rs:2893-2898`). `t` fails at its next terminal step with `"transaction was conflict-aborted by another transaction"` (`state.rs:3335-3347`). |
| `WouldWait(owner)` | Access not granted. The policy would block on `owner`. | **Does not block.** `handle_conflict_action` (`state.rs:3398`) turns it into the error `"transaction conflict would wait for transaction N"`. The requester aborts. |

A refusal is not an action. It is an `Err` whose message starts with `"transaction read conflict"` or `"transaction write conflict"`.

---

## 1.2 Interface: `TransactionConcurrencyControl`

### Purpose

The per-granule admission and validation policy. It owns no data values. It only tracks owners, readers, recorded versions and timestamps.

### Files and key types

| Item | Location |
| --- | --- |
| Trait | `concurrency/mod.rs:194-268` |
| Selected type alias `SelectedConcurrencyControl` | `concurrency/mod.rs:118-131` |
| Facade `ConcurrencyControlState` | `concurrency/mod.rs:270-451` |
| Commit certification authority | `concurrency/optimistic_certification.rs` |
| Seven policies | `concurrency/{lock_based,no_wait_abort,optimistic_validation,strict_2pl,timestamp_ordering,wait_die,wound_wait}.rs` |
| Sharded host of the policy (shared runtime) | `region_runtime/lock_authority.rs`, `region_runtime.rs:3194-3400` |
| Callers | `state.rs:2868-2940` (acquire), `state.rs:2966` (commit), `crates/wasmtime/src/runtime/vm/libcalls.rs:1303`, `:1662` (commit libcalls) |

### Methods

```rust
pub(crate) trait TransactionConcurrencyControl {
    fn acquire_granule_read(&mut self, transaction: TransactionId, granule: GranuleId,
        current_version: u64) -> Result<TransactionConflictAction>;
    fn acquire_granule_write(&mut self, transaction: TransactionId, granule: GranuleId,
        current_version: u64) -> Result<TransactionConflictAction>;
    fn validate_read(&self, transaction: TransactionId, granule: GranuleId,
        current_version: u64) -> Result<()>;
    fn validate_write(&self, transaction: TransactionId, granule: GranuleId,
        current_version: u64) -> Result<()>;
    fn refresh_read_version(&mut self, transaction: TransactionId, granule: GranuleId,
        current_version: u64);
    fn release_transaction(&mut self, transaction: TransactionId);
    fn release_transaction_result(&mut self, transaction: TransactionId) -> Result<()>; // default: release, Ok
    fn owner_for_granule(&self, granule: GranuleId) -> Option<TransactionId>;
    fn read_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId>;
    fn write_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId>;
    fn commit_transaction_result(&mut self, _transaction: TransactionId) -> Result<()>; // default: Ok
    // #[cfg(test)] hooks: remove_owner_for_granule_for_test, remove_write_version_for_test,
    // committed_transactions_for_test, fail_commit_transaction_once_for_test
}
```

Contracts, as the seven implementations and their callers use them:

| Method | Inputs / outputs | Contract |
| --- | --- | --- |
| `acquire_granule_read` | Requester, granule, the granule's current version. Returns an action or a conflict error. | Called on first read of a granule in the transaction (single-version), or on reads of unversioned granules (MVCC). Must be idempotent for repeat calls with the same version. If a version is already recorded for `(transaction, granule)` and differs, it must fail with a read-version-mismatch error. Must not record state when it returns `WouldWait` or an error. |
| `acquire_granule_write` | Same. | Called before the first write. Must fail if the transaction recorded a different read version for this granule. On success the policy must be able to answer `validate_write` for this pair. |
| `validate_read` | Same, read-only. | Called at commit for each read granule. Fails if another transaction owns the granule (owner-based policies) or the recorded read version differs from `current_version`. A granule with no recorded version passes. |
| `validate_write` | Same, read-only. | Called at commit for each written granule. Owner-based policies require ownership. Ownerless policies require the recorded write version to equal `current_version`. |
| `refresh_read_version` | No result. | Overwrites an *existing* recorded read version. Never creates one. Called after a wound so the requester's record matches the version after the victim's cleanup. |
| `release_transaction[_result]` | — | Drops every owner, reader and version entry of the transaction. Called on commit, abort and wound. Must be idempotent. |
| `owner_for_granule` | Current exclusive owner, if any. | Ownerless policies return `None`. The shared runtime uses this to take a one-shard fast path when there is no foreign owner (`region_runtime.rs:3194-3224`). |
| `read_/write_granules_for_transaction` | Footprint. | Used by the local (non-shared) path. The shared runtime keeps footprints in `TransactionState::read_granules`/`write_granules` instead, because each shard has its own policy instance. |
| `commit_transaction_result` | — | Called once per touched shard after the commit is applied (`region_runtime.rs:3346-3366`, `state.rs:3252-3261`). Only `TimestampOrdering` uses it. |

All conflict errors are created with `bail!(kind.message())`. Each policy has a private `*ConflictKind` enum with a test alias (for example `concurrency/lock_based.rs:21-49`).

### Where `current_version` comes from

The caller computes it. The policy never reads storage.

1. The libcall computes a backend version (`crates/wasmtime/src/runtime/vm/libcalls.rs:8643`, `current_granule_version`):
   - `TMemory`: the tmemory sidecar's per-granule version.
   - `Object` / `VolatileObject`: `TransactionState::current_object_version_for_granule` (`state.rs:3133`). With a shared runtime this is the shared semantic write version. Under MVCC, persistent objects use the directory version instead (`region_runtime.rs:1481`).
   - All other kinds: `TransactionState::versioned_granule_version` (`state.rs:3098`).
2. `TransactionState::current_version_for_granule` (`state.rs:3102-3131`) may replace it:
   - Single-version, not strict 2PL, shared runtime: use the shared `granule_versions` map (`region_runtime.rs:3478`) for every granule except `TMemory`. Use it for `TMemory` too when the policy is optimistic validation or timestamp ordering, or when storage is shared file-backed.
   - Otherwise, kinds that pass `granule_uses_transaction_state_version` (`mod.rs:374`: memory size, globals, tables, table size, data, elem) use the state or shared-runtime version map. Other kinds keep the backend version.
3. Versions advance by `bump_versioned_granules` (`state.rs:3469`, shared form `region_runtime.rs:3488`). It runs over a commit's or a conflict-aborted transaction's write set. The shared form locks all affected shards and adds 1 to each version.

### `ConcurrencyControlState` (the facade)

`concurrency/mod.rs:270-451`

```rust
pub(crate) struct ConcurrencyControlState {
    policy: SelectedConcurrencyControl,
    #[cfg(any(not(feature = "transaction-cc-strict-2pl"), feature = "transaction-mvcc"))]
    commit_certification: Arc<OptimisticCertificationAuthority>,
}
impl ConcurrencyControlState {
    pub(crate) fn for_config(policy: ConcurrencyControl) -> Result<Self>;          // :281
    pub(crate) fn sharing_certification(&self) -> Self;                             // :288
    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn acquire_mvcc_granule_write(..) -> Result<TransactionConflictAction>; // :320
    #[cfg(not(feature = "transaction-cc-strict-2pl"))]
    pub(crate) fn acquire_optimistic_certification(&self, transaction: TransactionId,
        reads: &BTreeSet<GranuleId>, writes: &BTreeSet<GranuleId>)
        -> Result<OptimisticCertificationPermit>;                                   // :391
    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn acquire_mvcc_certification(..) -> Result<MvccCertificationPermit>; // :409
}
```

- `for_config` calls `ensure_compiled_for_build` and returns the default state.
- `sharing_certification` returns an empty policy that shares the same certification authority. The lock authority builds its 64 granule shards this way (`region_runtime/lock_authority.rs:90-105`). So policy state is **per shard**, and certification is **per runtime**.
- The facade also implements the trait by delegation (`concurrency/mod.rs:453-527`).
- `acquire_mvcc_granule_write` currently calls the same `acquire_granule_write` as the single-version path.

---

## 1.3 Commit certification authority

`concurrency/optimistic_certification.rs`

### Purpose

It makes "validate, then apply" atomic for overlapping commits. Without it, an ownerless policy could validate two commits that each invalidate the other. It is a sharded table of reader/writer latches, held only during commit.

### Types and methods

```rust
pub(crate) enum CertificationMode { Shared, Exclusive }                      // :17
pub(crate) struct OptimisticCertificationAuthority { shards: [Shard; 64], .. } // :108
impl OptimisticCertificationAuthority {
    pub(crate) fn acquire(self: &Arc<Self>, transaction: TransactionId,
        reads: &BTreeSet<GranuleId>, writes: &BTreeSet<GranuleId>)
        -> Result<OptimisticCertificationPermit>;                             // :198
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn quarantine_for_recovery(&self) -> Result<()>;              // :166
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn reset_after_validated_recovery(&self) -> Result<()>;       // :180
}
pub(crate) struct OptimisticCertificationPermit { .. }                       // :401
impl Drop for OptimisticCertificationPermit { .. }                           // :421
```

`acquire` contract:

- Reads become `Shared` latches. Writes become `Exclusive` latches. A write subsumes a read of the same granule (`sorted_reservations`, `:386`).
- Reservations are sorted by shard (`sharded_reservations`, `:374`). Shards are locked in ascending order.
- All or nothing. If every latch is compatible, it reserves all of them and returns a permit.
- If one shard blocks, it releases the others, keeps the blocking shard, rechecks, and then waits on that shard's `Condvar`. After waking it starts over. **This is the only blocking wait in the CC layer.**
- Errors: lock poisoning; and, in address-offset builds, `"optimistic certification recovery required"` after `quarantine_for_recovery`.
- Dropping the permit releases latches one shard at a time and notifies waiters only if the shard's waiter count is nonzero.

Wait time is recorded under the `w_cc_certify` and `w_cc_certify_release` wait timers.

### Who uses it

| Build | Certification at commit |
| --- | --- |
| Single-version, any policy except strict 2PL | `acquire_active_optimistic_certification` (`state.rs:1815`) around read/write validation and apply (`state.rs:2982`, `crates/wasmtime/src/runtime/vm/libcalls.rs:1352-1356`). |
| Single-version, strict 2PL | None. The held 2PL locks already exclude conflicting commits. |
| MVCC, any policy | `acquire_active_mvcc_certification` (`state.rs:1829`, shared form `region_runtime.rs:3391`). After latching, each granule in `reads ∪ writes` must have `latest_committed_timestamp(granule) <= snapshot`. Otherwise `"transaction MVCC certification conflict on …"`. |

---

## 1.4 The seven policies

### Selection

Exactly one policy is compiled.

- Cargo features: `crates/wasmtime/Cargo.toml:210-216` (`transaction-cc-lockbased`, `-nowait-abort`, `-optimistic-validation`, `-strict-2pl`, `-timestamp-ordering`, `-wait-die`, `-wound-wait`). Each enables `transaction`.
- `transaction-cc-lockbased` is in the default feature set (`crates/wasmtime/Cargo.toml:163`). To pick another policy you need `--no-default-features` plus the other features you need (see `docs/shisoft/2026-11-10-wasmtime-component-modules.md`).
- `config.rs:7-102`: `compile_error!` for every pair of CC features ("select exactly one transaction concurrency-control feature").
- `config.rs:104-124`: `compile_error!` when `transaction` is on and no CC feature is ("transaction requires one transaction concurrency-control feature").
- `concurrency/mod.rs:50-68` compiles only the selected module. `lock_based.rs` is also compiled when `transaction` is off.
- `ConcurrencyControl` (`config.rs:237`, public as `wasmtime::TransactionConcurrencyPolicy`, `mod.rs:149`) names the policies. `default_for_build()` (`config.rs:255`) returns the compiled one. `ensure_compiled_for_build()` (`config.rs:305`) fails with "transaction concurrency-control policy X is not compiled into this build; selected policy is Y".
- Checks run in `TransactionConfig::set_concurrency_control` (`config.rs:618`), `ConcurrencyControlState::for_config`, and `TransactionBuildComponents::validate` (`components.rs:62`), which `Store::configure_transaction_components` calls through `TransactionComponentConfig::validate` (`components.rs:205`, `crates/wasmtime/src/runtime/store.rs:974`).

### Behaviour

| Policy (file) | State kept | Read rule | Write rule | Conflict outcome | Blocks? |
| --- | --- | --- | --- | --- | --- |
| `LockBased` (`lock_based.rs:12`) | `owners: granule→tx`, `read_versions: (tx,granule)→u64` | Foreign owner: if requester is older, wound the owner (`AbortOther`); else fail. Record version. | Same resolution, then become owner. | Older wins by wounding; younger fails. | No |
| `NoWaitAbort` (`no_wait_abort.rs:10`) | `owners`, `read_versions` | Any foreign owner → fail. | Any foreign owner → fail. | Requester always fails. | No |
| `StrictTwoPhaseLocking` (`strict_2pl.rs:8`) | `readers: granule→{tx}`, `writers: granule→tx`, `read_versions` | Foreign writer → fail. Add to readers. | Foreign writer → fail. Any other reader → fail (`WriteReadLockedByOther`). Upgrade only for the sole reader. | Requester fails (no-wait 2PL). | No |
| `WoundWait` (`wound_wait.rs:11`) | `owners`, `read_versions` | Older requester wounds the younger owner; younger requester fails. | Same. | Older wins. | No |
| `WaitDie` (`wait_die.rs:8`) | `owners`, `read_versions` | Older requester → `WouldWait(owner)`, no state change; younger → fail. | Same. | Runtime converts `WouldWait` to an abort of the requester. | No (see limits) |
| `OptimisticValidation` (`optimistic_validation.rs:8`) | `read_versions`, `write_versions` | Record version; mismatch with own record → fail. | Record version; mismatch → fail. No owner. | Detected at commit by version validation under certification latches. | Only at certification |
| `TimestampOrdering` (`timestamp_ordering.rs:11`) | `read_timestamps: granule→ts`, `write_timestamps: granule→ts`, `read_versions`, `write_versions` | Fail if `ts < write_ts(g)`. Raise `read_ts(g)` to `max`. Record version. | Fail if `ts < read_ts(g)` or `ts < write_ts(g)`. Record version. No owner. | Requester fails. `write_ts` advances only in `commit_transaction_result` (`:111`). | Only at certification |

Notes on the table:

- Every policy except the two ownerless ones (`OptimisticValidation`, `TimestampOrdering`) validates at commit that it still owns its writes. All policies validate recorded read versions at commit.
- `LockBased` and `WoundWait` have the same decision logic in this commit. `LockBased` compares ids directly (`transaction < owner`, `lock_based.rs:228`). `WoundWait` uses `is_older` (`wound_wait.rs:204`), which is the same comparison. `LockBased` differs only in its test hooks (`committed_transactions_for_test`, `fail_commit_transaction_once_for_test`).
- In the shared runtime an older requester never wounds an owner that has started its terminal commit. `check_terminal_owner_conflict` (`region_runtime.rs:3908`) fails the requester instead. Ownerless policies return `Continue` in that case (test `shared_region_runtime_terminal_owner_cannot_be_preempted`, `tests.rs:10874`).

### How conflicts surface

| Where | What the guest or host sees |
| --- | --- |
| Structured commit (`transaction_commit_structured`, `crates/wasmtime/src/runtime/vm/libcalls.rs:687`) | The transaction is aborted. The builtin returns `1` instead of `0`. |
| `tref.cast_read` / `tref.cast_write` (`libcalls.rs:3448`, `:3480`) | The transaction is aborted and a structured failure is set (`fail_allocated_objects`, code 0). Later `ttry`/`tfunc` entry builtins see `structured_failure_pending()` and return `2` (`libcalls.rs:357`, `:371`). Guests read the code with `transaction_failure_code`. |
| Other transactional accesses (for example `transaction_tmemory_load`, `libcalls.rs:4600`; `transaction_tglobal_get`, `:3512`) | `abort_active_transaction_on_error` (`libcalls.rs:7696`) aborts the transaction. The error propagates as a trap. |
| Host boundary | A structured failure still pending when Wasm returns becomes the error `"uncaught transaction failure with code N"` (`crates/wasmtime/src/runtime/func.rs:1780-1786`). |

Classification is by message text. `transaction_error_is_conflict` (`libcalls.rs:665`) matches `"transaction read conflict"`, `"transaction write conflict"`, `"transaction conflict would wait"`, `"transaction was conflict-aborted"` and `"transaction MVCC certification conflict"`. It returns false if any cause contains `"failed to abort"`.

**The runtime never retries.** Retry belongs to the guest (re-enter the transaction after commit returns 1 or after a structured failure) or to the host.

---

## 1.5 Interface: `TransactionVisibility`

### Purpose

It chooses the value a transactional read returns. Single-version returns the current value. MVCC returns the newest version committed at or before the transaction's snapshot.

### Files and key types

| Item | Location |
| --- | --- |
| Trait | `visibility.rs:14-84` |
| `CommitTimestamp = u64`, `BASELINE_TIMESTAMP = 0` | `visibility.rs:87`, `:90` |
| `SelectedTransactionVisibility`, `SelectedVisibilitySnapshot` | `visibility.rs:92-99` |
| `VisibilityReadContext { visibility, snapshot }` | `visibility.rs:103` |
| `SingleVersionVisibility` | `visibility/single_version.rs:9`, impl `:17` |
| `MvccVisibility(Arc<MvccRuntime>)` | `mvcc/visibility.rs:11`, impl `:108` |
| `TransactionVisibilityMode { SingleVersion, Mvcc }` (public) | `components.rs:11` |

### Methods

```rust
pub(crate) trait TransactionVisibility: Clone + core::fmt::Debug + Default {
    type Snapshot: core::fmt::Debug;
    fn begin_snapshot(&self) -> Result<Self::Snapshot>;
    fn snapshot_timestamp(snapshot: &Self::Snapshot) -> CommitTimestamp;
    fn finish_snapshot(&self, snapshot: Self::Snapshot) -> Result<()>;
    fn read_memory<F: FnOnce() -> Result<Vec<u8>>>(&self, snapshot: CommitTimestamp,
        granule: GranuleId, current: F) -> Result<Vec<u8>>;
    fn read_memory_size<F: FnOnce() -> Result<u64>>(&self, snapshot: CommitTimestamp,
        granule: GranuleId, current: F) -> Result<u64>;
    fn read_global<F: FnOnce() -> Result<GlobalSnapshot>>(&self, snapshot: CommitTimestamp,
        granule: GranuleId, current: F) -> Result<GlobalSnapshot>;
    fn read_table<F: FnOnce() -> Result<TableGranuleSnapshot>>(&self, snapshot: CommitTimestamp,
        granule: GranuleId, current: F) -> Result<TableGranuleSnapshot>;
    fn read_table_size<F: FnOnce() -> Result<u64>>(&self, snapshot: CommitTimestamp,
        granule: GranuleId, current: F) -> Result<u64>;
    fn read_object<F: FnOnce() -> Result<Option<ObjectPayload>>>(&self, snapshot: CommitTimestamp,
        object: ObjectId, current: F) -> Result<Option<ObjectPayload>>;
    fn read_object_request<F: FnOnce() -> Result<Option<ObjectReadResult>>>(&self,
        snapshot: CommitTimestamp, object: ObjectId, request: ObjectRead, current: F)
        -> Result<Option<ObjectReadResult>>;
}
```

| Method | Contract |
| --- | --- |
| `begin_snapshot` | Called at transaction begin, **before** the id is allocated (`state.rs:1481-1495`, `:1497-1515`). If id allocation fails, the snapshot is finished. MVCC registers the snapshot. It fails if persistent GC holds the MVCC barrier (`"persistent GC is active"`) or, in offset builds, if recovery is required. |
| `snapshot_timestamp` | Associated function. Single-version returns 0. MVCC returns the visible timestamp captured at begin. |
| `finish_snapshot` | Called exactly once at commit or abort. MVCC unregisters the snapshot and then prunes up to 8 chains (`mvcc/visibility.rs:119-131`). Pruning errors are ignored. |
| `read_*` | `current` reads the live value. Single-version always calls it. MVCC calls it only when the granule has no version chain. If a chain exists but has no visible version, typed reads fail (`"MVCC chain has no visible value"`, `mvcc/domains.rs:793-806`) and object reads return `None` (`mvcc/domains.rs:452-470`). |

`read_*` must not call `current` while holding a lock that `current` needs. MVCC calls `current` under the domains mutex. So `current` must not take the MVCC domains lock.

### Selection

- `transaction-mvcc` (`crates/wasmtime/Cargo.toml:182`) selects MVCC. Its absence selects single-version. It does not choose a CC policy.
- `visibility.rs:7-11`: normal MVCC libraries do not compile `single_version.rs`. MVCC unit-test builds do, to keep its typed-read test.
- `TransactionBuildComponents::compiled().visibility` (`components.rs:47-51`) reports the choice. `validate()` rejects a mismatched request.

### Implementations compared

| Aspect | Single-version | MVCC |
| --- | --- | --- |
| Snapshot type | `()` | `SnapshotRegistration` (`mvcc/coordinator.rs:379`) |
| Reads enter CC? | Yes, every first read (`state.rs:2884-2900`). | Only `VolatileObject`, `TData`, `TElem`. Other reads just join `read_granules` (`state.rs:2873-2880`). |
| Writes enter CC? | Yes. | Yes, via `acquire_mvcc_granule_write` (`state.rs:2907-2926`). |
| Commit check | Policy `validate_read`/`validate_write` under certification latches (or 2PL locks). | Policy `validate_write`; unversioned reads re-validated (`libcalls.rs:1639`); then certification with first-committer-wins on `reads ∪ writes`. |
| Read-only commit | Normal path. | Skips certification and publication (`libcalls.rs:1742-1747`). |
| Extra state | None. | Version chains, coordinator clock, snapshot registry. |

---

## 1.6 What MVCC keeps

### Version chains

- `Version<T> { commit: Arc<CommitRecord>, value: T }` and `VersionChain<T>` (`mvcc/version_chain.rs:9`, `:16`). A chain is a `VecDeque`, newest first.
- `CommitRecord` (`commit_record.rs:18`) is one atomic `u64`: 0 = pending, `u64::MAX` = aborted, otherwise the commit timestamp. Every version written by one commit shares one record. Publishing the record makes all of them visible at once.
- `read_visible(snapshot)` (`:41`) returns the newest version with `Committed(ts)` and `ts <= snapshot`.
- `MvccDomainState` (`mvcc/domains.rs:85`) has one table per domain: memories, memory sizes, globals, tables, table sizes, objects. `TData`, `TElem` and `VolatileObject` have no chains.
- A chain is created lazily on first write. `begin_prepare` (`mvcc/domains.rs:284`) captures the committed predecessor as a baseline version, so older snapshots still see it. `append_prepared_values` (`:829`) appends the pending versions, and removes them all if any step fails.

### Snapshots and the clock

`MvccCoordinator` (`mvcc/coordinator.rs:70`) holds `CoordinatorState` (`:12`): `visible_timestamp`, `baseline_timestamp`, `active_snapshots` (timestamp → count), `pending_commits`, `gc_active` and, in offset builds, `reserved_timestamp` and `recovery_required`.

| Operation | Location | Effect |
| --- | --- | --- |
| `begin_snapshot` | `:168` | Captures `visible_timestamp`, counts it. |
| `register_pending_commit` | `:186` | Counts a pending commit. Fails while GC is active. |
| `reserve_timestamp` (offset builds) | `:455` | Reserves `visible + 1` for the durable seal. Other reservations and publications wait. |
| `publish` | `:478` | Commits the record at the reserved or next timestamp. Sets `visible_timestamp`. Timestamps are consecutive. |
| `abort` | `:551` | Aborts the record. The caller removes its versions with `remove_aborted_commit_versions` (`mvcc/domains.rs:194`). |
| `pruning_horizon` | `:232` | Oldest active snapshot, or `visible_timestamp`. |

`latest_committed_timestamp(granule)` (`mvcc/domains.rs:489`) returns the newest committed timestamp in the chain, or `baseline_timestamp` if no chain exists. Certification compares it with the snapshot.

### Pruning and rebase

- `prune_versions(budget)` (`mvcc/gc.rs:76`) visits up to `budget` chains in round-robin over the six tables. `prune_for_horizon` (`mvcc/version_chain.rs:105`) keeps all versions newer than the horizon plus one committed predecessor. It keeps pending and aborted versions.
- A full rebase (`prepare_full_rebase`, `mvcc/gc.rs:154`; `complete_full_rebase`, `:170`) runs only under the GC barrier. It validates current objects, clears **all** chains and sets `baseline_timestamp = visible_timestamp` (`mvcc/coordinator.rs:275-299`).

### Certification

See 1.3. MVCC uses the same `OptimisticCertificationAuthority` (`MvccCertificationAuthority` is a type alias, `concurrency/mod.rs:89-92`). It exists even with strict 2PL when MVCC is on.

The reference model is `SerializableMvccModel` (`mvcc/model.rs:53`, test-only). Its `commit` (`:90`) applies the same rule: any granule in reads or writes newer than the snapshot is a conflict.

---

## 1.7 GC admission per visibility

Both files define `TransactionState::with_persistent_gc_admission(objects, mode, operation)`. Exactly one is compiled (`state.rs:62-64`).

| Step | `state/gc_admission_single_version.rs:6` | `state/gc_admission_mvcc.rs:6` |
| --- | --- | --- |
| MVCC barrier | None. | `visibility.begin_gc_barrier()` first (`:28`). It fails unless there are no active snapshots and no pending commits (`mvcc/coordinator.rs:209-229`). It does not wait. |
| Shared admission | `begin_persistent_gc_with_policy` (exclusive) or `begin_durable_gc_with_policy`. | Same, after the barrier. Declaration order makes the shared admission drop before the MVCC permit. |
| Undo cleanup | `retry_post_commit_linear_undo_retirement()` | Same. |
| Policy | Shared admission's policy, else local policy. | Same. |
| MVCC view | Always `None`. | For full modes: full rebase, then `Some(metadata)` if the collector is `GcMvccMode::MvccCompliant`. `RetainedTrace` and `RetainedPreparation` get `None` and no rebase. |

While the MVCC barrier is held, `begin_snapshot` and `register_pending_commit` fail. So new transactions cannot begin during an MVCC GC interval.

---

## 1.8 Combination rules

| Combination | Rule | Where |
| --- | --- | --- |
| Two CC features | Compile error. | `config.rs:7-102` |
| `transaction` without CC | Compile error. | `config.rs:104-124` |
| Requested CC/visibility ≠ compiled | Runtime error at setup. | `components.rs:62-83`, `config.rs:305` |
| Undo or Redo logging + MVCC | Rejected: in-place writes destroy old versions that MVCC readers need. | `logging/mod.rs:128-131` |
| Undo or Redo + `OptimisticValidation` or `TimestampOrdering` | Rejected: these policies read object bytes without excluding a committer, so a read could see a home mid-commit. | `logging/mod.rs:136-143` |
| Undo or Redo + `LockBased`, `NoWaitAbort`, `StrictTwoPhaseLocking`, `WoundWait`, `WaitDie` | Accepted. | `logging/tests.rs` (`in_place_schemes_reject_unsupported_components`) |
| Undo or Redo + persistent offsets, or a collector other than Reference | Rejected (not CC/visibility, listed for completeness). | `logging/mod.rs:132-149` |
| Zero logging | Accepts every combination. | `logging/mod.rs:125-127` |
| Strict 2PL, single-version | No certification authority is compiled. | `cfg` gates in `concurrency/mod.rs:3-7`, `state.rs:1811-1814`, `libcalls.rs:1352-1356` |

`validate_components` runs when persistent storage is created or reopened (`reopen.rs:82-83`).

---

## 1.9 Adding a new concurrency-control policy

1. **Feature.** Add `transaction-cc-<name> = ["transaction"]` to `crates/wasmtime/Cargo.toml` next to lines 210-216.
2. **Build guards.** Add every new pair to the `compile_error!` list in `config.rs:7-102`. Add the feature to the "none selected" list in `config.rs:104-124`.
3. **Config enum.** Add a variant to `ConcurrencyControl` (`config.rs:237`). Add a `#[cfg]` arm to `default_for_build` (`config.rs:255`) and to its final `not(any(...))` list.
4. **Module.** Create `concurrency/<name>.rs` with a `#[derive(Debug, Default)]` struct that implements `TransactionConcurrencyControl`. Follow the existing pattern: a private `*ConflictKind` enum, `*_typed` functions, `map_conflict_result` with `bail!`.
5. **Error text.** Start every refusal with `"transaction read conflict"` or `"transaction write conflict"`. Otherwise `transaction_error_is_conflict` (`libcalls.rs:665`) treats it as a hard failure, not a retryable conflict.
6. **Register.** In `concurrency/mod.rs` add the `#[cfg] mod`, the `SelectedConcurrencyControl` alias, and test re-exports (lines 50-131). Add matching test imports in `mod.rs:124-146`.
7. **Ownership class.** If the policy has no exclusive owner, also add it to:
   - the shared-version lists in `state.rs:3108-3121` and `region_runtime.rs:3492-3500`;
   - `transaction_cc_is_ownerless_multiwriter` (`tests.rs:1861`);
   - the Undo/Redo rejection in `logging/mod.rs:136-143`, if it reads without excluding committers.
8. **Certification.** A new policy gets the certification authority automatically (it is not strict 2PL). To opt out, you must change the `transaction-cc-strict-2pl` cfg gates in `concurrency/mod.rs`, `state.rs`, `region_runtime.rs`, `region_runtime/lock_authority.rs` and `libcalls.rs`.
9. **Names.** Add a name to `single_version_policy_name` (`benchmark/config.rs:249`) and to `BASE_POLICIES` in `scripts/transaction-cc-bench.py:59`.
10. **Verification.** Update the profile count in `scripts/transaction-component-modules-check.py:118` (`len(report["profiles"]) == 14` becomes 16). Add unit tests in `tests.rs` gated on the new feature. Run the module check script on the test server.

Adding a new visibility is harder. `TransactionVisibilityMode` has two variants, `transaction-mvcc` is a boolean feature, and `#[cfg(feature = "transaction-mvcc")]` branches are spread across `state.rs`, `libcalls.rs` and `region_runtime.rs`. A third mode needs a new feature, its own `gc_admission_*.rs`, and a review of every one of those branches.

---

## 1.10 Tests and models

| Coverage | Location |
| --- | --- |
| Per-policy unit tests | `tests.rs:32040-32870` (for example `lock_based_*`, `no_wait_abort_*`, `wound_wait_older_writer_wounds_younger_owner`, `wait_die_older_requester_would_wait_for_younger_owner`, `strict_2pl_upgrades_only_for_sole_reader`, `timestamp_ordering_aborted_write_does_not_advance_write_timestamp`) |
| Certification | `optimistic_certification_disjoint_permits_coexist` (`tests.rs:32695`), `optimistic_certification_write_skew_sets_block_atomically` (`:32720`), `optimistic_validation_disjoint_tfunc_commits_overlap_certification` (`:5194`); quarantine tests in `concurrency/optimistic_certification.rs:467` |
| Shared-runtime CC | `shared_runtime_wait_die_would_wait_does_not_conflict_abort_owner` (`tests.rs:10845`), `shared_region_runtime_terminal_owner_cannot_be_preempted` (`:10874`) |
| MVCC × CC | `mvcc_snapshot_read_does_not_enter_selected_cc` (`tests.rs:443`) to `mvcc_selected_policy_write_validation_rejects_changed_version` (`:652`) |
| MVCC GC admission | `mvcc_gc_policy_*` (`tests.rs:666-1181`), `transaction_gc_mvcc_snapshots_and_pending_commits_pin_versions` (`:333`) |
| MVCC model | `SerializableMvccModel` and `generate_model_schedules` (`mvcc/model.rs`), driven from `tests.rs:6625` |
| Coordinator | `mvcc/coordinator.rs:632-1202` |
| Lock-based reference model | `model_lock_based_*` (`tests.rs:22408-22464`) |
| Logging combinations | `logging/tests.rs` |
| TLA+ | `tests/transaction_gc_tla/certification_shards/` (`CertificationShards.tla`, `check.py`, `evidence/`). It checks `LatchesExclusive`, `HeldReserved`, `NoStrandedWaiter`, `WaitersCounted`, with three negative controls and two witnesses. Safety only; quarantine and poisoning are not modelled. |
| Build matrix | `scripts/transaction-component-modules-check.py`: 7 policies × 2 visibilities = 14 profiles. Checks dependency files so only the selected policy and visibility files are linked, runs `runtime::transaction::` tests per profile, and checks the two `compile_error!` messages. |

No TLA+ model in `tests/transaction_gc_tla/` covers the seven policies' decision rules or MVCC snapshot visibility. MVCC appears in several GC/offset models only as part of GC and visibility interaction (for example `offset_mutator_view/Visibility.tla`).

---

## 1.11 Known limits

1. **Timestamp ordering never prunes.** `read_timestamps` and `write_timestamps` (`timestamp_ordering.rs:12-13`) are never cleared. `release_transaction` (`:100`) removes only per-transaction versions. Memory grows with the number of distinct granules touched, in each of the 64 shards.
2. **`WouldWait` never waits.** Wait-die therefore aborts the older requester too. It differs from no-wait only in the error text and in which side is refused.
3. **`LockBased` equals `WoundWait`** in decision logic in this commit.
4. **Strict 2PL is no-wait.** A refused lock is an immediate abort. Readers also refuse writers.
5. **No automatic retry.** Conflicts end the transaction. The guest or host must retry.
6. **String-based conflict classification** (`libcalls.rs:665`). A changed message can turn a retryable conflict into a trap.
7. **Most access conflicts trap.** Only structured commit and `tref.cast_*` produce structured outcomes.
8. **MVCC GC needs quiescence.** The barrier fails, not waits, if any snapshot or pending commit exists. New snapshots fail while GC runs.
9. **MVCC timestamps** stop at `u64::MAX - 1` (`mvcc/coordinator.rs:605`).
10. **Per-shard policy instances.** A policy instance sees only the granules of its shard. Policies that need a global view of a transaction cannot be written against one instance.
11. **Wound cleanup is partial on remote victims.** `discard_conflict_aborted_transaction` (`state.rs:3408`) bumps versions only for a victim suspended in the same `TransactionState`. Other victims clean up at their own next terminal step.

---

## Open questions

1. Is the transaction-id counter persisted across restart? `TransactionTimestamp` is the id, and the shared runtime starts at 10 001 (`region_runtime.rs:815`). For in-memory policy state this is harmless. It matters only if a policy ever persists timestamps.
2. Is `WouldWait` meant to block later? Nothing in the runtime parks a thread on it. The design notes do not say whether wait-die is "abort both" by intent.
3. Is the `LockBased`/`WoundWait` equivalence intended? `docs/shisoft/2026-06-19-five-concurrency-controls-implementation-plan.md` may describe a different baseline. I did not reconcile it.
4. Why are `OptimisticValidation` and `TimestampOrdering` the only policies that use shared versions for `TMemory` (`state.rs:3108-3121`)? The code does it. No comment explains why owner-based policies may use the sidecar version.
5. Should timestamp ordering apply the Thomas write rule? It does not. A write older than `write_ts` always fails.
6. `prune_for_horizon` keeps aborted versions. They are removed by `remove_aborted_commit_versions`, which is called from `crates/wasmtime/src/runtime/vm/libcalls.rs:2327` and `state.rs:10311`. I did not confirm that every MVCC abort path reaches one of these.
7. Is every `WouldWait` caller covered? Only `state.rs:3398` inspects it. Test-only and benchmark entry points that call the policy directly may ignore it.


---

# 2. Durability logging schemes and transaction publication

Commit `51100ce5e6` (worktree `.worktrees/logging-schemes-2026-11-14`). Paths
are relative to `crates/wasmtime/src/runtime/` unless they start with
`crates/`, `docs/` or `tests/`. Everything below was read from the code. Where
a design note disagrees, the code is described and the difference is listed
under 2.10.

## 2.1 Overview

A build compiles in one *primary* logging scheme. Object storage defines it;
transactional linear memory (tmemory) follows it.

- **Zero** (default). Objects are written out of place as new versions, so the
  data records are the log. Tmemory uses undo, in place.
- **Undo**. Objects live in mutable in-place *homes*. Before-images are logged,
  then homes are overwritten before the commit point. Tmemory uses undo.
- **Redo**. Objects live in in-place homes. After-images are logged, the
  transaction commits, then homes are installed. Tmemory uses redo.

All three schemes use the same commit point: bit 0 of `tx_meta` on the last
log entry of the transaction's run. They differ in what is durable before that
point, what happens after it, and what recovery does. A transaction never
mixes mechanisms, so no cross-scheme decision record exists.

Durable writes go through a *stream*: a numbered log segment leased from the
region runtime. A Store keeps its lease across transactions when the outcome
is clean (2.5).

## 2.2 Scheme selection: `TransactionLoggingScheme`

### Purpose

Name the compiled scheme, bind it into persistent storage, reject component
combinations it cannot support, and give the commit driver two predicates.

### Files and key types

| Item | Location |
|---|---|
| `enum TransactionLoggingScheme { Zero, Undo, Redo }` | `transaction/logging/mod.rs:43` |
| Mutual-exclusion `compile_error!` | `transaction/logging/mod.rs:33-39` |
| Cargo features | `crates/wasmtime/Cargo.toml:187-188` |
| Public re-export | `transaction/mod.rs:123`, `runtime.rs:121` |
| `TransactionBuildComponents::logging` | `transaction/components.rs:39`, filled at `:57` |
| Manifest encode / check | `transaction/reopen.rs:57-59`, `:246-252` |
| Unit tests | `transaction/logging/tests.rs` |

### Cargo features

```toml
transaction-logging-undo = ["transaction", "transaction-gc-reference"]
transaction-logging-redo = ["transaction", "transaction-gc-reference"]
```

Neither feature selects Zero. Both together fail to compile. Both features
enable the reference collector, because in-place homes require it.

### Methods

```rust
pub const fn compiled() -> Self                              // logging/mod.rs:64
pub(crate) const fn in_place_objects(self) -> bool           // :75  — Undo | Redo
pub(crate) const fn memory_homes_after_commit(self) -> bool  // :81  — Redo only
pub(crate) const fn manifest_bits(self) -> u8                // :88
pub(crate) const MANIFEST_MASK: u8 = 0b0011_0000;            // :97
pub(crate) fn from_manifest_bits(byte: u8) -> Result<Self>   // :99
pub(crate) fn validate_components(
    self,
    build: TransactionBuildComponents,
    collector: Option<TransactionPersistentCollector>,
) -> Result<()>                                              // :120
```

- `compiled()` reads the Cargo features. `Default` returns it. There is no
  runtime setter; the scheme is a build property.
- `in_place_objects()` selects home updates in the commit driver
  (`vm/libcalls.rs:1462`), disables control capture in GC maintenance
  (`transaction/state.rs:7585`), disables the mixed-chunk cleaner
  (`transaction/durable_gc/cleaner.rs:184`), and makes `Reference` the
  default collector (`transaction/collector.rs:23`).
- `memory_homes_after_commit()` selects redo for tmemory and object images
  (`vm/libcalls.rs:7848`, `transaction/state.rs:2476`, `:5083`) and drops the
  "floors" guard from log retirement (`transaction/state.rs:2794`).
- `manifest_bits()` returns Zero = 0, Undo = `0x10`, Redo = `0x20`. These are
  bits 4-5 of the checked manifest's recovery-format byte. The collector
  format owns bits 0-3. Zero = 0, so older manifests read as Zero and new Zero
  manifests are byte-identical.
- `from_manifest_bits()` fails on code 3 (`0x30`).

### Manifest binding

`CheckedModule::manifest_format()` writes `collector.recovery_format() |
compiled().manifest_bits()` (`transaction/reopen.rs:57`). On reopen the stored
scheme must equal the compiled one, or setup fails with "persistent logging
scheme mismatch" (`transaction/reopen.rs:246-251`). The collector format is
then compared with the scheme bits masked out.

Redo formats also fail closed at the record level. `REDO_FORMAT` is true only
in Redo builds (`vm/memory/tmemory/durable_log.rs:43`). Other builds reject
block kind 5 (`:67`), log role 3 (`:479`) and data role 4 (`:775`).

### `validate_components` restrictions

Zero accepts every combination. Undo and Redo enforce four rules
(`transaction/logging/mod.rs:120-151`):

| Rule | Rejected | Reason (from the code comment) |
|---|---|---|
| Single-version visibility | `TransactionVisibilityMode::Mvcc` | MVCC readers need old versions that an in-place write destroys. Using the undo log as a version store is future work. |
| Object-table addressing | `TransactionAddressingMode::PersistentOffset` | Direct offsets keep version chains. |
| Lock-based concurrency control | `OptimisticValidation`, `TimestampOrdering` | Those policies read object bytes without excluding a committer, so they could see a home mid-commit. |
| Reference collector | `RetainedGraph`, `ParallelSnapshot` | The reference collector never overlaps a transaction. |

`collector = None` passes the collector rule. Accepted lock-based policies in
the tests: `LockBased`, `NoWaitAbort`, `StrictTwoPhaseLocking`, `WoundWait`,
`WaitDie` (`transaction/logging/tests.rs:74-85`).

Call sites: `TransactionComponentConfig::validate` (`transaction/components.rs:215`)
and `CheckedModule::with_storage_backend` (`transaction/reopen.rs:82`).

### Fallback for logs without in-place homes

`TxDurableLog::supports_in_place_object_homes()` (`transaction/persist.rs:1496`)
is true only for a non-volatile backend whose `TxDurableLogBackend` says so.
`DurableRegionLog<R>` (single-region native log, file-backed or DAX) returns
true (`transaction/persist.rs:3784`). The trait default is false
(`:831`). When it is false, `commit_object_payloads_into_with_homes`
(`transaction/state.rs:5613`) produces no home updates, and objects are
published as new versions, as in Zero. Tmemory still uses the compiled scheme.
This is a silent fallback, not a setup error.

## 2.3 The commit sequence: prepare, commit point, finish

### Where it is defined

There is **no Rust trait** for a scheme's commit sequence. The three steps are
a documented convention (`transaction/logging/mod.rs:17-23`). They are
implemented as methods on `TransactionState` (`transaction/state.rs`) and on
`StreamPublisher` (`transaction/persist.rs:4082`). The single-version commit
driver calls them in order and branches on the two predicates
(`vm/libcalls.rs:1381`, `transaction_commit_single_version_certified`). Two
narrower drivers exist: `commit_tmemory_owned_inner`
(`transaction/state.rs:5056`, used by tests and benchmark kernels) and the MVCC
terminal commit (`vm/libcalls.rs:2190-2230`), which only runs under Zero.

| Scheme | Prepare (before the commit point) | Commit point | Finish (after it) |
|---|---|---|---|
| Zero | data records durable, then one log entry each | commit bit on the last entry | object-table install; undo-chunk cleanup |
| Undo | before-images durable, then homes written in place and made durable | commit bit on the last image entry | retire undo chunks |
| Redo | after-images durable | commit bit on the last image entry | install homes and make them durable, then retire redo chunks |

### 2.3.1 Publication owner: `ActivePublication`

`ActivePublication` (`transaction/state.rs:762`) is the one publication route
of a transaction. It holds the transaction id, an optional stream lease, a
`BoundPublication` binding, a phase, and two flags:

- `image_logged`: an undo or redo image was logged;
- `records_published`: object, root or size records were published.

`PublicationPhase` (`transaction/state.rs:776`):

| Phase | Entered by | Meaning |
|---|---|---|
| `Prepared` | `prepare_active_publication` | Bound; no durable effect yet. |
| `EffectsStarted` | `mark_uncommitted` on the first image or record write | Durable uncommitted state may exist. |
| `CommitAttempted` | `publish_commit_lp_authority`, just before the LP | Outcome unknown until the LP returns. |
| `CommitAcknowledged` | `mark_commit_lp` after a durable LP | Committed. |
| `RecoveryRequired` | LP error, or `quarantine_active_publication_for_recovery` | Store must be discarded and recovered. |

`CommitAttempted` and `RecoveryRequired` are sticky. In those phases every
further publication call fails, `release` fails, and `Drop` marks the binding
recovery-required (`transaction/state.rs:839-850`). The unwind checkpoint
treats `CommitAttempted`, `CommitAcknowledged` and `RecoveryRequired` as
protected (`transaction/state/unwind.rs:15`).

### 2.3.2 Steps and their contracts

All publish methods require that `(stream_id, txid)` equal the prepared
binding, that the binding belongs to the current thread's active transaction,
and that the phase is not `CommitAttempted` or `RecoveryRequired`
(`publication_binding`, `transaction/state.rs:2074`).

```rust
// transaction/state.rs:2000
pub(crate) fn prepare_active_publication(&mut self) -> Result<()>
pub(crate) fn durable_publication_ids(&mut self) -> Result<(u32, u32)>   // :2068
```
Prepare once per transaction, before any durable write. It takes the held
lease or a fresh one, binds it (2.5.3), and stores `ActivePublication` in
`Prepared`. Repeated calls are no-ops. Without a shared region runtime it
prepares a volatile publication with no lease.

```rust
// transaction/state.rs:2408
pub(crate) fn publish_tmemory_undo_before_in_place_write(
    &mut self, stream_id: u32, txid: u32, undo: &PendingGranuleUndo,
) -> Result<PendingCommitLogEntry>
```
Log one before-image. Marks the publication uncommitted and `image_logged`,
adds the stream to `uncommitted_publication_streams`, and records the image's
chunk in `pending_linear_undo_chunks`. Durable order
(`transaction/persist.rs:4110`): data record in the `TMemoryUndo` data stream
(a `LinearUndo` chunk), `flush_data`, `fence`, log entry with role
`TMemoryUndo`, `flush_log`, `fence`. Contract: on return the image is durable,
so the caller may overwrite the home.

```rust
// transaction/state.rs:2436
pub(crate) fn publish_tmemory_redo_before_commit(
    &mut self, stream_id: u32, txid: u32, redo: &persist::PendingGranuleRedo,
) -> Result<PendingCommitLogEntry>
```
Log one after-image. Same flags, but the chunk goes to `pending_redo_chunks`,
which stay needed past the commit point. Durable order
(`transaction/persist.rs:4157`): data record in the `RedoImage` data stream
(tag `0xC000_0000`, a `RedoLog` chunk), `flush_data`, `fence`, log entry with
role `RedoImage`, `flush_log`, `fence`. The home is not touched.

```rust
// transaction/state.rs:2465
pub(crate) fn publish_object_image_before_commit(
    &mut self, stream_id: u32, txid: u32, update: &ObjectHomeUpdate,
) -> Result<PendingCommitLogEntry>
// transaction/state.rs:2500
pub(crate) fn write_object_home(
    &mut self, stream_id: u32, txid: u32, update: &ObjectHomeUpdate,
) -> Result<()>
```
Object images reuse the two tmemory paths with the object's packed id and
domain (`TStruct`/`TArray`). The image version comes from
`TransactionRegionRuntime::next_object_image_version()`
(`transaction/region_runtime.rs:2271`), a clock seeded above every image
version in the log. Under Redo the after-bytes are logged, otherwise the
before-bytes. `write_object_home` calls `overwrite_object_home_in_region`
(`transaction/persist.rs:2489`). It checks that the target header has the
same logical id, home version, role `TObjectPub` and length; that the block is
a live `ObjectData` chunk; and that the object header bytes are unchanged.
Then it writes only the record, flushes it and fences. `ObjectHomeUpdate`
(`transaction/object_table.rs:149`) is built by `object_home_update`
(`:2348`). It re-encodes the new values with the home's own version, so the
header, length and original log entry stay valid, and it requires the record
size to stay the same.

```rust
// transaction/state.rs:2550
pub(crate) fn publish_object_publications_before_commit_with_markers(
    &mut self, stream_id: u32, txid: u32,
    object_table: &ObjectTable, publications: &[persist::PendingPublication],
) -> Result<Vec<PendingCommitLogEntry>>
```
Zero-style publication of objects, roots and size records (in every scheme,
new objects, roots and sizes are publications). Marks the publication
uncommitted and `records_published`, persists needed type layouts, then
(`transaction/persist.rs:4269`): append all data records, `flush_data`,
`fence`, append one `TObjectPub` log entry per record, `flush_log`. Returns a
marker per record. Under offset addressing a failure quarantines the
publication.

```rust
// transaction/state.rs:2683
pub(crate) fn publish_commit_lp(
    &mut self, stream_id: u32, txid: u32, marker: PendingCommitLogEntry,
) -> Result<()>
// :2697
pub(crate) fn publish_commit_lp_authority(&mut self, stream_id: u32, txid: u32,
    marker: PendingCommitLogEntry) -> Result<()>
// :2744
pub(crate) fn finish_commit_lp_cleanup(&mut self, stream_id: u32)
```
`publish_commit_lp` = authority, then cleanup. Offset addressing calls the two
halves separately around reference relocation (`vm/libcalls.rs:1260-1301`).

`publish_commit_lp_authority` is the commit point. It computes
`has_pending_cleanup` (non-empty `pending_linear_undo_chunks` for the stream),
sets `CommitAttempted`, and calls
`StreamPublisher::publish_commit_lp_deferred_retirement`
(`transaction/persist.rs:4429`): `mark_last_log_entry_committed` (sets bit 0
of `tx_meta` on the stream's last entry and rewrites it,
`vm/memory/tmemory/block_region.rs:5919`), `flush_log_for`, `fence_for`. On
error the sink quarantines the uncertain commit, the phase becomes
`RecoveryRequired`, and image-log retirement is blocked. On success the lease
is marked `PendingCleanup` or `Reusable`, the phase becomes
`CommitAcknowledged`, the stream leaves `uncommitted_publication_streams`, and
the LP's log block is recorded in `committed_image_log_blocks`. After
acknowledgement only infallible bookkeeping runs.

`finish_commit_lp_cleanup` is infallible. It hands the stream's undo chunks to
the runtime's claimed deferred cleanup (or keeps them in
`post_commit_linear_undo_chunks` if that fails), retries their retirement,
releases the claim so other Stores may retry, then calls
`retire_committed_image_logs` (2.5.4). Chunk retirement is best effort.

```rust
// transaction/state.rs:2522
pub(crate) fn finish_tmemory_redo_install(&mut self, stream_id: u32)
```
Redo only. Call after every home of the transaction is installed and flushed.
It moves the stream's redo chunks into `pending_linear_undo_chunks` and runs
`finish_commit_lp_cleanup`, so they retire on the undo-chunk path.

```rust
// transaction/state.rs:2121
pub(crate) fn quarantine_active_publication_for_recovery(&mut self) -> Result<()>
```
Sets `publication_recovery_required`, blocks image-log retirement, sets
`RecoveryRequired`, marks the binding, and clears the thread's current
transaction. Used for any failure whose outcome RAM rollback cannot express.

### 2.3.3 Driver order (single-version commit)

`transaction_commit_single_version_certified` (`vm/libcalls.rs:1381`):

1. Validate reads and writes. A commit with nothing durable ends without a
   publication (`:1418-1428`).
2. `durable_publication_ids()` prepares the publication (`:1433`).
3. `undo.mark_install_started()` (`:1441`); apply memory sizes.
4. `commit_staged_tmemory_records` (`:1448`, body `:7837`). Zero/Undo: log
   every undo image, then write every home with `commit_range` (write, flush,
   fence per granule; durable backend at `vm/memory/tmemory.rs:1314`). Redo:
   log every redo image; homes are returned as `RedoTMemoryInstalls`. Volatile
   memories are written directly.
5. Apply other staged records (globals, tables) in RAM.
6. Collect object work. Undo/Redo: `commit_object_payloads_into_with_homes`
   splits committed persistent objects into `home_updates` and new objects
   into publications. Zero: all become publications. Roots and tmemory sizes
   are appended as publications (`:1458-1482`).
7. `publish_object_publications_before_commit_with_markers` (`:1488`).
8. One object image per home update (`:1503-1508`). These come after the
   publications, so the last image carries the commit point.
9. Undo only: `undo.mark_irreversible_install()`, then `write_object_home` for
   every update (`:1510-1518`).
10. LP: `publish_transaction_commit_authority` (`:1529`). Test crash hooks sit
    just before and after (`:1528`, `:1541`).
11. Redo only: `install_redo_tmemory_after_commit_point` (`:1546`, body
    `:7946`): object homes first, then tmemory homes, then
    `finish_tmemory_redo_install`. A failure quarantines ("transaction committed
    durably; redo installation requires recovery").
12. `note_home_updated` per update (`:1579`).
13. `install_committed_mapped_object_publications` (Zero-style object-table
    install). A failure after the LP quarantines.
14. `complete_commit_with_persistent_root_delta` (`:1624`), then best-effort GC
    observation. `clear_active` (`transaction/state.rs:9303`) ends the
    publication and decides the lease (2.5.2).

If no image or record was logged, there is no LP, and the driver asserts that
no image was logged without a commit point (`:1569-1572`).

### 2.3.4 Durable write and fence order per scheme

Notation: D = data record append, L = log entry append, F = flush, Fe = fence,
LP = commit bit + flush + fence.

| Scheme | Prepare | Commit point | Finish |
|---|---|---|---|
| Zero, objects | all D; F(data); Fe; all L (`TObjectPub`); F(log) | LP | object-table install; nothing durable |
| Zero/Undo, tmemory | per granule: D (undo); F; Fe; L (`TMemoryUndo`); F; Fe. Then per granule: home write; F; Fe | LP | defer and retire `LinearUndo` chunks; retire older image-only log blocks |
| Undo, objects | per object: D (before-image); F; Fe; L; F; Fe. Then per object: validated home write; F; Fe | LP | as tmemory undo |
| Redo, tmemory and objects | per image: D (after-image, `RedoLog` chunk); F; Fe; L (`RedoImage`); F; Fe | LP | object homes write; F; Fe; tmemory homes write; F; Fe; then retire `RedoLog` chunks |

Flushes write back only dirty 64-byte lines per backing file
(`block_region/dirty_lines.rs`, per `docs/shisoft/2026-11-15-logging-schemes-results.md`,
"Fixes" item 2).

### 2.3.5 RAM rollback: `CommitUndo`

`CommitUndo` (`vm/libcalls/single_version_commit.rs:6`) is a RAM journal
captured before the commit (`vm/libcalls.rs:1358`). It saves the old values of
staged globals, tables, tmemory granules (`read_committed`) and volatile
objects, and notes growth.

`finish_on_error` (`single_version_commit.rs:179`) decides the outcome of a
failed commit:

| Condition | Result |
|---|---|
| Publication already requires recovery | Quarantine. |
| Commit acknowledged, or install started with growth or an irreversible install | Quarantine ("installation requires recovery"). |
| Install not started | Plain error; the transaction aborts. |
| Install started, reversible | Restore RAM (and tmemory homes by rewriting old bytes); quarantine if that fails. |

`mark_irreversible_install` (`:174`) is set by Undo before writing object
homes. The journal cannot restore homes, so a pre-LP failure after that point
quarantines the Store and recovery rolls the homes back from their undo
images. It is never a RAM-only abort.

## 2.4 Recovery entry points

### Classification

Recovery groups each stream's entries into runs with one txid. A run is
committed only if its last entry has the commit bit
(`vm/memory/tmemory/recovery.rs:2260-2300`). Undo images of uncommitted runs
become *loose* undo entries; committed ones become committed undo entries
(they set a per-granule *committed floor*). Redo images likewise
(`:2266`, `:2298`). They feed `UndoMetadata`
(`vm/memory/tmemory/recovery/undo_recovery.rs:8`) through `note_pending`,
`note_committed`, `note_redo_pending`, `note_redo_committed`
(`recovery.rs:525-536`; control activation at
`recovery/control_activation.rs:322`, `:387-389`). Object images
(`TStruct`/`TArray` domain) are kept apart from tmemory images.

### What each scheme's recovery guarantees

| Entry point | Location | Guarantee |
|---|---|---|
| Undo rollback (tmemory, Zero and Undo) | `UndoMetadata::materialize_region` / `materialize_backends`, `undo_recovery.rs:248`, `:272` | For each loose undo image above its granule's committed floor, restore the before-image. A required image whose body is missing is an error. Committed undo bodies that are still live are validated. |
| Redo replay (tmemory) | `tmemory_redo_replays`, `recovery.rs:2544`; `materialize_redo_region` / `materialize_redo_backends`, `undo_recovery.rs:164`, `:179` | For each granule, take the newest committed redo image. Replay it only if its body is still live. A retired newest body means it was already installed; an older image is never replayed over it. Two committed images with one version is an error. |
| Object home repair (Undo and Redo) | `UndoMetadata::object_home_repairs`, `undo_recovery.rs:86`; `RecoveredRegion::object_home_repairs`, `recovery.rs:1174`; `repair_object_homes`, `transaction/persist.rs:2533` | Undo: per object, write the oldest uncommitted image above the committed floor over the home. Redo: write the newest committed image if its body is live. Both kinds in one store is an error. Each repair uses the same validated overwrite as a commit. |

Home repair runs before any object body is read, on every reopen path:
file-backed store (`transaction/persist.rs:1996`), native PMEM
(`:1840`), pending recovery (`transaction/persist/pending_recovery.rs:101`)
and the test opener (`transaction/region_runtime.rs:3960`).

Reopen also:
- seeds granule versions and the object image clock above every logged undo
  or redo version (`RecoveredRegion::tmemory_version_floor`,
  `recovery.rs:1189`), so new images never fall below a committed floor;
- blocks image-log retirement if a loose undo image exists
  (`has_pending_undo_images`, `recovery.rs:1183`; `store.rs:2539`,
  `transaction/region_runtime.rs:3980`);
- notes leftover image chunks if any `LinearUndo` or `RedoLog` chunk is live
  (`has_live_image_chunks`, `vm/memory/tmemory/block_region.rs:1341`;
  `note_leftover_image_chunks`, `transaction/region_runtime.rs:2537`).

### Cut before or after the commit point

| Scheme | Crash before the commit point | Crash after it, before finish |
|---|---|---|
| Zero, objects | Run uncommitted; its publications are not winners. Old versions stay. | Committed publications are selected; the object table is rebuilt from the log. |
| Zero/Undo, tmemory | Homes may hold new bytes; undo rollback restores them. | Homes already hold new bytes; the committed floor suppresses older rollbacks; leftover undo chunks stay live and pause log retirement. |
| Undo, objects | Home repair writes the before-image. | Nothing to repair. |
| Redo | Homes untouched; loose redo images only raise the version floor. | Newest committed image with a live body is replayed into the home. |

## 2.5 Stream leases and image-log retirement

### 2.5.1 Types

```rust
// transaction/state.rs:753
pub(super) struct DurableLogSegmentLease {
    runtime: TransactionRegionRuntime,
    segment: Option<region_runtime::DurableLogSegment>,
    release: DurableLogSegmentRelease,
}
// transaction/state.rs:853
enum DurableLogSegmentRelease { Reusable, PendingCleanup, Uncommitted }
// transaction/region_runtime.rs:600
pub(super) enum LogSegmentRelease { Reusable, PendingCleanup, Uncommitted }
```

A lease starts `Reusable`. The first durable write makes it `Uncommitted`
(`mark_uncommitted`, `:868`). A durable LP makes it `PendingCleanup` if the
stream has undo chunks to clean up, else `Reusable` (`mark_commit_lp`, `:872`).
Dropping a lease releases it (`:900`).

Release kinds map to the region runtime (`release_log_segment_reusable`,
`retire_log_segment_pending_cleanup`, `retire_log_segment`,
`transaction/region_runtime.rs:3046-3059`) and then to
`StreamShard::release` (`transaction/region_runtime/log_streams.rs:150`):

| Kind | Effect on the stream name |
|---|---|
| `Reusable` | Leaves the assignment. Not a cleanup candidate. The name is never issued again. |
| `PendingCleanup` | Leaves the assignment and becomes a retired cleanup candidate, unless cleanup already finished (`reclaim_on_release`). |
| `Uncommitted` | Leaves the assignment and becomes a retired cleanup candidate. |

Fresh names come from a monotonic issuer and are never reused
(`acquire_log_segment_for_permit`, `transaction/region_runtime.rs:2592`).

### 2.5.2 `held_log_segment`: one stream per Store

`TransactionState::held_log_segment: Option<DurableLogSegmentLease>`
(`transaction/state.rs:671`) keeps a clean lease for the Store's next
transaction. The next publication takes it in `held_or_fresh_log_segment`
(`:2052`) if it belongs to the same runtime, and binds it like a fresh name.
This keeps successive transactions in one stream and one data chunk instead of
a fresh 512 KiB chunk and log block each (fix `f97a44e03f`).

`ActivePublication::release_keeping_clean_lease` (`transaction/state.rs:815`),
called from `clear_active` (`:9336`), decides:

1. Phase `CommitAttempted` or `RecoveryRequired`: mark recovery required and
   fail.
2. Phase `Prepared` or `CommitAcknowledged`, lease `Reusable`, and not
   image-only (`image_logged && !records_published`): keep the lease in
   `held_log_segment`.
3. Otherwise release it with its kind.

Suspended aborts always release (`release_log_segment_after_last_suspended_abort`,
`:1761`). Changing the shared region runtime drops a held lease
(`set_shared_region_runtime`, `:2220`). Dropping the Store drops it.

Resulting behaviour per outcome:

| Outcome | Zero | Undo | Redo |
|---|---|---|---|
| Abort before any durable effect | kept | kept | kept |
| Abort after a durable effect | released (`Uncommitted`) | same | same |
| Commit with object/root/size records only | kept | kept (new objects only) | kept |
| Commit that updates committed objects | n/a (records) → kept | released (`PendingCleanup`: undo chunks) | kept if it also published records; released if image-only |
| Commit with tmemory images | released (`PendingCleanup`) | released (`PendingCleanup`) | released if image-only; kept if records too |
| Crash, quarantine | lease ends | same | same |

Image-only commits release on purpose. Their log block can be retired only
once a *later* stream of the Store commits (2.5.4), so they must move to newer
streams.

### 2.5.3 Binding a held or fresh lease

`prepare_active_publication` calls `prepare_publication_target`, then
`target.bind`, which reaches `bind_log_segment_for_permit` /
`bind_log_segment_admitted` (`transaction/region_runtime.rs:2984`, `:2999`).
The result is a `DurableStreamBinding` (`:161`):

- **Known**: the selected control seal captured this name in this scope; the
  stream continues.
- **BornUntrimmed** (kept): the name is at or above the selected birth floor,
  shares the issuer, and is unbound or bound to the same scope.
- Otherwise the old name leaves the assignment as a cleanup candidate
  (`retire_rebound`) and a fresh name is bound (`rebind_fresh`).

The block layer revalidates a cached data-chunk tail before each append and
starts a new chunk if GC retired or reused it (per the model README).

### 2.5.4 Image-log retirement: `retire_committed_image_logs`

```rust
// transaction/state.rs:2785
fn retire_committed_image_logs(&mut self, stream_id: u32)
// transaction/persist.rs:1479
pub(crate) fn retire_committed_image_log_block(&mut self, block: u32, stream: u32) -> Result<bool>
// vm/memory/tmemory/block_region.rs:1358 (region implementation)
```

Runs at the end of `finish_commit_lp_cleanup`, in every scheme. Steps:

1. Take this stream's LP block from `committed_image_log_blocks`.
2. Stop and clear `retirable_image_logs` if there is no shared runtime, if the
   log does not support in-place homes (volatile or multi-region), or, under
   Zero and Undo, if retirement is blocked.
3. Add `(stream, block)` to `retirable_image_logs`.
4. Wait (return) if any undo chunk is pending or post-commit in this state, or
   the runtime has deferred or leftover image chunks
   (`image_chunks_outstanding`, `transaction/region_runtime.rs:2545`).
5. Wait if a control capture is in progress (`image_log_retirement_window`
   returns `None`, `:2553`).
6. Keep the newest stream. For every older one: skip it if it is below the
   seal's birth floor (persistent GC owns it), else call
   `retire_committed_image_log_block`, best effort.

The region retires the block only if (`block_region.rs:1358-1425`): it is a
live one-block `Log` chunk owned by the stream; its header has
`block_seq == 0` and no next block; its last entry has the commit bit; every
entry has a valid CRC and role `TMemoryUndo` or `RedoImage`; and no entry's
data chunk is still live at its logged generation. Object publications are
never retired here; under Zero they stay for persistent GC.

Guards, each required by `docs/shisoft/logging-retirement-model/README.md`:

| Guard | Applies to | Code |
|---|---|---|
| Keep newest committed stream (names never reissued) | all | step 6 |
| Block once an uncommitted undo image may exist | Zero, Undo | step 2; `block_image_log_retirement`, set at LP failure, quarantine, `clear_active` with uncommitted streams (`state.rs:9314`), reopen with loose undo images |
| Wait for outstanding image chunks | all (needed by Redo) | step 4 |
| Leave seal-captured streams to GC; pause during capture | Zero | steps 5-6 |

Under Redo, cleanup runs twice: at the LP (in `publish_commit_lp`) and after
install (`finish_tmemory_redo_install`). The first call consumes the LP block,
so retirement of older blocks happens at the commit point, before installs.
The current block is the newest and is kept.

### 2.5.5 TLA+ model: `tests/transaction_gc_tla/worker_stream_lease`

`WorkerStreamLease.tla` models workers that hold a lease across transactions.
Actions: `Begin`, `Effect`, `Commit(w, cleanup)`, `Abort`, `Capture`, `Crash`
(`WorkerStreamLease.tla:72-172`). `Commit(w, TRUE)` stands for every commit
that releases its lease (pending cleanup or image-only). Bounds: two workers,
two regions, names 1-8, five transactions, one capture and seal, one crash.

Invariants: `Authority`, `ScopeStable`, `NoReissue`, `NoReuseDirty`,
`UniqueLease` (together `Safe`), and `FreshOnlyWhenForced`.

| Config | Expected | Recorded result (`evidence/checks.json`) |
|---|---|---|
| `safe.cfg` | `Safe` and `FreshOnlyWhenForced` hold | pass, 4,679,062 distinct states |
| `release_always_safe.cfg` | old policy is safe | pass |
| `release_always.cfg` | violates `FreshOnlyWhenForced` (the regression) | violation found |
| `skip_rebind_authority.cfg` | no bind violates `Authority` | violation found |
| `skip_rebind_scope.cfg` | ... and `ScopeStable` | violation found |
| `hold_dirty.cfg` | holding after an abort with effects violates `NoReuseDirty` | violation found |
| `known_continuation_witness.cfg`, `shared_stream_witness.cfg` | witnesses | reachable |

Run `./check.py`; it writes `evidence/`. The model abstracts the seal and does
not model log or chunk retirement inside a held stream.

## 2.6 Scheme comparison

| | Zero | Undo | Redo |
|---|---|---|---|
| Cargo feature | none | `transaction-logging-undo` | `transaction-logging-redo` |
| Manifest bits 4-5 | 0 | 1 | 2 |
| Object data lives in | new out-of-place versions | first committed record (home), overwritten | home, overwritten after commit |
| Tmemory | undo, in place | undo, in place | redo, installed after commit |
| Logged before commit | object/root/size records; tmemory before-images | records of new objects; before-images of objects and tmemory | records of new objects; after-images of objects and tmemory |
| Homes written | tmemory before LP | before LP | after LP |
| Commit point | commit bit on the last entry | same | same |
| Recovery, uncommitted | ignore records; roll back tmemory | roll back tmemory and object homes | nothing (raise version floor) |
| Recovery, committed | select winners | nothing | replay newest committed image with a live body |
| Cleanup | object table install; retire undo chunks; GC reclaims records | retire undo chunks | install, then retire redo chunks |
| Log blocks retired at commit | image-only blocks | image-only blocks | image-only blocks |
| Retirement guards | newest, block, seal, outstanding | newest, block, outstanding | newest, outstanding |
| Lease kept after object commit | yes | only without home updates | yes unless image-only |
| Visibility | single-version, MVCC | single-version | single-version |
| Addressing | object table, offset | object table | object table |
| Concurrency control | all | lock-based | lock-based |
| Collector | all | reference | reference |
| GC on objects | full (copy, control capture) | whole dead chunks only | whole dead chunks only |
| Formats | roles 0-2, kinds 0-4 | same | adds log role 3, data role 4, block kind 5, stream tag `0xC000_0000` |

## 2.7 Adding a new scheme

There is no plug-in point. A new scheme touches every site below.

1. **Variant and feature.** Add the variant and a Cargo feature; extend the
   `compile_error!` and `compiled()` (`logging/mod.rs:33-72`). Decide whether
   the feature enables the reference collector.
2. **Manifest code.** Code 3 (`0x30`) is the only free value in bits 4-5.
   Update `manifest_bits` and `from_manifest_bits`, and the round-trip test.
3. **Predicates.** Decide `in_place_objects()` and
   `memory_homes_after_commit()`, or add a new predicate. Audit every caller
   listed in 2.2, plus `benchmark/config.rs:261` (scheme name).
4. **Restrictions.** Extend `validate_components` with reasons, and the tests
   in `logging/tests.rs` and `components/tests.rs`.
5. **Formats.** Log roles (2 bits) and data-stream tags (2 bits) are full.
   A new image kind needs a new encoding or must reuse an existing one. Gate
   new codes so other builds fail closed, as `REDO_FORMAT` does.
6. **Commit sequence.** Add prepare, LP and finish branches in
   `transaction_commit_single_version_certified` and
   `commit_staged_tmemory_records` (`vm/libcalls.rs`), and in
   `commit_tmemory_owned_inner` (`transaction/state.rs:5056`). Keep the LP as
   the single durable decision. Mark irreversible pre-LP installs in
   `CommitUndo`.
7. **Recovery.** Classify the new entries in `recovery.rs:2260-2300` and
   `control_activation.rs`, add a materializer in `UndoMetadata`, and make
   home repair run on every reopen path. Seed version floors.
8. **Cleanup and retirement.** Decide how image chunks retire, which
   retirement guards apply, and whether the region's role check must accept
   the new role. Re-run `docs/shisoft/logging-retirement-model/model.py` with
   the new sequence.
9. **Leases.** Check `release_keeping_clean_lease` and the `has_pending_cleanup`
   rule. If the scheme holds a lease through pending cleanup, extend the TLA
   model first.
10. **Tests.** Add the scheme to the cut tests in `in_place_home_tests.rs` and
    `restart_undo_tests.rs`, the Optane crash tests, and the full suite.

## 2.8 Tests and models

| Test or model | Location | Covers |
|---|---|---|
| Manifest round trip; component rules | `transaction/logging/tests.rs:4`, `:25`, `:40` | bits, Zero accepts all, in-place rejections |
| Component matrix | `transaction/components/tests.rs:25-56` | scheme × collector |
| Manifest tag swap | `transaction/durable_gc_integration_tests/reference.rs:371-421` | stored scheme bits |
| In-place vs versioned update | `transaction/in_place_home_tests.rs:75` | home use per scheme |
| Object update under every cut | `in_place_home_tests.rs:182`, `:197` | two-field atomicity, with and without restart |
| Persistent GC around homes | `in_place_home_tests.rs:239` | homes not copied, repaired on reopen |
| Object + memory under every cut | `in_place_home_tests.rs:316` | one commit point for both |
| Tmemory restart rollback | `transaction/restart_undo_tests.rs:238-261` | version floors after restart |
| Tmemory cuts | `restart_undo_tests.rs:495`, `:500` | two-granule atomicity |
| Crash right after the LP | `restart_undo_tests.rs:508` | Redo replay |
| Cuts while retiring logs | `restart_undo_tests.rs:558` | log retirement under cuts |
| Optane crash before/after LP | `transaction/optane_home_recovery_tests.rs:112`, `:123` | real fsdax home repair and replay |
| Post-LP undo retirement failure | `transaction/persist.rs:5602` | LP success stands |
| Pre-LP failure retires the segment | `transaction/tests.rs:10082`, `:10154`, `:18103` | `Uncommitted` release |
| Same stream across transactions | `transaction/tests.rs:27075` | held lease |
| Stream allocator | `transaction/region_runtime/stream_allocator_tests.rs` | names, Known/BornUntrimmed, rebind |
| Retirement guards | `docs/shisoft/logging-retirement-model/` | placement and guards per scheme |
| Lease lifecycle | `tests/transaction_gc_tla/worker_stream_lease/` | 2.5.5 |

Crash tests use the hooks `WASMTIME_TX_CRASH_BEFORE_COMMIT_LP` and
`WASMTIME_TX_CRASH_AFTER_COMMIT_LP` (`vm/libcalls.rs:1225`, `:1244`). Recorded
results: `docs/shisoft/2026-11-15-logging-schemes-results.md`.

## 2.9 Known limits

- **One scheme per build.** A store written under one scheme cannot be opened
  by another build.
- **In-place restrictions.** Undo and Redo need single-version visibility,
  object-table addressing, lock-based concurrency control and the reference
  collector.
- **Silent fallback.** Under Undo or Redo, volatile and multi-region logs
  publish object versions as Zero does; tmemory still follows the scheme.
- **Fixed record size.** An in-place update must keep the record length.
- **GC.** In-place stores reclaim whole dead chunks only. No mixed-chunk
  cleaning, no control capture, so fragmentation grows and GC history is not
  trimmed by the control path.
- **Image-only commits take a fresh stream each, by design.** Their blocks
  retire once a later stream commits.
- **Undo object updates take a fresh stream each.** Pending undo-chunk cleanup
  releases the lease (`PendingCleanup`). The Kotlin app tests keep a
  4096-block log for this (commit `f97a44e03f` message).
- **Retirement switches off for the rest of the runtime** after any possible
  uncommitted undo image, and waits forever after a leftover image chunk.
  Neither flag is ever cleared in a runtime
  (`transaction/region_runtime.rs:2524`). Recovery resolves those images but
  does not retire them.
- **Tmemory on native object storage.** `CheckedModule` rejects modules with
  tmemory on native (Optane/CXL) object storage (`transaction/reopen.rs:84-88`);
  this is not scheme-specific.
- **No scheme measurements yet.** On Optane all three schemes cost about
  2.1 ms per commit, dominated by region-wide allocator work (results doc).

## 2.10 Open questions

1. **No fence before the LP on the object-publication path.**
   `publish_object_publications_before_commit_with_markers` ends with
   `flush_log` and no `fence` (`transaction/persist.rs:4413`), and
   `mark_last_log_entry_committed` does not fence before writing the bit
   (`block_region.rs:5919-5972`). The image paths do fence. The cut tests pass,
   but I did not confirm whether DAX ordering makes this safe, or whether a
   torn non-final entry would only fail recovery's CRC check
   (`recovery.rs:2254`).
2. **Redo retirement timing.** Under Redo, `retire_committed_image_logs` runs at
   the LP, before installs, and its `outstanding` check ignores
   `pending_redo_chunks`. It looks safe because the current block is the
   newest and is kept. The model orders retirement after install; confirm the
   two agree.
3. **Pending undo images on every reopen path.** `store.rs:2539` and the test
   opener block retirement when recovery finds loose undo images. The native
   PMEM path at `transaction/persist.rs:1830-1843` notes leftover chunks but I
   did not trace whether it also blocks retirement for loose images.
4. **Stale documentation.** `transaction/region_runtime/log_streams.rs:3`
   ("Every transaction leases a fresh stream") and the design doc's "Log
   retirement" paragraph predate `f97a44e03f`. The design doc lists "file-backed
   or DAX single-region logs for in-place homes" under restrictions "rejected
   at setup"; the code falls back instead (2.2).
5. **No `LoggingScheme` trait.** The design doc's §2-§4 trait
   (`LoggingScheme`, `LoggedDomain`, `HomeDomain`) does not exist; its
   Implementation section supersedes it. Confirm this is final for the manual.
6. **Lease rule for Undo may change.** The primary checkout (branch
   `research/undo-lease-hold-2026-11-18`) has uncommitted edits to the
   `worker_stream_lease` model (a `hold_pending` case) and to `state.rs`. This
   section documents `51100ce5e6` only.
7. **No direct unit test** asserts that image-only or `PendingCleanup` commits
   release the lease. Only the model and `tests.rs:27075` (lease kept) cover
   the rule.


---

# 3. Persistent garbage collection and collectors

Base commit: `51100ce5e6` (worktree `.worktrees/logging-schemes-2026-11-14`).
The code is the authority. Where a design note disagrees, this section follows the code and says so.

Path abbreviations used below:

| Prefix | Expands to |
|---|---|
| `T/` | `crates/wasmtime/src/runtime/transaction/` |
| `S/` | `crates/wasmtime/src/runtime/store/` |
| `TLA/` | `tests/transaction_gc_tla/` |

## 3.1 Overview

Persistent GC reclaims durable storage that holds unreachable persistent objects. It is separate from two other collectors:

- The WasmGC heap collector that upstream Wasmtime already has.
- The volatile transactional-object collector (`Store::transaction_gc`). It removes unreachable non-persistent objects from the Store's RAM object table. It never deletes durable records.

A persistent GC *cycle* has these stages:

1. **Admission.** Close user transaction admission. Require one attached Store and a quiescent host boundary.
2. **Capture.** Record a cut E: roots, the application log frontier, and a retained source view. Publish them as a durable context.
3. **Mark.** Trace from the captured roots over the immutable E graph. Publish mark progress as paged manifests (PGC1) in the main log.
4. **Close (interleaved cycles only).** Capture a later cut F. Seal the union of E-marked objects and objects published since E.
5. **Resident cleanup.** Drop dead slots and directory entries from RAM metadata.
6. **Post-mark maintenance.** Retire wholly dead chunks. Optionally copy survivors out of mixed chunks. Publish a new control seal, then retire history it covers.

The *collector* choice only changes stage 3 (and whether stages can be split across calls). Stages 1, 2 and 4–6 are shared.

## 3.2 The collector component

### 3.2.1 Type

`T/collector.rs:7`

```rust
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransactionPersistentCollector {
    Reference,         // synchronous, single-threaded full trace
    RetainedGraph,     // durable incremental tracing of the retained graph
    ParallelSnapshot,  // concurrent parallel tracing of an immutable snapshot
}
```

Re-exported as `wasmtime::TransactionPersistentCollector` (`T/mod.rs:52`).

Capability methods (`T/collector.rs:37-117`):

```rust
pub const fn is_available(self) -> bool;
pub const fn supports_incremental_collection(self) -> bool; // !Reference && available
pub const fn supports_interleaved_marking(self) -> bool;    // == incremental
pub const fn supports_moving_objects(self) -> bool;
pub(crate) fn validate(self) -> Result<()>;                  // errors if !is_available
pub(crate) fn validate_gc(self, config: TransactionPersistentGcConfig) -> Result<()>;
pub(crate) const fn recovery_format(self) -> u8;
```

`validate_gc` (`T/collector.rs:72`) checks, in order:

1. The collector is compiled in.
2. `config.validate()` passes (see 3.3.2).
3. `interleave_transactions` is false unless the collector supports interleaved marking.
4. `max_slices` is `None` for `Reference`. Message: "reference collection is synchronous and requires max_slices = None".

### 3.2.2 Cargo features

Declared in `crates/wasmtime/Cargo.toml:184-209`. The CLI crate forwards them (`Cargo.toml:641-645`).

| Feature | Effect |
|---|---|
| `transaction-gc-retained` | Compiles `RetainedGraph`. **In the default feature set** of both `wasmtime` and the CLI. |
| `transaction-gc-parallel` | Compiles `ParallelSnapshot`. |
| `transaction-gc-batching-experiment` | Implies `-parallel`. Adds A/B mark batching via `WASMTIME_GC_MARK_BATCHING=baseline|batched` and four extra report fields. Research only. |
| `transaction-gc-reference` | Compiles `Reference`. |
| `transaction-gc-offset-moving` | Implies `transaction-address-offset` and `-retained`. Adds an exclusive moving compaction after `RetainedGraph` marking, and `Store::transaction_persistent_gc_relocate`. |
| `transaction-logging-undo`, `transaction-logging-redo` | Each implies `transaction-gc-reference`. Undo/Redo require the reference collector. |

Several collector features may be compiled at once. Each Store binds exactly one collector to its storage.

### 3.2.3 Default selection

`impl Default` (`T/collector.rs:19`) picks the first match:

| Condition | Default |
|---|---|
| Compiled logging scheme keeps objects in place (Undo or Redo) | `Reference` |
| `transaction-gc-retained` | `RetainedGraph` |
| `transaction-gc-parallel` | `ParallelSnapshot` |
| `transaction-gc-reference` | `Reference` |
| none of the above | `RetainedGraph` (then fails `validate`) |

### 3.2.4 How a collector is chosen and bound

- `Store::create_transaction_storage` (`crates/wasmtime/src/runtime/store.rs:1052`) and `open_transaction_storage` (`store.rs:1158`) use `TransactionPersistentCollector::default()`.
- `Store::configure_transaction_components(module, &TransactionComponentConfig)` (`store.rs:974`) uses `config.persistent_collector` (`T/components.rs:185`). `TransactionComponentConfig::new` fills in the default (`T/components.rs:198`).
- `TransactionComponentConfig::validate` (`T/components.rs:205`) calls `persistent_collector.validate()` and `build.logging.validate_components(build, Some(collector))`. It also validates `automatic_gc` against the collector.
- `CheckedModule::with_storage_backend` (`T/reopen.rs:74`) repeats `collector.validate()` and `validate_components`.
- The checked manifest stores one recovery-format byte (`T/reopen.rs:57`): collector format in bits 0–3, logging scheme in bits 4–5. Reopen compares both (`T/reopen.rs:243-258`). A mismatch fails before backend recovery: "persistent GC recovery format mismatch".
- At run time the Store reads the bound collector with `selected_persistent_collector()` (`store.rs:2249`). Without checked storage it falls back to the default.

Recovery-format codes (`T/collector.rs:60`):

| Collector | Table addressing | `transaction-address-offset` | `transaction-gc-offset-moving` |
|---|---|---|---|
| `RetainedGraph` | 1 | 2 | 3 |
| `ParallelSnapshot` | 4 | 5 | n/a (unavailable) |
| `Reference` | 6 | 7 | 7 |

The durable mark context also carries a collector byte (`T/state.rs:394`, decoded at `T/state.rs:456`): 0 = RetainedGraph, 1 = ParallelSnapshot, 2 = Reference. Recovery rejects a manifest whose byte differs from the bound collector (`T/state.rs:6365`).

### 3.2.5 Restrictions from the logging scheme

`TransactionLoggingScheme::validate_components` (`T/logging/mod.rs:120`) is a no-op for `Zero`. For `Undo` and `Redo` (in-place object homes) it requires:

- single-version visibility (no MVCC);
- object-table addressing (no direct offsets);
- a lock-based concurrency-control policy (not optimistic validation or timestamp ordering);
- the `Reference` collector, when a collector is given.

The reason given in the code: the reference collector never overlaps a transaction. Copying is also unsafe for in-place homes, because a copy certificate checksums bytes that later in-place writes change (`T/state.rs:7581-7585`).

## 3.3 Public API

### 3.3.1 Entry points

`S/gc.rs:70-212`

```rust
// Volatile objects only. Never deletes durable records.
pub fn transaction_gc(&mut self) -> Result<TransactionGcReport>;

// One bounded, synchronous step of persistent collection.
pub fn transaction_persistent_gc(
    &mut self,
    config: TransactionPersistentGcConfig,
) -> Result<TransactionPersistentGcReport>;

// Only with transaction-gc-offset-moving, only for RetainedGraph.
pub fn transaction_persistent_gc_relocate(&mut self)
    -> Result<TransactionPersistentGcReport>;

// Upstream API. With `transaction`, also runs transaction_gc first.
pub fn gc(&mut self, why: Option<&GcHeapOutOfMemory<()>>) -> Result<()>;
```

**`Store::gc(None)` versus durable GC.** `Store::gc` reaches `StoreOpaque::do_gc` (`S/gc.rs:741`). That calls `collect_transaction_objects` (`S/gc.rs:1154`), then the WasmGC heap collector. `collect_transaction_objects` is the volatile collector. It returns `deferred: true` while there are Wasm frames, suspended continuations, concurrent component instances, a borrowed raw callback buffer, or non-quiescent transaction state. It never starts, resumes or completes a persistent cycle. Durable storage is reclaimed only by `transaction_persistent_gc` or by the automatic scheduler (3.3.5).

**Contract of `transaction_persistent_gc`** (doc comment at `S/gc.rs:86-156`; checks at `S/gc.rs:1269`):

- Requires checked file-backed module storage that is `ready`.
- Requires no guest frame, no suspended execution, no concurrent component execution, and no borrowed raw callback buffer.
- Requires `TransactionState::can_service_persistent_gc()` (`T/state.rs:6280`). That means no active, suspended or thread-local transaction, no terminal commit in progress, and no recovery-pending publication. The offset-moving build also allows resuming an installed moving cursor.
- Requires exactly one Store attached to the shared region runtime (`T/region_runtime.rs:2210`).
- The caller must have exclusive control of the storage files.
- Each call is synchronous. It runs until the cycle completes, `max_slices` is reached, or a stage needs another call.
- Read `report.transactions_allowed` to decide whether application transactions may run. An incomplete report does not grant admission by itself.

Dispatch (`S/gc.rs:1198`):

| Collector | Path |
|---|---|
| `Reference`, `ParallelSnapshot` | `collect_persistent_transaction_objects_in_place` (`S/gc.rs:1308`) |
| `RetainedGraph` | `collect_retained_graph` (`S/gc.rs:1218`). Wraps the same path. With offset-moving it holds a relocation guard, resumes a pending move, bootstraps moving control, and compacts after completion. |

`collect_persistent_transaction_objects_in_place` enumerates roots only when needed (`T/state.rs:6778`): registered handles, globals, tables and passive element segments. It then calls `TransactionState::durable_persistent_gc_with_collector` (`T/state.rs:6815`).

### 3.3.2 `TransactionPersistentGcConfig`

`T/state.rs:86`. Re-exported from `T/mod.rs:262`. `Clone, Copy, Debug, Eq, PartialEq`.

| Field | Type | Default | Meaning |
|---|---|---|---|
| `interleave_transactions` | `bool` | `false` | Start a new cycle that admits transactions between marking increments. Durable; fixed for the cycle even if a later call passes a different value. Not allowed for `Reference`. Copying and reclamation stay exclusive. |
| `slice_bytes` | `u64` | 64 KiB | Max object payload bytes inspected per incremental scan slice. Must be ≥ 56 (fixed record prefix). |
| `slice_work` | `u64` | 1024 | Max root/object slots or maintenance work units per slice. Must be > 0. |
| `slices_per_batch` | `u64` | 8 | Mark slices combined into one durable progress flush. Must be > 0. |
| `metadata_cache_bytes` | `Option<usize>` | `None` | Experimental RAM budget for collector mark metadata. `None` lets the dirty buffer grow. If set, it must cover 16 KiB of root buffers plus `PagedGcConfig::minimum_cache_bytes()` (`T/durable_gc/paged.rs:62`). |
| `metadata_work` | `u64` | 16 Ki | Max graph or completed-mark import work buffered before a metadata flush. Must be > 0. |
| `max_slices` | `Option<u64>` | `None` | Limit on preparation, scan, checkpoint and cleanup slices per call. Must be `None` for `Reference`. Root enumeration, recovery, retained inventory construction and MVCC rebasing are outside it. The offset-moving final epoch is outside it. |

`validate()` (`T/state.rs:133`) checks the bounds above and converts to `PagedGcConfig` (`T/state.rs:362`). The budgets do not bound wall-clock time, total RAM or disk use.

### 3.3.3 `TransactionPersistentGcReport`

`T/state.rs:159`. `Clone, Debug, Default, Eq, PartialEq`. Counters are per call, not cumulative.

Core fields:

| Field | Meaning |
|---|---|
| `transactions_allowed: bool` | Whether application transactions may run after this call. True when the cycle completed, or when an interleaved cycle is in an open marking or interleavable closing stage. |
| `epoch: u64` | Durable cycle identity. |
| `complete: bool` | Tracing, resident cleanup and conservative reclamation all finished. The durable cycle is closed. |
| `slices: u64` | Preparation, scan, checkpoint and cleanup steps run. |
| `marked_objects: u64` | Identities marked in the current cycle so far. |
| `reclaimed_chunks: Vec<u32>` | Whole object-data chunks retired by this call (from whole-dead, mixed cleaning and control retirement). |
| `copied_objects`, `copied_bytes` | Objects (and encoded bytes) whose relocation committed *and* whose resident source was refreshed. |
| `reused_copy_certificates` | Existing committed certificates carried forward after full validation. Not new copies. |
| `retained_oversize_chunks` | Cleaner candidates kept because an object exceeds the copy size limit. |
| `recovery_retraced: bool` | Opening this Store needed a fresh reachability trace (no usable manifest). |
| `root_inventories`, `root_handles`, `root_enumeration_nanos` | Store root enumeration done by this call. |
| `durable_batches`, `durable_metadata_bytes` | PGC manifest publications and their payload bytes (excluding 44-byte framing). |
| `source_preparation_bytes`, `source_preparation_work` | Retained-source validation work done before edge traversal. |

Control and reclamation fields: `control_capture_encoded_bytes`, `control_capture_encoded_records`, `control_capture_synchronous_nanos`, `control_capture_rollback_bytes`, `control_retired_bytes`, `control_forget_batches`, `control_prepare_calls`, `control_finalize_calls`, `control_prepare_unbounded_calls`, `control_prepare_unbounded_nanos`.

Phase wall times: `retained_close_nanos`, `closing_retries`, `resident_cleanup_nanos`, `whole_dead_nanos`, `mixed_clean_nanos`, `control_prepare_nanos`, `control_finalize_nanos`, `control_retire_nanos`, `forget_control_nanos`.

Diagnostic timers: about twenty `measurement_*_nanos` fields (`T/state.rs:186-227`). They are wall time for nested parts of one call (Store adapter, state operation, root authentication, entry probe, capture, control initialization, cycle take/restore). None is an admission-wait measurement. `measurement_cycle_size_bytes` is a compile-time size, not traffic.

With `transaction-gc-batching-experiment` only: `parallel_mark_wall_nanos`, `parallel_publication_locks`, `parallel_discovery_input_ids`, `parallel_published_ids`.

### 3.3.4 Volatile report

`TransactionGcReport` (`T/object_gc.rs:10`): `deferred`, `live_objects`, `reclaimed_objects`, `retained_records`, `reclaimed_records`, `volatile_record_bytes`, `volatile_capacity_bytes`, `retired_handle_ranges`. It describes RAM only.

### 3.3.5 Automatic scheduling

`S/transaction_gc_schedule.rs`. Re-exported from `store.rs:161` (needs `transaction` and `gc`).

```rust
pub struct TransactionPersistentGcSchedule {        // :14
    pub gc: TransactionPersistentGcConfig,
    pub interval_calls: u64,          // completed outer calls between cycles; 0 = pressure/request only
    pub pressure_check_calls: u64,    // host attempts between pressure samples; must be > 0
    pub free_block_watermark: Option<u64>, // None disables sampling
}

impl<T> Store<T> {
    pub fn set_transaction_persistent_gc_schedule(&mut self, config: Option<TransactionPersistentGcSchedule>) -> Result<()>; // :181
    pub fn request_transaction_persistent_gc(&mut self) -> Result<()>;                       // :218
    pub fn transaction_persistent_gc_status(&self) -> TransactionPersistentGcStatus;          // :233
    pub fn poll_transaction_persistent_gc(&mut self) -> Result<TransactionPersistentGcStatus>; // :241
}
```

Default schedule (`:31`): `interval_calls = 32`, `pressure_check_calls = 64`, `free_block_watermark = None`. If the default collector is incremental, `gc.interleave_transactions = true` and `gc.max_slices = Some(8)`. For `Reference`, `interleave_transactions = false` and `max_slices = None`.

Validation (`:49`): `collector.validate_gc(gc)`; incremental collectors need `max_slices = Some(n > 0)`; `pressure_check_calls > 0`. Enabling also needs ready checked storage and one quiescent Store (`with_gc_observation`, `T/region_runtime.rs:2170`). `TransactionComponentConfig::automatic_gc` applies a schedule during setup; it is rejected for volatile storage.

Behaviour:

- Hooks run only at the *outer* typed/untyped call boundary (`func.rs:1406,1448`, `func/typed.rs:175,232`) and before instance creation (`instance.rs:331`). Nested calls and unsafe raw calls do not run GC.
- `transaction_gc_before_call` (`:469`) may sample pressure and run one maintenance tick. If admission stays closed, the call fails with `TransactionPersistentGcBackpressure` *before* the guest executes. Retrying advances another step.
- `transaction_gc_after_call` (`:553`) counts the call, latches a request every `interval_calls`, and ticks. Errors here go to `status.last_error`. They never change the call's own result or trap.
- `transaction_gc_tick` (`:404`) runs only when a cycle is active or requested. It calls the same `collect_persistent_transaction_objects` with `schedule.gc`.
- Pressure: when any region's sampled free blocks are ≤ the watermark, a cycle is requested. If a completed pressured cycle does not restore the watermark, `pressure_hold` defers entries until geometry changes, a request, or reconfiguration. Probes read ≤ 1024 block entries per batch.
- Scheduling is process-local. Re-enable it after reopen. The durable manifest restores the cycle itself.

`TransactionPersistentGcStatus` (`:102`) fields: `enabled`, `requested`, `phase` (`idle`, `requested`, `capture`, `mark`, `seal`, `reclaim`, `recovery`, `pressure`), `transactions_allowed`, `pressure`, `pressure_hold`, `application_calls`, `maintenance_calls`, `completed_cycles`, `deferred_calls`, `sampled_blocks`, `sampling_nanos`, `max_maintenance_nanos`, `retired_bytes`, `metadata_bytes`, `copied_bytes`, `last_error`, `last_report`, `space: Vec<TransactionPersistentGcSpace>`. `phase` comes from `TransactionState::durable_gc_phase` (`T/state.rs:6722`).

`TransactionPersistentGcSpace` (`:69`): `region`, `total_blocks`, `free_blocks`, `largest_free_run`. It is a rolling observation, not a snapshot or reservation.

## 3.4 Internal interfaces

### 3.4.1 Cycle state

`RuntimePagedGc` (`T/state.rs:300`) is the per-cycle state held in `TransactionState::paged_gc`. Key fields: `collector: PagedDurableGc`, `parallel_trace`, `retained_view: Option<RetainedGraphView>`, `interleave`, `finalized`, `closing: Option<RetainedClosing>`, resident cleanup cursors, `retirement: GcObjectRetirementCursor`, `cleaner: MixedChunkCleaner`, `control: Option<ControlCaptureCycle>`, `retirement_control`, `forget_barrier`, `forget_control`, `anchor`, `cleanup_done`, `postmark: PagedPostmark`.

Other GC fields on `TransactionState` (`T/state.rs:606-616`): `gc_capture: Option<RuntimeGcCapture>`, `gc_maintenance_replay: bool`, `gc_epoch_floor: u64`, `durable_gc_recovery_retraced: bool`.

### 3.4.2 GC admission

Purpose: make GC and user commits mutually exclusive, and pin the Store count to one while a durable cycle is pending.

Files and types:

- `TransactionRegionRuntime` (`T/region_runtime.rs:190`) with `GcCoordinationState` (`:737`): `gc_active`, `durable_gc_pending`, `retained_phase`, `attached_stores`, capture session, source leases.
- `PersistentGcRegionPermit` (`:199`). Dropping it clears `gc_active` and republishes user admission (`:4376`).
- `RetainedGcAdmission` (`:761`): `ExclusiveTrace`, `OpenTrace`, `Finalized`.
- `GcAdmissionMode` (`T/state.rs:118`): `Exclusive`, `Durable`, `RetainedTrace`, `RetainedPreparation`.

Rule for user admission (`:768`): users may commit when no durable GC is pending, or when the retained phase is `OpenTrace`. Direct-chain recovery closes it in offset builds.

Methods:

```rust
fn begin_gc_with_policy(&self, durable: bool) -> Result<PersistentGcRegionAdmission>; // :2210
pub(crate) fn set_durable_gc_pending(&self, pending: bool) -> Result<()>;             // :1900
pub(crate) fn set_retained_gc_admission(&self, phase: RetainedGcAdmission) -> Result<()>; // :1915
pub(crate) fn close_retained_gc_admission(&self) -> Result<()>;                       // :1931
pub(crate) fn ensure_quiescent_cleaner_admission(&self) -> Result<()>;                // :2197
pub(crate) fn source_retirement_authority<'a>(&'a self, permit: &'a PersistentGcRegionPermit)
    -> Result<SourceRetirementAuthority<'a>>;                                          // :1759
pub(crate) fn begin_capture_session(&self, permit: &PersistentGcRegionPermit)
    -> Result<PersistentGcCaptureSession>;                                             // :1946
pub(crate) fn with_gc_observation<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T>; // :2170
pub(crate) fn ensure_durable_gc_mutation_allowed(&self) -> Result<()>;                 // :2181
```

Contracts:

- `begin_gc_with_policy`: fails if GC is already active or a user commit is in progress. Durable mode requires exactly one attached Store. Exclusive (volatile) mode instead requires no durable GC pending. On success it closes the user fast path and sets `gc_active`.
- `set_retained_gc_admission`: requires `gc_active`, `durable_gc_pending`, one attached Store and no user commits.
- `close_retained_gc_admission`: runs at the start of every durable GC call. It moves `OpenTrace` back to `ExclusiveTrace`.
- `ensure_quiescent_cleaner_admission`: requires active, pending, exclusive GC that does **not** retain a graph (`retained_phase` not `ExclusiveTrace`/`OpenTrace`). The mixed cleaner, copy publication and source retirement all check it.
- `PersistentGcCaptureSession`: a process-local identity for a resumable control capture. It is not a permit. While it lives, `set_durable_gc_pending(false)` fails. A new Store in the same process can adopt the pending runtime through `attach_store_for_pending_recovery` (`store.rs:2344`).

Wrapper: `TransactionState::with_persistent_gc_admission` has two builds.

- Single-version (`T/state/gc_admission_single_version.rs:6`): take the runtime admission, retry post-commit linear undo retirement, then run the operation with the policy and the permit.
- MVCC (`T/state/gc_admission_mvcc.rs:6`): take the MVCC GC barrier first, then the runtime admission. For `Durable` and `Exclusive` modes, run a full MVCC rebase and pass a `TransactionMvccGcView`. `RetainedTrace` and `RetainedPreparation` skip the rebase.

Mode choice (`T/state.rs:6828`): `RetainedTrace` when `max_slices` is set and the Store owns an unfinished retained trace; `RetainedPreparation` for a one-slice private closing step; otherwise `Durable`.

Inside the admitted operation, root handles are authenticated under the permit. In offset builds a persistent direct root that cannot be authenticated stops the call.

### 3.4.3 Capture

`start_paged_gc_capture` (`T/state.rs:7172`) and `advance_gc_capture` (`T/state.rs:7262`).

- Starts when no cycle exists or the previous one finished cleanup.
- `PreparedCaptureCut` (`T/state.rs:515`) records the application frontier, the anonymous (forgotten) commit count, a `RetainedGraphView` of E, and its encoded cut. It requires mapped storage.
- Sets `durable_gc_pending = true` (`T/state.rs:7228`). User admission closes.
- `GcCapturePhase` (`T/state.rs:501`): `DurableRoots → Handles → Bridges → Visit → RootsFinish → Frontier → FrontierFinish → View → ViewFinish → Publish`. Roots include durable roots, registered host handles and persistent targets reached through volatile bridges. Process-local handles are not persisted.
- `Publish` builds the runtime context (roots, frontier, view, interleave flag, collector byte) and calls `PagedDurableGc::begin` (`T/durable_gc/paged.rs:491`). The new epoch comes from `fresh_gc_epoch`, never below `gc_epoch_floor`.

### 3.4.4 Marking

Common interfaces in `T/durable_gc.rs`:

```rust
pub struct GcView { pub generation: u64, pub publication_cut: u64, pub birth_frontier: u64 } // :31
pub trait GcGraph {                                                                          // :81
    type Error;
    fn root_at(&mut self, view: GcView, cursor: u64, budget: ReadBudget) -> Result<ScanRead, Self::Error>;
    fn edge_at(&mut self, view: GcView, object: u64, cursor: u64, budget: ReadBudget) -> Result<ScanRead, Self::Error>;
}
pub enum GcPhase { Roots, Marking, Marked, Complete }                                        // :149
```

`GcGraph` contract: cursors strictly increase; every non-yield result consumes nonzero work; reads stay within budget even on error; the graph is never mutated.

`PagedDurableGc` (`T/durable_gc/paged.rs:444`) is the durable mark store. A leaf covers 256 identities; 14 levels of 16-way index cover the rest. `flush_step` (`:832`) copies dirty leaves and their ancestor paths, then commits one PGC1 manifest on stream `PAGED_GC_STREAM = 0x1fff_fffd` (`T/persist/gc_pages.rs:15`). Any append error poisons the writer. Liveness after completion is `id >= birth_frontier || marked(id)`.

`TransactionState::advance_paged_gc_cycle` (`T/state.rs:7923`) loops until `max_slices`. It flushes when the collector asks or after `slices_per_batch` slices, then dispatches to one trace step:

| Collector | Step function | Behaviour |
|---|---|---|
| `Reference` | `advance_reference_trace` (`T/state/reference.rs:89`) | Calls `durable_gc::reference::trace` (`T/durable_gc/reference.rs:28`): unbounded stack + `BTreeSet`, full trace in one call. Then imports every live ID as a completed mark and publishes. Requires `!interleave`. |
| `RetainedGraph` | `advance_retained_trace` (`T/state/retained_graph.rs:62`) | One bounded slice per step: either prepares (validates) one source object, or runs `PagedDurableGc::slice` over root/edge cursors. Progress is durable at each flush. |
| `ParallelSnapshot` | `advance_parallel_trace` (`T/state/parallel_snapshot.rs:411`) | First call starts a coordinator thread (`wasmtime-persistent-gc`) with 2–4 workers (`:275`) over a read-only copy of E. Returns `Waiting` while it runs. When joined, the Store thread imports marks in `slice_work` chunks. |

`parallel_trace_waiting_report` (`T/state/parallel_snapshot.rs:392`) returns early, with no admission, while workers run and `max_slices` is set. `ParallelTrace::drop` cancels and joins workers before the Store releases source admission.

### 3.4.5 Retained closing (interleaved cycles)

`RetainedClosing` (`T/state/retained_closing.rs:30`) and `advance_retained_closing` (`:489`).

- Runs after E marking completes, only when `interleave` is set.
- Phases (`:134`): `Gather, Prepare, Handoff, Layouts, Reconcile, DurableRoots, Handles, Bridges, Visit, AddDelta, DrainUnion, View, ViewFinish, Frontier, FrontierFinish, SetContext, Seal`.
- Captures F. Keeps the union of E-marked identities and identities published or changed since E. Installs their latest F records.
- Returns true only after the Keep union and the exact F context are durably published. Then the runtime moves to `RetainedGcAdmission::Finalized`.
- Objects that died during the cycle survive until a later cycle.

### 3.4.6 Resident cleanup

After the mark is complete (and finalized, if interleaved):

1. `ObjectTable::persistent_gc_cleanup_step` removes dead object slots. Each dead ID is passed to `forget_gc_collected_persistent_object` (`T/region_runtime.rs:3744`). That removes resident directory metadata only; it retires no physical source.
2. A second pass walks `next_persistent_directory_candidate` for directory entries not in the slot table.

### 3.4.7 Post-mark maintenance

`advance_paged_postmark` (`T/state.rs:7560`). Requires `ensure_quiescent_cleaner_admission`, a complete mark, and finished resident cleanup. `PagedPostmark` (`T/state.rs:339`):

```text
WholeDead, Mixed, Control, ControlRetire, ForgetControl, PgcHistory, Complete
```

Order by configuration:

| Configuration | Sequence |
|---|---|
| Table addressing, Zero logging | Control init → WholeDead → Mixed → Control (prepare, finalize, install) → ControlRetire → ForgetControl → Complete |
| Table addressing, Undo/Redo (in-place homes) | WholeDead → Complete |
| `transaction-address-offset` | Control init → Control (GCIP1 in-place witnesses) → ControlRetire → ForgetControl → Complete. WholeDead is skipped; dead bodies are retired under ControlRetire. Mixed cleaner starts `Done`. |
| `+ transaction-gc-offset-moving` | As above, then `compact_direct_persistent_graph` (`S/transaction_direct_gc.rs:9`) |

**Whole-dead chunk retirement.** `TxDurableLog::retire_dead_object_chunks_step` (`T/persist/gc_retirement.rs:111`):

```rust
pub(crate) fn retire_dead_object_chunks_step(
    &mut self,
    cursor: &mut GcObjectRetirementCursor,
    work: usize,
    retain: &mut dyn FnMut(u64) -> Result<bool>,
    authority: &SourceRetirementAuthority<'_>,
) -> Result<GcRetirementReport>;
```

`retain(id)` returns true for live or unknown IDs; only a proven dead ID may return false. A chunk retires only if every record in it is dead. All physical versions of a retained identity stay. A live source lease reports `blocked`. The call then returns with progress but not completion; this is backpressure, not an error.

**Mixed-chunk cleaner.** `MixedChunkCleaner` (`T/durable_gc/cleaner.rs:167`):

```rust
pub(crate) fn step(
    &mut self, log: &mut TxDurableLog, objects: &mut ObjectTable,
    runtime: &TransactionRegionRuntime, context: &mut GcCopyContext,
    work: usize, byte_budget: usize,
    is_live: &mut dyn FnMut(&mut TxDurableLog, u64) -> Result<bool>,
) -> Result<CleanerReport>;
```

Phases (`:104`): `Select → Preflight → Scan → ValidateSource → Allocate → Copy → VerifyDestination → Finalize → Publish → ReleaseCaches → Retire → Done`, plus `Poisoned`. It copies live records out of a sealed, object-only chunk, then retires the chunk. Byte work is ranged (min 56 bytes per step). Any error installs `Poisoned`; the cleaner then refuses to run until relocation replay. It starts in `Done` under direct-offset addressing or in-place homes (`:176-189`).

**Copy groups and certificates.**

- `GcCopyCertificate` (`T/persist/gc_copy/certificate.rs:25`), 264 bytes. Fields: `serial`, `epoch`, `predecessor_serial`, `kind`, `origin: GcPublicationOrigin`, `expected`, `replacement`. `validate` requires the same object, version, layout, length and checksum on both sides. Table builds use magic `GCRL2` and require a physical copy (`expected != replacement`). Direct builds use `GCIP1`: original and replacement are identical, and only the selected main control seal commits it (`T/direct_gc.rs`).
- `GcCopyBatch` (`T/copy_batch.rs:72`): `stage(PendingGcCopy)` enforces one scope, one epoch, increasing serials and no repeated object. `publish(...)` (`:146`) marks itself poisoned, rechecks cleaner admission, rechecks each source's provenance and current directory entry, and calls `TxDurableLog::publish_gc_copy_group` (`T/persist/gc_copy/publisher.rs:31`). That writes one GC wrapper and one LP for the group. Only after commit does it install each relocation into the resident directory. Success clears the poison.
- A copy is not a publication. Only a committed GCRL2 group redirects a source. Logical identity and record version never change.

**Control capture, seal and deferred retirement.** `ControlCaptureCycle` (`T/state/control_capture.rs:40`): `Initializing(ControlInitializationCursor)`, `Preparing(PreparedControlCapture)`, `Finalizing(FinalControlCapture)`.

- Preparing enumerates the whole resident table after cleanup. In table mode each survivor gets a raw copy, readback and committed GCRL2 record, unless an existing certificate validates and is reused. In direct mode survivors stay in place with GCIP1 witnesses.
- Finalizing encodes control carriers (`T/persist/gc_control.rs`), publishes the main control seal, verifies it, and installs it with `install_control_publication`. Only that installation consumes the session and moves to `ControlRetire`. It also raises `gc_epoch_floor`.
- `ControlRetire` retires history and data chunks covered by the installed control authority (`report.control_retired_bytes`, `reclaimed_chunks`). Retirement is deferred until this point: no history goes before an installed seal names its replacement.
- `ForgetControl` optionally installs a fact-preserving successor that forgets retired names. It may be deferred; the installed seal remains authoritative.
- `Complete` discards obsolete resident records, clears `durable_gc_pending`, sets `cleanup_done` and `report.complete`.

### 3.4.8 What each collector does differently

| Aspect | `Reference` | `RetainedGraph` | `ParallelSnapshot` |
|---|---|---|---|
| Feature | `transaction-gc-reference` | `transaction-gc-retained` (default) | `transaction-gc-parallel` |
| Mark algorithm | DFS, stack + `BTreeSet`, one call | Durable paged marking with per-object cursors | 2–4 worker threads over immutable E, batched discovery |
| Mark RAM | Whole live set in RAM | Dirty leaves (optional cap) | Whole live set in RAM |
| Mark progress durable before completion | No (imports after full trace) | Yes, each flush | No (imports after join) |
| `max_slices` | Must be `None` | Any | Any |
| Interleaving | Rejected | Supported | Supported |
| Recovery of unfinished mark | Restart; manifest must be at `Roots`, cursor 0 | Resume from durable frontier | Restart; same check as Reference |
| Undo/Redo logging | Required | Rejected | Rejected |
| Moving in table mode (Zero) | Yes (mixed cleaner, control copies) | Yes | Yes |
| Direct offset | Nonmoving | Nonmoving, or moving with `-offset-moving` | Nonmoving; unavailable with `-offset-moving` |
| `transaction_persistent_gc_relocate` | No | Yes (offset-moving) | No |
| Recovery format | 6 / 7 | 1 / 2 / 3 | 4 / 5 |

All three share capture, closing, resident cleanup, post-mark maintenance and recovery.

## 3.5 Crash points and recovery

Recovery entry points: `prepare_durable_gc_recovery` at open (`T/state.rs:6304`), the manifest probe at the start of every GC call (`T/state.rs:6901-6979`), `recover_paged_gc_from` (`T/state.rs:6348`), `durable_gc_recovery_required_roots` (`T/state.rs:6568`) and `recover_gc_maintenance_objects` (`T/state.rs:7125`).

General rules:

- A PGC manifest is the only durable cycle record. If there is none, the next call starts a fresh capture and `recovery_retraced` is true.
- Recovery validates every page reference. A missing page is an error, never "empty".
- A sink or publication error poisons the in-memory writer. Work resumes only from committed records.
- `durable_gc_pending` (user admission closed) is restored as `!completed_authority || gc_maintenance_replay`.
- Completed marks are structural evidence only. Reopening never resumes physical retirement from an old manifest. It needs a new acknowledged manifest.

| Crash or failure point | What is durable | How recovery resolves it | Guarantee |
|---|---|---|---|
| During capture, before `PagedDurableGc::begin` publishes | Nothing for this cycle | No manifest → fresh trace on the next call | No reclamation authority exists |
| During marking, between flushes | Last committed PGC prefix | `RetainedGraph` resumes from the durable frontier; buffered work repeats. `Reference`/`ParallelSnapshot` restart the full trace. All captured roots, including host/bridge roots, are re-required | Partial marks never authorize reclamation. Non-interleaved cycles fail if the application frontier changed |
| Mark flush append error (in process) | Unknown | Cycle is dropped; next call re-probes the committed manifest | Committed and uncommitted outcomes are both handled |
| Interleaved, E complete, before F seal | E manifest without final view | Closing is restartable and rederived from committed E and a fresh F snapshot | Nothing is cleaned before the F seal |
| After completed (and finalized) manifest, during resident cleanup, whole-dead or mixed cleaning | Completed mark; any retired chunks | Reopen sets `cleanup_done`, clears pending, admits the application. Remaining maintenance waits for a fresh cycle | Retired chunks held only dead records. Others are kept |
| GCRL2 copy group, in-process error or lost acknowledgement | Group may or may not be committed | `gc_maintenance_replay = true`. Next call recovers the manifest (must be complete and unchanged), refreshes allocator state, rematerializes reachable objects with all required roots, and reconciles resident sources with committed redirects | No source retires and no new copy starts until reconciliation |
| GCRL2 copy group, process crash | Committed groups | Recovery validates committed redirect chains before decoding application publications | Identity and version preserved; uncommitted destinations are abandoned |
| Control finalize/install, or ControlRetire/ForgetControl/Complete, error | Seal may be committed | Cycle stays installed; the error is returned; pending stays set. Only authenticated installation reopens admission. The offset-moving docs require reopening storage before reuse | Old authority stays valid until the new seal is installed |
| During retirement (whole-dead or ControlRetire) | Some blocks retired | Recovered backend authority governs; process-local leases do not survive | Only proven-dead or covered sources retire; live leases block retirement |
| Offset-moving after move installation | Pending move completion | `resume_direct_move_retirement` (`S/transaction_direct_gc.rs:133`) finishes retirement; `can_service_persistent_gc` allows it | Application stays closed until done |

Tests that inject these failures include `T/durable_gc/cleaner.rs` (`fail_after_next_relocation_commit_for_test`, `fail_after_next_copy_increment_for_test`), `T/copy_batch.rs` (`fail_after_install_for_test`), `T/durable_gc_integration_tests/reference.rs` (`reference_gc_real_io_fault_process_exit_and_cold_recovery`), and `S/transaction_gc_schedule/tests/{crash.rs,reference_crash.rs}`.

## 3.6 How to add a collector

1. Add a variant to `TransactionPersistentCollector` (`T/collector.rs:7`). Add a Cargo feature in `crates/wasmtime/Cargo.toml` and forward it in the root `Cargo.toml`.
2. Fill in `is_available`, `supports_incremental_collection`, `supports_interleaved_marking` and `supports_moving_objects`. Decide where it sits in `Default`.
3. Give it unused `recovery_format` codes for each addressing profile. The value must fit in bits 0–3 (bits 4–5 are the logging scheme). Codes 1–7 are taken.
4. Add a collector byte in `paged_runtime_context_for_mode` (`T/state.rs:394`) and `runtime_context_collector` (`T/state.rs:456`). Decide the unfinished-recovery rule in `recover_paged_gc_from` (`T/state.rs:6365-6382`).
5. Implement a trace step returning `TraceStep` and add it to the match in `advance_paged_gc_cycle` (`T/state.rs:7923`). Reuse `GcGraph` (`T/durable_gc.rs:81`) over `RetainedGraphView`. Publish marks only through `PagedDurableGc`: `slice` (`T/durable_gc/paged/retained.rs:48`) or `import_completed_mark` + `finish_completed_import` (`T/durable_gc/paged/completed_import.rs:7,39`).
6. Add dispatch in `collect_persistent_transaction_objects` (`S/gc.rs:1198`) and, if needed, `transaction_persistent_gc_relocate`.
7. Update `validate_gc` and `TransactionLoggingScheme::validate_components` if the collector has restrictions.
8. Check `TransactionPersistentGcSchedule::default` still validates.
9. Add tests modelled on `T/durable_gc_integration_tests/reference.rs`: format-tag rejection, swapped sidecars, crash and reopen, and comparison runs. Add a TLA+ model if the marking protocol is new.

## 3.7 Tests

Unit and integration tests (all under `crates/wasmtime/src/runtime/`):

| File | Covers |
|---|---|
| `transaction/durable_gc/tests.rs`, `durable_gc/paged/{tests,validation_tests,final_keep_tests}.rs` | Mark protocol, paged manifests, validation |
| `transaction/durable_gc/reference/tests.rs`, `transaction/state/reference/tests.rs` | Reference trace |
| `transaction/state/parallel_snapshot/tests.rs` | Parallel workers, cancellation |
| `transaction/state/retained_closing/tests.rs`, `.../tests/native_seams.rs` | F closing |
| `transaction/durable_gc/cleaner/multi_region_tests.rs`, `transaction/persist/gc_copy/{tests,multi_region_tests}.rs` | Cleaner, copy groups |
| `transaction/state/control_capture/retention_tests.rs` | Control capture retention |
| `transaction/durable_gc_integration_tests/{reference,interleaved,pending_publication,native_extern_root_tests,moving_epoch_report_regression}.rs` | End-to-end cycles, interleaving, collector tag checks |
| `transaction/in_place_home_tests.rs` (`persistent_gc_preserves_in_place_homes`) | Undo/Redo: no copies, home not moved, whole-dead chunks reclaimed |
| `store/transaction_gc_schedule/{tests,pressure_tests}.rs`, `tests/{crash,reference_crash}.rs` | Scheduler, pressure, crash |
| `store/transaction_direct_gc/tests.rs`, `tests/overlap.rs` | Offset moving |
| `transaction/durable_gc_*measurement_tests*.rs` | Measurements (not correctness gates) |

Root-level tests calling `transaction_persistent_gc`: `tests/transaction_offset_mutator.rs`, `tests/transaction_lifetime_stress.rs`, `tests/transaction_offset_forward_chain.rs`.

## 3.8 TLA+ models

All under `TLA/`. Each suite has its own `check.py` (the root `TLA/check.py` runs the original five suites). Configurations are finite. Each suite has positive exhaustive checks and negative controls that must fail on a named invariant. They are protocol checks, not refinement proofs of the Rust code.

| Suite | Modules | What it checks |
|---|---|---|
| `progress/` | `Progress.tla` | Durable mark progress: child discoveries commit with the cursor that depends on them; `DurablePrefix`, `WorkingPrefix`, `CompletionSound`; liveness including unreachable objects |
| `checkpoint/` | `Checkpoint.tla`, `CommittedCuts.tla` | Pages/indexes durable before the manifest; `MissingPagesNotEmpty`, `NoUnsafeTrim`, `RecoveryExact`, `RecoverySelectsLatest`, `CommittedBoundaries` |
| `relocation/` | `Relocation.tla`, `Generation.tla` | Copy, conditional publish, retire: `NeededSourceNeverFreed`, `RetirementAuthorized`, `LatestVersionPreserved`, `LogicalTimestampPreserved`, `MappingDurableComplete`, `NoABA`, `GenerationBeforeReuse` |
| `directory_checkpoint/` | `DirectoryCheckpoint.tla`, `ReplacementCheckpoint.tla` | Complete object base with closed cuts; replacement checkpoints keep the previous base readable (`CrashBaseReadable`) |
| `incremental_directory/` | `IncrementalDirectory.tla`, `StableRanges.tla` | Page reuse across generations, pruning, previous vs attempted publication |
| `interleaved_view/` | `InterleavedView.tla` | Interleaved marking: `CapturedRootClasses`, `ClosedReferenceContainment`, `ContextStable`, `EventuallyReclaims`, `EventuallyTerminates` |
| `retained_cut/` | `RetainedCut.tla`, `RetainedProgress.tla`, `ReferenceClosure.tla`, `SingleVersionGc.tla` | Retained E view: `RetainedE`, `GraphReadsE`, `ApplicationReadsCurrent`, `ExclusiveClosing`, `LatestFinal`, `PrivateInvisible`, `RecoveredView` |
| `retained_transactions/` | `RetainedTransactions.tla` | Transactions during retained marking: `DeltaEqualsPublications`, `EReadAvailable`, `CurrentReadAvailable` |
| `parallel_mark_batching/` | `ParallelMarkBatching.tla` | `ParallelSnapshot` batching: exact mark set, `NoFalseCompletion`, `UniqueWork`, `NoExportOnError`, `PartialImportIncomplete` |
| `relocation_packing/` | `RelocationPacking.tla` | Grouped GCRL2 publication under append error, lost ack, partial error and power loss: `VisibleContainsDurable`, `SourceRecoverable`, `ReplayBeforeResume`, `OpenOnlyInstalled` |
| `carrier_packing/` | `CarrierPacking.tla` | Packing control-carrier frames into GC records; reader accepts only whole, contiguous groups |
| `scan_recovery/` | `CopyCertificate.tla` | Certificates: `PublishedCopyComplete`, `PreviousSourceExact`, `CanonicalOriginalStable` |
| `scan_capture_inventory/`, `scan_capture_supersession/` | `CaptureInventory.tla`, `CaptureSupersession.tla` | Control capture inventory; the seal is the only PGC reset: `SealHasCompleteReplacement`, `ResetOnlyAfterSeal`, `NoFakeCommit`, `NoStaleUndo` |
| `scan_control_rollover/`, `scan_stream_birth/`, `scan_stream_forgetting/` | `ControlRollover.tla`, `StreamBirth.tla`, `StreamForgetting.tla` | Control rollover receipts, stream naming, the forget successor (ForgetControl) |
| `scan_retirement_repair/` | `RetirementRepair.tla`, `OrphanGeneration.tla` | Retirement: `WriterRetirementAuthorized`, `WriterPinsDischarged`, `ReuseAfterCleanupFence` |
| `scan_allocation_publication/` | `AllocationPublication.tla` | Allocation/publication repair across owners and kinds |
| `bounded_metadata/` | `EpochFloors.tla`, `ReservationFloors.tla`, others | Epoch floors and identity frontiers survive replacement (`EpochBurnsPreserved`, `IdentityFrontierPreserved`) |
| `automatic_scheduling/` | `BoundaryScheduler.tla`, `SpacePolicy.tla`, `PressureHold.tla`, `OngoingCalls.tla` | Scheduler: `OuterBoundaryOnly`, `RefusalBeforeExecution`, `CommittedNeverFails`, `DeliveredRooted`, `AdmissionClosed` |
| `offset_segment_retention/`, `offset_shortening/` | `SegmentRetention.tla`, `CertificateLifecycle.tla`, others | Direct-offset certificate and segment lifecycles |

Not GC-specific (listed for completeness): `certification_shards`, `user_permit_stripes`, `worker_stream_lease`, `rust_alloc_chunks`, `stream_authority_cache`, `table_borrowed_*`, and the other `offset_*` read/barrier suites.

## 3.9 Known limits

- **In-place homes reclaim only wholly dead chunks.** Under Undo/Redo, control capture never starts, the mixed cleaner starts `Done`, and the postmark goes `WholeDead → Complete` (`T/state.rs:7581-7690`, `T/durable_gc/cleaner.rs:176-189`). A chunk with one live record is never reclaimed. There is no compaction and no control retirement. Covered by `persistent_gc_preserves_in_place_homes`.
- Undo/Redo also force `Reference`, single-version visibility, object-table addressing and lock-based CC.
- **Direct-offset addressing is nonmoving** unless `transaction-gc-offset-moving` is compiled. Mixed chunks are not cleaned; dead bodies retire only under ControlRetire.
- **Reference** keeps the whole live set in RAM and runs unbounded. It cannot interleave or be sliced.
- **ParallelSnapshot** also keeps the whole live set in RAM. It is unavailable with offset-moving.
- Exactly one Store may be attached while a durable cycle runs. Persistent GC never runs inside a guest frame.
- Copy and reclamation phases are always exclusive, even in interleaved cycles.
- Objects that die during an interleaved cycle survive until a later cycle.
- Budgets bound slices, not wall time, RAM or disk. Backend allocation and retirement metadata scans are synchronous. Control preparation in moving builds has explicitly unbounded calls (`control_prepare_unbounded_*`).
- Copy-stream chunks and relocation records stay protected until a certified control boundary retires them. The code does not claim bounded long-run copy storage (`T/persist/gc_copy.rs:1-10`).
- Physical maintenance left after a completed seal is not resumed on reopen. It waits for a fresh cycle.
- Scheduling is process-local and has no background thread.

## 3.10 Open questions

1. `PagedPostmark::PgcHistory` (`T/state.rs:345`, handled at `:7853`) is never assigned in this commit. PGC history retirement appears unreachable. Is it dead code or awaiting a caller?
2. `docs/shisoft/2026-11-04-automatic-gc-results.md` says default builds keep the exclusive mode and MVCC builds interleave. The code (`S/transaction_gc_schedule.rs:31-45`) interleaves whenever the default collector is incremental, which includes the default `RetainedGraph` build without MVCC. Which is intended?
3. If no collector feature is compiled, `Default` returns `RetainedGraph`, which then fails validation. Is a build without any `transaction-gc-*` feature supported at all?
4. `ParallelSnapshot` and `Reference` report `supports_moving_objects() == true` in table mode. That relies on the shared mixed cleaner and control copies, not on the collector. Should the capability move off the collector type?
5. For control-install failures in table mode, the code keeps the cycle and returns the error. The public docs require reopening only for the offset-moving build. Is in-process retry after an uncertain seal supported in table mode?
6. `GcAdmissionMode::RetainedTrace` and `RetainedPreparation` take the same runtime admission as `Durable` in the single-version build. The difference only shows in the MVCC build (no rebase). Confirm this is intended.


---

# 4. Storage backends, durable region layout, and addressing

This section describes the storage layer under the transactional runtime. It
covers four interfaces:

1. The **storage backend** component: how bytes reach durable media.
2. The **durable region layout**: the on-media image format shared by the
   persistent backends.
3. The **addressing** component: how a persistent reference names an object.
4. The **public storage API** on `Store`.

Source state: worktree `logging-schemes-2026-11-14`, commit `51100ce5e6`.
Code is the authority. Design notes are cited only where they agree with code.

Path convention. Unless a path starts with `crates/`, `docs/` or `tests/`, it is
relative to `crates/wasmtime/src/runtime/`. Two prefixes are shortened:

- `tm/` = `vm/memory/tmemory/`
- `br.rs` = `vm/memory/tmemory/block_region.rs`

---

## 4.1 Storage backend component

### Purpose

A storage backend maps a durable file (or anonymous memory) and offers byte
writes, an aligned atomic word store, a cache-line flush, and an ordering
fence. Everything above it (log streams, commit protocol, GC, recovery) is
written against these primitives. Backends differ in how they qualify the
medium and in what `flush` and `fence` actually do.

### Layers and key types

The backend is not one trait. It is a stack of four layers.

| Layer | Trait / type | Location | Role |
|---|---|---|---|
| Media policy | `PersistentStorageBackend` (enum) | `transaction/storage/mod.rs:19` | Selects FileBacked, OptanePmem or CxlPmem; qualifies paths; supplies the recovery identity and `PersistenceMode`. |
| Mapped bytes | `DurableMappedBytes` (trait) | `br.rs:2273` | Byte-level persistence primitives over one mapping. |
| Persist engine | `PersistEngine`, `PersistenceMode` | `br.rs:3967`, `br.rs:200` | CLWB/SFENCE, or no-op in research mode. |
| Block region | `BlockRegionBackend` (trait) | `br.rs:4381` | Chunk allocation and block metadata over a region image. |
| GC view | `PersistentGcRegion` (trait) | `br.rs:4645` | Block-metadata access and retirement for the persistent collector. |
| Log storage | `DurableRegionStorage` (trait) | `transaction/persist.rs:1202` | Streams, appends, commit marking, recovery snapshot. |
| Log backend | `TxDurableLogBackend` (trait) | `transaction/persist.rs:824` | What `TxDurableLog` calls; implemented by `DurableRegionLog<R>` for any `R: DurableRegionStorage`. |
| Linear memory | `TMemoryBackendStorage` (trait) | `vm/memory/tmemory.rs:55` | Byte view for transactional linear memory (`tmemory`). |

Concrete implementations:

| Type | Location | Implements |
|---|---|---|
| `FileBackedMapping` | `br.rs:332` | `DurableMappedBytes` (`br.rs:2292`), `MappedRegionSource` (`br.rs:2426`) |
| `DaxPmemMapping` | `br.rs:2550` | `DurableMappedBytes` (`br.rs:2846`); wraps a `FileBackedMapping` plus a `PersistEngine` |
| `VMemoryBlockRegion` | `br.rs:5504` | `BlockRegionBackend` (`br.rs:6421`); volatile |
| `DaxPmemBlockRegion` | `br.rs:6488` | `BlockRegionBackend` (`br.rs:8611`), `PersistentGcRegion` (`br.rs:8565`), `DurableRegionStorage` (`persist.rs:2859`) |
| `FileBackedMemoryBlockRegion` | `br.rs:8682` | `BlockRegionBackend` (`br.rs:10355`), `PersistentGcRegion` (`br.rs:10309`), `DurableRegionStorage` (`persist.rs:2568`) |
| `InMemoryTxDurableLog` | `transaction/persist.rs:1374` | `TxDurableLogBackend` (`persist.rs:2209`); volatile |
| `VMemory`, `DaxPmemMemory`, `FileBackedMemory` | `vm/memory/tmemory.rs:758`, `:1077`, `:1415` | `TMemoryBackendStorage` |

The Optane and CXL backends are **not** separate region types. Both use
`DaxPmemBlockRegion` with a `DaxPmemMapping`. Only the media policy, the
`PersistenceMode`, the recovery identity and the cleanup identity differ
(`transaction/persist.rs:1719`).

### `DurableMappedBytes`: the persistence primitives

```rust
// br.rs:2273
pub(crate) trait DurableMappedBytes: core::fmt::Debug {
    fn len(&self) -> usize;
    fn with_mapped_slice(&self, offset: usize, len: usize,
                         f: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>;
    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>>;
    fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()>;
    fn store_atomic_word(&mut self, offset: usize, bytes: [u8; 8]) -> Result<()>;
    fn flush(&self, offset: usize, len: usize) -> Result<()>;
    fn fence(&self) -> Result<()>;
    fn remap_len(&mut self, new_len: usize) -> Result<()>;
}
```

Contracts, as implemented:

| Method | Contract | File-backed (`br.rs:1924`–`2260`) | DAX (`br.rs:2846`–`2914`) |
|---|---|---|---|
| `write` | Copies bytes into the mapping. Visible to readers. **Not durable.** Marks the touched lines dirty. Bounds-checked. Takes the native mutation guard, which enforces execution ownership. | `copy_nonoverlapping` into the `MAP_SHARED` mapping (`br.rs:1928`). | Same copy, through the wrapped mapping, into a `MAP_SHARED_VALIDATE \| MAP_SYNC` mapping. |
| `store_atomic_word` | One naturally aligned 8-byte `AtomicU64` store with `Release` ordering (`br.rs:1993`). Unaligned offsets are rejected. Used for the TRG5 metadata gate. Not durable until flushed and fenced. | Same. | Same. |
| `flush` | Initiates write-back of `[offset, offset+len)`. Durable only after a later `fence`. | `msync(MS_SYNC)` over the page-aligned range (`br.rs:3764`). Dirty-line set is consumed; on error it is re-marked so a retry still writes back. | CLWB of every **dirty** 64-byte line in the range, not every line (`br.rs:2874`). Clean lines are skipped. |
| `fence` | Orders and completes all earlier flushes. After it returns, flushed bytes are durable under the backend's persistence model. | `File::sync_data` (fdatasync) (`br.rs:2092`). | `SFENCE` (`br.rs:4070`). |
| `remap_len` | Grows the backing file and remaps. Shrinking a fixed window is refused. Invalidates every handle's allocator image. | `set_len`, remap, unmap old, then `sync_all` (`br.rs:2154`). | Same, plus explicit zero-fill and `sync_data` of the new range (`prezero_sync_dax_range`, `br.rs:3334`), then re-check the DAX inode attribute (`br.rs:2910`). |

`FileBackedMapping` also has `fence_all` (`sync_all`, `br.rs:2123`). It is used
after file creation and remap, where file-size metadata must be durable.

`PersistEngine::for_mode` (`br.rs:3973`) maps a mode to a flush kind:

| `PersistenceMode` (`br.rs:200`) | Flush kind | `flush` | `fence` |
|---|---|---|---|
| `ResearchPretendDaxPmem` | `NoopResearch` | no-op | no-op |
| `RequireDaxPmem` | `X86Clwb` (needs CPUID.7.EBX bit 24) | `clwb` loop (`br.rs:4037`) | `sfence` |
| `RequireCxlPmem` | `X86Clwb`; also needs feature `transaction-storage-cxl` | `clwb` loop | `sfence` |

Non-x86_64 targets fail with "DAX PMEM is unsupported on this target"
(`br.rs:4023`). There is no `clflushopt` or ARM fallback.

Note the two "persistence mode" enums. `TMemoryPersistenceMode`
(`transaction/config.rs:148`) has only `ResearchPretendDaxPmem` and
`RequireDaxPmem`; it configures linear memory. `PersistenceMode` (`br.rs:200`)
adds `RequireCxlPmem`; it configures the mapping engine.

### `BlockRegionBackend`

```rust
// br.rs:4381 (abridged)
pub(crate) trait BlockRegionBackend: Sync {
    fn volatile_replay_incarnation(&self) -> Option<StorageIncarnation> { None }
    fn block_size(&self) -> usize;
    fn num_blocks(&self) -> usize;
    fn bytes_len(&self) -> usize;
    fn line_mark_count(&self) -> usize;
    fn alloc_chunk(&mut self, block_count: usize) -> Result<RegionChunk>;
    fn block_meta(&self, block: u32) -> Result<BlockMeta>;            // default: bail
    fn block_metas(&self) -> Result<Vec<BlockMeta>>;                   // default: per block
    fn with_mapped_slice(&self, offset: usize, len: usize,
                         f: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>;
    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>>;
    fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()>;
    fn flush(&self, offset: usize, len: usize) -> Result<()>;
    fn fence(&self) -> Result<()>;
    fn resize_bytes(&mut self, new_len: usize) -> Result<()>;          // default: bail
    fn mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>>;
    fn storage_backing_pins(&self) -> Result<Vec<Arc<StorageBackingPin>>>;
    fn grow_to_blocks(&mut self, new_block_count: usize) -> Result<Option<RegionChunk>>;
    fn grow_linear_payload_to_blocks(&mut self, n: usize) -> Result<Option<RegionChunk>>;
}
```

Rules from the code:

- A persistent backend must return `None` from `volatile_replay_incarnation`.
  A corrupt header must not opt into volatile replay (`br.rs:4382`).
- `alloc_chunk` returns a contiguous run of blocks whose metadata is durably
  `Active` before it returns (see TRG5 below).
- `grow_*` default to an error. Only regions that support growth override them.

### `PersistentGcRegion`

```rust
// br.rs:4645 (required methods)
fn gc_view(&self) -> BlockRegionBackendView<'_>;
fn gc_num_blocks(&self) -> usize;
fn gc_block_meta(&self, block: u32) -> Result<BlockMeta>;   // physical, not cached
fn gc_mark_block_large_free(&mut self, block: usize) -> Result<()>;
fn gc_write_block_meta(&mut self, block: usize, meta: BlockMeta) -> Result<()>;
fn gc_flush_block_meta_range(&self, start: usize, count: usize) -> Result<()>;
fn gc_fence(&self) -> Result<()>;
fn gc_current_log_block(&self, stream: u32) -> Option<u32>;
fn gc_current_data_chunk(&self, stream: u32) -> Option<u32>;
```

Provided methods include `gc_retire_generation` (`br.rs:4672`). It retires a
chunk only if the metadata is Active or Sealed, the generation and kind match,
the block is the chunk start, and the chunk is not the current writable tail of
its stream. Otherwise it returns `Ok(false)`. Retirement authority must come
from a durable replacement; callers must never match by address after reuse.

### Media qualification (Optane, CXL)

`PersistentStorageBackend` methods (`transaction/storage/mod.rs`):

```rust
pub(crate) fn tag(self) -> u8;                                   // :26  0/1/2
pub(crate) fn validate_available(self) -> Result<()>;            // :33  feature + Linux
pub(crate) fn preflight_path(self, path: &Path) -> Result<()>;   // :57  topology of nearest existing ancestor
pub(crate) fn validate_mapping(self, file: &File, path: &Path) -> Result<()>; // :73 actual opened FD
pub(crate) fn create_recovery_identity(self, path: &Path) -> Result<Vec<u8>>; // :84
pub(crate) fn verify_recovery_identity(self, path: &Path, baseline: &[u8]) -> Result<()>; // :95
pub(crate) fn persistence_mode(self) -> Result<PersistenceMode>; // :103 FileBacked => error
```

What each policy checks:

- **All native policies.** The opened file must carry the `STATX_ATTR_DAX`
  attribute (`ensure_fsdax_file`, `br.rs:3795`; `statx`, `br.rs:3821`). The
  writable mapping must accept `MAP_SHARED_VALIDATE | MAP_SYNC`
  (`FileMappingPolicy::SyncDax`, `br.rs:364`). There is no fallback to a plain
  shared mapping. The policy survives clones and remaps.
- **Optane** (`transaction/storage/optane.rs`). Sysfs topology for the FD's
  device must have provider `ACPI.NFIT`, persistence domain `memory_controller`
  or `cpu_cache`, and every DIMM must report NFIT vendor `0x8089` or `0x8086`
  with no `cxl` child (`transaction/storage/cxl_topology.rs:141`). Recovery
  identity is empty.
- **CXL** (`transaction/storage/cxl.rs`). Sysfs topology must show a CXL NVDIMM
  region with a protected `memory_controller` domain
  (`cxl_topology.rs:46`). The recovery identity binds the namespace UUID and,
  per mapped device, its stable serial and dirty-shutdown counter
  (`encode_identity`, `cxl.rs:33`). Missing UUID, missing or zero serial,
  missing counter, counter `>= u32::MAX`, or duplicate devices are errors. The
  identity is written into the module manifest at creation
  (`transaction/reopen.rs:190`). On open, a changed identity refuses recovery
  with "persistent storage identity or CXL dirty-shutdown count changed;
  recovery is refused" (`storage/mod.rs:95`).

### Execution ownership

Each actual backing file is owned by at most one execution runtime per process.

- `StorageCoordinationKey` (`br.rs:215`) identifies a backing by
  `(device, inode)` on Unix. Paths are locators, not identities.
- `StorageBackingPin` (`br.rs:282`) keeps a duplicated FD open as lifetime
  evidence. It grants no mutation rights.
- `StorageExecutionOwner` (`tm/block_region/execution_owner.rs:10`) holds pins.
  `claim(pins)` (`:55`) publishes ownership of all pins atomically in a
  process-global registry. It requires each backing's operation lock to be idle;
  claim before opening or recovery.
- `check_storage_execution_owner` (`:34`) runs in the native mutation guard. If
  another live owner holds the key, mutation fails with **"storage belongs to
  another execution runtime; use its shared runtime"**. Pure mapped reads need no
  ownership.

The fix for this error is to share the runtime that already owns the storage,
not to open the file a second time. Tests: `vm/memory/tmemory.rs:2269`–`2342`,
`transaction/persist_region_set/tests/linear_execution_owner_tests.rs:76`.

---

## 4.2 Durable region layout

### Purpose

All persistent backends (FileBacked, DAX research, DAX fsdax, Optane, CXL) use
one region image format for the transaction log. DAX linear memory uses the
same format with one payload chunk. File-backed linear memory does **not**: it
is a raw byte file (`FileBackedLinearRegion`, `tm/linear_region.rs:469`).

### Version and magic

```rust
// tm/durable_log.rs:15
pub(crate) const REGION_MAGIC: u32 = 0x5452_4735;   // "TRG5"
pub(crate) const LOG_BLOCK_MAGIC: u32 = 0x544c_4f47;
pub(crate) const DATA_CHUNK_MAGIC: u32 = 0x5444_4154;
```

The magic is the format version. The comment at `durable_log.rs:8`–`14` states
the rule: TRG5 images only. TRG4 assumed an atomic 32-byte metadata write; it and
older images are rejected. There is no migration path.

A second format switch is `REDO_FORMAT` (`durable_log.rs:43`). Log role 3, data
role 4 and `BlockKind::RedoLog = 5` are valid only in a build with
`transaction-logging-redo`. Other builds fail closed on them.

### Image geometry

`BLOCK_SIZE` is 512 KiB (`br.rs:153`). The image is an array of blocks.

| Block(s) | Content | Source |
|---|---|---|
| 0 | `RegionHeader` (48 bytes) | `tm/metadata.rs:11` `REGION_HEADER_BLOCK` |
| 1 .. 1+T | Block metadata table, 32 bytes per block. `T = ceil(num_blocks*32 / 512 KiB)`, at least 1. | `metadata.rs:19` |
| next 1 | Metadata descriptor table (one `MetaDataDesc`, 32 bytes) | `metadata.rs:27` |
| next 1 | Type-layout metadata block (4-byte length + `TypeLayoutRegistry` encoding) | `metadata.rs:33`, `:39` |
| rest | Payload: log blocks and data chunks | |

`reserved_metadata_blocks(n)` (`metadata.rs:39`) returns the count of reserved
blocks. With one table block, that is 4. One table block covers 16,384 blocks
(8 GiB). A region with no blocks beyond the reserved ones is refused ("has no
data capacity", `br.rs:6537`).

### `RegionHeader`

```rust
// tm/durable_log.rs:245   (little-endian, 48 bytes)
pub(crate) struct RegionHeader {
    pub(crate) magic: u32,                       // REGION_MAGIC
    pub(crate) block_size: u32,                  // 512 KiB
    pub(crate) num_blocks: u32,
    pub(crate) block_table_start_block: u32,     // 1
    pub(crate) block_table_block_count: u32,
    pub(crate) metadata_descs_start_block: u32,
    pub(crate) metadata_descs_block_count: u32,  // 1
    pub(crate) num_descs: u32,                   // 1
    pub(crate) storage_incarnation: StorageIncarnation, // 16 bytes, nonzero
}
```

`StorageIncarnation` (`durable_log.rs:306`) is a random 128-bit identity created
at initialization (`fresh_storage_incarnation`, `br.rs:161`). Deferred cleanup
and allocator coordination bind to it, not to the path. Validation on open
(`validate_region_header`, `br.rs:8460`) checks magic, nonzero incarnation,
block size, canonical table geometry, `num_blocks` equal to the mapping
length, and exactly one type-layout descriptor. In offset builds,
`validate_direct_region_geometry` (`br.rs:4524`) applies the same canonical
geometry for the direct user reader.

`PWRegionHeader`, `BlockEntry`, `ChunkHeader` and `LineMark` (`br.rs:4086`–`4184`)
are Wizard-style in-RAM allocator structures. `BlockEntry` and `LineMark` are
kept per block and per 256-byte Immix line in RAM. They are not part of the
TRG5 on-media header (see Open questions).

### `BlockMeta`: the 32-byte descriptor

```rust
// tm/durable_log.rs:75   (repr(C), little-endian on media)
pub(crate) struct BlockMeta {
    pub(crate) state: u8,          // byte 0      ┐
    pub(crate) kind: u8,           // byte 1      │ 8-byte atomic gate
    pub(crate) reserved0: u16,     // bytes 2..4  │
    pub(crate) generation: u32,    // bytes 4..8  ┘
    pub(crate) owner_thread: u32,  // bytes 8..12  ┐
    pub(crate) chunk_start: u32,   // bytes 12..16 │ body
    pub(crate) chunk_blocks: u32,  // bytes 16..20 │ (padding 20..24 = 0)
    pub(crate) reserved1: u64,     // bytes 24..32 ┘
}
```

`BlockState` (`durable_log.rs:21`): `Free = 0`, `Active = 1`, `Sealed = 2`,
`Retired = 3`.

`BlockKind` (`durable_log.rs:47`): `Free = 0`, `Log = 1`, `ObjectData = 2`,
`LinearUndo = 3`, `Metadata = 4`, `RedoLog = 5` (Redo builds only).

Every block of a chunk carries the same descriptor. `chunk_start` and
`chunk_blocks` name the chunk. `owner_thread` holds the stream id for log and
data chunks (`alloc_log_block` passes `stream_id`, `br.rs:7450`).

Decoding rules (`BlockMeta::from_bytes`, `durable_log.rs:155`):

- If the gate says `Free`, kind must be `Free`. The body is **ignored** and
  the result is `free()` with the gate's generation. The generation is never
  reset on recovery.
- Otherwise padding and `reserved1` must be zero, kind must not be `Free`,
  `chunk_start != NO_NEXT_BLOCK`, and `chunk_blocks > 0`.

### TRG5 persistence rules

The helpers are at `br.rs:5254`–`5339`. The first 8-byte word is the only
authority gate. Bytes 8..32 may change only while the gate is durably `Free`.

| Rule | Code | Statement |
|---|---|---|
| R1. Gate is atomic | `block_meta_gate`, `write_persistent_block_meta` | State changes are one `store_atomic_word` on bytes 0..8. A 32-byte write is never assumed atomic. |
| R2. Free gate ignores body | `BlockMeta::from_bytes` | A Free gate makes any old/new mix of body bytes harmless. Moving to Free never clears the body. |
| R3. Body before Active | `stage_block_meta_body` (`br.rs:5265`) | Write bytes 8..32 of every block, flush, fence. Only then store the Active gate. |
| R4. Live body is immutable | `write_persistent_block_meta` (`br.rs:5314`) | Changing a body under a non-Free gate fails: "cannot change live metadata body; stage through durable Free first". Seal and retire change only the gate. |
| R5. Retired reuse | `prepare_retired_reuse` (`br.rs:5282`) | A Retired block at generation g is first gated `Free` at g+1, flushed and fenced, **before** the old chunk header or body is touched. |
| R6. Same geometry for reuse | `reusable_chunk_generation` (`br.rs:5341`) | A Retired span is reusable only as the identical chunk (same start and length). Mixed Free/Retired spans or mixed generations are not reused. |
| R7. Empty framing before Active | `alloc_chunk_for_kind_with_initializer` (`br.rs:6973`) | The new empty log or data header is written, flushed and fenced before the Active gates. |

The full allocation order for a chunk is therefore:

1. Check the durable preimage of every block matches the RAM cache
   ("allocation preimage is stale; refresh before allocation").
2. R5: Retired → Free(g+1); flush; fence.
3. R7: write empty header; flush; fence.
4. R3: stage body for all blocks; flush; fence.
5. R1: Active gate for each block; flush the table range; fence.

A failure at any step invalidates the arenas involved so every handle re-reads
them.

Generation limits. `TxEntryMeta` stores a 30-bit data block generation
(`MAX_DATA_BLOCK_GENERATION`, `durable_log.rs:431`). In offset builds the
limit is 13 bits (`MAX_DIRECT_GENERATION`). Exhaustion is permanent for that
span: it is never wrapped or reset (`br.rs:5369`–`5380`).

### Log blocks, data chunks, and stream chains

| Header | Location | Fields |
|---|---|---|
| `LogBlockHeader` (20 B) | `durable_log.rs:319` | `magic`, `stream_id`, `block_seq`, `next_block`, `entry_count` |
| `DataChunkHeader` (28 B) | `durable_log.rs:358` | `magic`, `stream_id`, `chunk_seq`, `next_chunk`, `chunk_blocks`, `tail_block_delta`, `tail_in_block` |
| `TxLogEntry` (32 B, align 32) | `durable_log.rs:406` | `logical_id`, `version`, `tx_meta`, `data_block`, `data_offset`, `crc32`, `entry_meta` |

- A **log block** is a one-block chunk of kind `Log`. Fixed 32-byte
  `TxLogEntry` records follow the header. Two entries share one 64-byte cache
  line.
- A **data chunk** is a multi-block chunk of kind `ObjectData`, `LinearUndo` or
  `RedoLog`. Variable-length data records follow the header. The tail is
  `(tail_block_delta, tail_in_block)`.
- A **stream** is a singly linked chain per `stream_id`: log blocks via
  `next_block` with increasing `block_seq`, data chunks via `next_chunk` with
  increasing `chunk_seq`. `NO_NEXT_BLOCK = u32::MAX` ends a chain.
- Log entries point to records by `(data_block, data_offset)` and carry the
  data block's generation in `tx_meta`. Recovery uses the generation to reject
  entries that point into a reused chunk.

Commit points, roles and recovery are covered in the logging and recovery
sections of this manual.

### Metadata tables (`tm/metadata.rs`)

- `TYPE_LAYOUT_META_KIND = 0x5459_5045_4c41_594f` ("TYPELAYO", `:10`) is the
  only descriptor kind written. `MetaDataDesc` (`br.rs:4098`) is 32 bytes:
  `kind`, `fixed_bytes`, `unit_size`, `bytes_per_unit`, zero padding, `offset`.
- The type-layout block holds a 4-byte payload length and the encoded
  registry. `append_type_layout_to_block` (`:73`) appends one layout, is a
  no-op if an equal layout exists, and fails when the block is full ("type
  layout metadata block is full").
- `IMMIX_LINE_MARK_META_KIND` (`br.rs:4185`) exists but no such descriptor is
  written to the image in this commit.

---

## 4.3 Growth (changing)

> **Changing.** A crash-safe live-growth protocol for DAX linear memory is being
> added on a separate branch. This subsection describes commit `51100ce5e6`
> only.

| Operation | Location | Behavior in this commit |
|---|---|---|
| Transaction log growth | `store.rs:1030` | Not automatic. Capacity is fixed by `tx_log_blocks` at creation. |
| `DaxPmemBlockRegion::grow_to_blocks` | `br.rs:7752` | Remaps, writes Free gates for new blocks, rewrites the header, flushes, fences. Refused if the block table, descriptor or type-layout blocks would move. |
| `FileBackedMemoryBlockRegion::grow_to_blocks` | `br.rs:9715` | Same steps on the file-backed region. |
| `DaxPmemBlockRegion::grow_linear_payload_to_blocks` | `br.rs:7812` | From zero payload: initializes the image and allocates the payload chunk. Extending a **live** payload under `RequireDaxPmem` fails before any mutation with "durable DAX live payload growth requires a crash-safe growth protocol" (`br.rs:7871`). Under `ResearchPretendDaxPmem` it rewrites the live body and gate in place, which makes no power-loss claim. |
| File-backed linear memory | `tm/linear_region.rs:609` | `remap_len` on the raw file; no region metadata. |

The live-growth refusal is tested by
`dax_pmem_fsdax_live_growth_is_refused_before_mutation`
(`vm/memory/tmemory.rs:2875`, ignored, needs real PMEM).

---

## 4.4 Backend selection

Selection happens at two levels.

**Compile time (Cargo features, `crates/wasmtime/Cargo.toml:180`–`181`).**

- `transaction-storage-optane` enables `OptanePmem`.
- `transaction-storage-cxl` enables `CxlPmem` and `PersistenceMode::RequireCxlPmem`.
- Both may be enabled. FileBacked and Volatile are always available.

**Run time (public API).** The embedder chooses a variant of
`TransactionStorageConfig` (`transaction/components.rs:103`):

```rust
pub enum TransactionStorageConfig {
    Volatile,
    FileBacked { memory_path: PathBuf, log_path: PathBuf, mode: TransactionStorageMode },
    OptanePmem { memory_path: PathBuf, log_path: PathBuf, mode: TransactionStorageMode },
    CxlPmem    { memory_path: PathBuf, log_path: PathBuf, mode: TransactionStorageMode },
}
pub enum TransactionStorageMode { Create { log_blocks: u32 }, Open }
```

`persistent_parts()` (`components.rs:139`) maps it to the private
`PersistentStorageBackend`. If the feature is missing, `validate_available`
fails; there is no silent substitution (test
`native_storage_features_fail_explicitly_without_substitution`,
`components/tests.rs:270`).

Inside the store, the backend chooses the internal `TransactionConfig`
(`store.rs:2216`, `:2269`):

- FileBacked → `TransactionConfig::with_file_backed_tmemory_path` /
  `_existing_path`.
- Optane, CXL → `TransactionConfig::with_dax_pmem_fsdax_path` /
  `with_dax_pmem_existing_fsdax_path`.

The log itself is created by `TxDurableLog::create_persistent_for_execution`
(`transaction/persist.rs:1696`). FileBacked builds a
`FileBackedMemoryBlockRegion`. Native policies build
`DaxPmemBlockRegion::create_persistent_log_for_execution` (`br.rs:6530`) and
tag the cleanup identity `DaxPmem` (Optane) or `CxlPmem` (CXL)
(`persist.rs:1719`).

### Internal `TransactionConfig` constructors (`transaction/config.rs`)

These are `pub(crate)`. They configure transactional linear memory, not the log.

| Constructor | Line | Backend | Persistence mode |
|---|---|---|---|
| `default()` | `:348` | `VMemory` | `ResearchPretendDaxPmem` (unused) |
| `with_tmemory_backend(DaxPmem)` | `:364` | `DaxPmem` + `ResearchTemp` | `ResearchPretendDaxPmem` |
| `with_file_backed_tmemory_temp()` | `:370` | `FileBackedMemory` temp file | n/a |
| `with_dax_pmem_fsdax_path(path)` | `:376` | `DaxPmem` + `FsDaxPath` | `RequireDaxPmem` |
| `with_dax_pmem_existing_fsdax_path(path)` | `:386` | `DaxPmem` + `ExistingFsDaxPath` | `RequireDaxPmem` |
| `with_file_backed_tmemory_path(path)` / `_existing_path` | `:396`, `:406` | `FileBackedMemory` | n/a |
| `with_dax_pmem_fsdax_regions(regions)` / `_existing_` | `:416`, `:427` | multi-region DAX, fixed address windows | `RequireDaxPmem` |
| `with_file_backed_tmemory_regions(regions)` / `_existing_` | `:440`, `:453` | multi-region file | n/a |

`set_dax_pmem_backing` (`:602`) derives the mode: only `ResearchTemp` is
research mode; every path-backed DAX backing is `RequireDaxPmem`.
`DaxPmemMemory::new_with_execution_owner` (`vm/memory/tmemory.rs:1111`)
rejects any other mode/backing pair. Multi-region configurations take a
`TMemoryRegionConfig` (`config.rs:154`: path, address base, reserved length,
optional NUMA node) and are validated through `RegionSetDescriptor`
(`tm/region.rs`).

### Backend comparison

| | Volatile | FileBacked | DAX research | DAX fsdax (internal) | OptanePmem | CxlPmem |
|---|---|---|---|---|---|---|
| Public selection | `Volatile` | `FileBacked`, or `Store::create/open_transaction_storage` | internal / tests | internal / tests | `OptanePmem` | `CxlPmem` |
| Feature | — | — | — | — | `transaction-storage-optane` | `transaction-storage-cxl` |
| OS / arch | any | Unix mmap | any (temp file) | Linux, x86_64 | Linux, x86_64 | Linux, x86_64 |
| Log type | `InMemoryTxDurableLog` | `FileBackedMemoryBlockRegion` | `DaxPmemBlockRegion` | `DaxPmemBlockRegion` | `DaxPmemBlockRegion` | `DaxPmemBlockRegion` |
| Mapping | anon | `MAP_SHARED` | `MAP_SHARED` temp | `MAP_SHARED_VALIDATE\|MAP_SYNC` | same | same |
| `flush` / `fence` | — | `msync` / `fdatasync` | no-op / no-op | CLWB dirty lines / SFENCE | same | same |
| Media check | — | regular file, no symlink | none | DAX inode attribute | + NFIT topology, Intel vendor | + CXL region, memory-controller domain |
| Recovery identity in manifest | — | empty | — | — | empty | namespace UUID + per-device serial and shutdown count |
| Manifest tag | — | 0 | — | — | 1 | 2 |
| Transactional linear memory | yes (`VMemory`) | yes (raw file) | yes | yes | **rejected** | **rejected** |
| Restart recovery | no | yes | no power-loss claim | yes | yes | yes |

The rejection of linear memory for native backends is in
`CheckedModule::with_storage_backend` (`transaction/reopen.rs:85`): "native
persistent object storage does not support transactional linear memory".

---

## 4.5 Addressing component

### Purpose

The addressing mode decides what a persistent reference word contains and how a
read finds the object's bytes. It is a compile-time choice.

```rust
// transaction/components.rs:20
pub enum TransactionAddressingMode {
    ObjectTable,       // stable names resolved through the object table
    PersistentOffset,  // physical offsets + separate identity metadata
}
```

`TransactionBuildComponents::compiled()` (`components.rs:44`) reports
`PersistentOffset` exactly when `transaction-address-offset` is enabled.
`validate()` (`:62`) rejects a request for the other mode. The feature also
enables `wasmtime-environ` and `wasmtime-cranelift` support for the 64-bit
reference ABI (`Cargo.toml:196`).

### Object table (default)

- A persistent reference is a stable `ObjectId`. The `ObjectTable`
  (`transaction/object_table.rs:181`) maps it to an `ObjectTableSlot`
  (`:49`): kind, version, type layout, persistence flags and the current record
  handle.
- A read resolves the slot, then the record.
- Recovery rebuilds the table from recovered object winners
  (`ObjectIndexPersistencePolicy::RebuildOnRecovery`, `config.rs:331`).
  `PersistentIndex` is declared but rejected as not implemented.
- GC may move objects. Relocation updates the table, so references need no
  rewrite. All three collectors support moving in this mode
  (`collector.rs:105`).
- Undo and Redo logging **require** this mode
  (`TransactionLoggingScheme::validate_components`,
  `transaction/logging/mod.rs:132`).

### Persistent offsets (`transaction-address-offset`)

The reference word is a 64-bit `DirectRef` (`transaction/direct_address.rs`):

```text
Persistent: bits 63..51 generation (13 bits) | bits 50..2 byte offset | bits 1..0 = 0b10
I31:        low bit 1
Volatile:   bit 63 tag, handle << 2, low bits 00
Extern:     bit 62 tag, handle << 2, low bits 00
Null:       0
```

```rust
pub(crate) const MAX_DIRECT_GENERATION: u32 = (1 << 13) - 1;   // :10
pub(crate) const MAX_DIRECT_FILE_OFFSET: u64 = (1 << 51) - 4;  // :11
impl PersistentDirectRef { pub(crate) fn new(file_offset: u64, generation: u32) -> Result<Self>; } // :24
impl DirectRef {
    pub(crate) fn decode(raw: u64) -> Result<Self>;          // low bits classified first
    pub(crate) fn as_raw(self) -> Result<u64>;
    pub(crate) fn decode_durable(raw: u64) -> Result<Self>;  // :116 rejects Volatile/Extern
}
```

Contracts:

- The offset is relative to one admitted storage image. A word is not portable
  between stores or backings.
- Offsets are 4-byte aligned.
- The generation is the block-metadata generation of the addressed chunk. A
  read validates framing, bounds and generation under source admission. A
  chunk reused at generation g+1 cannot satisfy a stale reference to g.
- `decode_durable` refuses process-local handles inside persistent records.
- The allocator never hands out a span whose generation would not fit 13 bits
  (`br.rs:5373`). Exhaustion permanently removes that span.

Implications:

| Concern | Object table | Persistent offset |
|---|---|---|
| Read path | slot lookup, then record | direct mapped record; no table lookup for payload |
| Object metadata | table | table still kept for CC, visibility, identity, layout, inventory |
| Moving GC | yes (copying, GCRL2 certificates) | nonmoving by default (GCIP1 in-place witness); moving only with `transaction-gc-offset-moving` + `RetainedGraph` (`collector.rs:105`) |
| GC recovery format byte | 1 / 4 / 6 | 2 or 3 / 5 / 7 (`collector.rs:60`) |
| Logging schemes | Zero, Undo, Redo | Zero only |
| Generation width | 30 bits (log entry) | 13 bits (reference word) |
| Space | old versions reclaimed by moving GC | nonmoving GC keeps any chunk holding a version of a live object |

The measured trade-off (offsets write about one third of the GC bytes, but end
2.56x more occupied after repeated updates) is in
`docs/shisoft/2026-11-14-nonmoving-offset-vs-moving-table-gc.md`. Integration
scope and restrictions are in
`docs/shisoft/2026-11-10-offset-addressing-integration.md`.

---

## 4.6 Public storage API on `Store`

All are behind `feature = "transaction"`.

```rust
// store.rs:1052
pub fn create_transaction_storage(
    &mut self, module: &Module,
    memory_path: impl AsRef<Path>, log_path: impl AsRef<Path>,
    tx_log_blocks: u32,
) -> Result<()>;

// store.rs:1158
pub fn open_transaction_storage(
    &mut self, module: &Module,
    memory_path: impl AsRef<Path>, log_path: impl AsRef<Path>,
) -> Result<()>;

// store.rs:974
pub fn configure_transaction_components(
    &mut self, module: &Module, config: &TransactionComponentConfig,
) -> Result<()>;
```

`create_transaction_storage` and `open_transaction_storage` always use the
FileBacked backend and the default collector. Use
`configure_transaction_components` with `TransactionComponentConfig::new(storage)`
(`components.rs:194`) to choose Optane, CXL or Volatile.

Preconditions (`ensure_transaction_storage_unconfigured`, `store.rs:1227`):

- storage not already configured on this store or its region runtime;
- no instances created;
- no active transaction.

Create sequence (`store.rs:1088`):

1. Check module, collector, logging scheme and backend
   (`CheckedModule::with_storage_backend`).
2. Validate the two paths are distinct regular paths, not symlinks.
3. `tx_log_blocks > 0`; neither file exists.
4. `preflight_path` on the log path.
5. Write `<log_path>.module` manifest: magic, backend tag, format byte
   (collector and logging bits), recovery identity, exact Wasm bytes; `fsync`
   file and parent directory (`reopen.rs:190`).
6. Create the region image and claim execution ownership.

Open sequence (`store.rs:1190`, `:2269`):

1. Verify the manifest **before** touching the log: backend tag, logging
   scheme, collector, module bytes, recovery identity (`reopen.rs:216`).
2. `preflight_path`.
3. Compute `tx_log_blocks` from the file length.
4. Detect and resume any pending publication cohort; it requires a fresh store
   and the same backend and linear backings.
5. Claim ownership of the log and every existing linear backing.
6. Recover; it never falls back to creation.

Error behavior:

- Preflight failures on open leave the store retryable.
- Failures after preflight require discarding the store.
- Creation is not atomic across files. Inspect partial files before retrying.
- Wrong backend on open: "persistent storage backend mismatch"
  (`reopen.rs:239`); test `manifest_backend_mismatch_rejected_before_log_recovery`
  (`components/tests.rs:476`).
- Second runtime on the same files: "storage belongs to another execution
  runtime".

Limits stated in the API docs: one module instance per store, exact module bytes
on reopen, no schema migration, and the caller must ensure exclusive file
access across processes.

---

## 4.7 How to add a backend

There are two cases.

### Case A: a new qualified PMEM medium on the existing DAX format

This is how CXL was added (`docs/shisoft/2026-11-13-cxl-native-backend.md`).

1. Add a Cargo feature in `crates/wasmtime/Cargo.toml` next to
   `transaction-storage-cxl`.
2. Add a variant to `PersistentStorageBackend` (`storage/mod.rs:19`) with a new
   `tag()`. Never reuse a tag; the manifest stores it.
3. Implement, in a new `storage/<name>.rs`, `preflight_path` (nearest existing
   ancestor) and `validate_mapping` (the actual opened FD). Extend
   `validate_available`.
4. If the medium has health or identity evidence, return it from
   `create_recovery_identity`. It is compared byte-for-byte on reopen.
5. Return a `PersistenceMode` from `persistence_mode()`. Add a variant to
   `PersistenceMode` (`br.rs:200`) and a flush kind to `PersistEngine::for_mode`
   if the flush or fence differs.
6. Add a `TransactionStorageConfig` variant and map it in `persistent_parts`.
7. Map the backend to a `DurableLogCleanupBackend` in `from_native_pmem_backend`
   (`persist.rs:1719`). Add a new cleanup variant if reclaim authority must not
   cross media.
8. Extend `components/tests.rs` (feature-absent rejection, shared runtime
   retention, manifest mismatch) and add an ignored real-hardware test.

### Case B: a new mapping or region implementation

1. Implement `DurableMappedBytes` with the contracts in §4.1. `store_atomic_word`
   must be a single aligned 8-byte store; `flush` plus `fence` must make data
   durable; a failed flush must leave the range dirty.
2. Build a region on it that keeps the TRG5 image and rules (§4.2). The safest
   route is to reuse `DaxPmemBlockRegion` by wrapping the new mapping.
3. Otherwise implement `BlockRegionBackend`, `PersistentGcRegion` and
   `DurableRegionStorage`. `DurableRegionLog<R>` then provides
   `TxDurableLogBackend` for free (`persist.rs:3365`).
4. Pin the backing with `StorageBackingPin` and route every mutation through the
   native mutation guard so execution ownership is enforced.

---

## 4.8 Tests and models

### Always-run tests (no hardware)

| Area | Test(s) | Location |
|---|---|---|
| Component selection | `requirements_reject_other_builds_without_silent_substitution`, `native_storage_features_fail_explicitly_without_substitution`, `shared_native_configuration_retains_backend_and_cohort_locks` | `transaction/components/tests.rs:4`, `:270`, `:322` |
| Native embedding (skip when the backend is unavailable) | `native_linear_module_rejected_before_storage_creation`, `native_ordinary_filesystem_rejection_leaves_setup_retryable`, `manifest_backend_mismatch_rejected_before_log_recovery` | `components/tests.rs:430`, `:451`, `:476` |
| CXL identity | `recovery_identity_binds_counter_device_and_namespace_not_sysfs_names`, `missing_or_untrustworthy_shutdown_health_is_not_clean` | `transaction/storage/cxl.rs:96` |
| Non-DAX rejection | `dax_pmem_fsdax_path_rejects_non_dax_storage` | `vm/memory/tmemory.rs:2775` |
| Execution ownership | owner tests | `vm/memory/tmemory.rs:2269`–`2342`; `persist_region_set/tests/linear_execution_owner_tests.rs` |
| Crash cuts on file-backed log | production log/GC cut tests using `persistence_sim` | `transaction/cxl_failure_tests.rs`; simulator `tm/block_region/persistence_sim.rs` |
| Direct reference codec | `persistent_generation_high_bits_are_not_handle_tags`, `canonical_words_round_trip_and_reject_truncation` | `transaction/direct_address.rs:127` |

`persistence_sim` is a test-only shadow of what survives a cut. It decides
durability from flush and fence events only. It rejects `remap_len`.

### Ignored tests that need real PMEM

| Test | Location | Environment |
|---|---|---|
| `dax_pmem_mapping_accepts_real_fsdax_path` | `br.rs:13427` | `WASMTIME_TEST_REAL_PMEM` set; `WASMTIME_TEST_DAX_PMEM_DIR` (default `/pmem0/wasmtime-dcpmm`) |
| `dax_pmem_fsdax_commit_survives_reopen` | `vm/memory/tmemory.rs:2836` | same |
| `dax_pmem_fsdax_live_growth_is_refused_before_mutation` | `vm/memory/tmemory.rs:2875` | same |
| `dax_pmem_fsdax_zero_capacity_grows_after_reopen` | `vm/memory/tmemory.rs:2909` | same |
| `dax_pmem_fsdax_durable_log_reuses_retired_object_chunk_after_reopen` | `transaction/persist.rs:7870` | same |
| `dax_pmem_fsdax_persistent_data_stress` | `transaction/persist.rs:7988` | `WASMTIME_TEST_REAL_PMEM=1` (exactly `1`), `WASMTIME_DAX_STRESS_BYTES` (per-root budget); optional `WASMTIME_DAX_STRESS_DIRS` (comma list), `WASMTIME_DAX_STRESS_SEED`, `WASMTIME_DAX_STRESS_KEEP_FILES=1`, `WASMTIME_DAX_STRESS_OBJECT_ONLY=1` |
| `optane_object_update_rolls_back_when_crashed_before_commit_point`, `optane_object_update_survives_crash_after_commit_point` | `transaction/optane_home_recovery_tests.rs:112`, `:123` | `WASMTIME_TX_PMEM_TEST_DIR` (a `dax=always` directory); feature `transaction-storage-optane`. Spawns the ignored child `optane_home_recovery_child`, which uses `WASMTIME_OPTANE_HOME_DIRECTORY`, `WASMTIME_OPTANE_HOME_MODE`, and `WASMTIME_TX_CRASH_BEFORE_COMMIT_LP` / `_AFTER_COMMIT_LP` (exit 77). |
| `cxl_native_guest_fixture` | `transaction/cxl_failure_tests.rs:262` | `CXL_GUEST_STORE_DIR` (absolute), `CXL_GUEST_ACTION=seed\|update\|read\|gc`; optional `CXL_GUEST_BACKEND=cxl\|optane\|file`, `CXL_GUEST_TMEMORY=1` (file only), `CXL_GUEST_HOLD=1`, `WASMTIME_STORAGE_FIXTURE_WAIT_FOR_GO=1` |
| `optane_pmem_commit_profile` (profiling) | `transaction/benchmark/storage.rs:596` | `WASMTIME_TRANSACTION_BENCH_PMEM_DIR`; optional `WASMTIME_TX_PROFILE_WAITS` |

Most real-PMEM tests return early with a message when the variable is missing,
so a run without it passes silently. Check the output for "set
WASMTIME_TEST_REAL_PMEM=1".

### Models

| Model | Location | Covers |
|---|---|---|
| Allocation / header / LP publication | `tests/transaction_gc_tla/scan_allocation_publication/` | Gate ordering, header-before-Active, retired reuse, cross-kind and cross-owner reuse; 138 checks incl. negative controls (`SkipSpanFence`, `ActiveBeforeHeader`, `ReuseBeforeCleanupFence`) |
| Retirement repair | `tests/transaction_gc_tla/scan_retirement_repair/` | Span metadata repair after cut |
| CXL persistence | `tests/transaction_cxl/model/` (`CxlPersistence.tla`, `WritebackOrder.tla`, `Concurrency.tla`, `Metadata.tla`) | Body before marker, out-of-order write-back, 8-byte word persistence, CAS, two crashes |
| CXL simulator | `tests/transaction_cxl/` (`sim/`, `qemu/`, `guest/`) | QEMU-routed CLWB/SFENCE to a durable shadow; results in `docs/shisoft/2026-11-13-cxl-failure-simulation-results.md` |
| Offset addressing | `tests/transaction_gc_tla/offset_*` | Direct-reference read/write/shortening protocols |

---

## 4.9 Known limits

1. The transaction log does not grow. Size it with `tx_log_blocks` at creation.
2. Region growth cannot move the reserved metadata blocks. One block-table block
   covers 16,384 blocks (8 GiB); growth past that boundary is refused.
3. Live DAX linear-memory growth under `RequireDaxPmem` is refused
   (**changing**, §4.3).
4. Optane and CXL backends reject modules with transactional linear memory.
5. Native PMEM needs Linux fsdax, `MAP_SYNC`, and x86_64 with CLWB. No other
   architecture is supported.
6. `ResearchPretendDaxPmem` flush and fence are no-ops. It makes no power-loss
   claim.
7. CXL health is a probe-time dirty-shutdown count. In-session resets,
   hot-plug and reconfiguration are outside the check.
8. Creation is not atomic across the manifest, log and memory files.
9. One module instance per store; exact module bytes on reopen; no migration of
   TRG4 or older images, or of older manifests.
10. Cross-process exclusion is the caller's job. Execution ownership is
    process-local.
11. Offset addressing: 13-bit generations; Zero logging only; nonmoving GC
    unless `transaction-gc-offset-moving`; words are not portable between images.
12. `ObjectIndexPersistencePolicy::PersistentIndex` is not implemented.
13. `persistence_sim` cannot model resize.

---

## Open questions

1. **`PWRegionHeader` and friends.** `PWRegionHeader`, `ChunkHeader`, `BlockEntry`
   and `ListKind` (`br.rs:4086`–`4171`) look like Wizard-era structures. The code
   writes `RegionHeader` to block 0, not `PWRegionHeader`. Confirm whether
   `PWRegionHeader` is still read anywhere or is dead.
2. **Tmemory mode for native backends.** Optane and CXL stores set the tmemory
   config through `with_dax_pmem_fsdax_path`, which yields `RequireDaxPmem`,
   even for CXL. Because linear memory is rejected for native backends this has
   no effect today. Should it become `RequireCxlPmem` when linear memory is
   allowed?
3. **Interleaved GC with offsets.** The 2026-11-10 integration note says
   `supports_interleaved_marking()` is false in the offset build. In this commit
   it equals `supports_incremental_collection()` (`collector.rs:99`), and the
   `RetainedGraph` doc says interleaving works "with either addressing policy".
   The note appears stale; confirm.
4. **Region header durability on creation.** `initialize_region_image`
   (`br.rs:7978`) writes the header, table and type-layout block, then does one
   flush and fence. A cut before that fence leaves a partial image. Is the
   expected recovery "reject and recreate", as the non-atomic creation docs
   imply?
5. **`IMMIX_LINE_MARK_META_KIND`.** Declared (`br.rs:4185`) but the image has
   exactly one descriptor (type layout). Is a line-mark table planned?
6. **Multi-region logs and in-place homes.** `DurableRegionLog<R>` reports
   `supports_in_place_object_homes() == true` for both the FileBacked and DAX
   regions (`transaction/persist.rs:3784`); the trait default is `false`
   (`:831`), and `TxDurableLog` also requires non-volatile publication
   (`:1496`). This section did not trace whether multi-region
   (`MultiRegionDurableLogBackend`) logs are reachable with Undo/Redo; see the
   logging section.


---

# 5. Guest-facing interface: Wasm extensions, guest SDK, rewriters, and the host API

This section describes what a guest program sees and what an embedder calls.
It covers five interfaces, from the lowest level up:

1. the Wasm-level extensions (instructions, types, declarations);
2. the `twasm_intrinsics` import ABI used by Rust guests;
3. the Rust SDK and the Rust rewriter (`twasm-rust`);
4. the Kotlin toolchain (`twasm-kotlin`);
5. the host (embedder) API on `Store`, `Instance` and `Linker`.

All paths are relative to the repository root at commit `51100ce5e6`, unless
they start with `wasm-tools-transaction/` (the parser fork, a sibling of the
repository root, commit `048b5f89b`) or `wasm-persistence/` (the reference
proposal and OCaml interpreter, also a sibling).

Conventions: "tfunc" means a function whose type carries the transaction flag.
"Transactional context" means the body of a tfunc or the main arm of a
`tblock`. "Persistent" means reachable after a restart; "transactional" alone
means commit/abort semantics only.

---

## 5.1 Wasm-level contract

### Purpose

The extensions add a second, transactional namespace beside every ordinary
Wasm entity (functions, globals, memories, tables, GC types). Code in a
transactional context reads and writes that namespace with commit/abort
semantics. The reference definition is
`wasm-persistence/proposals/simple-transactions/MVP.md`. This fork implements
it in the parser fork and lowers it in Cranelift.

### Files and key types

| Concern | Location |
| --- | --- |
| Operator list (`@transaction` group) | `wasm-tools-transaction/crates/wasmparser/src/lib.rs:247-344` |
| Binary decoding, `0xFA` prefix | `wasm-tools-transaction/crates/wasmparser/src/binary_reader.rs:1156,1172-1272,1274-1404` |
| Transactional composite types | `wasm-tools-transaction/crates/wasmparser/src/readers/core/types.rs:2526-2548` |
| `tref` value type and permission byte | `wasm-tools-transaction/crates/wasmparser/src/readers/core/types.rs:2157-2183`, `TransactionRefPermission` at `:1062-1100` |
| Import/export kinds `0x41/0x42/0x43/0x53` | `wasm-tools-transaction/crates/wasmparser/src/binary_reader.rs:266-269` |
| Memory namespace bit | `wasm-tools-transaction/crates/wasmparser/src/readers/core/memories.rs:21-30` |
| Validator rules | `wasm-tools-transaction/crates/wasmparser/src/validator/operators.rs` (lines cited below) |
| Cranelift lowering of `tblock`/`ttry`/`tfail` | `crates/cranelift/src/translate/code_translator.rs:376-417` |
| Module environment (`tmemories`, `tglobals`, `persistent`) | `crates/environ/src/module.rs:315,343,349`; `crates/environ/src/types.rs:2038` |
| Global flags, `pglobal` | `docs/shisoft/transactional-globals.md` |
| Permissions, identity | `docs/shisoft/transaction-object-identity-and-lifetimes.md`, `docs/shisoft/transactional-wasm-runtime-core-design.md:1125-1190` |

### Encoding namespace

All transactional instructions use the one-byte prefix `0xFA`, followed by a
LEB128 sub-opcode. The proposal writes this prefix as `PP` because it is
provisional (`MVP.md:995-1000`). The sub-opcode reuses the ordinary opcode of
the counterpart instruction where one exists.

| Family | Encoding | Examples |
| --- | --- | --- |
| Core counterparts | `0xFA <core opcode>` | `tcall` `0xFA 0x10`, `return_tcall` `0xFA 0x12`, `tblock` `0xFA 0x02`, `ttry` `0xFA 0x04`, `tfail` `0xFA 0x0F`, `tglobal.get/set` `0xFA 0x23/0x24`, `i32.tload` `0xFA 0x28` ... `i64.tstore32` `0xFA 0x3E`, `tmemory.size/grow` `0xFA 0x3F/0x40` |
| `tref` basics | `0xFA 0x50`-`0x56` | `tref.null`, `tref.is_null`, `tref.tfunc` (`0x52`), `tref.eq`, `tref.as_non_null`, `br_on_tnull`, `br_on_tnon_null` |
| GC counterparts | `0xFA` + sub-opcode whose low byte is `0x7B`; the GC opcode is in the upper bits | `tstruct.new` (GC `0x00`), `tref.cast_read` (`0x1F`), `tref.cast_write` (`0x20`) |
| Bulk counterparts | low byte `0x7C` | `tmemory.copy` (`0x0A7C`), `tmemory.fill` (`0x0B7C`), `ttable.*`, `tdata.drop` |
| SIMD counterparts | low byte `0x7D` | `v128.tload*`, `v128.tstore*` |

Type and declaration encodings:

| Entity | Encoding |
| --- | --- |
| tfunc type | `0xE0 0x7D` + ordinary func type (sets `FuncType::transaction`) |
| `tstruct` / `tarray` | `0xDF 0x7D` / `0xDE 0x7D` + ordinary struct/array body |
| `tref` value type | `0xE3 0x7D` (nullable) or `0xE4 0x7D` (non-null), heap type, then a permission byte: `0` none, `1` read, `2` write |
| Abstract transactional heap types | `0xEA 0x7D` (`tarray`) ... `0xF3 0x7D` (`tnofunc`) |
| `tmemory`, `ttable` | ordinary limits with flag bit `0x40` set |
| `global` / `tglobal` / `pglobal` | flags `0x00/0x01`, `0x40/0x41`, `0x50/0x51` (immutable/mutable) |
| Import/export kind | `ttable 0x41`, `tmemory 0x42`, `tglobal 0x43`, `pglobal 0x53` |

`0x10` (persistence) without `0x40` (transactional) is malformed. A `pglobal`
import cannot be satisfied by a `tglobal` export and vice versa
(`transactional-globals.md`, "Encoding and access"). `tglobal` and `pglobal`
share one index space and the same `tglobal.get`/`tglobal.set` opcodes.

### Instruction reference

| Construct | Stack type | Validation rule | Runtime semantics |
| --- | --- | --- | --- |
| `tfunc` | as its type | body is a transactional context (`operators.rs:443-444`) | Called from the host or ordinary code: starts a transaction; normal return commits; trap or uncaught `tfail` aborts. Called from a tfunc: joins the caller's transaction (flat nesting). |
| `call` / `return_call` | as callee | callee must not be a tfunc: `"call must target a normal function"` (`operators.rs:3314-3329`) | ordinary call |
| `tcall` / `return_tcall` | as callee | callee must be a tfunc: `"tcall must target a transactional function"` (`:3330-3345`) | allowed in ordinary code, where it starts a transaction. `return_tcall` stays in the same transaction. |
| `tcall_ref`, `tcall_indirect` and return forms | as callee | type must be a tfunc type (`:3382`, `:3400`); ordinary table requires `flags=0` (`:3445`, `:3485`) | as `tcall`, through a reference or table |
| `tblock bt ... else ... end` | `bt` | sets transactional context (`:2479-2487`). `else` is mandatory in binary: `"transaction control requires an \`else\` handler"` (`:3240-3248`). Handler receives `bt` params plus `i32` code (`:3115-3135`). | Starts a transaction if none is running. Exit commits. On failure control enters `else` with the abort code; Wasmtime restores the entry local snapshots. |
| `ttry bt ... else ... end` | `bt` | does not set transactional context (`:2488-2494`) | Does not start a transaction. Its `else` catches failures of transactional calls made inside it (`MVP.md:900-909`). |
| `tfail` | `[i32] -> []` (unreachable after) | transactional context only (`:2495-2500`) | Fails the current transaction with the code. Uncaught at the host boundary it becomes an error (see 5.5). |
| `tglobal.get` | `[] -> [t]` | mutable globals need a transactional context (`:2501-2508`) | reads staged/committed value; joins the read set |
| `tglobal.set` | `[t] -> []` | transactional context only (`:2509-2514`) | staged; published on commit; `pglobal` publishes the reachable object graph as a persistent root |
| `*.tload`, `*.tstore`, `tmemory.*` | as ordinary | transactional context; memory operand indexes `tmemory` space | byte ranges join read/write sets at granule size (64 B in the Rust allocator's assumption, `crates/transaction-sdk/src/alloc.rs:12`) |
| `tstruct.*`, `tarray.*` | as GC counterparts | operand `tref` must carry `read` (gets) or `write` (sets) permission | object-granule access |
| `tref.cast_read` / `tref.cast_write` | `[tref] -> [tref]` | transactional context only (`:2937-2944`) | dynamic acquisition point; same identity, upgraded permission type-state |
| `tref.eq` | `[tref tref] -> [i32]` | | identity comparison of transactional references |

Permission rules (`transactional-wasm-runtime-core-design.md:1125-1190`):

- A fresh `tref` read from a global or field has permission `none`.
- Field access needs a permissioned type; `tarray.len` is the one exception.
- Permissions are transaction-scoped. A `tblock` handler that starts its own
  transaction strips permissions from its results (`operators.rs:3120-3126`).
- Returning a reference to ordinary code never exports write authority.
  Scalars returned from a transaction are plain copies.

Persistence roots: only committed `pglobal` values are durable roots. A
committed `tglobal` keeps its graph alive in the volatile transactional heap
and resets to its initializer on reopen. Checked storage accepts only
transactional any-hierarchy object references (and nullable `textern`) as
persistent roots (`crates/wasmtime/src/runtime/transaction/reopen.rs:106-121`).

### Worked example

`examples/transaction_storage.wat` is the smallest complete module. It
declares a `pglobal` root, initialises it in a tfunc called from `start`
through a `tblock`, and exports `balance`, `withdraw` and `aliases` as tfuncs.
The ordinary export `abort` shows explicit failure:

```wat
(func (export "abort") (param $amount i64) (result i32)
  (tblock (result i32)
    ((drop (tcall $withdraw (local.get $amount))) (tfail (i32.const 7)))
    (else)))   ;; handler leaves the i32 code (7) as the result
```

`withdraw` joins the `tblock`'s transaction, `tfail` aborts it, and the
handler returns 7. The withdrawal is rolled back.

---

## 5.2 The `twasm_intrinsics` ABI

### Purpose

Rust cannot emit transactional opcodes. The SDK instead calls a small set of
imported functions in the module `twasm_intrinsics`. The rewriter recognises
each import, removes it, and replaces each call with real instructions. A
rewritten module has no `twasm_intrinsics` imports left.

### Files

- Declarations: `crates/transaction-sdk/src/marker.rs:8-21` (wasm32 only; host
  builds get stubs that panic or do nothing).
- Recognition and lowering: `crates/transaction-tools/src/rust/rewrite.rs:13-17`
  (names), `:53-59` (`IntrinsicKind`), `:2555-2570` (`intrinsic_kind`),
  `:686-712` (lowering), `:2195-2215` (taint analysis).

### Import table

| Import | Wasm signature | SDK wrapper | Lowered to | Status |
| --- | --- | --- | --- | --- |
| `__twasm_persistent_addr_mut` | `(i64) -> i32` | `marker::persistent_addr_mut(PersistentId) -> *mut u8` (`marker.rs:24`) | `i64.const 0x0fff_ffff_ffff_ffff; i64.and; i32.wrap_i64; i32.const 0x8000_0000; i32.or`. The result is a tagged persistent pointer. | stable |
| `__twasm_mark_transaction_func` | `() -> ()` | `marker::mark_transaction_func()` (`marker.rs:38`) | deleted. The enclosing function becomes a tfunc. | stable |
| `__twasm_mark_persistent_arg` | `(i32) -> ()` | `marker::mark_persistent_arg(index)` (`marker.rs:46`) | deleted. Parameter `index` is treated as a persistent pointer. The argument must be an `i32.const` directly before the call, or a local last set from an `i32.const`. | stable |
| `__twasm_abort` | `(i32) -> ()` | `marker::abort(code) -> !` (`marker.rs:60`), `Tx::abort` | `tfail` | stable |
| `__twasm_chunk_hint_get` | `() -> i32` | `marker::chunk_hint()` | `tglobal.get $hint` in transactional code; `i32.const 0` elsewhere | **changing** |
| `__twasm_chunk_hint_set` | `(i32) -> ()` | `marker::set_chunk_hint(base)` | `tglobal.set $hint` in transactional code; `drop` elsewhere | **changing** |

The two chunk-hint intrinsics are in progress in the worktree
`.worktrees/rust-alloc-hint-2026-11-18` and are not in `51100ce5e6`. That
change appends one mutable, non-persistent `i32` `tglobal` to the module's
global section. An aborted chunk claim then also rolls back the hint. It fails
with `"the allocator chunk-hint intrinsics require a module with a global
section"` when the input has no global section. At `51100ce5e6` the hint is an
ordinary static, `CHUNK_HINT` (`alloc.rs:76-78`), and is not rolled back.

Any other function import from `twasm_intrinsics` is rejected:
`"unsupported twasm_intrinsics function import {name}"` (`rewrite.rs:468`).

### How to add an intrinsic

1. Declare it in `marker.rs` inside the `#[link(wasm_import_module =
   "twasm_intrinsics")]` block with a `__twasm_` link name. Add a public
   wrapper with a non-wasm32 fallback so the SDK stays host-testable.
2. In `rewrite.rs`, add a name constant, an `IntrinsicKind` variant and a
   match arm in `intrinsic_kind`.
3. Lower it in `rewrite_function_body`, inside the `Operator::Call` arm. Keep
   the analysis stack consistent: pop one entry per parameter and push one
   per result, tainted only if the result is a persistent pointer.
4. Mirror its stack effect in `analyze_function_taints_for_body`. Both matches
   are on `Option<IntrinsicKind>`, so the compiler reports any arm you missed.
5. Decide what happens outside a transactional context. The chunk-hint change
   is the model: a plain fallback there, a transactional instruction inside.
6. If it needs new module entities (globals, types), count them in
   `analyze_module` and emit them in `rewrite_module`. The chunk-hint diff does
   this for its `tglobal`.
7. Add WAT tests to `crates/transaction-tools/tests/rewrite_tmemory.rs`. An old
   rewriter rejects the new import by name, so a version mismatch fails loudly.

---

## 5.3 Rust guest SDK (`wasmtime-transaction-sdk`)

### Purpose

The SDK lets ordinary `no_std` Rust (with `alloc`) keep data in transactional
linear memory (`tmemory`). Guests use normal `Vec`, `String`, `Box` and
`BTreeMap`. Persistence comes from the allocator and the rewriter, not from
special collection types.

### Files and key types

| Item | Location | Notes |
| --- | --- | --- |
| `transaction!` | `crates/transaction-sdk/src/lib.rs:30-38` | enters allocation mode, marks the function, binds a `Tx` |
| global allocator | `lib.rs:21-23` | `TxAllocator`, wasm32 only |
| `Tx<'tx>` | `src/tx.rs:6-68` | `root_ref`, `root_mut`, `abort`, `write_root` |
| `StaticRoot<T>`, `Root<T>`, `PersistentRoot<T>` (sealed) | `src/root.rs:12,43,70` | root identity |
| `PRef<'tx,T>`, `PMut<'tx,T>` | `src/root.rs:94,113` | `as_ref()`, `as_mut()` |
| `Persist` trait, `PersistField` | `src/persist.rs:1-65` | unsafe marker with layout metadata |
| `PersistentId`, `PersistentIdKind` | `src/id.rs` | 4-bit kind, 60-bit payload |
| `TxAllocator`, `enter_transaction`, `CHUNK_BYTES`, `current_chunk` | `src/alloc.rs:85,101,16,436` | |
| `#[derive(Persist)]`, `#[txn_func]` | `crates/transaction-sdk-macros/src/lib.rs:14,22` | |

### Signatures

```rust
macro_rules! transaction { ($tx:ident, $body:block) => { ... } }

impl<'tx> Tx<'tx> {
    pub unsafe fn from_marker() -> Self;
    pub fn root_ref<'b, T: Persist>(&'b self, root: &(impl PersistentRoot<T> + ?Sized)) -> PRef<'b, T>;
    pub fn root_mut<'b, T: Persist>(&'b mut self, root: &(impl PersistentRoot<T> + ?Sized)) -> PMut<'b, T>;
    pub fn abort(&mut self, code: u32) -> !;
    pub fn write_root<T: Persist>(&mut self, root: &(impl PersistentRoot<T> + ?Sized), value: T);
}

impl<T: Persist> StaticRoot<T> { pub const fn new() -> Self; pub fn id(&self) -> PersistentId; }
impl<T: Persist> Root<T> {
    pub const fn from_id(id: PersistentId) -> Self;
    pub const fn tmemory_offset(offset: u32) -> Self;
}

pub unsafe trait Persist: Sized + 'static {
    const TYPE_NAME: &'static str;
    const SIZE: usize = size_of::<Self>();
    const ALIGN: usize = align_of::<Self>();
    const FIELDS: &'static [PersistField] = &[];
}

pub fn marker::abort(code: u32) -> !;
```

### Contracts

- **Transaction scope is the whole function.** `transaction!` calls
  `mark_transaction_func`, and the rewriter turns the entire enclosing
  function into a tfunc. Code before the macro in the same function also runs
  inside the transaction. An exported function that uses `transaction!`
  becomes an exported tfunc.
- **Roots.** Declare roots as `static ROOT: StaticRoot<T> =
  StaticRoot::new();`. The static's linked address is used as an offset into
  `tmemory`. Its ordinary bytes are never accessed. `Root::tmemory_offset` is
  for a fixed, hand-chosen layout. The linked layout is part of the
  persistence ABI. A rebuild that moves statics needs a data migration
  (`docs/shisoft/transactional-rust-heap-allocator-design.md`, "Allocator
  Metadata").
- **Borrowing.** `PRef`/`PMut` borrow the `Tx`. A doc-test checks that a
  `PMut` cannot escape the macro (`tx.rs:24-38`, `compile_fail`).
- **`write_root`** copies a fresh value byte by byte and `forget`s it. It
  never drops the old value.
- **Allocation.** `TxAllocator` routes to the persistent heap while the
  transaction depth is above zero, and to a volatile bump heap above
  `__heap_base` otherwise. The persistent heap is a chain of chunks (16 KiB
  default) claimed from one cursor. Each chunk has a 64-byte header
  `[bump, end]`. Dealloc is a no-op. `realloc` grows in place when it can.
  `TWASM_ALLOC_CHUNK_BYTES` overrides the chunk size at guest build time. It
  must be a multiple of 64 and at least 128.
- **`#[derive(Persist)]`** requires a non-generic struct with `#[repr(C)]` or
  `#[repr(transparent)]`. Every field type must be `Persist`. It emits a
  `twasm.persist` custom-section record (`TPRS`, version 1, name). Errors:
  `"Persist can only be derived for non-generic structs"`, `"Persist can only
  be derived for structs; enums and unions are unsupported"`, `"Persist derive
  requires #[repr(C)] or #[repr(transparent)]"`.
- **`#[txn_func]`** takes no arguments (`"txn_func attribute does not accept
  arguments"`). It inserts `mark_transaction_func()` and one
  `mark_persistent_arg(i)` per `&mut` parameter (including `&mut self`). It
  also adds `T: Persist` bounds for those parameters.
- **Host builds.** Dereferencing a persistent reference outside wasm32
  panics: `"persistent references are only materialized for wasm32
  transaction guests"`.

### Example (`examples/transaction-rust/accounts/src/lib.rs`)

```rust
#[derive(Persist)] #[repr(C)]
pub struct Bank { pub balances: Vec<i64> }
static BANK: StaticRoot<Bank> = StaticRoot::new();

#[unsafe(no_mangle)]
pub extern "C" fn withdraw(id: u32, amount: i64) -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        let bank = tx.root_mut(&BANK);
        match bank.as_mut().balances.get_mut(id as usize) {
            Some(b) if *b >= amount => { *b -= amount; *b }
            Some(_) => abort(INSUFFICIENT_FUNDS),
            None => abort(NO_SUCH_ACCOUNT),
        }
    })
}
```

The crate is a `cdylib`. Its `build.rs` sets `--initial-memory`, because the
allocator does not grow `tmemory` (see Limits). Other guests in
`examples/transaction-rust/` are `bank` (`#[txn_func]`), `heap` (`String`,
`Vec`), `kv` (`BTreeMap`), `lanes` (per-worker lists, reports
`current_chunk`) and `pressure` (all scalar widths).

---

## 5.4 Rust rewriter (`twasm-rust`)

### Purpose

The rewriter turns the `wasm32-unknown-unknown` output of an SDK guest into a
transactional module. It removes intrinsics, creates tfuncs, adds a
transactional copy of linear memory, and routes persistent accesses to it.

### Files and entry points

| Item | Location |
| --- | --- |
| CLI `twasm-rust {inspect, rewrite, build}` | `crates/transaction-tools/src/rust/cli.rs:10-40` |
| `build` driver | `cli.rs:80-124` |
| `pub fn rewrite_module(&[u8]) -> Result<(Vec<u8>, RewriteReport)>` | `src/rust/rewrite.rs:155` |
| `RewriteReport` (serialised as JSON) | `rewrite.rs:30-51` |
| Module analysis | `analyze_module`, `rewrite.rs:432` |
| Per-function rewrite | `rewrite_function_body`, `rewrite.rs:561` |
| Clone set | `transactional_clones`, `rewrite.rs:1447` |
| Call routing | `call_target`, `rewrite.rs:1409` |
| Memory cap | `capped_memory_type`, `rewrite.rs:1500` |
| `pub fn inspect_module` (reads `twasm.persist`) | `src/rust/metadata.rs:16` |
| Library re-exports | `crates/transaction-tools/src/lib.rs:35-39` |

```text
twasm-rust inspect <input.wasm>                        # prints MetadataReport JSON
twasm-rust rewrite <input.wasm> -o <out.wasm> [--report r.json]
twasm-rust build --manifest-path <Cargo.toml> -o <out.wasm> [--release] [--report r.json]
```

`build` runs `cargo build --target wasm32-unknown-unknown --target-dir target`,
reads `target/wasm32-unknown-unknown/<profile>/<package_with_underscores>.wasm`,
rewrites it and writes the output. The target directory is relative to the
current directory.

### Pipeline

1. **Analyse.** Record intrinsic imports and drop them from the function index
   space. Find functions that call `__twasm_mark_transaction_func`. Record
   `mark_persistent_arg` parameters. Compute return taints and
   parameter-store taints to a fixed point (`recompute_function_return_taints`).
2. **Clone.** Every defined function reachable by direct `call`/`return_call`
   from a marked function, and not itself marked, gets a tfunc clone. Clones
   are appended after the last function, in source order.
3. **Types.** For each source type used by a tfunc or clone, append a tfunc
   type with the same params and results.
4. **Memory.** The single source memory stays as ordinary memory 0. An
   identical `tmemory` 0 is added. Both are capped at 32,768 pages (2 GiB), so
   bit 31 is never a valid offset. Every data segment is emitted twice, once
   in each namespace, and the data count is doubled.
5. **Bodies.** In ordinary functions, accesses stay plain. In tfuncs and
   clones:
   - an access through a proven persistent pointer is untagged
     (`i32.xor 0x8000_0000`) and becomes `*.tload`/`*.tstore`/`tmemory.copy`;
   - any other access dispatches at run time:
     `addr < 0 ? untag; tload : load`. The same applies to stores,
     `memory.copy` and `memory.fill`, and mixed copies become byte loops.
6. **Calls.** A call to a marked function is a `tcall` from anywhere. From an
   ordinary caller this starts a transaction. In transactional code a call to
   a function that has a clone becomes a `tcall` to the clone. Everything else
   stays a `call`. `return_call` maps the same way to `return_tcall`.
7. **Custom sections.** `name` is dropped. Others pass through.

Taint (persistent-pointer) tracking follows locals, arithmetic, full-width
`i32.load` from a tainted address, out-parameters and return values. It does
not follow narrow loads or pointers spilled to memory and reloaded. The
pointer tag makes a missed taint a trap rather than a silent wrong read
(`docs/shisoft/transactional-rust-heap-allocator-design.md`, "Persistent
Pointer Tagging").

### Rejections

| Message | Cause |
| --- | --- |
| `unsupported non-core wasm module` | component input |
| `unsupported twasm_intrinsics function import {name}` | unknown intrinsic |
| `native transaction rewrite does not support an imported source memory` | imported memory |
| `native transaction rewrite requires exactly one source memory, found {n}` | multi-memory or none |
| `native transaction rewrite requires an unshared 32-bit memory with 64 KiB pages` | memory64, shared, custom page size |
| `memory minimum of {n} pages exceeds the 32768-page limit that keeps persistent pointers tagged` | initial memory above 2 GiB |
| `persistent pointer escapes to imported function {callee} from function index {caller} with tainted args [...]` | passing a persistent pointer to a host import. Allowed when the call is followed directly by `unreachable`, the panic path. |
| `persistent pointer escapes to unrecognized call in function index {i}` | tainted operand to `call_indirect`, `call_ref` or their return forms, or `return_call` to an intrinsic |
| `persistent arg marker refers to non-parameter {p} in function index {i}` | bad `mark_persistent_arg` index |
| `expected i32.const before __twasm_mark_persistent_arg in function index {i}` | non-constant marker argument |
| `obsolete shisoft.transaction.objects metadata is not accepted` | old metadata format |
| `function return taint analysis did not converge` | analysis limit |

A module with no markers and no `persistent_addr_mut` import passes through
unchanged except for the `name` section (`rewrite_module_is_noop` test).

### Build a Rust guest end to end

```sh
rustup target add wasm32-unknown-unknown
cargo run -p wasmtime-transaction-tools --bin twasm-rust -- \
  build --manifest-path examples/transaction-rust/accounts/Cargo.toml \
  --release --output /tmp/accounts.twasm.wasm --report /tmp/accounts.json
```

Then load it with the host API in 5.6. The tests do exactly this
(`tests/transaction_rust_toolset.rs:36-72`, `:85-112`).

### Tests

- `crates/transaction-tools/tests/rewrite_tmemory.rs` (28 tests): scalar and
  narrow lowering, mixed `memory.copy`, taint through spills, out-params,
  branchy helpers, returns, the import and indirect-call escape rejections,
  unknown intrinsics, clone routing for `return_call`.
- `crates/transaction-tools/tests/{inspect,build_cli,module_layout}.rs`: CLI
  and `twasm.persist` framing.
- `crates/transaction-sdk/tests/macros.rs` (10 tests) and the unit tests in
  `src/{lib,alloc,id,root}.rs`: macro expansion, chunk-size parsing, nesting
  depth, host panics.
- `tests/transaction_rust_simple_transactions.rs`: rewritten `pressure` covers
  every scalar t-op, and `bank` runs on Wasmtime.
- `tests/transaction_rust_toolset.rs`: file-backed recovery of `bank`,
  `pressure`, `heap`, `accounts` and `kv`; abort codes; tag dispatch and
  traps (`rust_untracked_persistent_pointer_dispatches_or_traps`); per-worker
  chunks under contention (`rust_lane_workers_allocate_from_separate_chunks`).
- `tests/transaction_gc_tla/rust_alloc_chunks`: TLC model of the chunk
  allocator.

---

## 5.5 Kotlin toolchain (`twasm-kotlin`)

### Purpose

Kotlin/Wasm (WASI target) produces WasmGC code. The Kotlin toolchain rewrites
annotated classes into `tstruct`/`tarray` objects, annotated properties into
`tglobal`/`pglobal` roots, and `transaction { }` blocks into `tblock`s. It is
packaged so that it can be built outside this repository.

### Files and key types

| Item | Location |
| --- | --- |
| Package, README, limits | `tools/transactional-kotlin/README.md`, `VERIFICATION.md` |
| Kotlin SDK (common) | `tools/transactional-kotlin/kotlin/sdk/src/commonMain/kotlin/twasm/Transaction.kt` |
| Kotlin SDK (marker imports) | `.../sdk/src/wasmWasiMain/kotlin/twasm/TransactionMarkers.kt` |
| Global frontend (Gradle `buildSrc`) | `tools/transactional-kotlin/kotlin/buildSrc/src/main/kotlin/TxnGlobalFrontend.kt` |
| CLI | `tools/transactional-kotlin/src/kotlin/cli.rs:17-90` |
| Build driver | `src/kotlin/driver.rs:87` (`build_project`) |
| Sidecar schema | `src/kotlin/metadata.rs:11-171` (`KotlinSidecar`, version 1) |
| Rewriter | `src/kotlin/rewrite.rs:1035` (`rewrite_kotlin_module`) |
| Marker recognition | `src/kotlin/rewrite.rs:41-91` |
| Reference-profile adapter | `src/kotlin/reference.rs`, `reference_host.rs` |
| In-tree forwarding | `crates/transaction-tools/src/lib.rs:1-4`, `src/kotlin/main.rs` |

### Guest API

```kotlin
annotation class TxnClass          // class becomes a tstruct
annotation class TxnFunc           // function becomes a tfunc
annotation class TxnPersistent     // top-level var -> pglobal (durable root)
annotation class TxnGlobal         // top-level var -> tglobal (volatile)
annotation class TxCopyable
class TransactionAbortedException(val code: Int = 1) : IllegalStateException
inline fun <T> transaction(block: () -> T): T
inline fun abortTransaction(code: Int = 1)
inline fun <reified T> root(name: String): T              // lowered marker
inline fun <reified T> setRoot(name: String, value: T)    // lowered marker
```

`transaction` calls the imports `twasm.transaction.begin`, `end_result` and
`abort_code`. When `end_result` returns false it throws
`TransactionAbortedException(code)`. `abortTransaction` calls
`twasm.transaction.abort`. The frontend replaces each annotated property with
getter/setter stubs, a `twasm.global.initialized` import and an exported
`__txn_global_initialize_<n>` that initialises the property once, inside a
transaction.

### Lowering

| Kotlin construct | Output |
| --- | --- |
| `begin` ... `end_result` | snapshot locals; `tblock`; `else` stores the code, clears the status and restores the snapshots; the status is then pushed as the result |
| `abort` | `tfail` |
| `@TxnFunc` / sidecar `transactionFunctions` | tfunc; callers use `tcall` |
| field read / write on a persistent type | `tref.cast_read` / `tref.cast_write` then `tstruct.get/set` |
| getter / setter of an annotated property | `tglobal.get` / `tglobal.set` |
| field reads between blocks (production build) | routed through generated accessor tfuncs |

### Inputs and outputs

- Input: a Gradle project with one `wasmWasi` executable subproject, and the
  sidecar `twasm.kotlin.json`. The sidecar lists `persistentTypes`,
  `copyableTypes`, `transactionFunctions`, `roots`, the `gcWasm` capture
  policy (`sidecarTypes` or `allModuleGcTypes`) and `denyTypes`. `globals` is
  generated into `build/txnGlobals/twasm.kotlin.json`. Do not write it by hand.
- Output: one `.txn.wasm` module. Optionally also WAT, a JSON report
  (`KotlinRewriteReport`: transaction functions, persistent types, roots,
  rewritten tfuncs, rewritten object ops), and target-check results.

```sh
twasm-kotlin build kotlin --module bank --output dist/bank.txn.wasm \
  --wat dist/bank.txn.wat --report dist/bank.build.json [--mode production]
twasm-kotlin rewrite in.wasm --metadata twasm.kotlin.json --output out.txn.wasm
twasm-kotlin check out.txn.wasm --target wasmtime|simple-transactions
twasm-kotlin inspect --metadata twasm.kotlin.json [--wasm in.wasm]
twasm-kotlin print out.txn.wasm [--output out.wat]
twasm-kotlin run-reference out.wasm --interpreter wasm.exe [--script a.wast]
```

The in-tree tests call the library directly:
`parse_kotlin_sidecar` and then `rewrite_kotlin_module(&input, &sidecar)`
(`tests/transaction_kotlin_apps.rs:46-95`).

### Rejections and limits

- **Binaryen-optimised output cannot be rewritten.** Binaryen strips the GC
  type names that the rewriter maps by. The production build is supported
  only before Binaryen (`tests/transaction_kotlin_apps.rs:38-41`;
  `docs/shisoft/2026-09-08-transactional-kotlin-wasmtime-conceptual-design.md:1051-1054`).
- `exception handling inside Kotlin transaction blocks is not supported yet`;
  `native Kotlin rewrite cannot encode transactional operator throw`.
- `Kotlin return cannot bypass transaction end`; `Kotlin branch cannot bypass
  transaction end`.
- `Kotlin functions containing transaction blocks must not also be @TxnFunc`.
- Nested `transaction { }` blocks do not give independent rollback.
- `@TxnGlobal`/`@TxnPersistent` must be on top-level, explicitly typed,
  non-null reference `var`s with an initializer and no custom accessors or
  delegates. Scalar properties are rejected. Using both annotations is
  rejected.
- Type metadata is partly manual. The build accepts only the template's
  single-subproject layout.
- `unknown Kotlin transaction marker {name}` and `invalid Kotlin transaction
  marker signature for {name}` guard the import ABI.
- The OCaml reference profile (`--target simple-transactions`) is volatile
  only. It rejects `pglobal` and requires output without tables.

### Tests

`crates/transaction-tools/tests/kotlin_{rewrite,metadata,inspect,wasm_shape}.rs`
include the package's own tests. Integration tests are in
`tests/transaction_kotlin_toolset.rs` (18 tests: build, inspect, atomic
global initialisation, inline-block local restore, zero-code abort,
promotion, recovery), `tests/transaction_kotlin_apps.rs` (accounts and kv in
development and production builds) and
`tests/transaction_kotlin_collections.rs`. They need Gradle. Without it they
reuse prebuilt artifacts or skip with a printed message.

---

## 5.6 Host API

### Purpose

The embedder enables transaction support, attaches storage to a `Store`,
instantiates, and calls exports. A call to an exported tfunc is one
transaction.

### Files and signatures

| API | Location |
| --- | --- |
| Cargo feature `transaction` (plus `transaction-mvcc`, `transaction-cc-*`, `transaction-logging-{undo,redo}`, `transaction-address-offset`, `transaction-storage-{optane,cxl}`, `transaction-gc-*`) | `crates/wasmtime/Cargo.toml:173-216` |
| `Store::create_transaction_storage` | `crates/wasmtime/src/runtime/store.rs:1052` |
| `Store::open_transaction_storage` | `store.rs:1158` |
| `Store::configure_transaction_components` | `store.rs:974` |
| `TransactionComponentConfig`, `TransactionStorageConfig`, `TransactionStorageMode`, `TransactionBuildComponents` | `crates/wasmtime/src/runtime/transaction/components.rs:31,88,103,179` |
| `TransactionModuleNamespace`, `Instance::new_with_transaction_module_namespace` | `crates/wasmtime/src/runtime/instance.rs:50,158` |
| `Linker::instantiate_with_transaction_module_namespace` | `crates/wasmtime/src/runtime/linker.rs:1110` |
| Uncaught failure conversion | `crates/wasmtime/src/runtime/func.rs:1777-1786` |
| `Store::transaction_gc` | `crates/wasmtime/src/runtime/store/gc.rs:83` |
| `Store::transaction_persistent_gc`, `TransactionPersistentGcConfig` | `store/gc.rs:157`; `transaction/state.rs:86` |
| Automatic GC: `set_…_schedule`, `request_…`, `…_status`, `poll_…` | `store/transaction_gc_schedule.rs:181,218,233,241` |

```rust
impl<T> Store<T> {
    pub fn create_transaction_storage(&mut self, module: &Module,
        memory_path: impl AsRef<Path>, log_path: impl AsRef<Path>,
        tx_log_blocks: u32) -> Result<()>;
    pub fn open_transaction_storage(&mut self, module: &Module,
        memory_path: impl AsRef<Path>, log_path: impl AsRef<Path>) -> Result<()>;
    pub fn configure_transaction_components(&mut self, module: &Module,
        config: &TransactionComponentConfig) -> Result<()>;
    pub fn transaction_gc(&mut self) -> Result<TransactionGcReport>;
    pub fn transaction_persistent_gc(&mut self,
        config: TransactionPersistentGcConfig) -> Result<TransactionPersistentGcReport>;
    pub fn set_transaction_persistent_gc_schedule(&mut self,
        config: Option<TransactionPersistentGcSchedule>) -> Result<()>;
    pub fn request_transaction_persistent_gc(&mut self) -> Result<()>;
    pub fn transaction_persistent_gc_status(&self) -> TransactionPersistentGcStatus;
    pub fn poll_transaction_persistent_gc(&mut self) -> Result<TransactionPersistentGcStatus>;
}
```

### Storage contract

- Call before any instance exists in the Store. Otherwise: `"transaction
  storage must be configured before creating instances"`. A second call fails
  with `"transaction storage is already configured"`.
- The `Config` must set `retain_wasm_bytecode(true)`. The exact module bytes
  are written to a `<log_path>.module` manifest and checked on open
  (`"persistent module fingerprint mismatch"`).
- `tx_log_blocks` is the log capacity in 512 KiB blocks. It must be nonzero
  and the log does not grow. `create` never overwrites existing files.
  `open` never falls back to creating.
- Paths must be distinct regular files, not symlinks, with existing parent
  directories.
- Rejected modules: cross-engine modules, transactional tables, imported
  `tglobal`s, and persistent roots that are not transactional object
  references (`reopen.rs:84-121`). Optane and CXL backends also reject
  modules that contain a `tmemory`.
- The checked recovery contract covers `pglobal` object roots only. The file
  backend accepts `tmemory` modules, but persistent linear memory is not
  covered by this API (doc comment at `store.rs:1031-1033`). The Rust
  file-backed tests use the test-only helpers
  `wasmtime::_internal::transaction_persistence::{create,open}_file_backed_storage_for_test`
  (`crates/wasmtime/src/lib.rs:628-647`).
- A Store with no storage call runs transactions on volatile, process-local
  storage.
- One module instance per Store. The caller must give the Store exclusive
  access to the files. If setup fails after preflight, discard the Store.
- Instantiation with `Instance::new` or `Linker::instantiate` binds recovered
  roots before `start` and derives the function-identity namespace from the
  module fingerprint. An explicit `TransactionModuleNamespace` is only for
  lower-level embeddings, such as the volatile Kotlin reference profile.

### Calling, aborts, conflicts, retries

- **Entry.** `instance.get_typed_func::<P, R>(&mut store, "name")?.call(&mut
  store, args)`. Calling an exported tfunc starts a transaction. Normal return
  commits it before `call` returns.
- **Abort.** An uncaught `tfail`, including Rust `abort(code)`, returns
  `Err` with the message `uncaught transaction failure with code {code}`.
  Staged state and new allocations are discarded. The error is a formatted
  `wasmtime::Error`, not a typed variant, so hosts match on the text
  (`tests/transaction_rust_toolset.rs:271-285`).
- **Trap.** A trap aborts the transaction and returns the trap as usual.
- **Conflict.** Under concurrency the call returns `Err` whose text contains
  one of `transaction read conflict`, `transaction write conflict`,
  `transaction conflict would wait`, `transaction was conflict-aborted` or
  `transaction MVCC certification conflict`
  (`tests/transaction_rust_toolset.rs:512-523`). The runtime does not retry.
  The caller retries, usually with backoff, as the lanes test does
  (`:597-623`).
- **Poisoned publication.** After an uncertain commit publication, every
  entry fails with `transaction publication requires recovery; discard the
  Store before entering Wasm` (`func.rs:1731-1734`).
- **Kotlin exports** usually catch the abort inside the guest, because Wasm
  exports cannot throw to the host. The examples return a sentinel
  (`Long.MIN_VALUE`) and expose `lastAbortCode()`.

### GC calls

- `transaction_gc()` collects unreachable volatile transactional objects. It
  is deferred (an empty report) while Wasm frames or a transaction are live.
- `transaction_persistent_gc(config)` advances persistent collection at a
  quiescent boundary. It needs checked file storage and exactly one
  participating Store. Use `transactions_allowed` in the report to decide
  whether application calls may run next.
- The schedule APIs run collection automatically between outer calls. No
  background thread is used. The schedule is process-local, so re-enable it
  after reopening.

### Worked example (host side)

From `examples/transaction_storage.rs`:

```rust
let mut config = Config::new();
config.wasm_gc(true).retain_wasm_bytecode(true);
let engine = Engine::new(&config)?;
let module = Module::new(&engine, include_str!("transaction_storage.wat"))?;
let mut store = Store::new(&engine, ());
if create {
    store.create_transaction_storage(&module, dir.join("bank.memory"), dir.join("bank.log"), 64)?;
} else {
    store.open_transaction_storage(&module, dir.join("bank.memory"), dir.join("bank.log"))?;
}
let instance = Instance::new(&mut store, &module, &[])?;
let committed = instance.get_typed_func::<i64, i64>(&mut store, "withdraw")?.call(&mut store, 25)?;
```

Run it with `cargo run --features transaction --example transaction_storage --
create <dir>` and then `-- open <dir>`.

Engine features by guest:

- Rust guests: bulk memory, GC, reference types, function references and tail
  calls (`tests/transaction_rust_toolset.rs:74-83`).
- Kotlin guests: the same plus exceptions, and WASI preview 1 linked. After
  instantiation, call `_start` and then `__txn_global_initialize_<n>`
  (`tests/transaction_kotlin_apps.rs:97-138`).

### Tests

`tests/transaction_storage.rs`, `tests/transaction_reopen.rs`,
`tests/transaction_globals.rs`, `tests/transaction_gc.rs`,
`tests/transaction_reference_boundaries.rs` and
`tests/transaction_persistence_wast.rs`. The proposal WAST corpus runs with
`WASMTIME_TEST_TRANSACTION_WAST=1 cargo test --test wast`. Its status is in
`docs/shisoft/transactional-wasm-wast-ledger.md`.

---

## 5.7 Adding a language toolchain

Both toolchains follow the same pattern. A new language should too.

1. **Mark in source, lower in a post-pass.** Expose transaction boundaries as
   imports from a reserved module. Rust uses `twasm_intrinsics`, Kotlin uses
   `twasm.transaction`, `twasm.root.*` and `twasm.global.initialized`. The
   rewriter must remove every such import and must reject unknown names.
2. **Choose the state model.** Linear-memory languages use `tmemory` with a
   tagged-pointer split (Rust). GC languages use `tstruct`/`tarray` plus
   `pglobal` roots (Kotlin). Only `pglobal` object roots are covered by checked
   recovery today.
3. **Emit tfuncs and `tcall`s only where the validator allows them.** `call`
   cannot target a tfunc. Ordinary code may `tcall`, which starts a
   transaction. `tblock` handlers are mandatory in binary.
4. **Reuse the encoder and validator.** Build on the fork's `wasm-encoder` and
   `wasmparser` (`Instruction::TCall`, `TBlock`, `TFail`, `TGlobalGet`, and so
   on). Validate the output before writing it. `twasm-kotlin check` does this.
5. **Report.** Emit a JSON report like `RewriteReport` so tests can assert the
   shape.
6. **Test.** Add WAT-level rewriter tests under
   `crates/transaction-tools/tests/`. Add an end-to-end test in
   `tests/transaction_<lang>_*.rs` that builds an example, commits, aborts,
   reopens and checks the abort codes. The Kotlin `accounts` and `kv` examples
   mirror the Rust ones for this purpose.

---

## 5.8 Known limits (summary)

| Area | Limit |
| --- | --- |
| Wasm | `0xFA` and the type bytes are provisional, branch-local allocations. Exceptions inside transactions are not designed (`MVP.md:378-410`). |
| Rust SDK | The allocator is append-only: dealloc is a no-op. It does not grow `tmemory`, and allocation past the end traps. Chunk claims serialise on one cursor. An aborted claim can leave two workers sharing a chunk, which under MVCC can cause long retry streaks (fix in progress via the chunk-hint intrinsics). |
| Rust SDK | Static-root layout is part of the persistence ABI and there is no migration. Images written before pointer tagging are incompatible. |
| Rust rewriter | One unshared 32-bit memory, at most 2 GiB. Indirect calls and `call_ref` from tfuncs reach ordinary originals, so a persistent pointer argument traps or is rejected. Volatile accesses in tfuncs still pay a dispatch check. No persistent pointer may be passed to a host import. |
| Kotlin | No Binaryen-optimised input, no exception handling in blocks, no early return or branch out of blocks, no scalar roots, partly manual metadata, single-subproject Gradle layout. |
| Host | One instance per Store. Exact module bytes on reopen. Fixed log size. No schema migration. No cross-process locking. Abort and conflict errors are strings, not typed. No automatic retry. |

## Open questions

1. **Transaction depth after an abort.** `TRANSACTION_DEPTH` (`alloc.rs:80`)
   is ordinary memory, decremented by the guard's `Drop`. A `tfail` or trap
   leaves the tfunc without running `Drop`. I found no code that resets the
   counter, and no test that allocates outside a transaction after an abort.
   Whether later non-transactional allocations then take the persistent path
   is unverified.
2. **Who reads `twasm.persist`?** `#[derive(Persist)]` emits the section and
   `twasm-rust inspect` decodes it. I found no consumer in the rewriter or in
   the runtime.
3. **`ttry` in the toolchains.** The validator and Cranelift implement `ttry`.
   Neither rewriter emits it, and its runtime contract is only described in
   `MVP.md:900-909` and the WAST ledger.
4. **Persistent `tmemory` through the public API.** Public
   `create_transaction_storage` accepts `tmemory` modules on the file backend,
   but its doc comment excludes linear memory from the recovery contract.
   Rust recovery is tested only through the `_internal` helpers. Is a public
   path planned?
5. **Rules for plain memory in tfuncs.** The MVP forbids access to mutable
   non-transactional state in transactional code (`MVP.md:323-328`). The Rust
   rewriter emits plain loads and stores in tfuncs (the dispatch branch), and
   these validate and run. Which validator rule applies in this fork is not
   documented.
6. **Final ABI of the chunk-hint intrinsics.** The names and signatures above
   come from an uncommitted worktree and may change before merge.
