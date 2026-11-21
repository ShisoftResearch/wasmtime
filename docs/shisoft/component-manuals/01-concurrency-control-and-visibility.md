> Part of the [component interface manual](00-overview.md). Describes commit `9da5ed8d16`.

# 1. Concurrency control and visibility

Paths without a prefix are relative to `crates/wasmtime/src/runtime/transaction/`.
Paths that start with `crates/`, `scripts/`, `tests/` or `docs/` are relative to the repository root.

This section covers two build-time components:

- **Concurrency control (CC).** It decides whether a transaction may read or write a granule. It also decides what happens on a conflict.
- **Visibility.** It decides which version of a granule a transaction reads. The choices are single-version and MVCC.

Both components are chosen by Cargo features. They are not runtime switches. A configuration can only *require* the compiled choice. It cannot change it.

---

## 1.1 Shared vocabulary

### `GranuleId` — the unit of conflict

`granule.rs`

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

- A `TMemory` granule is 64 bytes (`TMEMORY_GRANULE_SHIFT = 6`, `granule.rs`).
- A `TTable` granule is 16 elements (`TTABLE_GRANULE_SIZE`, `granule.rs`).
- Persistent objects use one `Object` key for the whole object. The durable log still separates struct and array record domains (`granule.rs`).
- `Ord` is implemented by hand (`granule.rs`). Variants are ordered by `domain_order()` (`granule.rs`), then by their fields. All `BTreeMap`/`BTreeSet` policy state and the certification reservation order depend on this order.
- `granule_hash()` (`concurrency/mod.rs`) mixes the derived `Hash`. Both the lock authority (`region_runtime/lock_authority.rs`) and the certification authority (`concurrency/optimistic_certification.rs`) shard on its top 6 bits (64 shards).

### `TransactionId` as timestamp

`concurrency/mod.rs`

```rust
type TransactionTimestamp = TransactionId;
fn timestamp_for_transaction(transaction: TransactionId) -> TransactionTimestamp;
fn is_older(requester: TransactionId, owner: TransactionId) -> bool;   // requester < owner
fn is_younger(requester: TransactionId, owner: TransactionId) -> bool; // requester > owner
```

Ids come from a monotonic counter; in the shared region runtime it starts at 10 001 (`allocate_transaction_id`, `region_runtime.rs`). A smaller id is an older transaction. The waiting policies use a separate priority timestamp, `TransactionTimestamps` (`concurrency/mod.rs`): a first attempt's timestamp is its id, and an attempt that aborted on a conflict restarts with its original timestamp (`TransactionState::note_conflict_restart`), so it ages until it is the oldest. One registry is shared by every shard of a concurrency-control domain.

### `TransactionConflictAction`

`concurrency/mod.rs`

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
| `AbortOther(t)` | Access granted. The policy has already released `t`'s policy state ("wounded" it). | Marks `t` conflict-aborted in every shard (`region_runtime.rs`). Refreshes the caller's read version (`state.rs`). `t` fails at its next terminal step with `"transaction was conflict-aborted by another transaction"` (`state.rs`). |
| `WouldWait(owner)` | Access not granted. The policy would block on `owner`. | With a waiting policy (`WAITS`: wait-die, wound-wait) on a shared runtime, `TransactionState::acquire_granule_authority_waiting` (`state.rs`) blocks in `TransactionRegionRuntime::wait_for_conflict_holder` until a release, wound or end of a terminal commit bumps the release epoch, then retries (safety timeout 30 s, `CONFLICT_WAIT_TIMEOUT`). A waiter that shares its thread with another live transaction aborts instead. Otherwise `handle_conflict_action` (`state.rs`) turns it into the error `"transaction conflict would wait for transaction N"`. Design: `docs/shisoft/2026-11-18-textbook-wait-die-wound-wait.md`. |

A refusal is not an action. It is an `Err` whose message starts with `"transaction read conflict"` or `"transaction write conflict"`.

---

## 1.2 Interface: `ConcurrencyControl`

### Purpose

The per-granule admission and validation policy. It owns no data values. It only tracks owners, readers, recorded versions and timestamps.

### Files and key types

| Item | Location |
| --- | --- |
| Trait | `concurrency/mod.rs` |
| Selected type alias `SelectedConcurrencyControl` | `concurrency/mod.rs` |
| Facade `ConcurrencyControlState` | `concurrency/mod.rs` |
| Commit certification authority | `concurrency/optimistic_certification.rs` |
| Seven policies | `concurrency/{lock_based,no_wait_abort,optimistic_validation,strict_2pl,timestamp_ordering,wait_die,wound_wait}.rs` |
| Sharded host of the policy (shared runtime) | `region_runtime/lock_authority.rs`, `region_runtime.rs` |
| Callers | `state.rs` (acquire), `state.rs` (commit), `crates/wasmtime/src/runtime/vm/libcalls.rs` (commit libcalls) |

### Methods

```rust
pub(crate) trait ConcurrencyControl {
    // Facts (stated per policy, mirrored on `TransactionConcurrencyPolicy`,
    // checked by const asserts in `concurrency/mod.rs`):
    const KIND: TransactionConcurrencyPolicy;
    const WAITS: bool;                        // derived: wait-die, wound-wait
    const READS_EXCLUDE_COMMITTER: bool;      // read locks / ownership exclude a committer
    const CERTIFIES_COMMITS: bool;            // single-version commits take a certification permit (all but strict 2PL)
    const HOLDS_WRITES_THROUGH_PUBLISH: bool; // default READS_EXCLUDE_COMMITTER || CERTIFIES_COMMITS:
                                              // the write set is held exclusively (write locks or the
                                              // certification permit) until after publish
    const VALIDATES_READ_VERSIONS: bool;      // default !READS_EXCLUDE_COMMITTER
    const READS_REFUSE_OLDER_WRITERS: bool;   // default false; timestamp ordering: a read raises the
                                              // granule's read timestamp and an older writer is refused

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
    fn conflicting_holders(&self, transaction: TransactionId, granule: GranuleId,
        is_write: bool) -> Vec<TransactionId>;            // default: the foreign owner
    fn attach_transaction_timestamps(&mut self, timestamps: Arc<TransactionTimestamps>); // default: ignore
    fn read_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId>;
    fn write_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId>;
    fn commit_transaction_result(&mut self, _transaction: TransactionId) -> Result<()>; // default: Ok
    // #[cfg(test)] hooks: remove_owner_for_granule_for_test, remove_write_version_for_test,
    // committed_transactions_for_test, fail_commit_transaction_once_for_test
}
```

Who reads the facts: `READS_EXCLUDE_COMMITTER` and `HOLDS_WRITES_THROUGH_PUBLISH` feed compatibility rule 3 (in-place homes), and `READS_EXCLUDE_COMMITTER` with the version store's `VALIDATES_CURRENT_READS` derives `VALIDATED_HOME_READS` (`version_store.rs`: single-version reads of in-place homes go through the store's validated read, M06 6.4); `CERTIFIES_COMMITS` decides single-version certification (1.3); `VALIDATES_READ_VERSIONS` makes every granule's version, linear memory included, come from the shared counter (below); `WAITS` enables blocking on `WouldWait` and timestamp carry-over; `READS_REFUSE_OLDER_WRITERS` states the writer-starvation limit of timestamp ordering (1.11 item 12) and is read only by tests, which space their reader loops by it. Derived with the visibility in `concurrency/mod.rs`: `SINGLE_VERSION_CERTIFICATION = !MULTIVERSION && CERTIFIES_COMMITS` and `CERTIFICATION_AUTHORITY = MULTIVERSION || CERTIFIES_COMMITS`, each pinned by a const assert to the feature expression it replaced.

Contracts, as the seven implementations and their callers use them:

| Method | Inputs / outputs | Contract |
| --- | --- | --- |
| `acquire_granule_read` | Requester, granule, the granule's current version. Returns an action or a conflict error. | Called on first read of a granule in the transaction (single-version), or on reads of unversioned granules (MVCC). Must be idempotent for repeat calls with the same version. If a version is already recorded for `(transaction, granule)` and differs, it must fail with a read-version-mismatch error. Must not record state when it returns `WouldWait` or an error. |
| `acquire_granule_write` | Same. | Called before the first write. Must fail if the transaction recorded a different read version for this granule. On success the policy must be able to answer `validate_write` for this pair. |
| `validate_read` | Same, read-only. | Called at commit for each read granule. Fails if another transaction owns the granule (owner-based policies) or the recorded read version differs from `current_version`. A granule with no recorded version passes. |
| `validate_write` | Same, read-only. | Called at commit for each written granule. Owner-based policies require ownership. Ownerless policies require the recorded write version to equal `current_version`. |
| `refresh_read_version` | No result. | Overwrites an *existing* recorded read version. Never creates one. Called after a wound so the requester's record matches the version after the victim's cleanup. |
| `release_transaction[_result]` | — | Drops every owner, reader and version entry of the transaction. Called on commit, abort and wound. Must be idempotent. |
| `owner_for_granule` | Current exclusive owner, if any. | Ownerless policies return `None`. The shared runtime uses this to take a one-shard fast path when there is no foreign owner (`region_runtime.rs`). |
| `read_/write_granules_for_transaction` | Footprint. | Used by the local (non-shared) path. The shared runtime keeps footprints in `TransactionState::read_granules`/`write_granules` instead, because each shard has its own policy instance. |
| `commit_transaction_result` | — | Called once per touched shard after the commit is applied (`region_runtime.rs`, `state.rs`). Only `TimestampOrdering` uses it. |

All conflict errors are created with `bail!(kind.message())`. Each policy has a private `*ConflictKind` enum with a test alias (for example `concurrency/lock_based.rs`).

### Where `current_version` comes from

The caller computes it. The policy never reads storage.

1. The libcall computes a backend version (`crates/wasmtime/src/runtime/vm/libcalls.rs`, `current_granule_version`):
   - `TMemory`: the tmemory sidecar's per-granule version.
   - `Object` / `VolatileObject`: `TransactionState::current_object_version_for_granule` (`state.rs`). With a shared runtime this is the shared semantic write version. Under MVCC, persistent objects use the directory version instead (`region_runtime.rs`).
   - All other kinds: `TransactionState::versioned_granule_version` (`state.rs`).
2. `TransactionState::current_version_for_granule` (`state.rs`) may replace it:
   - Under `SINGLE_VERSION_CERTIFICATION` with a shared runtime: use the shared `granule_versions` map (`region_runtime.rs`) for every granule except `TMemory`; for `TMemory` too when the policy `VALIDATES_READ_VERSIONS` (its reads do not exclude a committer, so only the version comparison at commit finds one) or storage is shared file-backed.
   - Otherwise, kinds that pass `granule_uses_transaction_state_version` (`mod.rs`: memory size, globals, tables, table size, data, elem) use the state or shared-runtime version map. Other kinds keep the backend version.
3. Versions advance by `bump_versioned_granules` (`state.rs`, shared form `region_runtime.rs`). It runs over a commit's or a conflict-aborted transaction's write set. The shared form locks all affected shards and adds 1 to each version.

### `ConcurrencyControlState` (the facade)

`concurrency/mod.rs`

```rust
pub(crate) struct ConcurrencyControlStateG<C> {
    policy: C,
    timestamps: Arc<TransactionTimestamps>,
    commit_certification: Arc<OptimisticCertificationAuthority>, // every build
}
pub(crate) type ConcurrencyControlState = ConcurrencyControlStateG<SelectedConcurrencyControl>;
impl<C: ConcurrencyControl + Default> Default for ConcurrencyControlStateG<C>;
impl ConcurrencyControlState {
    pub(crate) fn for_config(policy: TransactionConcurrencyPolicy) -> Result<Self>;
    pub(crate) fn sharing_certification(&self) -> Self;
    pub(crate) fn acquire_optimistic_certification(&self, transaction: TransactionId,
        reads: &BTreeSet<GranuleId>, writes: &BTreeSet<GranuleId>)
        -> Result<OptimisticCertificationPermit>;
    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn acquire_mvcc_granule_write(..) -> Result<TransactionConflictAction>;
    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn acquire_mvcc_certification(..) -> Result<MvccCertificationPermit>;
}
```

- The transaction state holds `ConcurrencyControlStateG<K::ConcurrencyControl>`
  of its component bundle (M00 0.1.1); the facade's methods are those of the
  selected policy's domain, and the region runtime's lock authority uses the
  alias.
- `for_config` calls `ensure_compiled_for_build` and returns the default state.
- `sharing_certification` returns an empty policy that shares the same certification authority. The lock authority builds its 64 granule shards this way (`region_runtime/lock_authority.rs`). So policy state is **per shard**, and certification is **per runtime**.
- The facade also implements the trait by delegation (`concurrency/mod.rs`).
- `acquire_mvcc_granule_write` currently calls the same `acquire_granule_write` as the single-version path.

---

## 1.3 Commit certification authority

`concurrency/optimistic_certification.rs`

### Purpose

It makes "validate, then apply" atomic for overlapping commits. Without it, an ownerless policy could validate two commits that each invalidate the other. It is a sharded table of reader/writer latches, held only during commit.

### Types and methods

```rust
pub(crate) enum CertificationMode { Shared, Exclusive }
pub(crate) struct OptimisticCertificationAuthority { shards: [Shard; 64], .. }
impl OptimisticCertificationAuthority {
    pub(crate) fn acquire(self: &Arc<Self>, transaction: TransactionId,
        reads: &BTreeSet<GranuleId>, writes: &BTreeSet<GranuleId>)
        -> Result<OptimisticCertificationPermit>;
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn quarantine_for_recovery(&self) -> Result<()>;
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn reset_after_validated_recovery(&self) -> Result<()>;
}
pub(crate) struct OptimisticCertificationPermit { .. }
impl Drop for OptimisticCertificationPermit { .. }
```

`acquire` contract:

- Reads become `Shared` latches. Writes become `Exclusive` latches. A write subsumes a read of the same granule (`sorted_reservations`).
- Reservations are sorted by shard (`sharded_reservations`). Shards are locked in ascending order.
- All or nothing. If every latch is compatible, it reserves all of them and returns a permit.
- If one shard blocks, it releases the others, keeps the blocking shard, rechecks, and then waits on that shard's `Condvar`. After waking it starts over. **This is the only blocking wait in the CC layer.**
- Errors: lock poisoning; and, in address-offset builds, `"optimistic certification recovery required"` after `quarantine_for_recovery`.
- Dropping the permit releases latches one shard at a time and notifies waiters only if the shard's waiter count is nonzero.

Wait time is recorded under the `w_cc_certify` and `w_cc_certify_release` wait timers.

### Who uses it

| Build | Certification at commit |
| --- | --- |
| Single-version, `CERTIFIES_COMMITS` (every policy but strict 2PL) | `TransactionState::acquire_single_version_certification` (`state.rs`), which returns `None` when `SINGLE_VERSION_CERTIFICATION` is false, around read/write validation and apply (`state.rs`, `crates/wasmtime/src/runtime/vm/libcalls.rs`). |
| Single-version, strict 2PL | None. The held 2PL locks already exclude conflicting commits. The authority is compiled but unused. |
| MVCC, any policy | `acquire_active_mvcc_certification` (`state.rs`, shared form `region_runtime.rs`). After latching, each granule in `reads ∪ writes` must have `latest_committed_timestamp(granule) <= snapshot`. Otherwise `"transaction MVCC certification conflict on …"`. |

---

## 1.4 The seven policies

### Selection

Exactly one policy is compiled.

- Cargo features: `crates/wasmtime/Cargo.toml` (`transaction-cc-lockbased`, `-nowait-abort`, `-optimistic-validation`, `-strict-2pl`, `-timestamp-ordering`, `-wait-die`, `-wound-wait`). Each enables `transaction`.
- `transaction-cc-lockbased` is in the default feature set (`crates/wasmtime/Cargo.toml`). To pick another policy you need `--no-default-features` plus the other features you need (see `docs/shisoft/2026-11-10-wasmtime-component-modules.md`).
- `crates/wasmtime/build.rs` (`check_transaction_component_selection`): the build fails when two CC features are on ("select exactly one transaction concurrency-control feature") or when `transaction` is on and no CC feature is ("transaction requires one transaction concurrency-control feature").
- `concurrency/mod.rs` compiles only the selected module. `lock_based.rs` is also compiled when `transaction` is off.
- `TransactionConcurrencyPolicy` (`config.rs`, public as `wasmtime::TransactionConcurrencyPolicy`) names the policies. `default_for_build()` (`config.rs`) returns the compiled one. `ensure_compiled_for_build()` (`config.rs`) fails with "transaction concurrency-control policy X is not compiled into this build; selected policy is Y".
- Checks run in `TransactionConfig::set_concurrency_control` (`config.rs`), `ConcurrencyControlState::for_config`, and `TransactionBuildComponents::validate` (`components.rs`), which `Store::configure_transaction_components` calls through `TransactionComponentConfig::validate` (`components.rs`, `crates/wasmtime/src/runtime/store.rs`).

### Behaviour

| Policy (file) | State kept | Read rule | Write rule | Conflict outcome | Blocks? |
| --- | --- | --- | --- | --- | --- |
| `LockBased` (`lock_based.rs`) | `owners: granule→tx`, `read_versions: (tx,granule)→u64` | Foreign owner: if requester is older, wound the owner (`AbortOther`); else fail. Record version. | Same resolution, then become owner. | Older wins by wounding; younger fails. | No |
| `NoWaitAbort` (`no_wait_abort.rs`) | `owners`, `read_versions` | Any foreign owner → fail. | Any foreign owner → fail. | Requester always fails. | No |
| `StrictTwoPhaseLocking` (`strict_2pl.rs`) | `readers: granule→{tx}`, `writers: granule→tx`, `read_versions` | Foreign writer → fail. Add to readers. | Foreign writer → fail. Any other reader → fail (`WriteReadLockedByOther`). Upgrade only for the sole reader. | Requester fails (no-wait 2PL). | No |
| `WoundWait` (`wound_wait.rs`) | shared read and exclusive write locks (`LockTable`, `lock_table.rs`), read versions | Requester older than a conflicting holder wounds it (`AbortOther`); younger → `WouldWait`. | Same, against the writer and every reader. | Older wins; younger waits. | Yes (`WAITS`) |
| `WaitDie` (`wait_die.rs`) | `LockTable`, read versions | Requester older than every conflicting holder → `WouldWait`; younger → fail ("dies", restarts with its timestamp). | Same. | Older waits; younger dies. | Yes (`WAITS`) |
| `OptimisticValidation` (`optimistic_validation.rs`) | `read_versions`, `write_versions` | Record version; mismatch with own record → fail. | Record version; mismatch → fail. No owner. | Detected at commit by version validation under certification latches. | Only at certification |
| `TimestampOrdering` (`timestamp_ordering.rs`) | `read_timestamps: granule→ts`, `write_timestamps: granule→ts`, `read_versions`, `write_versions` | Fail if `ts < write_ts(g)`. Raise `read_ts(g)` to `max`. Record version. | Fail if `ts < read_ts(g)` or `ts < write_ts(g)`. Record version. No owner. | Requester fails. `write_ts` advances only in `commit_transaction_result`. | Only at certification |

Notes on the table:

- Every policy except the two ownerless ones (`OptimisticValidation`, `TimestampOrdering`) validates at commit that it still owns its writes. All policies validate recorded read versions at commit.
- `LockBased` keeps owners only and never waits: an older requester wounds the younger owner, a younger one fails. Wound-wait instead waits when younger and holds read locks.
- In the shared runtime an older requester never wounds an owner that has started its terminal commit. `check_terminal_owner_conflict` (`region_runtime.rs`) fails the requester instead. Ownerless policies return `Continue` in that case (test `shared_region_runtime_terminal_owner_cannot_be_preempted`, `tests.rs`).

### How conflicts surface

| Where | What the guest or host sees |
| --- | --- |
| Structured commit (`transaction_commit_structured`, `crates/wasmtime/src/runtime/vm/libcalls.rs`) | The transaction is aborted. The builtin returns `1` instead of `0`. |
| `tref.cast_read` / `tref.cast_write` (`libcalls.rs`) | The transaction is aborted and a structured failure is set (`fail_allocated_objects`, code 0). Later `ttry`/`tfunc` entry builtins see `structured_failure_pending()` and return `2` (`libcalls.rs`). Guests read the code with `transaction_failure_code`. |
| Other transactional accesses (for example `transaction_tmemory_load`, `libcalls.rs`; `transaction_tglobal_get`) | `abort_active_transaction_on_error` (`libcalls.rs`) aborts the transaction. The error propagates as a trap. |
| Host boundary | A structured failure still pending when Wasm returns becomes the error `"uncaught transaction failure with code N"` (`crates/wasmtime/src/runtime/func.rs`). |

Classification is by message text. `transaction_error_is_conflict` (`mod.rs`) matches `"transaction read conflict"`, `"transaction write conflict"`, `"transaction conflict would wait"`, `"transaction was conflict-aborted"` and `"transaction MVCC certification conflict"`. It returns false if any cause contains `"failed to abort"`.

**The runtime never retries.** Retry belongs to the guest (re-enter the transaction after commit returns 1 or after a structured failure) or to the host.

---

## 1.5 Interface: `Visibility`

### Purpose

It chooses the value a transactional read returns. Single-version returns the current value. MVCC returns the newest version committed at or before the transaction's snapshot.

### Files and key types

| Item | Location |
| --- | --- |
| Trait | `visibility.rs` |
| `CommitTimestamp = u64`, `BASELINE_TIMESTAMP = 0` | `visibility.rs` |
| `SelectedVisibility`, `SelectedVisibilitySnapshot` | `visibility.rs` |
| `VisibilityReadContext { visibility, snapshot }` | `visibility.rs` |
| `SingleVersionVisibility` | `visibility/single_version.rs`, impl |
| `MvccVisibility(Arc<MvccRuntime>)` | `mvcc/visibility.rs`, impl |
| `TransactionVisibilityMode { SingleVersion, Mvcc }` (public) | `components.rs` |

### Methods

```rust
pub(crate) trait Visibility: Clone + core::fmt::Debug + Default {
    const KIND: TransactionVisibilityMode;
    const MULTIVERSION: bool;                 // derived: KIND == Mvcc (rules 1 and 3)
    const READ_WITNESSES: bool;               // derived: !MULTIVERSION (lock authority epochs)
    type Snapshot: core::fmt::Debug;
    type State<A: Addressing>: VisibilityState; // SingleVersionState (zero-sized) | MvccState<A>
    type ReadBackoff: ReadBackoff;              // bool | NoReadBackoff (zero-sized)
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

    // Home version store (M06), single-version defaults:
    fn home_version_snapshot_pin(&self) -> Option<Arc<dyn SnapshotPinSource>>;  // None
    fn attach_home_version_store(&self, store: Arc<HomeVersionStore>) -> Result<()>; // no-op
    fn release_collapsed_home_chains(&self, store: &HomeVersionStore) -> usize;  // release all
    // Persistent GC beside snapshots (step 7, `gc_step.rs`), full-barrier defaults:
    fn gc_cut_timestamp(&self) -> Result<CommitTimestamp>;                      // BASELINE_TIMESTAMP
    fn gc_need_met(&self, need: GcVisibilityNeed) -> Result<bool>;              // true
    fn forget_collected_object(&self, object: ObjectId) -> Result<()>;           // no-op
    fn note_gc_trace_slices(&self, slices: u64);                                 // no-op
}
```

Shared code reads `MULTIVERSION` (`state.rs` granule acquisition and read
validation, `vm/libcalls.rs` published table writes and the tmemory access
snapshot `collect_tmemory_snapshot`: current bytes with their versions
registered, or the bytes visible at the snapshot) and calls the
visibility's hooks instead of naming a visibility:

- `READ_WITNESSES` (`!MULTIVERSION`): held lock-authority shards advance a
  witness epoch and terminal commits a generation, so a table-mutator read
  outside the lock can be revalidated (`region_runtime/lock_authority.rs`).
  MVCC builds keep the epochs unused. The witness capture and check
  (`region_runtime/atomic_read_witness.rs`) exist in every build; the capture
  certifies nothing unless `READ_WITNESSES`, and the table record cache and
  the offset direct reads (`state/table_mutator.rs`, `state/direct_chain_read.rs`)
  capture, revalidate and back off only under it. The table mutator's
  `backoff` flag and a suspended workspace's copy of it have type
  `ReadBackoff`: `bool` for single-version, the zero-sized `NoReadBackoff`
  (`mvcc/visibility.rs`, `is_set` always false) under MVCC, so MVCC builds
  carry no flag. A const assert ties `READ_WITNESSES` to a non-zero size.
- `MULTIVERSION` also selects the snapshot of an offset direct read
  (`direct_read_snapshot`, `u64::MAX` for single-version), the visible-history
  fallback of a direct read, the table cache's active-read check, and whether
  a GC install bumps single-version granule versions (`region_runtime.rs`).
- `State<A>`: what only this visibility keeps for a transaction, the field
  `visibility_state` of the state and of each suspended workspace
  (`VisibilityStateOf<K>`). Single-version keeps nothing:
  `SingleVersionState` (`visibility/single_version.rs`) is zero-sized, its
  hooks constant (a const assert checks the size). MVCC keeps
  `MvccState<A>` (`state/mvcc_commit.rs`): the terminal commit that outlives
  the call that began it (`terminal_commit: Option<MvccTerminalCommitState<A>>`)
  and, in unit tests, the benchmark's terminal commit and its Store-level
  counter. Shared code calls the `VisibilityState` hooks instead of naming
  the fields: `terminal_commit_pending` (the unwind boundary keeps such a
  workspace, `state/unwind.rs`), `ensure_no_terminal_commit`
  (`ensure_active`), and `take_workspace` / `install_workspace` (suspend and
  resume move the workspace part; Store-level parts stay).
- `CommitDriver` (`vm/libcalls.rs`, implemented for `SelectedVisibility` in
  `vm/libcalls/single_version_commit.rs` and `vm/libcalls/mvcc_commit.rs`):
  `commit` runs `transaction.commit`; `terminal_commit_pending` (default
  false) and `finish_terminal_commit` let entry points complete an MVCC
  terminal commit still in flight.

The visibility trait covers reads, snapshots, the version store's pins and GC
admission. The MVCC commit side (prepare, certification, publish) is a
build-time driver in `vm/libcalls.rs` and `state.rs`, not a hook of this
trait: recorded future work (a commit-driver interface).

| Method | Contract |
| --- | --- |
| `begin_snapshot` | Called at transaction begin, **before** the id is allocated (`state.rs`). If id allocation fails, the snapshot is finished. MVCC registers the snapshot. It fails if persistent GC holds the MVCC barrier (`"persistent GC is active"`) or, in offset builds, if recovery is required. |
| `snapshot_timestamp` | Associated function. Single-version returns 0. MVCC returns the visible timestamp captured at begin. |
| `finish_snapshot` | Called exactly once at commit or abort. MVCC unregisters the snapshot and then prunes up to 8 chains (`mvcc/visibility.rs`). Pruning errors are ignored. |
| `gc_barrier_available` | Whether the full GC barrier could be taken now: no snapshot open and no commit pending. Single-version: always. MVCC: asks the coordinator. A `GcStep::Quiescent` step that needs the barrier waits instead of failing; the offset moving epoch over in-place homes is skipped for the cycle (`DirectMoveDeferral::Snapshot`, counted as `moving_epochs_skipped_snapshot`; M03 3.4.7). Under a workload whose snapshots never all end that epoch never runs. |
| `read_*` | `current` reads the live value. Single-version always calls it. MVCC calls it only when the granule has no version chain. If a chain exists but has no visible version, typed reads fail (`"MVCC chain has no visible value"`, `mvcc/domains.rs`) and object reads return `None` (`mvcc/domains.rs`). |

`read_*` must not call `current` while holding a lock that `current` needs. MVCC calls `current` under the domains mutex. So `current` must not take the MVCC domains lock.

### Selection

- `transaction-mvcc` (`crates/wasmtime/Cargo.toml`) selects MVCC. Its absence selects single-version. It does not choose a CC policy.
- `visibility.rs`: normal MVCC libraries do not compile `single_version.rs`. MVCC unit-test builds do, to keep its typed-read test.
- `TransactionBuildComponents::compiled().visibility` (`components.rs`) reports the choice. `validate()` rejects a mismatched request.

### Implementations compared

| Aspect | Single-version | MVCC |
| --- | --- | --- |
| Snapshot type | `()` | `SnapshotRegistration` (`mvcc/coordinator.rs`) |
| Reads enter CC? | Yes, every first read (`state.rs`). | Only `VolatileObject`, `TData`, `TElem`. Other reads just join `read_granules` (`state.rs`). |
| Writes enter CC? | Yes. | Yes, via `acquire_mvcc_granule_write` (`state.rs`). |
| Commit check | Policy `validate_read`/`validate_write` under certification latches (or 2PL locks). | Policy `validate_write`; unversioned reads re-validated (`libcalls.rs`); then certification with first-committer-wins on `reads ∪ writes`. |
| Read-only commit | Normal path. | Skips certification and publication (`libcalls.rs`). |
| Extra state | None. | Version chains, coordinator clock, snapshot registry. |

---

## 1.6 What MVCC keeps

### Version chains

- `Version<T> { commit: Arc<CommitRecord>, value: T }` and `VersionChain<T>` (`version_chain.rs`). A chain is a `VecDeque`, newest first.
- `CommitRecord` (`commit_record.rs`) is one atomic `u64`: 0 = pending, `u64::MAX` = aborted, otherwise the commit timestamp. Every version written by one commit shares one record. Publishing the record makes all of them visible at once.
- `read_visible(snapshot)` returns the newest version with `Committed(ts)` and `ts <= snapshot`.
- `MvccDomainState` (`mvcc/domains.rs`) has one table per domain: memories, memory sizes, globals, tables, table sizes, objects. `TData`, `TElem` and `VolatileObject` have no chains.
- A chain is created lazily on first write. `begin_prepare` (`mvcc/domains.rs`) captures the committed predecessor as a baseline version, so older snapshots still see it. `append_prepared_values` appends the pending versions, and removes them all if any step fails.

### Snapshots and the clock

`MvccCoordinator` (`mvcc/coordinator.rs`) holds `CoordinatorState`: `visible_timestamp`, `baseline_timestamp`, `active_snapshots` (timestamp → count), `pending_commits`, `gc_active` and, in offset builds, `reserved_timestamp` and `recovery_required`.

| Operation | Location | Effect |
| --- | --- | --- |
| `begin_snapshot` | | Captures `visible_timestamp`, counts it. |
| `register_pending_commit` | | Counts a pending commit. Fails while GC is active. |
| `reserve_timestamp` (offset builds) | | Reserves `visible + 1` for the durable seal. Other reservations and publications wait. |
| `publish` | | Commits the record at the reserved or next timestamp. Sets `visible_timestamp`. Timestamps are consecutive. |
| `abort` | | Aborts the record. The caller removes its versions with `remove_aborted_commit_versions` (`mvcc/domains.rs`). |
| `pruning_horizon` | | Oldest active snapshot, or `visible_timestamp`. |

`latest_committed_timestamp(granule)` (`mvcc/domains.rs`) returns the newest committed timestamp in the chain, or `baseline_timestamp` if no chain exists. Certification compares it with the snapshot.

### Pruning and rebase

- `prune_versions(budget)` (`mvcc/gc.rs`) visits up to `budget` chains in round-robin over the six tables. `prune_for_horizon` (`version_chain.rs`) keeps all versions newer than the horizon plus one committed predecessor. It keeps pending and aborted versions.
- A full rebase (`prepare_full_rebase`, `mvcc/gc.rs`; `complete_full_rebase`) runs only under the GC barrier. It validates current objects, clears **all** chains and sets `baseline_timestamp = visible_timestamp` (`mvcc/coordinator.rs`).

### Certification

See 1.3. MVCC uses the same `OptimisticCertificationAuthority` (`MvccCertificationAuthority` is a type alias, `concurrency/mod.rs`). It exists even with strict 2PL when MVCC is on.

The reference model is `SerializableMvccModel` (`mvcc/model.rs`, test-only). Its `commit` applies the same rule: any granule in reads or writes newer than the snapshot is a conflict.

---

## 1.7 GC admission per visibility

Both files define `TransactionState::with_persistent_gc_admission(objects, mode, operation)`; exactly one is compiled.

| Step | `state/gc_admission_single_version.rs` | `state/gc_admission_mvcc.rs` |
| --- | --- | --- |
| MVCC admission | None. | `visibility.begin_gc_admission(allow_trace)`, with `allow_trace` for every mode but `GcAdmissionMode::Exclusive`. With no snapshot open and no commit pending it returns the full barrier (`MvccGcAdmission::Full`): new snapshots and commit registrations are refused ("persistent GC is active"). Otherwise, if allowed, a trace admission (`MvccGcAdmission::Trace`): snapshots begin and end, new commit registrations are refused, and each step of the cycle checks its need (`gc_step_admits`, M06 6.6). Exclusive calls still need the full barrier. |
| Shared admission | `begin_persistent_gc_with_policy` (exclusive) or `begin_durable_gc_with_policy`. | Same, after the MVCC admission; declaration order drops it before the MVCC permit. |
| Undo cleanup | `retry_post_commit_linear_undo_retirement()` | Same. |
| MVCC view and rebase | Always `None`. | Full barrier: full rebase (`rebase_mvcc_history`; skipped while a GC E pin is held), then `Some(metadata)` for a `GcMvccMode::MvccCompliant` collector; the store is drained where `DRAINED_AT_FULL_REBASE` (Undo). Trace admission: no rebase, no view (`TransactionState::gc_call_traced`). |

A step that may not run under the trace admission defers the call with its cycle intact; a later call continues.

---

## 1.8 Combination rules

| Combination | Rule | Where |
| --- | --- | --- |
| Two CC features | Compile error. | `config.rs` |
| `transaction` without CC | Compile error. | `config.rs` |
| Requested CC/visibility ≠ compiled | Runtime error at setup. | `components.rs`, `config.rs` |
| Undo or Redo logging + MVCC | **Accepted.** Undo (6a): snapshots read old versions of in-place objects from the pre-image store. Redo (6b): committed images wait in the store until no snapshot needs the installed base; the store answers every version it holds, the base too (read from the home under its shard lock). | `components/compatibility.rs`, rule 1; `in_place_mvcc_tests`, `in_place_mvcc_redo_tests` |
| Undo or Redo + `OptimisticValidation` or `TimestampOrdering` | **Accepted** (item C, 2026-11-20). Single-version: these policies read without excluding a committer (`READS_EXCLUDE_COMMITTER` false), so every read of a mapped home is the version store's validated read (`VALIDATES_CURRENT_READS`, selected by `VALIDATED_HOME_READS`): the newest committed version, an Undo pre-image while a writer is pending, a Redo image not yet installed, or a copy of the home kept only if the shard generation did not move; no home is borrowed. Conflicts are still found by version validation at commit. MVCC: the certification permit holds the write set exclusively from certification through the stamp (`HOLDS_WRITES_THROUGH_PUBLISH`, now derived), so R10 holds. Model `tests/transaction_gc_tla/inplace_occ`. | `components/compatibility.rs`, rule 3; `in_place_occ_tests` |
| Undo or Redo + `LockBased`, `NoWaitAbort`, `StrictTwoPhaseLocking`, `WoundWait`, `WaitDie` | Accepted; home reads keep the unvalidated path (their reads exclude a committer). | `components/compatibility/tests.rs` |
| Undo or Redo + persistent offsets | **Accepted** (design 2026-11-20, phases 1–5; not CC/visibility, listed for completeness): one home record per object, every policy and both visibilities, and the offset moving epoch, which waits for the full barrier (`gc_barrier_available`, below). Every collector is accepted; Reference is only the default. | `components/compatibility.rs`, rule 2 |
| Zero logging | Accepts every combination. | `components/compatibility.rs` |
| Strict 2PL, single-version | No commit takes a certification permit (`CERTIFIES_COMMITS` false); the authority is compiled but unused. | `concurrency/mod.rs` (`SINGLE_VERSION_CERTIFICATION`) |

`compatibility::validate` runs when persistent storage is configured, created or reopened (`components.rs`, `reopen.rs`).

---

## 1.9 Adding a new concurrency-control policy

1. **Feature.** Add `transaction-cc-<name> = ["transaction"]` to `crates/wasmtime/Cargo.toml` next to lines 210-216.
2. **Build guard.** Add the feature to the `CC` list of `check_transaction_component_selection` in `crates/wasmtime/build.rs` (exactly one CC feature).
3. **Config enum.** Add a variant to `TransactionConcurrencyPolicy` (`config.rs`). Add a `#[cfg]` arm to `default_for_build` (`config.rs`) and to its final `not(any(...))` list.
4. **Module.** Create `concurrency/<name>.rs` with a `#[derive(Debug, Default)]` struct that implements `ConcurrencyControl`. Follow the existing pattern: a private `*ConflictKind` enum, `*_typed` functions, `map_conflict_result` with `bail!`.
5. **Error text.** Start every refusal with `"transaction read conflict"` or `"transaction write conflict"`. Otherwise `transaction_error_is_conflict` (`mod.rs`) treats it as a hard failure, not a retryable conflict.
6. **Register.** In `concurrency/mod.rs` add the `#[cfg] mod`, the `SelectedConcurrencyControl` alias, and test re-exports (lines 50-131). Add matching test imports in `mod.rs`.
7. **Facts.** State `KIND`, `READS_EXCLUDE_COMMITTER` and `CERTIFIES_COMMITS` on the impl (`HOLDS_WRITES_THROUGH_PUBLISH` is derived from them; override it only for a policy that holds its writes some other way), and add the variant to the matching `const fn` mirrors on `TransactionConcurrencyPolicy` (`config.rs`); the const asserts in `concurrency/mod.rs` check them. The facts decide shared versions for linear memory (`VALIDATES_READ_VERSIONS`), certification (`CERTIFIES_COMMITS`) and compatibility rule 3; no other file needs an edit. If the policy has no exclusive owner, add it to `transaction_cc_is_ownerless_multiwriter` (`tests.rs`).
8. **Waiting.** A policy that returns `WouldWait` should set `KIND` to a variant for which `WAITS` holds, or the runtime turns the wait into an abort.
9. **Names.** Add a name to `single_version_policy_name` (`benchmark/config.rs`) and to `BASE_POLICIES` in `scripts/transaction-cc-bench.py`.
10. **Verification.** Update the profile count in `scripts/transaction-component-modules-check.py` (`len(report["profiles"]) == 14` becomes 16). Add unit tests in `tests.rs` gated on the new feature. Run the module check script on the test server.

Adding a new visibility is harder. `TransactionVisibilityMode` has two variants, `transaction-mvcc` is a boolean feature, and `#[cfg(feature = "transaction-mvcc")]` branches are spread across `state.rs`, `libcalls.rs` and `region_runtime.rs`. A third mode needs a new feature, its own `gc_admission_*.rs`, and a review of every one of those branches.

---

## 1.10 Tests and models

| Coverage | Location |
| --- | --- |
| Per-policy unit tests | `tests.rs` (for example `lock_based_*`, `no_wait_abort_*`, `wound_wait_older_writer_wounds_younger_owner`, `wait_die_older_requester_would_wait_for_younger_owner`, `strict_2pl_upgrades_only_for_sole_reader`, `timestamp_ordering_aborted_write_does_not_advance_write_timestamp`) |
| Certification | `optimistic_certification_disjoint_permits_coexist` (`tests.rs`), `optimistic_certification_write_skew_sets_block_atomically`, `optimistic_validation_disjoint_tfunc_commits_overlap_certification`; quarantine tests in `concurrency/optimistic_certification.rs` |
| Shared-runtime CC | `shared_runtime_wait_die_would_wait_does_not_conflict_abort_owner` (`tests.rs`), `shared_region_runtime_terminal_owner_cannot_be_preempted` |
| MVCC × CC | `mvcc_snapshot_read_does_not_enter_selected_cc` (`tests.rs`) to `mvcc_selected_policy_write_validation_rejects_changed_version` |
| MVCC GC admission | `mvcc_gc_policy_*` (`tests.rs`), `transaction_gc_mvcc_snapshots_and_pending_commits_pin_versions` |
| MVCC model | `SerializableMvccModel` and `generate_model_schedules` (`mvcc/model.rs`), driven from `tests.rs` |
| Coordinator | `mvcc/coordinator.rs` |
| Lock-based reference model | `model_lock_based_*` (`tests.rs`) |
| Logging combinations | `logging/tests.rs` |
| TLA+ | `tests/transaction_gc_tla/certification_shards/` (`CertificationShards.tla`, `check.py`, `evidence/`). It checks `LatchesExclusive`, `HeldReserved`, `NoStrandedWaiter`, `WaitersCounted`, with three negative controls and two witnesses. Safety only; quarantine and poisoning are not modelled. |
| Build matrix | `scripts/transaction-component-modules-check.py`: 7 policies × 2 visibilities = 14 profiles. Checks dependency files so only the selected policy and visibility files are linked, runs `runtime::transaction::` tests per profile, and checks the two build-script selection messages (`crates/wasmtime/build.rs`). |

No TLA+ model in `tests/transaction_gc_tla/` covers the seven policies' decision rules or MVCC snapshot visibility. MVCC appears in several GC/offset models only as part of GC and visibility interaction (for example `offset_mutator_view/Visibility.tla`).

---

## 1.11 Known limits

1. **Timestamp ordering never prunes.** `read_timestamps` and `write_timestamps` (`timestamp_ordering.rs`) are never cleared. `release_transaction` removes only per-transaction versions. Memory grows with the number of distinct granules touched, in each of the 64 shards.
2. **Waits are bounded and thread-aware.** A wait gives up after 30 s as a conflict, and a waiter that shares its thread with another live transaction aborts instead of blocking; a local (unshared) authority never waits.
3. **Restart priority is per `TransactionState`.** The next transaction begun on a state after a conflict abort inherits the old timestamp, whichever transaction it is.
4. **Strict 2PL is no-wait.** A refused lock is an immediate abort. Readers also refuse writers.
5. **No automatic retry.** Conflicts end the transaction. The guest or host must retry.
6. **String-based conflict classification** (`libcalls.rs`). A changed message can turn a retryable conflict into a trap.
7. **Most access conflicts trap.** Only structured commit and `tref.cast_*` produce structured outcomes.
8. **MVCC GC beside snapshots is partial.** Marking runs beside open snapshots (trace admission), but reclamation waits for no snapshot older than E, offset reclamation and in-place compaction wait for none at all, and exclusive (synchronous) collections still need the full barrier, which refuses new snapshots while it is held (M06 6.6).
9. **MVCC timestamps** stop at `u64::MAX - 1` (`mvcc/coordinator.rs`).
10. **Per-shard policy instances.** A policy instance sees only the granules of its shard. Policies that need a global view of a transaction cannot be written against one instance.
11. **Wound cleanup is partial on remote victims.** `discard_conflict_aborted_transaction` (`state.rs`) bumps versions only for a victim suspended in the same `TransactionState`. Other victims clean up at their own next terminal step.
12. **Timestamp ordering can starve a writer (accepted).** Every read raises the granule's read timestamp, and a writer older than the newest reader is refused (`READS_REFUSE_OLDER_WRITERS`). Basic timestamp ordering has no aging, and a restarted writer keeps no priority (it is not a waiting policy), so a writer whose begin-to-write window is longer than the spacing of other transactions' reads of the same granule can be refused on every restart. This is a liveness limit, never a safety one: no torn or uncommitted value is read. Seen on persistent offsets with in-place homes (Undo, Redo), where a guest write resolves the word and refreshes the object from the shared directory before the write is admitted: a writer against three host readers that re-read the object every 60–85 µs took thousands of restarts per commit or never committed (design 2026-11-20, Phase 3 notes). The object-table builds, with a shorter window, need a few dozen. Applications that need writer progress under read-heavy contention choose another policy; `in_place_occ_tests::concurrent_readers_never_commit_a_torn_or_uncommitted_home` spaces its readers by 1 ms under this fact and still bounds each writer round at 100,000 conflicts.

---

## Open questions

1. Is the transaction-id counter persisted across restart? `TransactionTimestamp` is the id, and the shared runtime starts at 10 001 (`region_runtime.rs`). For in-memory policy state this is harmless. It matters only if a policy ever persists timestamps.
2. Resolved: `WouldWait` blocks for the waiting policies (`WAITS`), and lock-based differs from wound-wait (2026-11-18 design note).
3. Resolved: the policies whose reads do not exclude a committer use shared versions for linear memory (`VALIDATES_READ_VERSIONS`): only the commit-time version comparison can find a conflicting committer.
5. Should timestamp ordering apply the Thomas write rule? It does not. A write older than `write_ts` always fails.
6. `prune_for_horizon` keeps aborted versions. They are removed by `remove_aborted_commit_versions`, which is called from `crates/wasmtime/src/runtime/vm/libcalls.rs` and `state.rs`. I did not confirm that every MVCC abort path reaches one of these.
7. Is every `WouldWait` caller covered? `state.rs` waits or aborts; the benchmark runs accesses under `with_deferred_conflict_waits`. Test entry points that call the policy directly may ignore it.
