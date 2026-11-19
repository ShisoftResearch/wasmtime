> Part of the [component interface manual](00-overview.md). Describes commit `51100ce5e6`; passages marked **changing** are affected by the freeze changes listed in the overview (0.5).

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
| Undo or Redo logging + MVCC | **Accepted.** Undo (6a): snapshots read old versions of in-place objects from the pre-image store. Redo (6b): committed images wait in the store until no snapshot needs the installed base; the store answers every version it holds, the base too (read from the home under its shard lock). | `components/compatibility.rs`, rule 1; `in_place_mvcc_tests`, `in_place_mvcc_redo_tests` |
| Undo or Redo + `OptimisticValidation` or `TimestampOrdering` | Rejected. Single-version: these policies read object bytes without excluding a committer (`READS_EXCLUDE_COMMITTER`), so a read could see a home mid-commit. MVCC: they do not hold write ownership through publish (`HOLDS_WRITES_THROUGH_PUBLISH`), which the stamp order (R10) relies on. | `components/compatibility.rs`, rule 3 |
| Undo or Redo + `LockBased`, `NoWaitAbort`, `StrictTwoPhaseLocking`, `WoundWait`, `WaitDie` | Accepted. | `components/compatibility/tests.rs` (`in_place_schemes_reject_unsupported_components`) |
| Undo or Redo + persistent offsets | Rejected (not CC/visibility, listed for completeness). Every collector is accepted; Reference is only the default. | `components/compatibility.rs`, rule 2 |
| Zero logging | Accepts every combination. | `components/compatibility.rs` |
| Strict 2PL, single-version | No certification authority is compiled. | `cfg` gates in `concurrency/mod.rs:3-7`, `state.rs:1811-1814`, `libcalls.rs:1352-1356` |

`compatibility::validate` runs when persistent storage is configured, created or reopened (`components.rs`, `reopen.rs`).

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
