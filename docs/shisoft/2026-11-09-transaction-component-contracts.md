# Transaction components: contracts, composition and engine adapters

Design and source-fit review, November 9, 2026. Runtime baseline: `transaction`
at `cf668e7b8d`, extending the component-selection facade in `c112bd8742`.
This document specifies the boundaries of the system. The operation names in
the contract tables are conceptual unless a current Rust symbol is explicitly
named. They are not a new public plugin ABI or a claim that the implementation
has already been extracted from Wasmtime.

The [November meeting review](2026-11-09-november-recording-follow-up.md) asks
for useful component choices, a clear account of their interfaces, and evidence
about the cost of flexibility. This document addresses the interface and
composition part. Additional implementations, a second-engine demonstration and
matched performance experiments remain backlog work. Existing correctness
results support the current implementation; they do not qualify every possible
composition of these contracts.

## Decision and scope

Use four component dimensions: **concurrency control, version visibility,
storage, and transactional garbage collection**. Keep a shared coordinator
responsible for the ordering that makes their combination safe. An engine
adapter supplies typed accesses, root handles, layouts and execution boundaries.
These are responsibilities, not a requirement to create six new Rust objects.

There is **one implemented durable collector**: retained-graph tracing with
durable progress, final survivor selection, relocation and authorized storage
reclamation. Exclusive and interleaved marking are execution modes of that
collector. Its MVCC wrapper, batch sizes, scheduling thresholds and volatile
object cleanup are not additional interchangeable persistent GC algorithms.

The first portability target is a reusable semantic contract with small ports
that already resemble the code. In particular, reuse `GcGraph` and
`GcPageStore`, which already separate tracing from engine object representation
and main-log persistence. Do not export the large internal
`TransactionPersistentGc` trait as the portable boundary: it accepts
`TransactionState` and `ObjectTable` and describes Wasmtime integration.
It can remain an internal adapter while the core ports become clearer.

Application visibility and GC history retention are separate. Single-version
transactions read current values under their CC policy; the collector reads its
protected E records. Retaining those records for GC does not enable snapshot
reads for application transactions. See the
[non-MVCC qualification](2026-11-09-single-version-gc-interleaving-results.md).

The shared rules retain the whole resident object table in RAM and rebuild it
by storage scanning. They require neither a persistent address directory nor
an object-table cache, nor globally bounded working metadata. All GC persistence
uses the main storage/log protocol. Original Wasmtime/WasmGC collection remains
an engine service; this design changes no original WasmGC algorithm. Format
changes may reject incompatible stores; no backward-compatibility or migration
layer is part of this contract.

## Responsibilities and ownership

| Part | Owns and decides | Must obtain from another part |
| --- | --- | --- |
| Engine/compiler adapter | Wasm operation lowering, module/type binding, typed field/array access, safe reference creation, registered host roots, guest execution state | Coordinator admission and transaction result; object identities and checked value/layout operations |
| Shared coordinator | Transaction/cycle lifecycle, admission, root publication, promotion identity, ordering of certification/publication/recovery, physical-retirement authorization | CC decisions, visibility selections, storage acknowledgments, GC progress and survivor evidence |
| CC policy | Conflict acquisition, validation/certification and victim/wait decisions within the selected isolation contract | Logical access keys, observed versions, transaction identities and ordered terminal outcomes |
| Visibility policy | Snapshot registrations, selection of committed values, reader/version lifetime, MVCC publication/pruning rules | Validated commits and storage-backed version availability; coordinator barriers |
| Storage implementation | Allocation, immutable record reads/appends, flush/fence, accepted publication scan, relocation provenance and physical retirement | Exact dependency sets, commit/checkpoint payloads, and validated retirement authority |
| Transactional collector | Trace work, discovered/scanned state, checkpoint batching, conservative survivor selection and maintenance progress under its declared protocol | Fixed typed graph view, retained sources, registered roots, main-log checkpoint service and coordinator exclusion |

CC and visibility are separate responsibilities but a **qualified pair**.
A CC policy's ordinary current-version validation is not automatically the
right validation for snapshot reads. Similarly, a storage implementation that
can append bytes is not automatically a durable-GC-capable backend.

The coordinator is a specification of shared invariants, not a new central
service, event bus or universal configuration object. Current operations can
remain distributed across `state.rs`, the region runtime, visibility and
persistence modules. Their ordering must have one documented owner. Avoid
extra dispatch on every object access merely to make the diagram symmetrical.

```mermaid
flowchart TB
    A[Application and compiler lowering] --> H[Engine adapter: typed operations and roots]
    H --> K[Shared coordinator: lifecycle and publication order]
    K <--> CC[Concurrency control]
    K <--> V[Version visibility]
    K <--> G[Transactional GC protocol]
    G --> R[Fixed graph read port]
    R --> H
    G --> P[Checkpoint and maintenance ports]
    K --> S[Storage: accepted publications and recovery]
    P --> S
    S --> L[Main sequential payload log]
```

The arrows denote permitted calls/data dependencies, not simultaneous threads.
Today GC runs synchronously at quiescent host boundaries in one attached Store.

## Portable values and capabilities

An implementation may use Rust newtypes/borrows, OCaml abstract types, or opaque
Virgil handles for these concepts. No interface argument needs a Wasmtime
pointer, `Store`, `TransactionState`, `ObjectTable`, or a runtime type index.
An adapter may privately retain such state while implementing an operation.

| Value | Meaning and lifetime |
| --- | --- |
| `DomainId`, `ObjectId` | Storage/object identity scope and logical object identity. Allocation, promotion and relocation preserve valid aliases. Old handles cannot alias a newly allocated identity after retirement/reuse. |
| `TxId`, `CycleId` | Unique attempt/cycle identity in its domain. A retry is distinguishable from the failed attempt. Persisted cycle identity must not collide after reopen. |
| `AccessKey` | Typed logical conflict unit: object, global slot, table element/range, memory granule or size metadata, with its domain. Its definition must match both CC and visibility. Supporting a transactional key does not imply its durable persistence is supported. |
| `VersionId`, `SnapshotLease` | Logical application version and reader registration. A physical copy is not a new application version. Snapshot leases are process-local and released by transaction completion/abort. |
| `RootHandle` | Registered, scoped or owned usable reference. Copying/transferring it preserves the root obligation. An integer ObjectId is not a substitute for registration or permission to resurrect an object. |
| `LayoutId`, `TypedValue` | Stored layout identity and validated scalar/reference value. Function and external leaves carry stable logical identities with explicit rebinding rules, not machine addresses. |
| `CutDescriptor`, `GraphLease` | Exact committed cut plus the retention obligation that makes its typed reads repeatable. A cut is reconstructible durable data; a live lease is process-local authority derived from that data. |
| `RecordRef`, `SourceLease` | Immutable storage record reference and protection for its physical backing. References are qualified by storage incarnation/generation. A source lease does not establish logical liveness. |
| `AppendReceipt`, `PublicationAuthority` | Receipt identifying the exact append, and validated evidence that a complete publication and its dependencies are accepted. Neither a raw address nor a RAM flag is sufficient. |
| `MaintenancePermit`, `RetirementAuthority` | Non-forgeable-in-the-interface capabilities for exclusion and a particular covered retirement scope. They are recreated by validation after recovery, not deserialized process pointers. |

These distinctions need not cause allocation or serializing more metadata.
Most already exist as types or state transitions. Strongly typed wrappers can
expose their meaning without changing the record format. Every capability is
scoped to its domain, incarnation, attempt/cycle and intended operation; stale
or mismatched capabilities fail before changing shared state.

The reference contract is closed: allocation, valid typed reads, promotion and
registered-root transfers produce usable references. Tref identity survives a
transaction where permitted by the language, but write/read permission still
comes from the current transaction. A reference escaping in a transaction's
result must be registered by the engine adapter before a subsequent collection.
Scalars carry no object-root obligation. A transaction-local object that remains
usable but is not persistently reachable belongs to volatile transactional
storage; persistent GC must not serialize its volatile body merely to keep a
persistent target alive. The root adapter supplies those target identities.

## Operations: transaction, conflicts and visibility

This is a semantic protocol. It preserves the existing distinction between
object version staging and linear-memory undo; it does not require rewriting
all writes into a new storage strategy.

| Operation | Preconditions, result and effects | Failure rule |
| --- | --- | --- |
| `begin(domain) -> TxLease` | Admission is open. Allocate attempt identity, register visibility snapshot and conflict state. No durable application effect. Nested execution follows the existing language/coordinator rules. | Unwind partial registrations; no half-started transaction becomes usable. |
| `access(tx, key, kind, observed_version) -> Decision` | Active transaction; logical key and read/write kind are validated. CC records the access and returns allow, wait/retry, abort-self or request-abort-other. | Coordinator performs victim rollback before using conflicting ownership. A policy cannot undo an already accepted commit. Waiting must follow the selected policy's documented progress behavior. |
| `read(tx, key, typed_request) -> value + version` | Consult private staged writes first, then the selected visibility policy. A snapshot read selects its eligible committed version; scalar/struct/array bounds and layout are validated. | Missing required history, invalid reference/layout or conflict is explicit; never silently substitute a newer value. |
| `stage(tx, key, typed_value)` | Check transactional permission, record tentative state and rollback information. Before an in-place durable write, establish the required durable undo protection. | Roll back only the attempt's tentative changes. Prepared object bodies alone do not publish an update. |
| `certify(tx, observations, writes) -> CommitPermit` | Freeze the transaction's write set; apply the qualified CC/visibility validation and hold its certification/exclusion until publication is ordered. | Conflict ends or retries the transaction according to language semantics. No durable commit decision has occurred. |
| `publish(tx, permit, body/root/layout changes) -> CommitOutcome` | Coordinator drives existing data-before-decision storage ordering, then visibility/current-root installation and release. Root and object publications belong to one accepted transaction outcome. | Distinguish definitely not committed from accepted and outcome-unknown. An acknowledgment error is not proof of abort. |
| `finish(tx, outcome)` | Release locks, snapshot registrations and temporary promotion/undo state in the correct terminal order. Accepted values remain committed. | Cleanup failure after accepted publication requires reconciliation; it cannot turn a committed transaction into an ordinary abort. |
| `prune_versions(horizon)` | Visibility may remove RAM history no active reader needs; coordinator/storage still preserve all GC and recovery dependencies. | Unresolved ownership or retention keeps the version/source protected. |

`CommitPermit` is a conceptual name for the existing certification/terminal
commit interval. It does not introduce a second commit, a distributed two-phase
protocol or a new log record. The policy must not call storage publication
directly. Conversely, storage durability does not certify a transaction's
isolation. The coordinator combines both obligations before reporting success.

The runtime's isolation statement belongs to the selected pair and access
domain. The API must not claim that selecting MVCC alone establishes full
serializability, or that every experimental CC implementation has identical
wait/abort behavior. Current snapshot-read behavior, including reading an older
committed value after another transaction writes a newer one, remains intact.

## Operations: storage and durable authority

Storage provides a coherent set of operations, not independent replaceable
flush, allocator and recovery policies. The backend's acknowledgment rule and
recovery scanner must agree on exactly which publications are accepted.
The table below specifies the durable backend contract. A volatile backend
can publish process-visible transactional outcomes, but cannot issue durable
authority or advertise restart recovery and persistent reclamation.

| Operation | Contract |
| --- | --- |
| `append_record(scope, kind, payload) -> RecordRef/AppendReceipt` | Append a complete framed record at an allocated location; qualify the receipt by identity/incarnation and exact append. A body or staged GC page is not itself application publication or GC authority. |
| `publish(dependencies, decision) -> PublicationAuthority` | Persist dependencies before making the complete decision recoverably accepted. Successful acknowledgment covers the final required durability fence. Validate receipts against the intended stream/attempt. |
| `read(ref, lease) -> checked bytes` | Validate bounds, generation/incarnation, framing, checksum and required provenance. Return immutable bytes or a scoped borrow whose source remains pinned. No unprotected physical pointer escapes. |
| `scan_accepted() -> RecoveryEvidence` | Scan storage and validate complete transaction decisions, GC manifests, relocation evidence and recovery replacements. Tentative bodies or a malformed partial group do not export an accepted prefix. Reconstruct derived inventories in RAM. |
| `stabilize_and_reconcile()` | Following uncertain in-process I/O, stabilize potentially visible publication headers under the storage exclusion and required fences, then replay accepted evidence and repair RAM mappings. Reading mapped bytes alone cannot establish durable acceptance. |
| `copy_version(ref, lease) -> tentative destination` | Copy the same logical identity/version/layout and preserve original publication lineage. A completed destination does not yet replace its source. |
| `publish_relocation(source, destination, lineage) -> authority` | Persist/validate relocation evidence before installing the destination mapping. Check the expected current mapping/version; never overwrite a newer application version with an old GC copy. |
| `retire(scope, authority, protections) -> retired/blocked` | Verify complete replacement coverage and all remaining reader/source/publication dependencies. Persist retirement metadata before making capacity reusable. Unknown protection means retain. |

GC payloads, immutable mark pages, manifests, relocation certificates and final
replacement records share the main log. A new checkpoint may reference old
unchanged pages: its existence does not make all earlier GC pages obsolete.
The current design retires history after the end-of-cycle replacement, with
transitive dependency checks; this interface introduces no mid-mark trimming.

“Sequential” means appending payloads within log extents. Counts, links,
allocator headers, generations and reuse metadata have their existing updates;
the contract does not promise that every physical device write is sequential.
Batching must preserve atomic publication of the logical facts it groups.
Derivable object mappings, E inventories and closing sets need not be logged
again. Store only the evidence needed to reconstruct their meaning.

## Operations: the one durable GC protocol

The replaceable GC component includes its graph-selection rule, progress codec,
recovery logic, survivor criterion and required barriers as a coherent protocol.
A future collector can use different internal work state, but it must declare
and satisfy its complete retention/admission contract. An arbitrary tracing
loop cannot be substituted while retaining incompatible checkpoint or reclaim
rules. There is no hypothetical collector in today's selection list.

### Fixed graph and ports

For the current collector, `E` is captured roots plus an exact committed cut.
`At(E, id)` selects the same committed logical version throughout the trace,
including after a restart or physical relocation. `BaseLive(E)` is the closure
of E's captured persistent targets through those versions.

E's retained dependency closure includes object bodies, layouts, accepted
publication proofs, the selected recovery baseline C and the closed positions
for participating streams. It is not just an MVCC timestamp or aggregate commit
counter. The compact cut descriptor is not an ObjectId-to-address index.
Recovery scans retained evidence to recreate E's version inventory and sources.

The portable trace interface is deliberately close to current `GcGraph`:

```text
root_at(E_handle, cursor, read_budget) -> Item(target?, next_cursor) | End | Yield
edge_at(E_handle, ObjectId, cursor, read_budget) -> Item(target?, next_cursor) | End | Yield
```

Successful items advance the cursor; `End` validates exhaustion. `Yield` makes
no logical progress. Results account for work/bytes. An adapter validates roots,
targets and layouts, reads only E's selected record and may prepare its retained
source before scanning. It cannot mutate E. Large arrays resume in the same
version using a stable slot cursor. A storage/graph contract error cannot be
converted into “no edge.”

Checkpoint storage stays close to current `GcPageStore`:

```text
read_page(reference) -> validated bytes
append_page(payload) -> immutable reference       // still unpublished
publish(manifest) -> committed manifest reference // pages/dependencies durable first
```

The current `GcView` has compact scalar fields; the exact retained cut lives in
the adapter's persisted context. A port must preserve both, not reinterpret
`GcView.publication_cut` as the complete cross-stream E descriptor. Likewise,
current `GcPageRef` is a concrete storage-qualified portable encoding, not a
promise that an arbitrary backend can invent a different address format without
adapting the page codec. Semantic reuse does not imply wire-format compatibility.

### Coordinator handshake and phases

| Phase/operation | Required authority and action | What permits application admission or reuse |
| --- | --- | --- |
| `request_maintenance` | Latch the request before the next outer host-to-guest interval. Let the current guest call and its nested transactions finish. | No scan or rewriting of a live guest frame. A guest that never returns provides no collection boundary. |
| `capture_E` | Quiescent host boundary, no active transaction/suspended guest execution, one attached Store and exclusive storage control. Close admission; capture typed roots, volatile bridges, exact E cut, inventories and retention context. | Keep admission closed until the protected recoverable context for open marking is established. |
| `trace_step(E, budget)` | Collector discovers E identities, scans exact E slots and records working cursors. Each maintenance call is exclusive. | Exclusive mode keeps admission closed for the cycle. Supported retained-graph interleaving may reopen it **between** marking calls, as reported by the coordinator. |
| `checkpoint_progress` | Append dirty pages and dependency paths; publish a complete manifest. Persist discovery of a child and advancement past its parent edge together. | Progress acknowledgment authorizes resumption, not reclamation. Unpublished work may repeat after crash. |
| `close_F` | Latch admission closed across returns. Under exclusion, derive current inventory, PostE and final survivor union; reconcile retained identities with their latest F records. | Interleaved marking cannot resume once closing is underway. Partial union manifests grant no reclaim permission. |
| `seal_F` | Persist the complete survivor union, exact F cut/frontier and dependency context; acknowledge it. | A completed mark alone is insufficient. E retention is discharged only as replacement/recovery/source dependencies permit. |
| `replace_and_reclaim` | Copy as needed; publish validated relocation and complete recovery replacement C; test its transitive coverage and independent protections; retire covered old storage. | Admission stays closed during physical maintenance. Reuse needs durable replacement authority **and** cleared protections. |
| `finish_or_recover` | Report completion/admission explicitly. On uncertainty, close admission and reconcile from accepted evidence before more mutation or retirement. | Only the validated state determines permission; an incomplete report or a returned error never implicitly permits application work. |

These phases are semantic obligations, not a proposed rewrite into eight
public methods. Current `durable_persistent_gc`, retained closing and storage
helpers already implement the transitions. The public driver can remain one
step call returning progress and `transactions_allowed`.

For interleaving, define:

```text
PostE(F) = identities first committed after E
           union identities whose committed application version changed after E
Keep(F)  = completed E marks union PostE(F)
survivor value(id) = latest committed F value(id), for id in Keep(F)
```

The current implementation derives PostE by comparing committed inventories.
It retains committed publications throughout open marking, even when a new
publication becomes unrooted. This relies on identities not disappearing or
being reused and committed version identities not cycling back during the
comparison interval. Promotion of an old volatile ObjectId after E counts as
first publication even if its numeric ID is below E's allocation frontier.
The frontier alone cannot define PostE.

F validates that current persistent roots and persistent targets through current
volatile roots belong to the union. Reconciliation includes E-only floating
descendants that a root-filtered RAM inventory may have omitted during recovery.
It selects current F records, never rolls application contents back to E.

In exclusive mode E stays current because persistent mutations remain excluded;
the current implementation does not need the optional interleaved F descriptor.
It still needs complete liveness and replacement authority before reuse. This
is a mode-specific implementation of the same collector, not a second algorithm.

### Recovery and failure semantics

Recovery runs before application admission. It reconstructs accepted current
application state, the latest valid GC checkpoint and its root/cut/context,
then the retained E inventory from storage. It restores the persisted cycle
mode; a new call's requested mode cannot reinterpret an unfinished cycle.
No process-local host handles, locks or snapshot registrations are restored.
Persistent targets captured in E's durable context remain protected even though
the original volatile root or process no longer exists.

| Recovered situation | Required continuation |
| --- | --- |
| Unpublished trace progress | Resume last committed cursor and repeat lost work. Never skip an edge whose child discovery was not durable. |
| Accepted application commit after E | Restore its current value; still trace E's selected older version. Include its changed/new identity when deriving PostE. |
| E complete, final union incomplete | Recreate exclusive closing from durable E and a fresh accepted current snapshot. A partial union is not complete F authority. |
| Complete F union, replacement incomplete | Preserve the union and all still-needed recovery/source dependencies; finish/restart replacement safely. No unsupported retirement is inferred from a mark bit. |
| Replacement C accepted, retirement partial | Recover from C plus uncovered accepted history and allocator state. Retire only remaining covered, unprotected extents. Repeating a validated retirement must not free a reused generation. |
| Lost acknowledgment / ambiguous publication | Rediscover accepted decisions, stabilize visible mapped prefixes when recovering in-process, and reconcile mappings before continuing. Never blindly append a different decision for the same unresolved attempt. |
| Missing retained source, invalid layout/provenance or incomplete authority | Stop admission/reclamation with an explicit integrity error. Do not treat the missing object as garbage. |

The current public collector may defer physical maintenance after a complete
seal to a fresh cycle on ordinary cold reopen. Resumable therefore means durable
safety/progress and a valid continuation; it does not promise resuming every
physical loop cursor at exactly the interrupted instruction.

If storage is exhausted, preserve accepted state and retained dependencies;
return pressure/failure or hold admission for available maintenance. An error
does not authorize reclaiming required evidence. Budgets limit the declared
slice work and checkpoint batches; they promise neither bounded total RAM nor
a wall-clock pause bound. Eventual completion assumes future host boundaries,
maintenance service, sufficient capacity and intervals without perpetual I/O
failure. Scheduling thresholds cannot override these rules.

## Composition and selection contract

| Choice | Selection time | Current meaning and restriction |
| --- | --- | --- |
| CC policy | Library build | One concrete selected implementation. A setup request must match it; no silent fallback or per-transaction replacement. |
| Visibility | Library build | Single-version or MVCC. Validate the CC/visibility pair's actual supported semantics. |
| Storage | Fresh Store setup | The checked embedding facade offers volatile or checked file-backed storage. File creation/opening are lifecycle actions for the same backend. Internal DAX machinery is not a checked public option. |
| Persistent collector | Setup descriptor; fixed implementation today | `RetainedGraph` is the only implemented choice. Its field is dormant for volatile storage; this does not enable durable GC there. |
| Exclusive/interleaved GC | Start of a new durable cycle | Interleaving requires protected, reconstructible E sources and the adapter admission/root contract; application MVCC is optional. Durable recovery retains the existing cycle mode. |
| Automatic scheduling and budgets | Host configuration / supported step boundaries | Manual and automatic calls use the same algorithm. Automatic persistent GC requires checked file storage. Timing/work tuning does not alter recovery authority. |

Necessary compatibility predicates are explicit: an engine must provide closed
reference provenance and a valid safepoint; storage must supply the required
publication/replay/retirement capabilities; interleaving needs reconstructible
E plus PostE/F handling and the implemented visibility/admission support.
Necessary predicates are not evidence that every combination is qualified.
The current source catalog and result ledger must distinguish **implemented**,
**tested under a stated configuration**, **rejected**, and **future**.

The narrow facade added with this work is the practical selection entry point:
`TransactionBuildComponents::compiled()` describes the linked build;
`TransactionComponentConfig::validate()` rejects mismatched build choices and
incompatible schedules; `Store::configure_transaction_components(module,
config)` validates then delegates to existing create/open/scheduler operations.
It introduces no policy hot-swap. Existing create/open APIs remain the actual
lifecycle primitives, not compatibility aliases.

Configuration validation must finish before creating files where possible.
Creation/opening still have real storage side effects and are not an atomic
multi-file transaction; backend/setup failures follow the existing discard and
inspection rules. The file profile retains exact-module checked reopen and its
native-object-root limitations. The volatile profile validates engine ownership
and fresh Store state without inventing persistent module restrictions.

The facade is a Wasmtime adapter API. Portable kernels should receive the
resolved policies and operations, not paths, a `Module`, or the entire facade
configuration. For a future engine, reproduce the same selection semantics
through that engine's ordinary construction/loading mechanism.

The automatic scheduler must distinguish a refused call from an executed call.
`TransactionPersistentGcBackpressure` precedes guest execution and permits a
later retry. A post-call maintenance failure preserves the application's result
and is observed through GC status; it does not justify replaying an already
executed transaction. There is no background thread: an idle host can service
work with `poll_transaction_persistent_gc`, checking its result and returned
error/admission status. The [selection guide](2026-11-09-transaction-component-selection.md)
defines these caller obligations alongside the setup recipes.

Build validation compares a request with the linked library; it is not a new
on-disk record of all component choices. Opening storage must additionally
validate its actual schema and unfinished cycle requirements before admission.
For example, a stored interleaved cycle cannot be reinterpreted as exclusive
merely because a different build or setup configuration asks for that mode.

## Fit to the current implementation

The following mapping is the fit test. Each row has an existing operation or
state transition; the contract does not require changing its algorithm. Links
target source files and symbols rather than freezing line numbers as the facade
is added. The remaining work is documenting or wrapping a boundary, unless the
row explicitly identifies an integration-only interface.

| Contract operation | Current implementation and boundary |
| --- | --- |
| Describe/validate selected build and setup | [`components.rs`](../../crates/wasmtime/src/runtime/transaction/components.rs): `TransactionBuildComponents`, `TransactionComponentConfig`; [`store.rs`](../../crates/wasmtime/src/runtime/store.rs): `configure_transaction_components`, existing create/open methods. Thin adapter; no new runtime dispatch. |
| Conflict access/certification/release | [`concurrency/mod.rs`](../../crates/wasmtime/src/runtime/transaction/concurrency/mod.rs): `TransactionConcurrencyControl`, `SelectedConcurrencyControl`, certification authorities; [`state.rs`](../../crates/wasmtime/src/runtime/transaction/state.rs): `commit_with_read_validation`, terminal commit and authority methods. Logical keys/versions already supplied. |
| Begin/read/finish snapshot | [`visibility.rs`](../../crates/wasmtime/src/runtime/transaction/visibility.rs): `TransactionVisibility`; [`mvcc/coordinator.rs`](../../crates/wasmtime/src/runtime/transaction/mvcc/coordinator.rs): snapshot registration, pending commits and GC barrier. A portable wrapper uses logical typed requests instead of engine value representations. |
| Version pruning/rebase | [`mvcc/gc.rs`](../../crates/wasmtime/src/runtime/transaction/mvcc/gc.rs): `prune_versions`, rebase plans; visibility's reader obligations remain distinct from E source retention. |
| Promotion and stable aliases | [`promotion.rs`](../../crates/wasmtime/src/runtime/transaction/promotion.rs) and [`state.rs`](../../crates/wasmtime/src/runtime/transaction/state.rs): iterative graph promotion, handle association, commit/root publication and abort cleanup. Keep existing attempt-local rollback and alias mapping. |
| Typed layouts/reference leaves | [`type_layout.rs`](../../crates/wasmtime/src/runtime/transaction/type_layout.rs), [`object_value.rs`](../../crates/wasmtime/src/runtime/transaction/object_value.rs), [`durable_ref.rs`](../../crates/wasmtime/src/runtime/transaction/durable_ref.rs), [`reopen.rs`](../../crates/wasmtime/src/runtime/transaction/reopen.rs). Engine binding remains private to the adapter. |
| Admission and host safepoint | [`store/gc.rs`](../../crates/wasmtime/src/runtime/store/gc.rs): `transaction_persistent_gc`; [`region_runtime.rs`](../../crates/wasmtime/src/runtime/transaction/region_runtime.rs): capture/admission/source protection; [`state.rs`](../../crates/wasmtime/src/runtime/transaction/state.rs): `with_persistent_gc_admission`, `durable_persistent_gc`. Preserve the existing outer-call boundary. |
| Capture/recover E | [`state.rs`](../../crates/wasmtime/src/runtime/transaction/state.rs): `start_paged_gc_capture`, `recover_paged_gc_from`; [`tmemory/recovery/retained.rs`](../../crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/retained.rs): `RetainedObjectCut` and inventories. The portable handle refers to this exact retained context. |
| Fixed graph read | [`durable_gc.rs`](../../crates/wasmtime/src/runtime/transaction/durable_gc.rs): `GcGraph`, `ReadBudget`, `ScanRead`; [`retained_view.rs`](../../crates/wasmtime/src/runtime/transaction/retained_view.rs): `RetainedGraphView::prepare_object`, `edge_at`, `changed_versions`; `PagedRuntimeGraph` in `state.rs` bridges them. Already a small algorithm port. |
| Durable trace/checkpoint | [`durable_gc/paged.rs`](../../crates/wasmtime/src/runtime/transaction/durable_gc/paged.rs): `PagedDurableGc`; [`durable_gc/page_store.rs`](../../crates/wasmtime/src/runtime/transaction/durable_gc/page_store.rs): `GcPageStore`; [`persist/gc_pages.rs`](../../crates/wasmtime/src/runtime/transaction/persist/gc_pages.rs): `TxGcPageStore`. Reuse these ports and current page representation. |
| PostE/F closing | [`state/retained_closing.rs`](../../crates/wasmtime/src/runtime/transaction/state/retained_closing.rs): `RetainedClosing::capture`, root checks, `advance_retained_closing`; current inventory comparison/reconciliation realizes the survivor operation. Keep exclusion across slices. |
| Commit receipts/main-log publication | [`persist.rs`](../../crates/wasmtime/src/runtime/transaction/persist.rs): `DurableSink`, `LogAppendReceipt`, `TxDurableLogBackend`; `state.rs`: publication/commit methods. Backend trait remains integration-rich; portable publication contracts can wrap it without copying all its methods into a new public trait. |
| Relocation and replacement authority | [`persist/gc_copy.rs`](../../crates/wasmtime/src/runtime/transaction/persist/gc_copy.rs), [`persist/gc_copy/publisher.rs`](../../crates/wasmtime/src/runtime/transaction/persist/gc_copy/publisher.rs), [`persist/gc_control.rs`](../../crates/wasmtime/src/runtime/transaction/persist/gc_control.rs), [`persist/gc_control_writer.rs`](../../crates/wasmtime/src/runtime/transaction/persist/gc_control_writer.rs). Preserve copy provenance, grouped acknowledgment and complete closure. |
| Uncertain I/O/reconciliation | `TxDurableLogBackend::{stabilize_gc_log_history,refresh_after_gc_failure}` in [`persist.rs`](../../crates/wasmtime/src/runtime/transaction/persist.rs), `recover_gc_maintenance_objects` in `state.rs`. The portable failure state names this existing obligation. |
| Physical retirement | [`persist/gc_retirement.rs`](../../crates/wasmtime/src/runtime/transaction/persist/gc_retirement.rs): `retire_gc_history_step`, `retire_dead_object_chunks_step`; source retirement authority in `region_runtime.rs`. Reuse dependency and incarnation checks. |
| Volatile transactional cleanup / MVCC integration | [`object_gc.rs`](../../crates/wasmtime/src/runtime/transaction/object_gc.rs): current-state collector wrapper and `TransactionPersistentGc`. This is an internal integration interface, not evidence of two selectable durable algorithms or a ready portable collector plugin. |

The deeper GC protocol and current qualification remain in
[Persistent GC for Eliot](persistent-gc-design-for-eliot.md) and the
[completion report](2026-11-09-gc-autopilot-completion-results.md). The existing
[retained-cut/reference models](../../tests/transaction_gc_tla/retained_cut/README.md)
cover finite abstractions of retained cuts, root provenance and admission
progress; they are not a proof of an arbitrary replacement component.
This document's review itself introduces no new model or runtime test result.

## Transfer to another engine and deferred work

An OCaml or Wizard adapter would first implement the typed operation/root port
and host-boundary admission, then provide the same logical identity, layout and
publication semantics to the selected kernels. It can use language-native
abstract records/functions rather than Rust traits. Keeping Wasmtime-owned
tables private inside an adapter is acceptable during extraction; leaking
their layout into `GcGraph` or a CC policy is not. A wrapper around the existing
Rust implementation is not yet proof that the algorithm works independently in
another language or runtime.

This contract transfers the responsibilities and invariants. It does not claim
the current Rust crates already build standalone, that the OCaml interpreter
implements `pglobal` persistence, or that Wizard can consume this disk format.
Those require explicit adapters and validation. A+B → A+C shared-module
identity/loading is also separate from the checked same-module file profile.

Keep the next work items in the project backlog: extracting only ports that a
real second consumer needs; demonstrating a second component implementation;
qualifying additional CC/visibility/storage combinations; designing the
cross-program module/type/root contract; and comparing matched flexible versus
specialized builds including generated code. No performance claim follows
merely from using static generic types or a trait interface.

The unresolved implementation choice is how much of the current Rust module
dependency graph a real second adapter should share, versus reimplementing the
same semantic contract. That choice should follow the first small adapter
experiment. The immediate interface does not depend on deciding it now.
