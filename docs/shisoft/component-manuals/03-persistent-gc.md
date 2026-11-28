> Part of the [component interface manual](00-overview.md). Describes commit `9da5ed8d16`; the logging-scheme restrictions (3.2.5) describe `6d34ebf0b3`; 3.2.5 and 3.2.6 (`MOVING`) describe `refactor/review-pass-2026-11-22`; 3.2.6 (the folded tracing members) and 3.2.7 describe the interface reduction (M00 0.8); names, counts and file references throughout were rechecked against `5460f25b17` (2026-11-25).

# 3. Persistent garbage collection and collectors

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

`T/collector.rs`

```rust
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransactionPersistentCollector {
    Reference,         // synchronous, single-threaded full trace
    RetainedGraph,     // durable incremental tracing of the retained graph
    ParallelSnapshot,  // concurrent parallel tracing of an immutable snapshot
}
```

Re-exported as `wasmtime::TransactionPersistentCollector` (`T/mod.rs`).

Capability methods delegate to the collector's trait type (3.2.6):

```rust
pub const fn is_available(self) -> bool;                    // C::AVAILABLE
pub const fn supports_incremental_collection(self) -> bool; // C::INCREMENTAL = available && !synchronous
pub const fn supports_interleaved_marking(self) -> bool;    // C::INTERLEAVED_MARKING = incremental
pub const fn supports_moving_objects(self) -> bool;         // C::MOVING
pub(crate) fn validate(self) -> Result<()>;                  // errors if !is_available
pub(crate) fn validate_gc(self, config: TransactionPersistentGcConfig) -> Result<()>;
pub(crate) const fn recovery_format(self) -> u8;            // C::RECOVERY_FORMAT
pub(crate) const fn context_marker(self) -> u8;             // C::CONTEXT_MARKER
pub(crate) fn from_context_marker(marker: u8) -> Option<Self>; // the collector a durable context names
pub(crate) const fn supports_offset_relocation(self) -> bool; // C::OFFSET_RELOCATION
pub(crate) const fn runs_moving_epoch(self) -> bool;        // C::MOVING_EPOCH
```

`validate_gc` (`PersistentCollector::validate_gc`, a provided method) checks, in order:

1. The collector is compiled in.
2. `config.validate()` passes (see 3.3.2).
3. `interleave_transactions` is false unless the collector supports interleaved marking.
4. `max_slices` is `None` for `Reference`. Message: "reference collection is synchronous and requires max_slices = None".

These are the collector's own rules. The GC entry points call
`compatibility::validate_gc` (`T/components/compatibility.rs`), which runs
`validate_gc` and then the cross-component rule for interleaving over in-place
homes.

### 3.2.2 Cargo features

Declared in `crates/wasmtime/Cargo.toml`. The CLI crate forwards them (`Cargo.toml`).

| Feature | Effect |
|---|---|
| `transaction-gc-retained` | Compiles `RetainedGraph`. **In the default feature set** of both `wasmtime` and the CLI. |
| `transaction-gc-parallel` | Compiles `ParallelSnapshot`. |
| `transaction-gc-reference` | Compiles `Reference`. |
| `transaction-gc-offset-moving` | Implies `transaction-address-offset` and `-retained`. Adds an exclusive moving compaction after `RetainedGraph` marking, and `Store::transaction_persistent_gc_relocate`. |
| `transaction-logging-undo`, `transaction-logging-redo` | Each implies `transaction-gc-reference`, the default collector of in-place homes. All three collectors are accepted with Undo/Redo. |

Several collector features may be compiled at once. Each Store binds exactly one collector to its storage.

### 3.2.3 Default selection

`impl Default` (`T/collector.rs`) picks the first match:

| Condition | Default |
|---|---|
| Compiled logging scheme keeps objects in place (Undo or Redo): `compatibility::default_collector` | `Reference` |
| `transaction-gc-retained` | `RetainedGraph` |
| `transaction-gc-parallel` | `ParallelSnapshot` |
| `transaction-gc-reference` | `Reference` |
| none of the above | `RetainedGraph` (then fails `validate`) |

### 3.2.4 How a collector is chosen and bound

- `Store::create_transaction_storage` (`crates/wasmtime/src/runtime/store.rs`) and `open_transaction_storage` (`store.rs`) use `TransactionPersistentCollector::default()`.
- `Store::configure_transaction_components(module, &TransactionComponentConfig)` (`store.rs`) uses `config.persistent_collector` (`T/components.rs`). `TransactionComponentConfig::new` fills in the default (`T/components.rs`).
- `TransactionComponentConfig::validate` (`T/components.rs`) calls `persistent_collector.validate()` and `compatibility::validate(build)` (rules 1–3; it takes no collector, since no rule of it combines one). It also validates `automatic_gc` against the collector.
- `CheckedModule::with_storage_backend` (`T/reopen.rs`) repeats `collector.validate()` and `compatibility::validate`.
- The checked manifest stores one recovery-format byte (`T/reopen.rs`): collector format in bits 0–3, logging scheme in bits 4–5. Reopen compares both (`T/reopen.rs`). A mismatch fails before backend recovery: "persistent GC recovery format mismatch".
- At run time the Store reads the bound collector with `selected_persistent_collector()` (`store.rs`). Without checked storage it falls back to the default.

Recovery-format codes (`T/collector.rs`):

| Collector | Table addressing | `transaction-address-offset` | `transaction-gc-offset-moving` |
|---|---|---|---|
| `RetainedGraph` | 1 | 2 | 3 |
| `ParallelSnapshot` | 4 | 5 | 8 |
| `Reference` | 6 | 7 | 7 |

The durable mark context also carries a collector byte (`T/state.rs`, decoded at `T/state.rs`): 0 = RetainedGraph, 1 = ParallelSnapshot, 2 = Reference. Recovery rejects a manifest whose byte differs from the bound collector (`T/state.rs`).

### 3.2.5 Restrictions from the logging scheme

The compatibility matrix (`T/components/compatibility.rs`) accepts every collector with every logging scheme. For `Undo` and `Redo` (in-place object homes) it requires an addressing whose homes may be overwritten in place (rule 2, `MUTABLE_HOMES`: object table and offsets both qualify), a home read that excludes a committer or is validated by the version store and, under MVCC, a commit that holds its write set through publish (rule 3: every policy qualifies), and accepts MVCC only with a version store that serves snapshots (rule 1: **Undo accepted (6a), Redo accepted (6b)**). The recorded table (`T/components/compatibility_golden.txt`) rejects no in-place combination. It names no collector rule: the concurrent collectors' markers read each in-place object's E version through the home version store (`T/retained_view.rs`), and interleaved marking over in-place homes requires such a store (rule 4, checked per GC call by `compatibility::validate_gc`). `Reference` is only the default (3.2.3).

Copying under certificates stays unsafe for in-place homes, because a copy certificate checksums bytes that later in-place writes change (`CERTIFIED_COPY_ALLOWED`); in-place stores on the object table compact mixed chunks in one quiescent step instead (`derived::IN_PLACE_COMPACTION`), and in-place stores on offsets never copy: they run the control capture with in-place witnesses (`derived::CONTROL_CAPTURE_RUNS`) and move homes only in the moving epoch (3.4.7).

**Reclamation mode (rule 5).** `TransactionPersistentGcConfig::reclamation` selects `Compacting` (default, the behaviour above) or `NonMoving` (3.3.2, 3.4.7). `compatibility::validate_reclamation` admits `NonMoving` only where every step of a cycle that moves survivors is one the cycle can skip. It reads facts the components state about themselves:

| Fact | Owner | Values |
|---|---|---|
| `GC_CONTROL_CAPTURE` | `LoggingScheme` (mirror `TransactionLoggingScheme::gc_control_capture`) | Zero true (every cycle ends with the control capture, the recovery baseline); Undo/Redo false (survivors move only in the skippable `InPlaceCompact` step on the object table, or in the moving epoch on offsets). An in-place store on offsets still runs the capture, because the offsets' seal carries chain members (`GC_CHAIN_MEMBERS`, `derived::CONTROL_CAPTURE_RUNS`), but it only witnesses survivors there |
| `GC_WITNESSES_SURVIVORS` | the addressing's GC record format `Addressing::Gc` (mirror `TransactionAddressingMode::gc_witnesses_survivors`) | the seal can certify a survivor where it lies with a GCIP1 witness: object table **true** (since item D, 2026-11-20; was false), offsets true |
| `GC_COPIES_SURVIVORS` (not read by the rule) | `Addressing::Gc` | a compacting cycle copies survivors (GCRL2): object table true, offsets false. With `GC_WITNESSES_SURVIVORS` and the cycle's reclamation it selects the capture's proof (`addressing::survivor_proof`): offsets always witness; the object table copies in a `Compacting` cycle and witnesses in a `NonMoving` one |
| `GC_MOVING_EPOCH` | `Addressing::Gc` (mirror `gc_moving_epoch`) | object table false; offsets true only in the moving format `OffsetMovingGcFormat`, selected by `transaction-gc-offset-moving`; the collector's manifest code reads it (`manifest_code`) |
| `OFFSET_RELOCATION` | `PersistentCollector` (mirror `supports_offset_relocation`) | `RetainedGraph`, `ParallelSnapshot` true; `Reference` false |

Rule: `NonMoving` is rejected if `GC_CONTROL_CAPTURE && !GC_WITNESSES_SURVIVORS` ("{scheme:?} logging with {addressing:?} addressing cannot witness survivors in its control capture, the recovery baseline, so it copies every survivor: NonMoving reclamation is unsupported"; no shipped addressing trips it since item D, it stays as the condition a new addressing must meet), or if `OFFSET_RELOCATION && GC_MOVING_EPOCH` ("{collector:?} collection relocates the live PersistentOffset graph when a cycle completes: NonMoving reclamation is unsupported", for `RetainedGraph` and `ParallelSnapshot`). Outcome:

| Build | `NonMoving` |
|---|---|
| Undo/Redo (object table), every collector, with or without MVCC | accepted; ends after `WholeDead` |
| Zero, Undo or Redo + `transaction-address-offset` | accepted; the existing behaviour (offset GC already moves nothing) |
| Zero, Undo or Redo + `transaction-gc-offset-moving` | `RetainedGraph` and `ParallelSnapshot` rejected (their moving epoch's control is bootstrapped before marking, `bootstrap_direct_moving_control`); `Reference` accepted (it never runs the epoch) |
| Zero + object table, every collector, with or without MVCC | accepted (item D): `Mixed` is skipped and the control capture witnesses each survivor where it lies instead of copying it (3.4.7). Before item D it was rejected because the capture copied every survivor. |

`Compacting` is accepted everywhere. The rule runs per GC call in `validate_gc`, after the collector contract and rule 4, so an automatic schedule (`TransactionPersistentGcSchedule::validate`) checks it too. `PersistentCollector::MOVING` keeps its meaning (this collector may move objects in this build); a `NonMoving` cycle never moves even when it is true.

### 3.2.6 The `PersistentCollector` trait

Each collector is a unit type implementing a statically dispatched trait
(`T/collector.rs`):

```rust
pub(crate) trait PersistentCollector: 'static {
    const KIND: TransactionPersistentCollector;
    const AVAILABLE: bool;                 // compiled into this build/profile
    const SYNCHRONOUS: bool;               // structural: Reference only
    const INCREMENTAL: bool;               // default: AVAILABLE && !SYNCHRONOUS
    const INTERLEAVED_MARKING: bool;       // default: INCREMENTAL
    const OFFSET_RELOCATION: bool;         // moving epoch + transaction_persistent_gc_relocate
    const MOVING_EPOCH: bool;              // default: AVAILABLE && OFFSET_RELOCATION
                                           //   && the addressing's GcRecordFormat::GC_MOVING_EPOCH;
                                           //   selects the Store entry
    const MOVING: bool;                    // default: AVAILABLE && (GC_COPIES_SURVIVORS
                                           //   || OFFSET_RELOCATION && GC_MOVING_EPOCH);
                                           //   both facts of the addressing's GcRecordFormat
    const RECOVERS_RETAINED_CURSOR: bool;  // RetainedGraph only
    const CONTEXT_MARKER: u8;              // durable context byte: 0 RG, 1 PS, 2 Ref
    const RECOVERY_FORMAT: u8;             // manifest code 1-8, addressing-dependent
    fn validate_gc(config) -> Result<()>;  // provided: this collector's own contract only
    // The marking step, over the cycle machinery of `T/state.rs`
    // (`RuntimePagedGc`, `TraceStep`). Provided: "persistent collector … is
    // unavailable in this build"; each impl overrides it under its feature.
    fn advance_trace(state: &mut TransactionState, cycle: &mut RuntimePagedGc,
                     config: TransactionPersistentGcConfig,
                     report: &mut TransactionPersistentGcReport) -> Result<TraceStep>;
    // Provided (no-op). Called by the shared offset relocation step before
    // moving admission; afterwards no marker state reads E's physical backing.
    fn quiesce_for_relocation(cycle: &mut RuntimePagedGc) -> Result<()> { Ok(()) }
}
pub(crate) struct Reference; pub(crate) struct RetainedGraph; pub(crate) struct ParallelSnapshot;
```

Each `advance_trace` override delegates to the algorithm's module:
`advance_reference_trace` (`T/state/reference.rs`), `advance_retained_trace`
(`T/state/retained_graph.rs`) or `advance_parallel_trace`
(`T/state/parallel_snapshot.rs`). The paged cycle loop and
`quiesce_trace_for_relocation` reach them through `dispatch_collector!`.
`TraceStep` and the cycle loop's call are compiled in every build; only the
`Waiting` and `PreparedSource` variants carry their collector's feature.

`ParallelSnapshot` overrides `quiesce_for_relocation` (under
`transaction-gc-parallel`, through `RuntimePagedGc::join_parallel_trace_for_relocation`). Its workers read E
between GC calls through cloned views of the physical inventory, so the hook
joins them and keeps the completed mark set. Marks are logical identities and
survive a move, so no re-marking pass follows. The retained marker runs only
inside GC calls and has nothing to release. Design and TLA+ model:
`docs/shisoft/2026-11-10-moving-offset-gc.md` (section "Item E").

A build compiles in a set of collectors and each store binds one, so the enum
stays the stored and configured identity. `dispatch_collector!(kind, C => …)`
is the one `match` that maps it to `C`; every use after it is static (usable in
`const fn`). A collector compiled out of the build keeps its impl: `AVAILABLE`
is false and the provided `advance_trace` returns "persistent collector … is
unavailable in this build" (`validate_gc` refuses it first). Shared
machinery (admission, capture, `PagedDurableGc`, retirement, cleaner, control
capture, schedule, `GcGraph`, `GcPageStore`) is outside the trait.
`TransactionState` has no collector type parameter.

### 3.2.7 The exclusive collection policy: `TransactionPersistentGc`

The second trait of the GC component is not a collector. It is the policy
behind the exclusive (uncoordinated) object-table collections of a
transaction state (`T/object_gc.rs`): volatile collection, the in-memory
persistent mark-sweep and its incremental steps, and explicit object
compaction. The state and the region runtime hold it as
`Arc<dyn TransactionPersistentGc>` (M00 0.1.2); every build uses
`CurrentStatePersistentGc`, and tests install a recording policy
(`set_persistent_gc_policy_for_test`). There is no `Selected*` alias.

The incremental mark lives in the state (`persistent_gc_state`). After each
single-version commit the state observes the commit's delta
(`observe_persistent_gc_commit_delta_after_commit`): a seeded mark takes one
bounded step, and a commit that invalidates it (any publication, in-place
overwrite or root change) leaves a restart that the next incremental step
seeds from the then-current roots (`PersistentGcState::restart_pending`).
Commits never seed a mark: seeding reads every root through the region's
shared object directory.

```rust
pub(super) trait TransactionPersistentGc: Debug + Send + Sync + 'static {
    fn mvcc_mode(&self) -> GcMvccMode;               // CurrentStateOnly | MvccCompliant
    fn collect_volatile_objects(&self, mvcc: Option<&MvccGcMetadata>,
        objects: &mut ObjectTable, roots: BTreeSet<ObjectId>)
        -> Result<TransactionGcReport>;              // provided; Store::transaction_gc
    #[cfg(test)] fn persistent_mark_sweep_collect(...);
    #[cfg(test)] fn persistent_gc_maintenance_step(...);
    #[cfg(test)] fn finish_persistent_gc_cycle_and_sweep(...);
    #[cfg(test)] fn compact_persistent_object_chunks(...);
}
```

Each member runs inside `with_persistent_gc_admission(..,
GcAdmissionMode::Exclusive, ..)` (M01 1.7). The MVCC argument is the
concrete `MvccGcMetadata` (`T/object_gc.rs`): `Some` only for an
`MvccCompliant` policy under the full barrier, after the rebase. Production
reaches only `collect_volatile_objects`, from `Store::transaction_gc`; the
four other members are `#[cfg(test)]` and serve the `*_for_test` wrappers
and the test-only benchmark. The durable paged cycle of this section
(`Store::transaction_persistent_gc` and the automatic schedule) takes the
same admission, but its operation ignores the policy and the metadata.
Until 2026-11-24 the metadata was a `TransactionMvccGcView` trait object.

## 3.3 Public API

### 3.3.1 Entry points

`S/gc.rs`

```rust
// Volatile objects only. Never deletes durable records.
pub fn transaction_gc(&mut self) -> Result<TransactionGcReport>;

// One bounded, synchronous step of persistent collection.
pub fn transaction_persistent_gc(
    &mut self,
    config: TransactionPersistentGcConfig,
) -> Result<TransactionPersistentGcReport>;

// Only with transaction-gc-offset-moving; collectors with OFFSET_RELOCATION
// (RetainedGraph, ParallelSnapshot), on an unfinished exclusive trace.
pub fn transaction_persistent_gc_relocate(&mut self)
    -> Result<TransactionPersistentGcReport>;

// Upstream API. With `transaction`, also runs transaction_gc first.
pub fn gc(&mut self, why: Option<&GcHeapOutOfMemory<()>>) -> Result<()>;
```

**`Store::gc(None)` versus durable GC.** `Store::gc` reaches `StoreOpaque::do_gc` (`S/gc.rs`). That calls `collect_transaction_objects` (`S/gc.rs`), then the WasmGC heap collector. `collect_transaction_objects` is the volatile collector. It returns `deferred: true` while there are Wasm frames, suspended continuations, concurrent component instances, a borrowed raw callback buffer, or non-quiescent transaction state. It never starts, resumes or completes a persistent cycle. Durable storage is reclaimed only by `transaction_persistent_gc` or by the automatic scheduler (3.3.5).

**Contract of `transaction_persistent_gc`** (doc comment at `S/gc.rs`; checks at `S/gc.rs`):

- Requires checked file-backed module storage that is `ready`.
- Requires no guest frame, no suspended execution, no concurrent component execution, and no borrowed raw callback buffer.
- Requires `TransactionState::can_service_persistent_gc()` (`T/state.rs`). That means no active, suspended or thread-local transaction, no terminal commit in progress, and no recovery-pending publication. The offset-moving build also allows resuming an installed moving cursor.
- Requires exactly one Store attached to the shared region runtime (`T/region_runtime.rs`).
- The caller must have exclusive control of the storage files.
- Each call is synchronous. It runs until the cycle completes, `max_slices` is reached, or a stage needs another call.
- Read `report.transactions_allowed` to decide whether application transactions may run. An incomplete report does not grant admission by itself.

Dispatch (`S/gc.rs`):

| Collector | Path |
|---|---|
| `MOVING_EPOCH` false (every collector without offset-moving; `Reference` always) | `collect_paged_cycle` (`S/gc.rs`) |
| `MOVING_EPOCH` true (`RetainedGraph`, `ParallelSnapshot` with offset-moving) | `collect_with_moving_epoch` (`S/gc.rs`). Wraps the same path: holds a relocation guard, resumes a pending move, bootstraps moving control before marking, and runs the moving epoch after completion. |

`collect_paged_cycle` enumerates roots only when needed (`T/state.rs`): registered handles, globals, tables and passive element segments. It then calls `TransactionState::durable_persistent_gc_with_collector` (`T/state.rs`).

### 3.3.2 `TransactionPersistentGcConfig`

`T/state.rs`. Re-exported from `T/mod.rs`. `Clone, Copy, Debug, Eq, PartialEq`.

| Field | Type | Default | Meaning |
|---|---|---|---|
| `interleave_transactions` | `bool` | `false` | Start a new cycle that admits transactions between marking increments. Durable; fixed for the cycle even if a later call passes a different value. Not allowed for `Reference`. Copying and reclamation stay exclusive. |
| `slice_bytes` | `u64` | 64 KiB | Max object payload bytes inspected per incremental scan slice. Must be ≥ 56 (fixed record prefix). |
| `slice_work` | `u64` | 1024 | Max root/object slots or maintenance work units per slice. Must be > 0. |
| `slices_per_batch` | `u64` | 8 | Mark slices combined into one durable progress flush. Must be > 0. |
| `metadata_cache_bytes` | `Option<usize>` | `None` | Experimental RAM budget for collector mark metadata. `None` lets the dirty buffer grow. If set, it must cover 16 KiB of root buffers plus `PagedGcConfig::minimum_cache_bytes()` (`T/durable_gc/paged.rs`). |
| `metadata_work` | `u64` | 16 Ki | Max graph or completed-mark import work buffered before a metadata flush. Must be > 0. |
| `max_slices` | `Option<u64>` | `None` | Limit on preparation, scan, checkpoint and cleanup slices per call. Must be `None` for `Reference`. Root enumeration, recovery, retained inventory construction and MVCC rebasing are outside it. The offset-moving final epoch is outside it. |
| `reclamation` | `TransactionGcReclamation` | `Compacting` | How a new cycle reclaims storage after marking. `NonMoving` retires whole dead chunks only and never moves an object (rule 5, 3.2.5). Durable (byte 255 of the runtime context; 0 in contexts written before the option) and fixed for the cycle: a later call that passes another value continues with the cycle's own mode, as for `interleave_transactions`. |

`validate()` (`T/state.rs`) checks the bounds above and converts to `PagedGcConfig` (`T/state.rs`). The budgets do not bound wall-clock time, total RAM or disk use.

### 3.3.3 `TransactionPersistentGcReport`

`T/state.rs`. `Clone, Debug, Default, Eq, PartialEq`. Counters are per call, not cumulative.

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
| `reused_copy_certificates` | Existing committed certificates (copies or witnesses) carried forward after full validation. Not new copies. |
| `witnessed_objects` | Survivors certified where they lie by a new GCIP1 witness the seal carries (offsets; Zero + object table `NonMoving`). No copy, no write, no standalone LP. |
| `retained_oversize_chunks` | Cleaner candidates kept because an object exceeds the copy size limit. |
| `reclamation` | The mode of the cycle this call advanced (the cycle's, not the call's). |
| `unreclaimed_mixed_chunks`, `unreclaimed_mixed_live_bytes`, `unreclaimed_mixed_dead_bytes` | `NonMoving` cycles only, counted once. In-place builds count after `WholeDead`: object-data chunks that hold both a live and a dead selected record, and the encoded bytes of each kind (selected records only; in-place homes overwrite their record). Builds with a control capture count when `ControlRetire` is prepared (`prepare_control_retirement_counting`): below-floor chunks kept only because a live (resident) record lies in them and that hold other used bytes; live bytes are the resident records, dead bytes the rest of the used bytes (dead records, superseded versions, records the seal replaces). The dead bytes are what a compacting cycle would have reclaimed. Zero otherwise. |
| `recovery_retraced: bool` | Opening this Store needed a fresh reachability trace (no usable manifest). |
| `root_inventories`, `root_handles`, `root_enumeration_nanos` | Store root enumeration done by this call. |
| `durable_batches`, `durable_metadata_bytes` | PGC manifest publications and their payload bytes (excluding 44-byte framing). |
| `source_preparation_bytes`, `source_preparation_work` | Retained-source validation work done before edge traversal. |

Control and reclamation fields: `control_capture_encoded_bytes`, `control_capture_encoded_records`, `control_capture_synchronous_nanos`, `control_capture_rollback_bytes`, `control_retired_bytes`, `control_forget_batches`, `control_prepare_calls`, `control_finalize_calls`, `control_prepare_unbounded_calls`, `control_prepare_unbounded_nanos`.

Phase wall times: `retained_close_nanos`, `closing_retries`, `resident_cleanup_nanos`, `whole_dead_nanos`, `mixed_clean_nanos`, `control_prepare_nanos`, `control_finalize_nanos`, `control_retire_nanos`, `forget_control_nanos`.

Diagnostic timers: about twenty `measurement_*_nanos` fields (`T/state.rs`). They are wall time for nested parts of one call (Store adapter, state operation, root authentication, entry probe, capture, control initialization, cycle take/restore). None is an admission-wait measurement. `measurement_cycle_size_bytes` is a compile-time size, not traffic.

### 3.3.4 Volatile report

`TransactionGcReport` (`T/object_gc.rs`): `deferred`, `live_objects`, `reclaimed_objects`, `retained_records`, `reclaimed_records`, `volatile_record_bytes`, `volatile_capacity_bytes`, `retired_handle_ranges`. It describes RAM only.

### 3.3.5 Automatic scheduling

`S/transaction_gc_schedule.rs`. Re-exported from `store.rs` (needs `transaction` and `gc`).

```rust
pub struct TransactionPersistentGcSchedule {
    pub gc: TransactionPersistentGcConfig,
    pub interval_calls: u64,          // completed outer calls between cycles; 0 = pressure/request only
    pub pressure_check_calls: u64,    // host attempts between pressure samples; must be > 0
    pub free_block_watermark: Option<u64>, // None disables sampling
}

impl<T> Store<T> {
    pub fn set_transaction_persistent_gc_schedule(&mut self, config: Option<TransactionPersistentGcSchedule>) -> Result<()>;
    pub fn request_transaction_persistent_gc(&mut self) -> Result<()>;
    pub fn transaction_persistent_gc_status(&self) -> TransactionPersistentGcStatus;
    pub fn poll_transaction_persistent_gc(&mut self) -> Result<TransactionPersistentGcStatus>;
}
```

Default schedule: `interval_calls = 32`, `pressure_check_calls = 64`, `free_block_watermark = None`. If the default collector is incremental, `gc.interleave_transactions = true` and `gc.max_slices = Some(8)`. For `Reference`, `interleave_transactions = false` and `max_slices = None`.

Validation: `collector.validate_gc(gc)`; incremental collectors need `max_slices = Some(n > 0)`; `pressure_check_calls > 0`. Enabling also needs ready checked storage and one quiescent Store (`with_gc_observation`, `T/region_runtime.rs`). `TransactionComponentConfig::automatic_gc` applies a schedule during setup; it is rejected for volatile storage.

Behaviour:

- Hooks run only at the *outer* typed/untyped call boundary (`func.rs`, `func/typed.rs`) and before instance creation (`instance.rs`). Nested calls and unsafe raw calls do not run GC.
- `transaction_gc_before_call` may sample pressure and run one maintenance tick. If admission stays closed, the call fails with `TransactionPersistentGcBackpressure` *before* the guest executes. Retrying advances another step.
- `transaction_gc_after_call` counts the call, latches a request every `interval_calls`, and ticks. Errors here go to `status.last_error`. They never change the call's own result or trap.
- `transaction_gc_tick` runs only when a cycle is active or requested. It calls the same `collect_persistent_transaction_objects` with `schedule.gc`.
- Pressure: when any region's sampled free blocks are ≤ the watermark, a cycle is requested. If a completed pressured cycle does not restore the watermark, `pressure_hold` defers entries until geometry changes, a request, or reconfiguration. Probes read ≤ 1024 block entries per batch.
- Scheduling is process-local. Re-enable it after reopen. The durable manifest restores the cycle itself.

`TransactionPersistentGcStatus` fields: `enabled`, `requested`, `phase` (`idle`, `requested`, `capture`, `mark`, `seal`, `reclaim`, `recovery`, `pressure`), `transactions_allowed`, `pressure`, `pressure_hold`, `application_calls`, `maintenance_calls`, `completed_cycles`, `deferred_calls`, `sampled_blocks`, `sampling_nanos`, `max_maintenance_nanos`, `retired_bytes`, `metadata_bytes`, `copied_bytes`, `last_error`, `last_report`, `space: Vec<TransactionPersistentGcSpace>`. `phase` comes from `TransactionState::durable_gc_phase` (`T/state.rs`).

`TransactionPersistentGcSpace`: `region`, `total_blocks`, `free_blocks`, `largest_free_run`. It is a rolling observation, not a snapshot or reservation.

## 3.4 Internal interfaces

### 3.4.1 Cycle state

`RuntimePagedGc` (`T/state.rs`) is the per-cycle state held in `TransactionState::paged_gc`. Key fields: `collector: PagedDurableGc`, `parallel_trace`, `retained_view: Option<RetainedGraphView>`, `interleave`, `finalized`, `closing: Option<RetainedClosing>`, resident cleanup cursors, `retirement: GcObjectRetirementCursor`, `cleaner: MixedChunkCleaner`, `control: Option<ControlCaptureCycle>`, `retirement_control`, `forget_barrier`, `forget_control`, `anchor`, `cleanup_done`, `postmark: PagedPostmark`, `reclamation` (the cycle's durable mode, 3.3.2) and `history` (the cursor of the `PgcHistory` step).

Other GC fields on `TransactionState` (`T/state.rs`): `gc_capture: Option<RuntimeGcCapture>`, `gc_maintenance_replay: bool`, `gc_epoch_floor: u64`, `durable_gc_recovery_retraced: bool`.

### 3.4.2 GC admission

Purpose: make GC and user commits mutually exclusive, and pin the Store count to one while a durable cycle is pending.

Files and types:

- `TransactionRegionRuntime` (`T/region_runtime.rs`) with `GcCoordinationState`: `gc_active`, `durable_gc_pending`, `retained_phase`, `attached_stores`, capture session, source leases.
- `PersistentGcRegionPermit`. Dropping it clears `gc_active` and republishes user admission.
- `RetainedGcAdmission`: `ExclusiveTrace`, `OpenTrace`, `Finalized`.
- `GcAdmissionMode` (`T/state.rs`): `Exclusive`, `Durable`, `RetainedTrace`, `RetainedPreparation`.

Rule for user admission: users may commit when no durable GC is pending, or when the retained phase is `OpenTrace`. Direct-chain recovery closes it in offset builds.

Methods:

```rust
fn begin_gc_with_policy(&self, durable: bool) -> Result<PersistentGcRegionAdmission>;
pub(crate) fn set_durable_gc_pending(&self, pending: bool) -> Result<()>;
pub(crate) fn set_retained_gc_admission(&self, phase: RetainedGcAdmission) -> Result<()>;
pub(crate) fn close_retained_gc_admission(&self) -> Result<()>;
pub(crate) fn ensure_quiescent_cleaner_admission(&self) -> Result<()>;
pub(crate) fn source_retirement_authority<'a>(&'a self, permit: &'a PersistentGcRegionPermit)
    -> Result<SourceRetirementAuthority<'a>>;
pub(crate) fn begin_capture_session(&self, permit: &PersistentGcRegionPermit)
    -> Result<PersistentGcCaptureSession>;
pub(crate) fn with_gc_observation<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T>;
pub(crate) fn ensure_durable_gc_mutation_allowed(&self) -> Result<()>;
```

Contracts:

- `begin_gc_with_policy`: fails if GC is already active or a user commit is in progress. Durable mode requires exactly one attached Store. Exclusive (volatile) mode instead requires no durable GC pending. On success it closes the user fast path and sets `gc_active`.
- `set_retained_gc_admission`: requires `gc_active`, `durable_gc_pending`, one attached Store and no user commits.
- `close_retained_gc_admission`: runs at the start of every durable GC call. It moves `OpenTrace` back to `ExclusiveTrace`.
- `ensure_quiescent_cleaner_admission`: requires active, pending, exclusive GC that does **not** retain a graph (`retained_phase` not `ExclusiveTrace`/`OpenTrace`). The mixed cleaner, copy publication and source retirement all check it.
- `PersistentGcCaptureSession`: a process-local identity for a resumable control capture. It is not a permit. While it lives, `set_durable_gc_pending(false)` fails. A new Store in the same process can adopt the pending runtime through `attach_store_for_pending_recovery` (`store.rs`).

Wrapper: `TransactionState::with_persistent_gc_admission` has two builds.

- Single-version (`T/state/gc_admission_single_version.rs`): take the runtime admission, retry post-commit linear undo retirement, then run the operation with the policy and the permit.
- The durable cycle's operation (`Durable`, `RetainedTrace`, `RetainedPreparation`) ignores the policy and the metadata: the `TransactionPersistentGc` methods run only for `Exclusive` calls (`Store::transaction_gc`'s volatile collection, and the test-only mark-sweep, maintenance and compaction entries). Every admission still selects the policy, and the MVCC one calls its `mvcc_mode` once.
- MVCC (`T/state/gc_admission_mvcc.rs`): take the MVCC admission first (`begin_gc_admission`), then the runtime admission. With no snapshot and no pending commit it is the full barrier: `Durable` and `Exclusive` calls run a full MVCC rebase (not while a GC E pin is held) and pass the rebased `MvccGcMetadata` (`T/object_gc.rs`, a plain copy of the coordinator's timestamps and quiescence) to an `MvccCompliant` policy. Otherwise a non-`Exclusive` call gets a trace admission beside the open snapshots: no rebase, no metadata, and each step of the cycle checks its need (`gc_step_admits`; step 7, M06 6.6). `Exclusive` calls need the full barrier.

Mode choice (`T/state.rs`): `RetainedTrace` when `max_slices` is set and the Store owns an unfinished retained trace; `RetainedPreparation` for a one-slice private closing step; otherwise `Durable`.

Inside the admitted operation, root handles are authenticated under the permit. In offset builds a persistent direct root that cannot be authenticated stops the call.

### 3.4.3 Capture

`start_paged_gc_capture` (`T/state.rs`) and `advance_gc_capture` (`T/state.rs`).

- Starts when no cycle exists or the previous one finished cleanup.
- `PreparedCaptureCut` (`T/state.rs`) records the application frontier, the anonymous (forgotten) commit count, a `RetainedGraphView` of E, and its encoded cut. It requires mapped storage.
- Sets `durable_gc_pending = true` (`T/state.rs`). User admission closes.
- `GcCapturePhase` (`T/state.rs`): `DurableRoots → Handles → Bridges → Visit → RootsFinish → Frontier → FrontierFinish → View → ViewFinish → Publish`. Roots include durable roots, registered host handles and persistent targets reached through volatile bridges. Process-local handles are not persisted.
- `Publish` builds the runtime context (roots, frontier, view, interleave flag, collector byte) and calls `PagedDurableGc::begin` (`T/durable_gc/paged.rs`). The new epoch comes from `fresh_gc_epoch`, never below `gc_epoch_floor`.

### 3.4.4 Marking

Common interfaces in `T/durable_gc.rs`:

```rust
pub struct GcView { pub generation: u64, pub publication_cut: u64, pub birth_frontier: u64 }
pub trait GcGraph {
    type Error;
    fn root_at(&mut self, view: GcView, cursor: u64, budget: ReadBudget) -> Result<ScanRead, Self::Error>;
    fn edge_at(&mut self, view: GcView, object: u64, cursor: u64, budget: ReadBudget) -> Result<ScanRead, Self::Error>;
}
pub enum GcPhase { Roots, Marking, Marked, Complete }
```

`GcGraph` contract: cursors strictly increase; every non-yield result consumes nonzero work; reads stay within budget even on error; the graph is never mutated.

The older DGC1 tracer (`DurableGc`, its replay `GcRecovery`, `GcConfig` and the DGC1 record format) is test-only: `T/durable_gc/oracle.rs`, declared `#[cfg(test)]`, is the oracle the `T/durable_gc/tests.rs` cases trace and replay. No runtime path uses it; the runtime mark store is `PagedDurableGc`.

`PagedDurableGc` (`T/durable_gc/paged.rs`) is the durable mark store. A leaf covers 256 identities; 14 levels of 16-way index cover the rest. `flush_step` copies dirty leaves and their ancestor paths, then commits one PGC1 manifest on stream `PAGED_GC_STREAM = 0x1fff_fffd` (`T/persist/gc_pages.rs`). Any append error poisons the writer. Liveness after completion is `id >= birth_frontier || marked(id)`.

`TransactionState::advance_paged_gc_cycle` (`T/state.rs`) loops until `max_slices`. It flushes when the collector asks or after `slices_per_batch` slices, then dispatches to one trace step:

| Collector | Step function | Behaviour |
|---|---|---|
| `Reference` | `advance_reference_trace` (`T/state/reference.rs`) | Calls `durable_gc::reference::trace` (`T/durable_gc/reference.rs`): unbounded stack + `BTreeSet`, full trace in one call. Then imports every live ID as a completed mark and publishes. Requires `!interleave`. |
| `RetainedGraph` | `advance_retained_trace` (`T/state/retained_graph.rs`) | One bounded slice per step: either prepares (validates) one source object, or runs `PagedDurableGc::slice` over root/edge cursors. Progress is durable at each flush. |
| `ParallelSnapshot` | `advance_parallel_trace` (`T/state/parallel_snapshot.rs`) | First call starts a coordinator thread (`wasmtime-persistent-gc`) with 2–4 workers over a read-only copy of E. Returns `Waiting` while it runs. When joined, the Store thread imports marks in `slice_work` chunks. |

`ParallelSnapshot` workers always batch discoveries: each sorts and dedups locally and publishes to the shared queue every 64 ids (`DISCOVERY_CAPACITY`) or 256 edge items (`DISCOVERY_EDGE_LIMIT`), and once more, with its active-count release, when its object is done. The mark-batching A/B experiment that chose this (`transaction-gc-batching-experiment`, `docs/shisoft/2026-11-14-parallel-mark-batching-results.md`) was removed on 2026-11-24; it is in git history at `0a68873009`.

`parallel_trace_waiting_report` (`T/state/parallel_snapshot.rs`) returns early, with no admission, while workers run and `max_slices` is set. `ParallelTrace::drop` cancels and joins workers before the Store releases source admission.

### 3.4.5 Retained closing (interleaved cycles)

`RetainedClosing` (`T/state/retained_closing.rs`) and `advance_retained_closing`.

- Runs after E marking completes, only when `interleave` is set.
- Phases: `Gather, Prepare, Handoff, Layouts, Reconcile, DurableRoots, Handles, Bridges, Visit, AddDelta, DrainUnion, View, ViewFinish, Frontier, FrontierFinish, SetContext, Seal`.
- Captures F. Keeps the union of E-marked identities and identities published or changed since E. Installs their latest F records.
- Returns true only after the Keep union and the exact F context are durably published. Then the runtime moves to `RetainedGcAdmission::Finalized`.
- Objects that died during the cycle survive until a later cycle.

### 3.4.6 Resident cleanup

After the mark is complete (and finalized, if interleaved):

1. `ObjectTable::persistent_gc_cleanup_step` removes dead object slots. Each dead ID is passed to `forget_gc_collected_persistent_object` (`T/region_runtime.rs`). That removes resident directory metadata only; it retires no physical source.
2. A second pass walks `next_persistent_directory_candidate` for directory entries not in the slot table.

### 3.4.7 Post-mark maintenance

`advance_paged_postmark` (`T/state.rs`). Requires `ensure_quiescent_cleaner_admission`, a complete mark, and finished resident cleanup. `PagedPostmark` (`T/state.rs`):

```text
WholeDead, InPlaceCompact, Mixed, Control, ControlRetire, ForgetControl, PgcHistory, Complete
```

Order by configuration:

| Configuration | Sequence |
|---|---|
| Table addressing, Zero logging | Control init → WholeDead → Mixed → Control (prepare, finalize, install) → ControlRetire → ForgetControl → Complete |
| Table addressing, Undo/Redo (in-place homes) | WholeDead → InPlaceCompact (one quiescent mixed-chunk compaction) → Complete. InPlaceCompact services delayed installs, requires the version store drained (`ensure_home_versions_drained`), and under MVCC is a `GcStep::Quiescent` step: it needs the full barrier and defers the call under a trace admission. A chunk that holds a committed root record (persistent global or table) is never retired (`chunk_contains_retained_records`): in-place builds run no control capture that could relocate the record. |
| Table addressing, Zero logging, `reclamation: NonMoving` | Control init → WholeDead → Control (GCIP1 witnesses; carried certificates reused) → ControlRetire (counts kept mixed chunks) → ForgetControl → Complete. `Mixed` is skipped: the cleaner starts `Done` (`MixedChunkCleaner::for_reclamation`). Nothing is copied; `ControlRetire` retires every below-floor chunk that holds no seal-named or resident record, which includes chunks of only superseded versions that `WholeDead` keeps. |
| Table addressing, Undo/Redo, `reclamation: NonMoving` | WholeDead → Complete. At the end of WholeDead the cycle services delayed installs (`service_installs_after_finalized`, shared with InPlaceCompact) and counts the mixed chunks it leaves (`count_unreclaimed_mixed_chunks`). No home moves; mixed chunks stay until a compacting cycle. |
| `transaction-address-offset` | Control init → Control (GCIP1 in-place witnesses) → ControlRetire → ForgetControl → Complete. WholeDead is skipped; dead bodies are retired under ControlRetire. Mixed cleaner starts `Done`. Under Redo (delayed installs, `DEFERRED_INSTALLS`) a control seal needs every committed image in its home ("install before the seal"): the seal becomes the recovery authority, and recovery replays only log entries after its cut (`control_activation` skips the streams the seal discharges and starts replay at the plan cursor), so an image logged before the cut and not installed would be lost by a crash after the seal. No commit runs during a slice, so none can land between the check and the cut. Single-version: every Control slice installs the images the cycle's E pin held (the pin ended at `Finalized`; `service_installs_after_finalized`) and fails if an image is still uninstalled (`ensure_no_uninstalled_home_images`). MVCC trace admission: the slice installs what the pins allow (`prepare_gc_reclaim`) and, while an open snapshot older than a commit still holds that commit's image, reports itself blocked; the call returns incomplete and a later call retries, and no transaction enters meanwhile (post-mark steps are exclusive) (tests `in_place_offset_tests::redo`, `in_place_offset_tests::mvcc::redo`). |
| `+ transaction-gc-offset-moving` | As above, then `compact_direct_persistent_graph` (`S/transaction_direct_gc.rs`). Over in-place homes (Undo/Redo, derived `MOVE_NEEDS_DRAINED_HOMES`) the epoch's admission comes first (below) |

**Moving epoch admission over in-place offset homes** (design 2026-11-20, Phase 4 notes; models `inplace_offset_homes`, `inplace_offset_move`). The epoch rewrites every word that names a home, so nothing keyed by an old word and no image whose payload holds old words may outlive it. Before admission the Store drains what it can (`direct_move_deferral`, `T/state/direct_moving_gc.rs`): Undo pre-images no pin needs (`VersionStore::advance`), Redo installs through its own sink (`service_installs_after_finalized`, which also polls the retirements of completed install groups), collapsed chains, post-commit undo chunk retirements. The epoch then waits while any cause holds, checked in this order (`DirectMoveDeferral`): `Snapshot` (an MVCC snapshot is open or a commit pending: the full barrier is unavailable, `Visibility::gc_barrier_available`), `GcPin` (a GC E pin), `UninstalledImage`, `StoreVersions` (the store is not drained), `ImageBody` (an image body of *this runtime's* commits is not retired: `image_retirements_outstanding`, the pending and post-commit undo chunk sets, `redo_groups_retained`). A waiting epoch is **skipped**: the call still reports the completed cycle complete (its reclamation is durable), nothing is copied, and the next completed cycle tries again; each skip is counted by cause (`moving_epochs_skipped_*`, `HomeStoreCounters`). The first GC call of a moving build bootstraps the moving control before marking and waits for the same causes (`direct_bootstrap_deferral`; the call returns incomplete with transactions allowed; `moving_bootstraps_deferred`). Under the admission `ensure_drained_homes_for_move` rechecks the same facts race-free before any latch is set, so a violation fails closed. The moving seal is a control seal and a recovery cut: recovery under it replays no log entry before its cut (rule (b) of the design), so an image chunk an earlier process left live (which no admission waits for) is never replayed into a moved home. Its carriers certify each copy's frame (`gc_record_checksum`, `certified_normalization_digest`); reopen validation over in-place homes checks the copies' frames and detached predecessors only (`validate_normalized_frames`). An explicit relocation of an unfinished exclusive trace (`transaction_persistent_gc_relocate`) waits the same way.

**Whole-dead chunk retirement.** `TxDurableLog::retire_dead_object_chunks_step` (`T/persist/gc_retirement.rs`):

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

**Mixed-chunk cleaner.** `MixedChunkCleaner` (`T/durable_gc/cleaner.rs`):

```rust
pub(crate) fn step(
    &mut self, log: &mut TxDurableLog, objects: &mut ObjectTable,
    runtime: &TransactionRegionRuntime, context: &mut GcCopyContext,
    work: usize, byte_budget: usize,
    is_live: &mut dyn FnMut(&mut TxDurableLog, u64) -> Result<bool>,
) -> Result<CleanerReport>;
```

Phases: `Select → Preflight → Scan → ValidateSource → Allocate → Copy → VerifyDestination → Finalize → Publish → ReleaseCaches → Retire → Done`, plus `Poisoned`. It copies live records out of a sealed, object-only chunk, then retires the chunk. Byte work is ranged (min 56 bytes per step). Any error installs `Poisoned`; the cleaner then refuses to run until relocation replay. It starts in `Done` under direct-offset addressing or in-place homes.

**Copy groups and certificates.**

- `GcCopyCertificate` (`T/persist/gc_copy/certificate.rs`), 264 bytes. Fields: `serial`, `epoch`, `predecessor_serial`, `kind`, `origin: GcPublicationOrigin`, `expected`, `replacement`. `validate` requires the same object, version, layout, length and checksum on both sides. The proof kind is per certificate (`is_witness`, `expected == replacement`), and the magic follows it. `GCRL2` is a physical copy, admitted where the addressing copies (`GC_COPIES_SURVIVORS`: table). `GCIP1` is a witness: original, expected and replacement are identical with no predecessor, admitted where `GC_WITNESSES_SURVIVORS` holds (both modes), with mode framing from `GcRecordFormat::validate_survivor_witness` (offsets: one region, a direct reference). Only the selected main control seal commits a witness (`T/direct_gc.rs`). Standalone GC-relocation groups and their recovery readers accept copies only. Table seals written by a `NonMoving` cycle contain GCIP1 frames; the seal magic is unchanged, and an older binary fails closed on them.
- `GcCopyBatch` (`T/copy_batch.rs`): `stage(PendingGcCopy)` enforces one scope, one epoch, increasing serials and no repeated object. `publish(...)` marks itself poisoned, rechecks cleaner admission, rechecks each source's provenance and current directory entry, and calls `TxDurableLog::publish_gc_copy_group` (`T/persist/gc_copy/publisher.rs`). That writes one GC wrapper and one LP for the group. Only after commit does it install each relocation into the resident directory. Success clears the poison.
- A copy is not a publication. Only a committed GCRL2 group redirects a source. Logical identity and record version never change.

**Control capture, seal and deferred retirement.** `ControlCaptureCycle` (`T/state/control_capture.rs`): `Initializing(ControlInitializationCursor)`, `Preparing(PreparedControlCapture)`, `Finalizing(FinalControlCapture)`.

- Preparing enumerates the whole resident table after cleanup. A survivor whose current record has a committed certificate reuses it, unless it is a witness and the cycle copies. Any other survivor gets the proof `addressing::survivor_proof` names for the cycle: a raw copy, readback and committed GCRL2 record (table addressing, `Compacting`), or a GCIP1 witness where it lies (offsets; table addressing, `NonMoving`). A witness is committed only by the seal; retirement keeps every chunk a selected carrier names. A `Compacting` cycle copies a witnessed survivor with the witness as predecessor.
- Finalizing encodes control carriers (`T/persist/gc_control.rs`), publishes the main control seal, verifies it, and installs it with `install_control_publication`. Only that installation consumes the session and moves to `ControlRetire`. It also raises `gc_epoch_floor`.
- `ControlRetire` retires history and data chunks covered by the installed control authority (`report.control_retired_bytes`, `reclaimed_chunks`). Retirement is deferred until this point: no history goes before an installed seal names its replacement. When its cursor is done the runtime clears the flags reopen set for an earlier process's leftover images (`reopen_leftovers_discharged`, M02 2.5): the installed seal discharges them.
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
| Undo/Redo logging | Supported (default) | Supported (E read through the version store) | Supported (E read through the version store) |
| Moving in table mode (Zero) | `Compacting`: yes (mixed cleaner, control copies); `NonMoving`: no (control witnesses) | Same | Same |
| Direct offset | Nonmoving | Nonmoving, or moving with `-offset-moving` | Nonmoving, or moving with `-offset-moving` (workers joined before a rebind) |
| `transaction_persistent_gc_relocate` | No | Yes (offset-moving) | Yes (offset-moving; waits for running workers) |
| Recovery format | 6 / 7 | 1 / 2 / 3 | 4 / 5 / 8 |

All three share capture, closing, resident cleanup, post-mark maintenance and recovery.

## 3.5 Crash points and recovery

Recovery entry points: `prepare_durable_gc_recovery` at open (`T/state.rs`), the manifest probe at the start of every GC call (`T/state.rs`), `recover_paged_gc_from` (`T/state.rs`), `durable_gc_recovery_required_roots` (`T/state.rs`) and `recover_gc_maintenance_objects` (`T/state.rs`).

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
| Zero + object table `NonMoving`: during preparation (witnesses) or finalization, before the seal is selected | Nothing new: witnesses live in RAM until the seal; no copy group was published | The previous authority (retained LPs, previous seal) still names every survivor at its record; the next call restarts the capture (no relocation replay) | Nothing moved; only wholly dead chunks retired |
| Zero + object table `NonMoving`: seal selected, during install, ControlRetire or ForgetControl | The seal with its GCIP1 carriers | Recovery names each survivor by its carried witness (and any later committed copy); restarted retirement protects every chunk a selected carrier names | Live records are never in a retired chunk (`zero_nonmoving_witness` model, `zero_nonmoving_gc_tests` crash tests) |
| During retirement (whole-dead or ControlRetire) | Some blocks retired | Recovered backend authority governs; process-local leases do not survive | Only proven-dead or covered sources retire; live leases block retirement |
| Offset-moving after move installation | Pending move completion | `resume_direct_move_retirement` (`S/transaction_direct_gc.rs`) finishes retirement; `can_service_persistent_gc` allows it | Application stays closed until done |
| Offsets: commit interrupted after its object bodies, before its first log entry | Bodies in the stream's data chunks; no LP | Recovery registers an aborted direct publication. The next capture abandons the stream, but its transaction floor counts only logged transactions, so the publication is not covered. A nonmoving checkpoint keeps it (an aborted member can still route old aliases). The moving epoch's normalized checkpoint drops it only when it is aborted and its stream is abandoned in the selected bundle, whose retirement then discharges the bodies (`checkpoint_abandons_stream`, `T/region_runtime/direct_chain_install.rs`); any other uncovered publication still refuses the move | Never visible; no alias names it after the move |

Tests that inject these failures include `T/durable_gc/cleaner.rs` (`fail_after_next_relocation_commit_for_test`, `fail_after_next_copy_increment_for_test`), `T/copy_batch.rs` (`fail_after_install_for_test`), `T/durable_gc_integration_tests/reference.rs` (`reference_gc_real_io_fault_process_exit_and_cold_recovery`), and `S/transaction_gc_schedule/tests/{crash.rs,reference_crash.rs}`.

## 3.6 Adding a variant: persistent collector

Every place a new collector must be named or registered, in the order that
keeps the tree compiling. Several collectors can be compiled at once, so a
collector has a feature of its own but no `Selected*` alias and no
build-script check: each store binds one (3.2.4). Steps marked *optional*
are needed only for the reason given. The contract of each item is in its
`///` docs (`PersistentCollector`).

1. **Public identity.** `T/collector.rs`: a `TransactionPersistentCollector`
   variant (with a doc line), an arm in `dispatch_collector!`, an entry in
   `ALL` (declaration order; it carries no meaning), and an arm in `manifest_code` with a recovery
   code per addressing profile. Codes 1-8 are taken and durable; never reuse
   one (bits 0-3 of the manifest byte; bits 4-5 are the logging scheme).
   Decide where the collector sits in `impl Default`.
2. **Collector type.** `T/collector.rs`: a unit type and
   `impl PersistentCollector`: `KIND`, `AVAILABLE` from the feature, the
   structural `SYNCHRONOUS`, `OFFSET_RELOCATION` and
   `RECOVERS_RETAINED_CURSOR`, an unused `CONTEXT_MARKER` (0-2 are taken;
   `from_context_marker` finds it through `ALL`), and `RECOVERY_FORMAT =
   manifest_code(..)`. `INCREMENTAL`, `INTERLEAVED_MARKING`, `MOVING_EPOCH`
   and `MOVING` are derived. Override `validate_gc` only for an extra rule
   of this collector alone. Extend the literal tables of the tests in
   `T/collector.rs` (`manifest_codes_are_the_durable_table`,
   `collector_constants_match_the_build_golden_values`,
   `moving_epoch_follows_offset_relocation_and_addressing`).
3. **Marking step.** `T/collector.rs`: in the type's
   `impl PersistentCollector`, override `advance_trace` under
   `#[cfg(feature = "transaction-gc-<name>")]`, delegating to a
   `TransactionState` method with the algorithm in its own
   `T/state/<name>.rs` declared under the feature (as `state/reference.rs`,
   `state/retained_graph.rs`, `state/parallel_snapshot.rs`). Reuse `GcGraph`
   (`T/durable_gc.rs`) over `RetainedGraphView`. Publish marks only through
   `PagedDurableGc`: `slice` (`T/durable_gc/paged/retained.rs`) or
   `import_completed_mark` + `finish_completed_import`
   (`T/durable_gc/paged/completed_import.rs`). If compiled out, the
   provided `advance_trace` reports the collector unavailable. Increment
   `report.slices` once per step that did work: the cycle loop's
   `max_slices` bound reads only that counter. A new
   `TraceStep` outcome is a variant under the feature and an arm in the
   cycle loop (`advance_paged_gc_cycle`). With `OFFSET_RELOCATION`, override
   `quiesce_for_relocation` (also under the feature) if the marker reads E
   outside GC calls.
4. **Per-cycle state.** *Optional, for a marker with state between GC
   calls* (as ParallelSnapshot's worker threads): a field of
   `RuntimePagedGc` (`T/state.rs`) under the feature, and, if a call may
   return while the marker works, an early report as
   `parallel_trace_waiting_report` is in `S/gc.rs` (`collect_paged_cycle`).
   Feature-gated paths in `T/retained_view.rs`, `T/direct_gc.rs` and
   `T/durable_gc/paged.rs` list the collectors that use them: add the feature
   where the new collector shares the path.
5. **Cargo feature.** `crates/wasmtime/Cargo.toml`:
   `transaction-gc-<name> = ["transaction"]`; root `Cargo.toml`: the
   passthrough `transaction-gc-<name> = ["transaction", "wasmtime/transaction-gc-<name>"]`.
   *Optional:* add it to the default feature sets (both files) only if it
   becomes the default.
6. **No `Selected*` alias, no build-script check, no const-assert pin.**
   Collectors are not exclusive; `AVAILABLE` is the only feature read.
7. **`TransactionComponentConfig`.** `validate` (`T/components.rs`) checks
   `persistent_collector.validate()` and the matrix: no edit.
   `TransactionBuildComponents` names no collector. Extend the collector list
   of `file_storage_requires_a_compiled_compatible_collector`
   (`T/components/tests.rs`).
8. **Compatibility matrix.** `T/components/compatibility.rs` reads
   `OFFSET_RELOCATION` (rule 5) and `default_collector`: no edit unless the
   collector needs a new rule (document it in M00 0.3). Add the variant to
   `COLLECTORS` in `T/components/compatibility_golden.rs`, regenerate
   `compatibility_golden.txt` (its build header records each collector
   feature: extend `build_header`), and extend
   `T/components/compatibility/tests.rs`. Check that
   `TransactionPersistentGcSchedule::default` still validates.
9. **Tests.** Model them on `T/durable_gc_integration_tests/reference.rs`:
   format-tag rejection, swapped sidecars, crash and reopen, comparison
   runs; marker unit tests in `T/state/<name>/tests.rs`. Review test `cfg`
   lists naming collector features (`git grep 'transaction-gc-' --
   crates/wasmtime/src`). Root-level tests calling
   `transaction_persistent_gc` (`tests/transaction_offset_mutator.rs`,
   `tests/transaction_lifetime_stress.rs`) run with the default collector.
   *Optional:* a TLA+ model under `TLA/` if the marking protocol is new.
10. **Scripts.** No script enumerates collectors; `BASE_FEATURES` of
    `scripts/transaction-cc-bench.py` holds the default collector feature.
    *Optional:* a row of the build server's check list.
11. **Manual.** 3.2.1 to 3.2.6 and 3.4.8 of this manual, M00 0.1, 0.3
    and 0.4.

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
| `transaction/in_place_home_tests.rs` (`persistent_gc_compacts_mixed_chunks_with_in_place_homes`, `mixed_chunk_compaction_recovers_under_every_cut`), `transaction/in_place_gc_tests.rs` | Undo/Redo: whole-dead reclamation, in-place compaction, concurrent markers reading E through the store |
| `transaction/zero_nonmoving_gc_tests.rs` | Zero + object table `NonMoving` (item D), every available collector: witnesses, no copies, unmoved records, kept mixed chunk counted, carried witnesses, a later `Compacting` cycle copies the witnessed survivor; process crashes (subprocess exit) at every postmark step of a `NonMoving` cycle and inside a following `Compacting` cycle |
| `store/transaction_gc_schedule/{tests,pressure_tests}.rs`, `tests/{crash,reference_crash}.rs` | Scheduler, pressure, crash |
| `store/transaction_direct_gc/tests.rs`, `tests/overlap.rs` | Offset moving |
| `transaction/cxl_failure_tests.rs`, `transaction/direct_chain/shortening_tests.rs` (`normalized_changed_topology_*`) | Serialized power-cut profile of a commit and a collection with cold recovery (in-process cuts only; cuts inside a capture preparation need process isolation); normalized checkpoint coverage |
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
| `parallel_offset_move/` | `ParallelOffsetMove.tla` | `ParallelSnapshot` under offset-moving: workers joined before a move (`NoRetiredRead`), kept logical marks (`MarksExact`), commits never inside a move (`PublishedBacked`), F closing (`SurvivorsCoverLive`) |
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
| `inplace_gc_view/` | `InPlaceGcView.tla` | The marker's E view of in-place homes through the version store, GC E pins, resumed closing (Undo, Redo); M06 6.5 |
| `inplace_version_store/` | `InPlaceVersions.tla`, `InPlaceMvcc.tla`, `InPlaceMvccRedo.tla`, `InPlaceMvccGuard.tla` | The version store: retention, install, MVCC registration, no rebase under an E pin; M06 6.8 |
| `mvcc_snapshot_gc/` | `MvccSnapshotGc.tla` | GC beside MVCC snapshots (step 7): which steps run while snapshots are open and commits pending; M06 6.6 |
| `zero_nonmoving_witness/` | `ZeroWitness.tla` | Zero control capture that witnesses (`NonMoving`) or copies (`Compacting`) survivors, seal-protected retirement, one crash anywhere: `LiveRecoverable`, `CarriersMatchBytes`, `NonMovingCopiesNothing`, `CompactingMovesSurvivors` (item D) |

Not GC-specific (listed for completeness): `certification_shards`, `user_permit_stripes`, `worker_stream_lease`, `rust_alloc_chunks`, `stream_authority_cache`, `table_borrowed_*`, and the other `offset_*` read/barrier suites.

## 3.9 Known limits

- **In-place homes are not copied under certificates.** Under Undo/Redo with the object table, control capture never starts and the sliced mixed cleaner starts `Done`; after `WholeDead` the postmark runs one quiescent compaction (`PagedPostmark::InPlaceCompact`, `T/state.rs`) under exclusive GC with a single attached Store, then `Complete`. There is no control retirement. Covered by `persistent_gc_compacts_mixed_chunks_with_in_place_homes`.
- Undo/Redo run with both addressings and every policy; both accept MVCC (Undo 6a, Redo 6b; on offsets since phase 3 of the in-place offset design). All three collectors are accepted. On offsets they take the offset control path with frame witnesses and never compact; under `transaction-gc-offset-moving` the moving epoch runs over in-place homes (since phase 4) only when the home version store is drained and this runtime's image bodies are retired, and is skipped otherwise (3.4.7). Under a workload whose MVCC snapshots never all end, the epoch never runs (`moving_epochs_skipped_snapshot`).
- **Redo + MVCC on offsets: the control seal waits for long snapshots.** A snapshot that stays open across interleaved marking holds the images of commits made during the cycle out of their homes; the seal needs them installed, so the cycle completes only after the snapshot ends, and no transaction enters meanwhile (post-mark steps are exclusive) (`installs_blocked_by_snapshot`).
- **A leftover image chunk is retired by the next completed cycle, not at reopen.** Reopen notes a live undo or redo image chunk an earlier process left (`note_leftover_image_chunks`, or `block_image_log_retirement_at_reopen` for a possible uncommitted undo image) and commit-time image-log retirement waits until that cycle (M02 2.5). The next completed cycle's capture takes the leftover's stream (abandoned: every application stream of a quiescent capture is) and `ControlRetire` retires its image chunks below the captured floor, with the image-log blocks the commits kept. When the control retirement cursor is done (the `ControlRetire` step, or `resume_direct_moving_sources` on the moving path) the runtime clears both reopen flags (`reopen_leftovers_discharged`; the failure origin of the block stays), since recovery under that seal reads none of the leftover's entries; commit-time retirement resumes in the same process (since 2026-11-22; model `logging-retirement-model --seal-cut`). Builds that run no capture (Undo and Redo on the object table) keep the flags for the process. Test `in_place_offset_tests::leftover` (Undo, Redo, moving and not).
- **Root records pin chunks under in-place compaction.** A chunk that holds a committed root record of a persistent global or table is never retired (`chunk_contains_retained_records`), so about one chunk per such global or table stays even after compaction moved every live object out (`persistent_gc_compacts_mixed_chunks_with_in_place_homes`).
- **GC beside MVCC snapshots is partial (step 7).** Marking runs beside open snapshots; reclamation waits for no snapshot older than E; under Zero offset addressing reclamation waits for no snapshot at all (`RECLAIM_NEEDS_QUIESCENCE`); in-place compaction needs the full barrier; under Redo on offsets the control seal waits for the installs an open snapshot holds back. A deferred step leaves the cycle for a later call (`steps_deferred`).
- **NonMoving reclamation fragments.** A `NonMoving` cycle never reclaims a chunk that holds any live object, so one live object can pin a chunk of garbage indefinitely. The GC report counts it per cycle (`unreclaimed_mixed_*`); a later `Compacting` cycle copies the survivors out and retires the chunk, unless retained metadata (for example type-layout records) still holds it, as for any compaction. Under Zero + object table, `ControlRetire` still retires chunks of only superseded versions and dead records, which `WholeDead` keeps; a chunk that holds a live record stays. Covered by `in_place_gc_tests::nonmoving` (all collectors, Undo and Redo, a reopen, a crash after the whole-dead pass, a mode change mid-cycle), `zero_nonmoving_gc_tests` (Zero + object table) and `compatibility::tests::non_moving_reclamation_needs_every_moving_step_to_be_skippable`.
- **Direct-offset addressing is nonmoving** unless `transaction-gc-offset-moving` is compiled. Mixed chunks are not cleaned; dead bodies retire only under ControlRetire.
- **Reference** keeps the whole live set in RAM and runs unbounded. It cannot interleave or be sliced.
- **ParallelSnapshot** also keeps the whole live set in RAM. Under offset-moving, an explicit rebind (`transaction_persistent_gc_relocate`) waits for running workers to finish marking.
- Exactly one Store may be attached while a durable cycle runs. Persistent GC never runs inside a guest frame.
- Copy and reclamation phases are always exclusive, even in interleaved cycles.
- Objects that die during an interleaved cycle survive until a later cycle.
- Budgets bound slices, not wall time, RAM or disk. Backend allocation and retirement metadata scans are synchronous. Control preparation in moving builds has explicitly unbounded calls (`control_prepare_unbounded_*`).
- Copy-stream chunks and relocation records stay protected until a certified control boundary retires them. The code does not claim bounded long-run copy storage (`T/persist/gc_copy.rs`).
- Physical maintenance left after a completed seal is not resumed on reopen. It waits for a fresh cycle.
- Scheduling is process-local and has no background thread.

## 3.10 Open questions

1. `PagedPostmark::PgcHistory` (`T/state.rs`) is handled but never assigned. PGC history retirement appears unreachable. Is it dead code or awaiting a caller?
2. `docs/shisoft/2026-11-04-automatic-gc-results.md` says default builds keep the exclusive mode and MVCC builds interleave. The code (`S/transaction_gc_schedule.rs`) interleaves whenever the default collector is incremental, which includes the default `RetainedGraph` build without MVCC. Which is intended?
3. If no collector feature is compiled, `Default` returns `RetainedGraph`, which then fails validation. Is a build without any `transaction-gc-*` feature supported at all?
4. `ParallelSnapshot` and `Reference` report `supports_moving_objects() == true` in table mode. That relies on the shared mixed cleaner and control copies, not on the collector. Should the capability move off the collector type?
5. For control-install failures in table mode, the code keeps the cycle and returns the error. The public docs require reopening only for the offset-moving build. Is in-process retry after an uncertain seal supported in table mode?
6. `GcAdmissionMode::RetainedTrace` and `RetainedPreparation` take the same runtime admission as `Durable` in the single-version build; under MVCC every non-`Exclusive` mode may take a trace admission (step 7).
