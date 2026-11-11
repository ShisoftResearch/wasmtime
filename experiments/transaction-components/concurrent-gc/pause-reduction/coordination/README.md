# Coordination: implementation handoff

GO for the fresh-current E factory and for owned-E-only trace admission that
skips full MVCC rebase. GO for private, read-only F preparation followed by a
validated exclusive handoff. These are scoped implementation candidates;
production implementation, Cargo validation and measurements belong to parent.
This lane changed only this new research directory and ran TLC, not Cargo.

The completed matrix has 38 matching outcomes: 9 safe, 17 expected faults and
12 witnesses. ClosingPreparation supplies 16 cases; TraceAdmission 11; the
FreshInventory selection lemma adds 11. RESULTS.md records each outcome.

## Immediate patch A: fresh E factory

In transaction/retained_view.rs add capture_current(recovered, reader), restricted
by call-path contract to the same fresh, exclusive, write-free recovery callback.
It returns the freshly captured RetainedObjectCut and a view made from
retained::current_inventory(recovered) through Self::from_inventory.

PreparedCaptureCut::new in transaction/state.rs consumes that pair and encodes
the returned cut. Both current callers are fresh recovery callbacks under the
outer exclusive admission; the early caller stabilizes GC log history before
recovery. Rename capture_f_snapshot to capture_current_snapshot to describe this
shared contract. Retain scan_cut's authority/cohort/backing/physical/stream-plan
preflight and observation-miss replay. Same callback alone is not exclusion.

Keep RetainedGraphView::new for saved/recovered E: it must validate the saved
boundary and filter inventory historically. Do not generalize the fresh factory
to arbitrary detached RecoveredRegion values or a saved cut.

Source equivalence argument, under successful native recovery and no mutations:

1. Ordinary object candidates have authenticated committed final LPs from the
   same application-stream replay. The fresh cut contains the last exclusive
   after position, so every such final LP is covered. A transaction's first
   entry is not its classification point. A pending tail adds no candidate.
2. Selected carried candidates have the selected baseline's batch identity.
   The fresh cut has that same baseline. Empty/discharged plans can have None
   suffix endpoints while their carried candidates remain covered. Born streams
   with commits have their own fresh endpoints; data-only empty names add no
   ordinary candidate and keep the supported replay fallback when needed.
3. Therefore every authenticated candidate accepted by current_inventory is
   accepted by cut.covers for this fresh cut. Both paths invoke the identical
   retained_selected implementation: global conflict validation, per-version
   joins (including aliases), then latest-version selection. Equality is of
   selected candidate evidence, not just IDs or record-version counts.
4. Fresh mappings, type layouts and source are projected from the same recovered
   object. from_inventory's mapped-backing check remains.

The old path calls cut.validate in RetainedGraphView::new and again inside
inventory_at. The factory removes those redundant historical validations.
FreshInventory checks a bounded candidate-selection lemma. It imports cursor
authenticity from the native/source argument and the earlier same-call-suffix
model; it does not independently implement native parsing, alias joins or
selected-control validation.

Moving-feature caveat: inventory_at has a trace_rebind saved-E branch. Native
source review found the supported producer binds its original cut to predecessor
authority; a fresh cut encodes the newer selected baseline and therefore does
not select that saved-cut branch (normal digest assumptions). Moving witnesses
of the same selected batch are covered. This source argument is additional to
FreshInventory, which does not model movement or trace-rebind encoding.

## Immediate patch B: owned-E trace admission

gc_admission_mvcc.rs currently acquires the MVCC barrier and runtime GC permit,
then prepares a full rebase, validates current object payloads, and clears all
six history tables while advancing the baseline. The durable collector closure
ignores the supplied MVCC view; its E graph reads owned retained sources.

Add a private admission mode (Full versus OwnedETrace), shared cleanly by the
feature-selected helpers. Every existing non-durable caller stays Full. Select
OwnedETrace only for an already owned retained_view, no capture/recovery replay,
no closing/finalized/cleanup state, and incomplete E tracing. Prefer only bounded
invocations initially; max_slices=None can retain the existing Full route.

OwnedETrace keeps begin_gc_barrier, runtime admission/policy selection and the
undo-cleanup hook. It skips ONLY prepare_full_rebase, validate_current_objects
and complete_full_rebase. It preserves history and does not manufacture rebased
metadata for generic policy consumers. Never cache an epoch-bound validated
rebase plan across permits.

Critical boundary in state.rs::advance_paged_gc_cycle: when E becomes complete,
this route must RETURN before advance_retained_closing. Entry phase alone is
insufficient: a single invocation can normally seal F and proceed directly into
local cleanup, shared directory cleanup and physical retirement. Re-enter the
existing Full route before F or any destructive phase. Preserve fresh F entry
root enumeration; the parent's root-inventory optimization remains separate.

This reduces redundant work for RetainedGraph trace and ParallelSnapshot import
increments. ParallelSnapshot already has an early waiting-report path that
skips admission/rebase while workers are running; do not claim that saving twice.
Write-free closing polls already have empty chains after the first rebase, so
rebase skipping alone is unlikely to remove their dominant cost.

This patch does not admit active MVCC snapshots: begin_gc_barrier still refuses
them. Existing worker E reads can continue independently while application work
runs. General Store-thread tracing with active/suspended workspaces or shared
snapshots requires its own non-rebasing admission/protection contract. Never
remove the barrier while retaining its clearing/rebase behavior. Before current
cleanup, full rebase still requires all snapshots and pending commits finished.

## Closing-only interleave: minimum native protocol

Opening the existing phase sequence through Reconcile and validating later is
unsafe. Reconcile already mutates the shared directory and local ObjectTable.
Root traversal mutates visitation state and carries cursors through the current
volatile graph. A late validation cannot undo stale writes or repair a mixed
root traversal.

The minimum state machine is:

    exclusive capture F -> private preparation (application admission open)
    -> exclusive stamp/root handoff -> existing closing tail -> existing postmark

The private preparation owns F inventory, mapped backing, exact cut/frontier,
E marks, changed IDs and a Vec/map of materialized winners. It performs no
directory/RAM installation, volatile root traversal, AddDelta, final context
publication or source retirement. Keep immutable E and retained-graph source
protection alive. Mapping Arc lifetime alone does not protect generations.
The model's Tail starts BEFORE Reconcile, not at native SetContext/Seal.

Native hooks:

| Location | Required change |
| --- | --- |
| state.rs RuntimePagedGc / retained_closing.rs | Separate private preparation from live RetainedClosing; own winners without installing them |
| RetainedClosing::capture | Split inventory/cut/materialization from current root capture and mutable application |
| state.rs advance_paged_gc_cycle | Budget the private phase and return to the host; never fall through from an open stage into closing/cleanup |
| state.rs report/reopen block (formerly about line 6031) | Permit OpenTrace for this private stage although E is complete; keep retained_phase in a graph-retaining state and finalized false |
| Store root-inventory predicate | A ready preparation requests a FRESH inventory on the next handoff invocation; an occupied closing field must not suppress it |
| handoff before Reconcile | Acquire existing exclusive runtime/MVCC admission, validate complete stamp, then install only matching prepared winners and capture fresh current roots |
| stale handling | Drop private F and winners, recapture current F, recompute delta/extra allocations against unchanged E; after two stale attempts keep admission closed and recapture |
| AddDelta through Seal and postmark | Keep current exclusive behavior, including error latches and recovery |

Handoff needs fresh registered/global/table/passive-element handles AND fresh
durable roots and volatile/bridge traversal. Parent's next-invocation handoff is
a simple way to guarantee fresh enumeration. A vector of old root handles does
not suffice. No current-state or root-dependent progress from an abandoned
candidate may survive into the new tail.

The tail remains exclusively admitted through full reconciliation, root
membership/volatile closure, AddDelta, mark flush, view/frontier context and
durable final F. On stale retry, no final F was published; later commits,
allocations, born streams and their logs are retained by the existing graph
fence and become part of the recaptured current F. Extra marks are not published
by private preparation, so no rollback/union recovery protocol is needed.

## Cheap native stamp refinement

The parent proposes TxDurableLog publication_revision: a monotone checked
AtomicU64 bumped before prepare_publication_target can perform any durable
effect. Pair it with the existing publication_instance so log replacement cannot
reuse a numeric revision. Aborted/prepared attempts may invalidate conservatively.
Failure or counter overflow must fail closed before writes; never wrap/reset.

Capture this pair coherently with the initial native F snapshot. Under exclusive
handoff compare it, the same runtime/backend identity, and exact owned
Vec<(ControlScope, AppendPolicyRevision)> authority/cohort. Read authority through
the existing runtime interlock; unavailable authority forces fallback, not an
invented empty genesis vector. Do not use next_id, record version maxima,
directory counts, persistent_gc_epoch or application-count sums as substitutes.

Why this can refine the model's exact snapshot equality in the scoped path:
all supported application publications use target preparation before layout,
data, root/size, undo and LP effects; unchanged instance/revision therefore
excludes those attempts. Sole-Store pending-GC ownership plus actual execution
owner and retained graph prevent other supported native source mutations.
The authority vector separately catches selected-control/cohort transitions.
Active/suspended/terminal work or uncertain outcomes still refuse admission.
Fresh roots cover changes that require no durable publication. Same-version
source movement must be excluded or invalidate the stamp/authority too.

This argument is a native refinement obligation, not a property already proved
about a future AtomicU64 field. Audit every production target bypass and source-
changing maintenance path before using the stamp to avoid full recapture. If
that coverage cannot be established, use a fresh coherent recovery snapshot and
compare exact candidates/cut/frontier/backing instead. That is safe but expensive.

Read-only qualification: the current MVCC read-only branch bypasses target
preparation. The single-version commit path calls durable_publication_ids before
discovering whether it has a final marker, so it may still conservatively bump
the proposed stamp. Safety survives; universal read-only stamp stability must
not be claimed without fixing/qualifying that path. No next_id comparison is
needed or appropriate.

The 27-case closing/trace evidence checks protocol ordering assuming a complete
freshness test; it does not establish stamp-hook coverage. Stage mismatch never
permits old F to overwrite a newer current object. The final tail remains closed
from validation through first install, publication and existing retirement.

## Performance and unsupported expansion

This is implementation GO, not a measured speedup. Earlier parent offset
profiling put F materialization near 9ms; private materialization alone cannot
remove the roughly 400ms close or the control preparation/finalization pause.
Fresh E capture's duplicate replay elimination is a separate stronger work
reduction and should be measured by the parent. More open phases require their
own model and native contract.

In particular, whole-dead reclaim currently accepts active or sealed tails and
keeps a scan cursor across slices. Opening it requires a sealed candidate set
or an atomic tail/publication/retirement claim preventing append and reuse.
Retirement SourceLease intents block readers, not every uncoordinated append.
Control preparation keeps a native exclusion across calls; changing runtime
admission alone cannot admit writers through it. Neither is part of this patch.

The protocol covers one Store alternating calls, both collectors, table and
nonmoving offsets. It does not provide simultaneous multi-Store execution,
moving-offset finalization, active-snapshot GC, bounded device latency or a
liveness proof under unbounded mutations. Two stale attempts trigger fallback
by the finite transition rules; error/crash/rebase-failure behavior is not
modeled. Existing error/recovery paths must retain their closed-admission latch.

## Evidence

Run check.py --jar /path/to/tla2tools.jar --output-dir /fresh/output to reproduce.
Frozen inputs, tool identity, complete compressed TLC logs and exact expected
fault/witness outcomes are in evidence. All 9 safe searches exhausted their
bounded queue. reviewed-27 is the earlier successful handoff run;
development-parser-rejected preserves a rejected draft (TraceAdmission logical
precedence typo), which contributes no successful evidence. SHA256SUMS.json
covers the current delivery while explicitly excluding superseded runs.
