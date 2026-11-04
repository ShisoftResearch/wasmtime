# GC with transactions between increments: algorithm contract

Date: 2026-11-04. Status: design candidate and first implementation batch.
The existing quiescent collector remains the implemented reference. Historical
view reads and open admission during marking are not yet implemented.

Worktree: `.worktrees/gc-interleaving`, branch `gc/interleaving-2026-11-04`,
based on consolidated commit `70142b8eda`. Its GC implementation is identical
to the verified `8a7e9d98d9` baseline. The
[next-phase plan](2026-11-02-persistent-gc-next-phase-plan.md) describes the stages.

## Operating contract

Initially support one Store and MVCC transactions between GC calls. Start a
cycle at a host boundary with no active transaction or guest frame. Each
maintenance call also runs after application execution has returned. Parallel
mutators/markers, suspended-frame tracing and multiple attached Stores are
outside this first mode.

Marking reads one retained graph view for the whole cycle. Application
transactions can publish newer versions between marking calls. Final copying,
authority publication and physical reclamation initially execute exclusively;
their measured pause is part of the public behavior.

Keep the resident object table and scan recovery. GC records use the main log.
ObjectIds remain stable. This design introduces no persisted object-address
directory, default RAM limit, compatibility reader or native WasmGC change.

## Data and abstractions

| Name | Meaning | Durable representation / lifetime |
| --- | --- | --- |
| `E` | The committed application cut at cycle start | An epoch plus sufficient durable publication-frontier information; never just a process-local MVCC timestamp. |
| `Roots(E)` | Persistent roots and persistent targets reachable through all registered runtime roots at E | The captured GC root context. Runtime-only roots do not become persistent application roots. |
| `At(E, id)` | The last committed record for id visible at E | Retained record and commit evidence, indexed in RAM and reconstructible by scan. |
| `BaseLive` | Persistent objects reachable from `Roots(E)` through `At(E, ...)` | A specification set; the runtime discovers it incrementally. No extra full set is required for implementation. |
| `Marked`, `Scanned` | Discovered IDs and IDs whose E-version references are fully processed | Existing paged seen/done state and pending summaries, extended to bind the correct view. |
| `Pending` | `Marked - Scanned`, with a cursor for partial objects | Existing pending lookup and cursor pages; not necessarily a queue. |
| `PostE` | IDs with a committed object publication after E while the cycle is active | Derived from retained committed publication cuts; includes allocations, updates and first persistence/promotions. |
| `VersionPins(E)` | Bodies, commit evidence and layouts needed to read the E view | Physical retention must agree with the logical version index. A source lease alone is insufficient. |
| `Working`, `Committed` | Buffered progress versus the last published batch | Existing dirty pages and manifest commit boundary. |
| `F` | The committed application/root cut at finalization | Captured under exclusive admission and included in the sealed recovery authority. |
| `Keep(F)` | IDs whose latest committed F-version must remain available | Conservatively `Marked(E) union PostE`, with required runtime/reader protections. |

`PostE` is defined by committed publication ordering, not by `id >= birth_cut`.
A volatile object can acquire its first persistent record after E while keeping
an older identity. New allocations can use the allocation frontier as a fast
case, but promotion and updates require publication evidence.

The implementation must first establish how an E cut identifies records in the
existing multi-stream commit format. Record versions and an in-memory timestamp
must not be assumed to contain enough ordering information. Reuse the existing
frontiers where sufficient; add only missing commit facts if necessary. The
resulting RAM version index is reconstructed from retained storage, not persisted
as another complete object-address mapping.

## Reference ownership and root capture

The first mode has a closed reference contract: application code obtains usable
transactional references through captured registered roots, ordinary typed
reads, allocations and persistence/promotion. Root changes transfer valid
references; they cannot fabricate references to arbitrary formerly unreachable
ObjectIds.

This matches the normal host API: `TransactionAnyRef` is scoped/rooted, and
`to_owned_rooted` retains it beyond a scope. Raw reconstruction is unsafe and
does not waive the caller's lifetime obligations. Audit the actual root paths
before enabling the mode: persistent globals/tables, transactional globals,
scoped and owned host roots, and volatile/WasmGC bridges to persistent targets.

At E, traversal through live volatile roots captures their persistent targets.
The volatile bodies themselves are not made restart-persistent. If the process
crashes, ordinary runtime roots disappear; durable GC root context may retain
their persistent targets conservatively for the unfinished cycle.

An API that admits an old object reference from outside this closed root cut
needs an explicit protection/closure protocol before it can participate. Merely
marking the newly admitted object's ID would not protect unscanned children.
The initial implementation must either prove an existing root path satisfies
the closed contract or add the required admission operation for that path.

## Why a fixed view is the first candidate

Suppose roots reach A and B, `A.next = X`, and `B.next = null`:

```text
GC scans B
transaction commits B.next = X; A.next = null
GC scans A
```

Reading the latest version on each visit misses X. Tracing `At(E, A)` still
finds X. Retaining old bytes only helps when the tracer actually reads the
retained view and binds partial-array cursors to that view.

The candidate's central argument is:

```text
application-visible persistent IDs at time t
    are a subset of BaseLive(E) union PostE(t)
```

Under complete initial root capture and the closed reference contract, typed
reads and root transfers cannot introduce a previously inaccessible old object.
New persistence introduces committed publications counted in `PostE`, including
promotion below the allocation frontier. An updated field can only acquire a
valid reference already protected by this argument. Retaining all such
publications until the next cycle is conservative.

The E trace eventually discovers `BaseLive`. Consequently, completed E marks
plus `PostE` cover the objects application execution can still use at F.
This is a candidate argument with explicit API assumptions, not a proof that
the current implementation already meets them. The small model/oracle tests the
logical argument; root coverage, view reconstruction and storage retention need
their own implementation checks.

Universal read logging is not part of this candidate. If the root/API audit or
model reveals a read path that violates the argument, define the needed read or
root protection before opening admission.

The containment argument proceeds by the normal application operations:

1. At capture, every usable persistent reference is reachable from the captured
   root classes, including persistent targets reached through volatile objects.
2. Reading an unchanged E record follows an E edge. Reading a record published
   after E follows references that the publishing transaction already held or
   created. Required first-persistence records for a newly published graph also
   belong to `PostE`.
3. Field writes and root transfers copy valid references. Allocations and
   promotions add their committed IDs to `PostE`; dropping a root can only
   reduce application reachability.
4. A process crash removes volatile roots. Recovery preserves committed
   application roots/publications and restores E, so it must reconstruct `PostE`
   instead of forgetting that protection.
5. After the E trace completes, `Marked(E) union PostE(F)` therefore covers
   current usable references under these assumptions. Finalization installs
   current F values for those IDs. Conservative survivors can be reconsidered
   in the next cycle.

The model checks specific finite histories using independent current-graph
reachability. This argument still requires an implementation audit of root
coverage and publication/recovery paths; assuming their correctness in the model
does not implement or validate those paths.

## Operations and publication order

```text
start_cycle():
    acquire exclusive admission at a quiescent host boundary
    capture a consistent application cut E and all required Roots(E)
    establish physical/logical retention for At(E, ...)
    publish the durable cycle context and initial checkpoint
    open application admission only after this context is acknowledged

discover(id):
    if id is already Marked: return
    mark id; initialize its E-version scan cursor
    make it Pending

mark_increment(budget):
    acquire the short maintenance exclusion at a host boundary
    choose Pending work
    read outgoing references from At(E, id), never refreshed latest contents
    discover children, then advance the same-version cursor
    when that version is fully scanned: set Scanned
    stage discoveries and cursor/completion together
    publish at batch/phase boundaries; otherwise retain working progress
    release maintenance exclusion while the cycle remains active

application_commit():
    publish the application's data and commit decision using the normal protocol
    retain/derive its PostE publications and required version evidence
    apply the chosen root/protection rule before another GC call can reclaim
    do not append redundant GC read/write records when commit evidence suffices

finish_cycle():
    require the E trace complete and its progress durable
    close application admission; resolve admitted publication/protection work
    capture a final cut F and the required current roots and PostE set
    for each kept ID, use the latest committed F-version, not its old E-version
    persist replacement bodies and the complete sealed recovery authority
    install that authority; retire only covered, unprotected storage
    release E retention when reader/recovery/source dependencies permit
    finish resident cleanup and reopen application admission
```

A pending durable cycle and closed application admission are distinct states in
the new mode. The current `durable_gc_pending` behavior cannot simply be
disabled: view retention, commit/root protection and recovery must exist first.

The initial exclusive finalization avoids racing a user update against copy
installation. If copying later becomes interleaved, source/version validation
must prevent an old GC copy from replacing a newer committed value.

The final authority must bind the completed E trace, admitted post-E
publications through F, and current F roots/copies. An E-only mark checkpoint
cannot by itself justify deletion after application commits have advanced.
The current unchanged-frontier capture/recovery assumptions need an explicit
replacement in the new format and validation rules.

The view is established before reopening admission. Process-local preparation
that crashes before its first acknowledged manifest can restart preparation.
After publication, recovery must preserve the E view even when newer accepted
application commits exist. This replaces the current unfinished-cycle rule
that requires an unchanged application frontier.

## Recovery and history retention

Recovery scans accepted records and selects committed authority. It reconstructs
the current application state, the active E cut, required E versions, `PostE`,
root context and committed mark/cursor state before admitting further work.
Uncommitted tracing repeats. Aborted application publications are not `PostE`.

The GC view pins both old bodies and the evidence that those bodies were
committed at the captured cut. It also pins layouts. Full MVCC rebasing and
pruning must honor this pin instead of clearing history at every GC invocation.
Release the pin only after the cycle's replacement authority makes that history
dispensable, while preserving independent application-reader/source protections.

Current mark checkpoints already persist consolidated logical state. Their old
physical history is normally retired after final capture. The
[interrupted-cycle measurements](2026-11-04-gc-first-batch-results.md) completed
within the tested storage envelope and observed later physical reuse. Defer
mid-cycle trimming for now; exact obsolete/staged-byte and replay-work counters
remain unavailable, and larger measured workloads may change this decision.
If trimming becomes necessary, a published checkpoint's shared older pages and
context remain protected. Publishing a new manifest is not permission to discard
all older page records.

## Safety and progress obligations

1. Every usable persistent reference belongs to the protected E closure or an
   admitted post-E publication/protection path.
2. A durable scan advance or completion cannot omit a required child discovery.
3. Restart restores the view associated with a scan cursor, not a newer body.
4. Published E-view data cannot overwrite the latest F-version during relocation.
5. Physical retirement/reuse follows durable replacement authority and cleared
   dependencies. Logical E pins and physical source leases serve different roles.
6. An E cycle scans a finite protected graph. New allocations do not force it
   to chase an endlessly growing latest graph; later-cycle retention is explicit.
7. With maintenance scheduled and protections eventually released, objects that
   remain garbage are reclaimed in a subsequent eligible cycle.

Tests must include the pointer move, root handoff, promotion below the birth
frontier, new-to-old references, abort, an interrupted batch, and stale copy
installation. Keep the model finite and ordinary; do not multiply arbitrary
corruption combinations. The existing collector supplies the quiescent oracle.

## First-batch outputs and implementation boundary

- This algorithm contract, reviewed against the existing public root API.
- A small TLA+ model and executable graph oracle, with safe cases and negative
  controls demonstrating that the reference move and promotion rules matter.
- An opt-in real-file interruption workload, with actual progress/occupancy and
  recovery timing, followed by successful completion and cold verification.

These outputs do not open production admission or implement historical graph
reads. Stage 3 of the plan implements those mechanisms; stage 4 enables the new
operating mode. Automatic scheduling follows a working interleaving protocol.

Verification on November 4: all ten bounded model/oracle checks matched their
expected results; default and MVCC real-file interruption runs passed; existing
public GC regressions passed 17 tests in each build. See the
[results and limits](2026-11-04-gc-first-batch-results.md) and
[model report](gc-evidence/2026-11-04-interleaved-view-model.json). The model
assumes retained E reads, complete root registration and durable application
publication selection; these remain runtime implementation obligations.
