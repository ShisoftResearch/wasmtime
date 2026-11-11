# Final-capture observation: source API proposal, not implementation GO

Worktree: `/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/logging-addressing`.
No Rust/Cargo/qualifier/fixture changes or executions. Parent owns qualification;
Kepler owns remote profiling. The 18/18 model receipt is
`/tmp/wasmtime-final-observation-model-20261111-v1/evidence-v1/report.json`.
Its initial complete observation is abstract, not a native bounded-time result.

## Recommendation

First share final-barrier selection, physical inventories and exact application
endpoints across the three consumers. Keep the existing full native recovery
in reconciliation, in its present position before real rollback. Materialize
nonobject output once at the present projection phase and keep it with the
finalization state for same-observation plan retries. Do not turn absence of a
linear memory or the F gate's successful unit result into an empty recovery.

This is a private source API, not a new Store interface, durable format,
persistent directory, global cache or authority. The first implementation is
scan sharing; it does not solve the full initial synchronous pause by itself.

## Concrete private API

Names below are proposed signatures, not code ready to compile.

```rust
// persist/control_linear.rs: fields private; only actual native capture creates it.
struct FinalCaptureReadInputs {
    read: CaptureReadObservation,
    selection: ControlSelection,
    application_endpoints:
        BTreeMap<(ControlScope, u32), ObservedCaptureEndpoint>,
}

struct ReconciledLinearCapture {
    inputs: FinalCaptureReadInputs,
    linear_pins: Vec<Arc<StorageBackingPin>>,
    rollback_bytes: u64,
}

impl ReconciledLinearCapture {
    // Freshness checked before AND after f. No unchecked getter escaping the
    // observation, no caller-supplied "complete" flag or writable facts.
    fn with_fresh<R>(
        &self, barrier: &CaptureBarrier<'_>, reader: &GcPageReader,
        f: impl FnOnce(FreshFinalCaptureInputs<'_>) -> Result<R>,
    ) -> Result<R>;
}

// metadata.rs: Arc owners, not cloning BTreeMap inventory contents.
fn MetadataSnapshot::read_reconciled(
    barrier, reader, runtime, permit, proof: &ReconciledLinearCapture,
) -> Result<MetadataSnapshot>;

// capture_nonobjects.rs: existing entrypoint keeps standalone behavior.
// The new internal implementation receives only guarded inputs from the proof.
fn CapturedNonobjects::read_reconciled_from_observation(
    barrier, reader, proof: &ReconciledLinearCapture,
) -> Result<CapturedNonobjects>;
```

`FreshFinalCaptureInputs` has read-only access to exact selected/inventory owners
and a fallible lookup of the authenticated observation for `(scope, stream)`.
Do not return bare endpoint maps, an owned proof-free payload vector, or a public
constructor. `with_fresh` should constrain the return to owned consumer results;
consumers must not retain a borrowed guard and treat it as a later validation.
Existing `validate_application_endpoint` remains an exact-value test, not a
membership-only predicate. Validate after the callback even when it returns
`Err`: capture its Result, perform the final freshness check, then return the
Result. The callback is read-only with respect to native storage; no partial
fact output is installed on error. Error paths discard/restart preparation,
rather than granting access to a partially filled observation.

`MetadataSnapshot.previous` becomes `Option<Arc<ValidatedControlBundle>>` and
`ObservedRegion.inventory` becomes `Arc<ControlPhysicalInventory>` (or snapshot
retains a single shared observation owner). No `(*arc).clone()` of the bundle
or inventory maps. Reconciliation pins remain alive through plan assembly.

## Exact ordering and completeness

1. Keep runtime admission and quiescence checks, create the read observation,
   and select actual C under this final barrier. Never reuse ReadyClosing/F
   owners: final-copy/frontier/retirement writes have occurred since F.
2. Preserve current per-region owner/backing validation, complete physical
   inventory validation, and exact application-endpoint observation before
   native recovery. Selected inventories can be Arc-shared from their opaque
   validated owner. No-C inventories require real physical scans. Every global
   region slot, including empty slots, must remain represented.
3. Run existing `recover_region_snapshot()` with its complete rejection set.
   It still performs its internal selection/discovery until a separate existing
   recovery-core extraction is source-reviewed. Do not claim this first patch
   removes every selection or discovery pass.
4. Only then use genuine recovered undo obligations and size winners with the
   existing shared-tmemory commit-write lock, storage owner, backing checks,
   pins and fences. Emit the proof only after real reconciliation succeeds and
   read-observation validation succeeds. No proof on partial rollback/error.
5. Snapshot borrows the same selection and inventories. It still captures and
   compares the real allocator before/after; checks assigned scoped leases;
   unions physical names, selected contract names, issued names, and explicit
   future maintenance names; rejects unsupported namespaces and below-floor
   headerless application streams; checks selected inventory/scope/revision.
   Reuse application endpoints only for exact observed keys. Issued-but-never-
   allocated application streams follow the existing authenticated-empty path.
   Maintenance endpoints and allocation frontiers must still run their actual
   validators unless separately included in the completed observation.
6. At the original projection point, `CapturedNonobjects` uses those exact
   scoped application observations instead of rediscovering selection,
   inventories and endpoints. All-version global canonical conflicts, carried
   joins, selected body framing/identity, size/root decoding, selected direct
   target validation and moving physical root validation remain unchanged.
7. Keep the completed typed result with snapshot/finalization (private Option,
   not a global cache), so a same-read-phase plan rebuild need not rescan it.
   At each use validate the same proof before and after assembly. Refactor
   assembly to borrow the typed vector and create new plan-owned carriers;
   moving roots must preserve their exact physical slots, not reconstructed IDs.
8. Validate freshness immediately before reservation as well. Consume/drop the
   reusable observation capability before the reserve attempt, including its
   error path. Retaining an Arc as a destruction owner is not reuse permission.
   Do not reconstruct a plan from old snapshot/facts after reserve returns Err.
   If the native barrier remains in a genuinely untouched read phase after a
   preflight rejection, any fresh observation/restart still needs explicit
   source review; the 18-case model does not license reserve-to-reuse. Existing
   opaque reservation retry tickets remain the only authority after native
   reservation starts; no local flag restores the prior observation.

The current producer first reads publisher 0 and later full recovery checks
other publishers. `SelectedControlCursor` checks other publishers first.
Switching initial selection to that cursor can change which corruption is
reported first when two faults coexist. This is not covered by the one-bad-class
18-case model. Preserve the present initial order for the first patch, or get
explicit source/model approval for the error-order change. Do not advertise
an opaque `ControlSelection` result without authentic whole-cohort checks.
A private constructor in selection.rs can assemble the final owner from the
same real validated selection plus actual inventories; no externally supplied
maps or bool can create it. No-C global absence is established only after the
existing whole-cohort legacy recovery succeeds, before consumer handoff.

## Typed facts and removal of the second nonobject reduction

A further small extraction can retain typed outputs already made by complete
legacy recovery, instead of reducing/materializing the same nonobject suffix a
second time. Keep this separate until source equivalence is reviewed:

- `recover_region_inner` and selected `merge_region_set` already complete the
  `NonobjectMetadata` canonical join and `SelectedNonobjectMetadata::materialize`.
- `classify_nonobject_facts` turns roots into `RecoveredRootWinner`, losing the
  explicit root key (recoverable through the existing logical-ID decoder).
  Sizes and real rollback payloads already have typed owned fields.
- Prefer a private capture-only completed-facts output at that existing join,
  or a consuming conversion from the *actual complete* recovered result; do
  not fabricate a `RecoveredRegion` containing empty unrelated fields.
- A candidate `CompleteFinalRecoveryFacts` owns `NonobjectFacts`,
  `Vec<RecoveredTMemoryUndoRollback>` and, for moving, exact validated physical
  roots. `ReconciledLinearCapture` owns it, while keeping rollback backing pins.
  Only after all legacy gates complete can any consumer access these facts.
- Moving cannot derive physical slots from `root_winners` / ObjectIds. Retain
  exact selected physical evidence using existing `physical_roots` semantics;
  until that extraction is proven, keep the current moving projector.
- Keep any additional projection-only rejection at its original post-rollback
  point. Do not move a new projection failure before rollback just to prefill
  the shared object. No exception-catching/recovery-to-empty fallback.

The smallest first patch need not change any native backend trait. It can share
read inputs and typed projection between snapshot/plan retries while leaving
legacy recovery opaque. Reusing full recovery's typed outputs is the next
reviewable source extraction; the model does not establish it automatically.

## Where ranged builders can produce complete facts

| Existing builder | What it already does | Required typed-output extension / residual |
|---|---|---|
| `SelectedControlCursor` | Log-only cohort bootstrap, selected authority, Arc inventories | Use only a fresh final-barrier instance. Nonmoving is staged; moving selected graph/rebind remains explicitly synchronous. Initial ordering note above applies. |
| `PhysicalInventoryCursor` | Ranged region/meta/log/data headers | Retain actual Arc result; no second scan. This is storage discovery only, not class completeness. |
| `SelectedReplayPreparation` + `CommittedStreamCursor` | Ranged authenticated selected start and committed event stream | Admit the same events to typed reducers, generic winners, canonical object join, undo floors and GC gates; do not rescan or drop reserved no-C namespaces. |
| `RetainedStreamCursor` | Existing shared ordinary/certificate stream semantics and opaque GC CRC/identity checks | Metadata output can feed a fresh final-observation builder. It does not itself produce endpoint uncommitted counts/next-txid. |
| `NonobjectValidationCursor` | Global all-version conflicts, generic no-C header/missing-latest gates, selected root/size framing and direct target validation | Today decoded size pages and root slots are discarded and `finish()` returns unit. Accumulate typed roots/sizes as each already-budgeted slot is validated; transfer complete result at finish. Carried vectors need bounded element-copy phases; moving needs exact physical slots plus existing target checks. Keep validation-only callers as wrappers discarding the typed result. |
| `UndoValidationCursor` | Committed global floors, raw incomplete transaction classification, committed/required undo header/framing checks | Today explicitly neither authenticates nor copies pending payloads. Add ranged required-body materialization using the *same old* `UndoMetadata::is_required` suppression and `materialize_required` rejection/decoder semantics. Do not promote existing `finish()->()` into rollback authority. Keep committed-header checks and global floors before any required body read. |
| `CanonicalCandidateCursor`, `GcRecordValidationCursor`, `PgcManifestValidationCursor`, resident winner builder | Existing object, opaque GC identity/CRC, latest PGC, generic winner gates | All remain mandatory before final complete facts. A linear-only projection cannot omit these just because it will not use object output. |
| `ControlAttemptCursor` | Ranged attempt reader already exists | `observe_control_frontiers` currently drains it synchronously; retain it as a per-region phase if the observation builder becomes cooperative. |

`observe_capture_endpoint` still calls `classify_transactions` synchronously,
which drains the cursor and buffers a transaction. A bounded endpoint builder
should use `RawTransactionCursor::step_ranged` and retain endpoint counters,
last committed boundary, latest physical log position, next-txid maximum and
uncommitted count. Its semantics must include selected baseline/discharge,
maintenance starts and selected validation, exactly as the existing helper.
Do not infer endpoint completeness merely from committed events; they omit
incomplete attempts and their txid floor.

A fresh `FinalCaptureObservationBuilder::step(ReadBudget)` could coordinate
these phases and return `SourcePreparation`. `finish()` must transfer complete
owners/typed facts, not perform whole-map loops or hide destructor work.
It may not reuse earlier F results across native writes. It must run the full
old rejection set or retain full legacy recovery as an explicit residual unit.
No native boundedness claim until the source gate equivalence and every bulk
helper listed here are closed.

## Remaining bulk work after simple sharing

The initial legacy recovery, moving selected-C validation, initial endpoint
classification, attempt frontiers, selected nonobject body materialization,
rollback application/fencing, carrier assembly/encoding and owner destruction
may still be proportional to input. `CaptureReadObservation::validate` checks
same identity, read-only state, owners/revisions and backing/geometry. In this
source it does NOT rescan all data headers; its cohort/lock work is not zero.
Retain these checks before every consumer rather than treating them as the
measured 0.8-second recovery pass.

Sharing is expected to remove duplicate work, not measured to reduce the
initial maximum. Separate first-observation/recovery, rollback I/O, snapshot,
nonobject projection and encoding metrics are needed to report actual gain.
No threshold-based timing assertion is proposed.

## Native regression handoff (parent runs)

- Equal exact contract/carriers/endpoints and preserved value/alias/cold reopen,
  selected/no-C, TABLE/OFFSET, MVCC/single and all supported collectors.
- Existing malformed object/copy, generic missing latest/old-version conflict,
  opaque GC CRC+duplicate identity, unknown namespace, latest PGC and root/size
  rejection cases still reject through shared final observation.
- Actual unresolved undo: rollback and fence before plan; committed later floor
  suppresses obsolete pending body; missing required body still rejects.
- Wrong barrier, different backing/incarnation/geometry, changed revision,
  reserve attempt and reserve I/O error reject old fact reuse, including a
  zero-payload/zero-record observation.
- Small-budget vs unbounded differential values/errors for any later builder;
  actual bytes/work counters and no More(0,0) forever on supported tiny budgets.

Existing standalone `CapturedNonobjects::read`, ordinary recovery entrypoints
and moving callers keep their current behavior until separately qualified.
The proposed entrypoints are used only by final control capture initially.

No implementation approval or native pass is claimed by this document.
