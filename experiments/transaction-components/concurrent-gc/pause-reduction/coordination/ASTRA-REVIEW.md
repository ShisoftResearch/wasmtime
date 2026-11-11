# Independent review

Astra reviewer thread: 01a1c4b9-170d-7802-950e-035a34abcc70. Review requested
under the user's continuing Astra/model-before-native workflow. Reviewer made
no runtime edits and ran no Cargo. This is a summary of the review exchange.

ClosingPreparation and TraceAdmission: no concrete blocker found in the bounded
models. Preparation remains private and read-only. Fresh equality and current
root membership precede Tail, which includes reconciliation and all mutable
root/union/context work. Two stale attempts lead to exclusive fallback. TraceOnly
preserves histories; a forced boundary and new Full admission precede cleanup.

Native review cautions: entry-phase selection alone is insufficient because a
single GC call can reach F and cleanup. No cheap complete existing mutation stamp
was found. Publication counters must cover root-only/linear publications and
exact physical source movement. The newly proposed publication_revision hook
is an implementation refinement obligation, not a fact proved by this model.

Fresh-current factory: no native counterexample found under the same fresh,
exclusive, write-free recovered snapshot. Ordinary final LPs precede the fresh
last-after boundary; carried and moving witnesses use the current selected
baseline. Both paths call identical groups/join/winner reduction. Saved-E
trace_rebind filtering must remain on its existing path. The fresh baseline is
the newer authority; supported trace-rebind production names the predecessor's
original cut, so the fresh cut does not match its saved digest. Moving/rebind
details and alias joins are source reasoning, not implemented by FreshInventory.

Limits retained in README: no error/crash/rebase-failure transitions, no model
of new MVCC work during reentry, no unbounded-writer liveness proof and no native
latency claim. Snapshot refusal remains in TraceOnly. Counter monotonicity and
native publication hook coverage require actual implementation audit.

Initial 27 cases matched before the native handoff. The 11-case fresh inventory
extension also matched, giving the current frozen 38-case matrix. No runtime
semantic changes were made by this lane before or after checking these models.

## Final native follow-up (read-only)

This follow-up supersedes the earlier statement that native publication-counter
coverage remained unaudited. It is a coordinating-agent source review, separate
from Astra's earlier bounded-model review. No runtime changes or Cargo runs were
performed by this lane. Parent benchmark/test outcomes remain parent evidence.

Current PreparationStamp captures the log publication_instance/revision pair,
strong runtime identity, and exact Vec<(ControlScope, AppendPolicyRevision)>.
The runtime getter requires exclusive pending admission, one attached Store and
zero active user permits. Handoff compares the complete stamp before the first
RAM install, refreshes durable roots and supplied handles, then clears the stamp
and enters the closed reconciliation/root/union/publication tail. Retry drops
private winners and recaptures F; the second stale retry disables reopening.

Target-level observation deliberately increments before allocator bootstrap,
user admission, target binding or any possible durable publication effect. The
checked counter fails closed on exhaustion. Attempts that later abort, fail,
emit no durable bytes, or reach target preparation for volatile-only work may
cause conservative false retries. This is intentional. It is not a count of
successful commits. The separate prepare_volatile_publication helper accepts
only a volatile backend; mapped F cannot use that path as a durable bypass.

No missing production application mutation hook was found in the audited
supported embedding routes:

* Object/root/size/layout publications obtain a bound target through active
  publication preparation. Direct record reservations/writes retain that same
  binding. Linear writes publish bound undo before modifying persistent bytes.
  TransactionalMemory host write/grow uses the normal staging/commit path.
* Ordinary Global::set/Table host mutation changes RAM/root coverage, so fresh
  handoff roots are essential even with an unchanged publication counter.
  TransactionalGlobal has no public setter exposing its private physical Global.
  Persistent transactional writes use commit; initialized non-null persistent
  globals are staged and committed by transaction_publish_initialized_pglobals.
* Instance creation checks admission first. Allocator bootstrap validates and
  binds the existing owner/cohort and reconciles issuer metadata; it does not
  replace log.storage or republish object bodies. Whole-log replacement changes
  publication_instance; runtime replacement fails runtime-identity comparison.
* Production application ensure_type_layout_for validates a bound publication;
  unbound convenience calls found are tests/fixtures. Maintenance layout/copy
  publication is excluded while the pending retained graph exists. Schema
  registration rejects incompatible reuse of an existing layout identity.
* Same-version physical movement is not detected by an object-version maximum.
  It is excluded here: table compaction's ordinary GC admission rejects pending
  durable GC; direct trace relocation requires unfinished noninterleaved E,
  whereas this preparation has completed E. Normal direct moving GC requires
  no existing paged cycle. Cleaner/control capabilities remain behind retained-
  graph/admission gates. Neither this stamp nor source Arc lifetime is permission
  to weaken those gates.
* Prepared targets and bound publications retain user admission through terminal
  and suspended handling. Existing active/suspended/terminal/recovery checks
  plus zero active permits prevent an old lease straddling handoff. Uncertain
  publication cannot be treated as an ordinary abort and still blocks admission.

Assumptions are exact: one Store alternating host calls, same pending GC cycle,
continuous retained source-generation protection, actual storage execution owner,
no supported source-changing maintenance in the private phase, fresh roots at
handoff, and closed admission from validation through tail/postmark. Unsupported
external file writes are excluded. This review makes no simultaneous multi-Store
or moving-offset finalization claim.

The final single-version no-publication shortcut was also inspected. Its
predicate requires empty write granules, staged objects, allocations, staged
records and no active publication after promotion/finalization. It rechecks
inside certification after read/write validation, calls the terminal gate and
complete_commit, and retains the outer user permit and existing error cleanup.
The outer bootstrap skip uses the same predicate. No blocker found. Parent ran
its five-case model before editing; this lane did not rerun that model. The new
branch removes the earlier single-version read-only false revision invalidation
for transactions that satisfy this strict predicate.

Root-admission review found no blocker: owned-E bounded admission stops before
F; open private F phases enumerate currently fresh handles; after Handoff the
stamp is absent and roots are frozen under closed admission. Source inspection
and the parent logs showed core profile totals 68/70/67/69 passing, not rerun here.

One additional narrow root optimization is separately checked in
../root-inventory/preparation: only stampSome +entry Gather/Prepare+Some(1) can
omit enumeration without a new yield. Every closing step consumes a slice, so
Handoff must occur in a later invocation. Capture/Handoff remain fresh, larger
or unbounded budgets stay conservative, and closed fallback keeps frozen roots.
All 12 expected outcomes matched, including fallthrough/missing-handoff faults
and root mutation during preparation. No native root predicate edit was made by
this lane. The original 38-case frozen inputs/results are unchanged.

Observed native follow-up HEAD: c8f69772c10b3ac07a12722aa4f80586653b1689
Recorded UTC: 2026-11-11T03:52:43.161708+00:00

## Single-slice private-F refinement: native integration

The separate 19-case admission refinement matched 9 safe, 6 fault and 4
witness outcomes, with Astra design GO. The implemented native diff was then
reviewed read-only: no blocker found. Exact Some(1) +stamped Gather/Prepare
selects distinct RetainedPreparation; local quiescence, MVCC barrier, runtime
durable admission and undo cleanup remain. Only rebase/metadata is skipped;
trace_only remains RetainedTrace-only. Handoff, recovery, stamp-None fallback
and larger/unbounded invocations retain full admission. Root omission uses
the separate checked single-slice predicate and Handoff remains fresh.

The new native regression was inspected for both collectors, active-snapshot
and pending-commit rejection, private history preservation, Handoff/Some(2)
full rebase and fresh roots, and reopen. It was not executed by this lane.
Parent reports CC6 green; final9 matrix is in flight and is not claimed passed.
Full review, limitations and exact native source hashes are in
../root-inventory/preparation/mvcc/ASTRA-REVIEW.md and
../root-inventory/preparation/mvcc/native-integration-review.json.
No production edits, Cargo runs or commits by this lane. All earlier frozen
model inputs/results remain unchanged.

Reviewed HEAD: c8f69772c10b3ac07a12722aa4f80586653b1689
