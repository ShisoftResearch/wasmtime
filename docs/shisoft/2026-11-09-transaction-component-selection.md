# Selecting transaction components

The system has four component dimensions: concurrency control, version
visibility, storage, and our transactional collector. A shared coordinator owns
the rules that make them compose safely. This is separate from the WebAssembly
Component Model and from Wasmtime's original WasmGC algorithms.

The [non-MVCC interleaving qualification](2026-11-09-single-version-gc-interleaving-results.md)
records the implementation and checks for visibility-independent marking.
The [component contracts](2026-11-09-transaction-component-contracts.md) define
the reusable boundaries. This guide maps those contracts to the running
Wasmtime implementation and its public configuration. The
[interface map](2026-11-09-transaction-component-map.html) shows the boundaries
and selectable combinations. Evaluation and additional implementations are in
the [backlog](2026-11-09-transaction-component-backlog.md).

## What can be selected

| Dimension | Implemented choices | Selection time | Current integration |
| --- | --- | --- | --- |
| Concurrency control | Lock-based, no-wait abort, strict 2PL, optimistic validation, timestamp ordering, wait-die, wound-wait | Build | One concrete implementation of `TransactionConcurrencyControl`; Cargo rejects multiple policies. |
| Visibility | Single-version, MVCC | Build | `TransactionVisibility` and its selected implementation own snapshots and version reads. |
| Storage | Volatile, file-backed, internal DAX research paths | Setup | TMemory storage and durable-log backend ports sit below common transaction/publication ordering. The checked public configuration exposes volatile and file-backed storage. |
| Transactional GC | **One** retained-graph persistent collector | Setup fixes the implementation; cycle start fixes its mode | Existing graph/page-store ports and the coordinator implement capture E, tracing, final sealing and authorized reclamation. |

Exclusive versus interleaved marking is a mode of the same collector.
Manual versus automatic maintenance is scheduling. Neither is an extra GC
algorithm. `CurrentStatePersistentGc` and its metadata integration are internal
adapters, not independent collector choices. The small DGC oracle remains test
and development infrastructure, not a second selectable production collector.

The sole persistent collector is dormant in a volatile configuration. Volatile
transactional objects still have our own `Store::transaction_gc` reclamation.
Original WasmGC remains responsible for its own managed objects.

These dimensions are choices of implementation, not permission to mix arbitrary
implementations during one transaction. Changing CC or visibility requires a
different build. Storage is established before instantiation. A recovered GC
cycle keeps its recorded mode even when a later call supplies different defaults.
This interface does not promise that an existing durable store can be reopened
under any different CC/visibility build; cross-build compatibility is separate
qualification work, not an implicit migration facility.

## Shared rules are not independent configuration knobs

All supported compositions retain stable object identity, typed reads and root
registration, atomic commit/abort, publication ordering, scan-based recovery,
source protection, and publish-before-reclaim. The coordinator owns admission
and decides when a caller holds an application or maintenance permit. A backend
cannot declare a commit by merely finishing a write, and a collector cannot
free storage merely because an object was not marked in an incomplete batch.

Our current collector requires an exact retained E, post-E publication coverage,
latest-F survivor selection for interleaved cycles, resumable checkpoints in the
main log, and validated replacement authority before history reuse. A future
collector could use a different proven reachability mechanism, but would still
have to discharge the same identity, recovery and reclamation obligations.
We do not expose those safety steps as mix-and-match flags.

The full resident object table and scan reconstruction remain fixed mechanisms.
There is no selectable persistent directory, radix address index or object-table
cache. Default GC/recovery buffers do not gain a new RAM bound. Optional existing
experimental GC buffer limits remain tuning parameters, not component choices.
There is no backward-compatibility layer in this design.

## Compatibility matrix

Each row applies to all seven existing CC build choices. “Supported” here means
the implementation admits the composition under these conditions; it does not
claim that every row has identical test coverage or measured performance.

| Storage | Visibility | Persistent collection mode | Scheduling | Status and conditions |
| --- | --- | --- | --- | --- |
| Volatile | Single-version or MVCC | Not applicable | Volatile collection at safe host boundaries | Supported public setup; no restart guarantee. |
| File-backed | Single-version or MVCC | Exclusive | Manual or automatic | Supported checked native-object persistence. |
| File-backed | Single-version or MVCC | Interleaved marking | Manual or automatic | Supported for one Store with protected, reconstructible E records; marking increments alternate with guest calls. Capture, closing, copying and reclamation remain exclusive. |
| File-backed | Either | No new cycle requested | Manual | Supported. The collector is available but no new cycle is started by configuration. An unfinished recovered cycle still needs service. |
| Volatile | Either | Persistent collection | Automatic | Rejected; process-local storage is not checked durable storage. |
| Internal DAX | Either | Dependent on native capabilities | Internal research setup | Not selectable through the checked public facade. Hardware verification and a checked public adapter are backlog work. |

Every public durable composition also requires the current checked module
subset: exact retained module bytes, one module instance, supported native
transactional object roots, no imported transactional roots and no transactional
tables. Persistent linear-memory recovery is not established by reserving a
`memory_path`. Cross-process coordination and GC inside live Wasm frames remain
outside this contract.

Compatibility is checked at the point that owns the necessary facts:

| Checkpoint | Checks |
| --- | --- |
| Build | Exactly one CC implementation; compile the requested visibility implementation. |
| Pure configuration validation | Requested build matches the linked library; schedule/budgets are valid; automatic persistent maintenance has durable storage. |
| Storage setup | Engine/module ownership, checked module subset, paths, explicit create/open operation, manifest and accepted storage evidence. |
| Maintenance admission | Safe host boundary, one participating Store, no active/suspended transaction, appropriate storage and source protections. |
| Recovery/cycle resumption | Actual durable schema, retained context, accepted checkpoint and recorded cycle mode. New process defaults cannot override them. |

`validate()` is therefore a useful preflight, not an assertion that a future
backend read or maintenance call cannot fail.

## How someone selects a composition

### Build the intended CC and visibility

For example, build optimistic validation with MVCC:

```console
cargo build -p wasmtime --no-default-features --features cranelift,wat,gc-drc,transaction-cc-optimistic-validation,transaction-mvcc
```

Use `--no-default-features` because the default feature set already selects
lock-based CC. The feature-to-policy mapping is:

| Policy | Feature |
| --- | --- |
| Lock-based | `transaction-cc-lockbased` |
| No-wait abort | `transaction-cc-nowait-abort` |
| Optimistic validation | `transaction-cc-optimistic-validation` |
| Strict 2PL | `transaction-cc-strict-2pl` |
| Timestamp ordering | `transaction-cc-timestamp-ordering` |
| Wait-die | `transaction-cc-wait-die` |
| Wound-wait | `transaction-cc-wound-wait` |

Add `transaction-mvcc` for MVCC; omit it for single-version visibility. An
embedding application's Wasmtime dependency must likewise disable default
features and request the intended feature set. Cargo feature unification must
not pull in a second CC through another dependency. `TransactionBuildComponents::compiled()`
reports the choices actually linked into the application.

### Configure storage and the collector before instantiation

The following is an embedding fragment. `engine`, `module` and `store` have
already been created; the module was compiled with retained Wasm bytes for
checked persistence. The parent directory must exist.

```rust
use wasmtime::{
    TransactionBuildComponents, TransactionComponentConfig,
    TransactionConcurrencyPolicy, TransactionPersistentCollector,
    TransactionPersistentGcSchedule, TransactionStorageConfig,
    TransactionStorageMode, TransactionVisibilityMode,
};

let mut components = TransactionComponentConfig::new(
    TransactionStorageConfig::FileBacked {
        memory_path: "bank-store/bank.memory".into(),
        log_path: "bank-store/bank.log".into(),
        mode: TransactionStorageMode::Create { log_blocks: 64 },
    },
);
components.build = TransactionBuildComponents {
    concurrency_control: TransactionConcurrencyPolicy::OptimisticValidation,
    visibility: TransactionVisibilityMode::Mvcc,
};
components.persistent_collector = TransactionPersistentCollector::RetainedGraph;
let mut schedule = TransactionPersistentGcSchedule::default();
schedule.gc.interleave_transactions = true;
components.automatic_gc = Some(schedule);

// Reject mismatched builds and incompatible schedules before file creation.
components.validate()?;
store.configure_transaction_components(&module, &components)?;
// Instantiate the application only after successful configuration.
```

For recovery, use `TransactionStorageMode::Open` with the same paths and exact
module. It never falls back to creation. To select volatile storage, use
`TransactionComponentConfig::new(TransactionStorageConfig::Volatile)` and leave
`automatic_gc` as `None`. Volatile modules need no durable manifest or retained
Wasm bytes; the module argument provides the engine context for setup.

The facade calls the existing checked create/open and scheduling operations; it
does not introduce a second commit or recovery path. Pure profile, engine,
module and path preflight failures do not establish storage. Backend setup is
not an atomic multi-file operation: after a backend or post-setup scheduler
failure, discard the Store, following the existing storage API contract.

### Select maintenance policy

Leave `automatic_gc` as `None` for manual maintenance. Use the existing
`Store::transaction_persistent_gc` with `TransactionPersistentGcConfig`; set
`interleave_transactions` for either visibility implementation. The retained
collector capability and checked storage/admission contract enable this mode;
application MVCC is independent. Respect the report's
`transactions_allowed` flag before executing more application work. Incomplete
progress alone does not grant admission. Budgets express work, not a wall-clock
pause guarantee.

Automatic schedules default to interleaved marking in both visibility builds;
manual `TransactionPersistentGcConfig::default()` remains exclusive. Explicitly
set the flag to select a different new-cycle mode.

Automatic schedules are process-local and must be configured again on reopen.
They do not replace the persisted cycle state. Disabling automatic scheduling
does not abandon a cycle; manual calls or re-enabled scheduling must finish it.

Automatic scheduling has three caller-visible cases:

- `TransactionPersistentGcBackpressure` is a refusal **before guest execution**.
  The same call can be retried at a later host opportunity; inspect status for
  maintenance failures or pressure holds instead of assuming every retry can
  immediately restore capacity.
- Maintenance after an executed call preserves that call's success or trap.
  Check `transaction_persistent_gc_status().last_error` for a maintenance error.
  Do not replay an already executed transaction merely because later GC failed.
- There is no background collector thread. After the last guest call, an idle
  host/event loop can call `poll_transaction_persistent_gc()` to service work.
  Check its returned status, including `last_error` and admission, as well as
  the method's own result.

These rules are part of the adapter/scheduler contract. A future engine must
provide equally clear execution-versus-maintenance outcomes.

## Interface fit in the current code

| Contract boundary | Existing implementation | Fit or targeted change |
| --- | --- | --- |
| CC access, validation and release | `concurrency::TransactionConcurrencyControl`, `ConcurrencyControlState` | Kept the concrete compile-selected path; exposed its existing enum through the public adapter. |
| Snapshot/version reads | `visibility::TransactionVisibility` | Kept the existing implementation; exposed its compiled mode as a value. |
| Storage effects | `TMemoryBackendStorage`, `TxDurableLogBackend` | Kept common transaction ordering above backend-specific effects. The public facade delegates file setup; it does not expose internal DAX prematurely. |
| Fixed graph reads | `durable_gc::GcGraph`, `RetainedGraphView` | Already separates tracing from Wasm object/layout decoding. Retention selection belongs to the adapter. |
| Immutable metadata publication | `durable_gc::page_store::GcPageStore` | Already separates page creation from main-log publication; publication errors require replay. |
| Admission, final cut and safe reuse | `TransactionRegionRuntime`, `state`, `persist` | Kept shared protocol ownership and authority checks. The broad internal `TransactionPersistentGc` hook is not exported as a portable plugin API. |
| Composition and preflight | `TransactionComponentConfig`, `Store::configure_transaction_components` | Small new adapter facade; validates requirements and delegates existing operations. |

The language-independent contract can be implemented by another engine without
adopting Wasmtime's `Store`, `TransactionState`, `ObjectTable` or pointers. Its
adapter must supply the logical operations and discharge the same obligations.
This is an interface specification and a working Wasmtime binding, not a claim
that an OCaml/Wizard binding or a standalone portable implementation exists.

## Extending or transferring a component

For another implementation, declare its guarantees and required operations
first: isolation/visibility behavior for a CC pair, durability and recovery
effects for storage, or graph/retention/checkpoint/reclamation requirements for
a collector. Implement the smallest applicable ports and keep engine-specific
representations inside the adapter. Reuse the coordinator rather than copying
its publication ordering into the new component.

Register the implementation at its actual selection point and extend the
compatibility rules. A new CC updates the build selection; a backend updates
construction and capability validation. A second collector must provide its
complete lifecycle and recovery format/binding, not just a new tracing loop or
enum variant. Unsupported combinations must fail explicitly. A different engine
can use native abstract types/functions for these same contracts.

Qualify the new component's obligations before advertising it as selectable.
Changing an incompatible durable representation requires explicit rejection;
this design adds no migration or backward reader. The actual substitution and
performance demonstrations remain separate backlog items.

## Acceptance and remaining work

This first milestone is component inventory, contracts, compatibility,
selection and an implementation fit check. Its test evidence is recorded in
the backlog's validation section. It does not complete the thesis performance
claim, a second collector, all-policy qualification, cross-program persistence,
or academic agreement on the final thesis scope.
