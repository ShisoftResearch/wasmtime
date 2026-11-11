# Bounded next scope: concrete composition and unresolved source gates

Design only. Companion first-fusion API is
`/tmp/wasmtime-final-capture-observation-api.md`. Astra has given that API-only
scope GO under the 18/18 model. No Rust changes authorized/applied here.
The first-fusion API retains full recovery and is staging, not a pause fix.

## Candidate implementation boundary

Introduce a PRIVATE `FinalCaptureObservationCursor` in recovery, freshly
constructed only after `FinalControlCapture` owns its actual final barrier:

```rust
struct FinalCaptureObservationCursor { /* owned phase cursors; no view borrow */ }
struct CompleteFinalCaptureFacts {
    selection: ControlSelection,
    endpoints: BTreeMap<(ControlScope, u32), ObservedCaptureEndpoint>,
    nonobjects: CapturedNonobjects, // exact physical roots in moving mode
    undo: Vec<RecoveredTMemoryUndoRollback>,
    size_winners: Vec<RecoveredTMemorySizeWinner>,
    frontiers: BTreeMap<ControlScope, ControlAllocationFrontiers>,
    // Retain scan owners until accounted destruction, not hidden finish loops.
}

fn FinalCaptureObservationCursor::new(reader: GcPageReader) -> Result<Self>;
fn step(&mut self, budget: ReadBudget) -> Result<SourcePreparation>;
fn finish(self) -> Result<CompleteFinalCaptureFacts>; // only complete/unpoisoned
```

The transaction-level owner creates `CaptureReadObservation`, checks it before
and after every step/finish, and wraps the completed facts in its private proof
owner. Native read validation also applies before each later consumer, including
snapshot, plan retry and pre-reserve. The builder itself cannot mint a barrier,
a reconciliation proof, a publication lease, or a caller-supplied safe boolean.
Only real rollback + fence under existing lock/backing/owner checks can mint
`ReconciledLinearCapture`. No earlier F output crosses intervening writes.

`FinalControlCapture::step` receives the current `ReadBudget` from the existing
GC slice configuration, owns this cursor across calls, and returns its actual
bytes/work progress. The State call at state.rs ~6882 needs a narrow budget
argument/plumbing change. No admission policy or open-between-steps change.
Reference/unbounded callers drain the SAME cursor through the existing outer
loop. Merely slicing while keeping admission closed reduces max API call, not
necessarily total application unavailability; sharing removes repeated work.

## Reuse the existing complete-gate coordinator, not a new parser

The simplest correct basis is a fresh `RetainedSnapshotCursor` core with an
internal final-observation sink. Extract its selection/layout/stream/canonical/
generic/GC/undo/PGC phase coordinator into a shared private core OR add a typed
internal constructor/output variant. Do not copy the recovery algorithm into a
second independent implementation. Original F constructor/result semantics stay
unchanged. The final-observation result skips ONLY retained-cut encoding after
all validation; it must not skip object/global/generic/PGC gates.

Exact source evidence: existing `F-VALIDATION-GATES.md` and
`F-COMPOSITION-SOURCE-REVIEW.md` already map these phases to old recovery's
rejection set. They license validation-only F, not rollback. Typed-output and
required-body additions below close the intentional difference. The final
source comparison must verify these additions before removing full recovery.

| Legacy full recovery check | Existing ranged counterpart | Final observation obligation |
|---|---|---|
| Load/merge immutable layouts, region/header/descriptor/geometry | `RetainedLayoutInputsCursor` + existing snapshot layout merge | Fresh inputs, all cohort slots, same record codecs/collision checks; do not substitute stale runtime layouts. |
| Actual selected authority / no-C discovery, all publishers | `SelectedControlCursor`, `PhysicalInventoryCursor` | Same final barrier. Preserve error precedence or approve reorder explicitly. Moving selected-C remains synchronous today. |
| Selected replay eligibility/start; raw no-C sequence0 policy | `SelectedReplayPreparation`, shared `CommittedStreamCursor` | Exact namespace eligibility; retain GC_COPY and 0x1fff_fffe no-C coverage. |
| All-version object origin/certificate/cross-region conflicts, committed floors | `CanonicalCandidateCursor::new_snapshot`, `step_join`, `replay_candidate`, reduction | Finish join before generic admissions/latest drop; retain exact selected mapping and chain validators. No hydration of raw generic winners. |
| Regional generic ties + missing newest + present obsolete unknown headers | `NonobjectValidationCursor` / resident winner builder | Preserve selected-vs-no-C distinction and generic-ties GO. Do not replace with app-only typed root reducer. |
| Opaque GC framing/header/stream + full CRC + duplicate(epoch,sequence) | `RetainedStreamCursor`, `GcRecordValidationCursor`, cohort identity join | Preserve ordinary multi-entry/empty opaque payload semantics; relocation certificates keep separate stricter rules. |
| Latest PGC manifest/GCM1/root identity+CRC and moving anchors | `PgcManifestValidationCursor`, selected bundle moving validation | Must finish even though output needs only linear facts. Gate finish unit is sufficient for rejection, not for rollback materialization. |
| Global normalized root/size all-version canonical join + selected bodies | `NonobjectValidationCursor` | Add typed output at existing decode/slot steps; details below. |
| Cohort committed undo floors + raw pending classification + required presence | `UndoValidationCursor` | Keep existing header gates; add FULL required payload output, details below. |
| Application endpoints including incomplete attempts and next-txid floors | Existing inventory helper uses synchronous classify_transactions | New ranged adapter over SAME raw classifier, preserving complete ObservedCaptureEndpoint; details below. |
| Actual control/carrier attempt allocation frontiers | `ControlAttemptCursor::step_ranged` | Retain per-region cursor state; derive existing allocation_frontiers only from complete actual attempts/selected owner. |

## Typed nonobjects: narrow extension of existing gate

`NonobjectValidationCursor::payload` already reads eight-byte pages, TABLE root
slots (eight bytes) or OFFSET root slots (sixteen bytes), then validates direct
targets through its target subcursor. It currently discards the decoded values.

Accumulate `RecoveredNonobjectRoot`/size values at those same charged steps.
OFFSET root slots may be appended to the result only once their target check
succeeds; preserve exact physical slots separately for moving mode. Logical IDs
alone cannot reconstruct moving physical roots. Null/I31/extern slot handling
must use the existing codec and preserve the old framing checks.

Carried selected roots/sizes/physical roots need explicit bounded output-copy
phases. Existing carried validation skipped copying variable root vectors by
reusing opaque bundle proof; turning one index lookup into `roots.clone()` would
reintroduce an input-sized unit. Copy one slot/ID per work unit. Do not clone all
carried groups in a new `finish` implementation.

Expose a separate private consuming `finish_facts()` returning typed facts;
retain `finish()->Result<()>` as the normal validation-only wrapper if useful.
No external caller can construct completed facts from keys/IDs/booleans.

## Required undo bodies: close the current deliberate gap

Keep global committed floors before pending selection, committed-header checks,
and the raw classifier's selected/genesis policies. For a committed record,
missing/reused body remains allowed and only the old retained-header checks run.
For a required uncommitted record, the existing
`FramedRecordCursor::undo(incarnation, entry, false)` supplies the validated
header/published extent. After checking TMemory role/ID/version/kind exactly as
`UndoMetadata::materialize_required` + `loose_end_tmemory_undo_rollbacks`, read
its ENTIRE payload through `RecordFrame::part` in budgeted chunks into the actual
owned `old_granule_bytes`. There was no undo body CRC/deep payload parser; do
not invent one or treat header-only success as copied payload validation.

Emit real `RecoveredTMemoryUndoRollback` only after every required byte was read.
Preserve original data_block/data_offset and checked regional composite offsets
if the output still requires them. Superseded pending bodies stay unread.
Transfer actual output vectors at finish; do not make a zero-undo inference from
`UndoValidationCursor::finish()->()` or a static module memory count.

## Ranged endpoints: complete raw transaction boundaries

Do NOT derive uncommitted counts or next-txid floors from committed events.
They omit incomplete attempts. Use `RawTransactionCursor::step_ranged` over the
same certified/untrimmed/maintenance start as `observe_capture_endpoint`.

The raw cursor currently emits entries with a committed bit but no explicit
transaction-end event. Add a private boundary callback/event at its existing
`output.read == output.end` transition (one charged work unit), preserving the
existing entry-only API through a no-op adapter. This avoids a transaction Vec
and counts each actual classified transaction, even if adjacent groups reuse a
txid. No alternate transaction classifier or guessed grouping by txid.

Retain selected baseline endpoint/floors and discharge behavior. Each boundary
updates next_txid, application_commits for committed application transactions,
last_committed using exact final-LP after-position, or uncommitted_transactions.
The final physical log header supplies endpoint.last_log even for empty tails.
Observe all needed maintenance names with their existing maintenance start,
not only application streams. Store previous_discharge unchanged.

A shared raw scan could admit pending undo while calculating endpoints; only do
so if it replaces the undo cursor's raw pass through a checked internal entry
API. Do not scan twice and claim the scans were fused. The first implementation
can keep two ranged traversals and report that residual honestly.

## MetadataSnapshot must also become cooperative

After completed native facts and successful real rollback, an owned snapshot
assembler validates allocator/scopes/assigned leases once per charged entry;
unions physical/contract/issued/future names incrementally; reuses exact
observed endpoints; uses completed frontiers; and transfers Arc inventories.
Existing absent-issued-stream, selected birth-floor, unsupported-namespace,
maintenance, revision and allocator-before/after checks remain.

No whole `MetadataSnapshot::read` call is wrapped and counted as one unit.
If stream/name unions use a BTreeSet, inserts/drains are charged per name;
no terminal full map clone, sort, or destruction in finish.

## Unresolved bulk / scope honesty

1. Moving selected-C/rebind graph validation remains synchronous. Default
   nonmoving profiles use the existing staged selected-C path.
2. Actual rollback application/fencing remains the existing real-I/O operation;
   this proposal bounds fact reads, not external I/O latency or a multi-granule
   write loop. A later same-lock/pin-compatible rollback stepper may be needed.
3. `MetadataSnapshot::publication` still builds streams/floors/carriers, and
   `ControlBatchAccumulator::finish` + plan encoding are bulk. Keep as an
   explicit measured residual or stage through existing encoder builders;
   no assertion that solving observation alone bounds all finalization.
4. Allocator operations, individual schema-capped layout decode, tree nodes,
   OS calls and error/cancellation destruction are not hard real-time bounds.
5. Preserve current initial-selection/endpoint/recovery/rollback failure order.
   Fresh shared core naturally groups gates differently; multiple-corruption
   precedence needs explicit source/model review before calling it equivalent.
6. Source GO for the 18-state-sharing model alone does not prove the complete
   extended cursor equivalent. The F source audit + new typed/body/boundary
   source comparison is the necessary additional approval before removing
   `recover_region_snapshot`.

This is the concrete candidate for reducing max API work and duplicate closed-
window work; no native run, wall-time improvement or complete source GO claimed.
