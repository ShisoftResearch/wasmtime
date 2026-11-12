# Bounded mutator views for direct offset reads

Base: `104234e8f31634fb77f21b2c3ad43b0d33e0115d`.
This record owns the candidate contract and focused model evidence. Production
integration belongs to the parent workstream. No runtime change is authorized
by an unfinished or merely expected model result.

## Architectural correction

Per-field lease registration and native-header authentication are consequences
of the current operation boundary, not intrinsic persistence costs. In the local
Wasmtime copying path, allocation/root/safepoint contracts let ordinary fields
be loaded without repeating GC lifetime registration. That local path includes
transaction research changes; this is not a claim about all upstream versions.
Our transaction visibility rules are additional to the GC lifetime problem.

User admission already excludes physical retirement: both ordinary source
maintenance and normalized moving retirement require zero active user permits.
The current contained reader nevertheless enters admission and registers an
individual source lease. Escaping host/GC pins need those independent leases;
contained mutator reads can instead rely on collective segment admission.

Collective entry must additionally reject pre-existing pending/quarantined
source intents. `user_admission_open()` does not itself assert an empty intent
table; SourceLeaseRegistry previously supplied the per-range rejection. Once
per segment, under the existing gc_state -> registry lock order, require
`live_intents == 0` and `quarantined_intents == 0` (or absent registry). Existing
user admission then excludes installation of a new intent for the whole segment.
An outstanding intent selects the strict per-range leased path or defers the
fast segment; an unrelated intent must not become authority to ignore a
quarantined span. This is a scalar usage check, not a per-field 256-cell scan.

## Chosen Rust and compiler contract

The first candidate uses bounded execution segments, never a guard retained for
an arbitrary transaction. The parent identified a feasible ownership shape:

```text
StateMutatorSegment {
    guard: Arc<UserTransactionRegionPermit>,
    nonce, topology_epoch, descriptor_binding, fresh_geometry,
    bounded receiver_facts
}
ReceiverFacts {
    original_raw_anchor, admitted/selected_physical_record,
    immutable framing and touched-block facts,
    transaction_id, snapshot, workspace_generation, policy_read_version,
    segment_nonce, topology_epoch, exact_source_binding
}
```

Facts are private, own only ordinary values/metadata, and contain neither a
permit nor a raw mmap pointer. They are physical-reference capabilities, not an
ObjectId-to-address directory. Any identity needed by permission validation is
authority metadata, not a locator. The durable/raw reference remains the
original anchor; selecting a historical snapshot body does not rewrite it.

An operation clones the segment's guard Arc locally and borrows that local
guard into a short scope, independently of its mutable State borrow. The scope
can reconstruct an admitted record from matching facts without a SourceLease.
An actual permit must remain alive until the last operation borrow ends; merely
clearing the State's Arc does not prove that condition. Strict leased readers
remain the boundary for records/pins escaping a segment and for GC use.

The agreed core seam is an opaque `DirectCollectiveFacts`, bound to descriptor,
runtime, incarnation, segment nonce and `Weak<UserTransactionRegionPermit>`.
The Weak retains no admission. `begin_collective(&Arc<UserPermit>, nonce)`
performs the intent-free collective entry check and fresh geometry sample.
`collective_scope(&Arc<UserPermit>, &facts, nonce)` borrows the actual guard;
`RecordProtection` distinguishes `Leased(SourceLease)` from
`Collective(SourceKey)`. `frame_facts` exports immutable framing/extents,
lazy-aux/certificate and the four validated block facts. `attach_frame` must
verify the same actual guard allocation (Weak/Arc identity), not just matching
runtime and caller-supplied nonce. A new segment invalidates old facts even if
its topology epoch is unchanged. Nonce exhaustion fails closed rather than
wrapping. No fact object exports a record/pointer lifetime beyond the guard.

Only successful `select_version_from` can mint `SelectedFacts`, and minting
alone is insufficient: the original anchor, transaction/snapshot, workspace and
CC read version must still match at use. The native CC witness must bind the
selected body to the policy's validated read version; the Visibility model
abstracts this as a semantic sampling point. If that binding is not established,
reuse frame facts while performing fresh version selection. Never substitute
the topology epoch for transaction conflict validation.

Reference/permission acquisition performs native physical authentication once
and obtains exact membership/outcome authority. Following reference-valued
fields establishes the next receiver's authority. The common scalar path checks
its segment/context stamp, the selected CC policy, local workspace and object
bounds, then copies immutable payload bytes through the existing native mapping
callbacks. It does not scan SourceLeaseRegistry per field. New/wider byte ranges
retain post-admission validation of every newly touched block; caching a header
does not certify unread allocation blocks. The prior SourceProof/BlockCache and
Geometry obligations remain inherited, not re-proved by these models.

The parent must choose explicit mutable acquisition versus interior mutability
for identity-helper cache access. A cache miss always takes authenticated
physical resolution; it cannot fall back to an ObjectId address locator.

## Standalone poll and handoff

The JIT poll has **no reference argument** and occurs before raw physical
arguments are copied into subsequent builtins. Existing independent 64-bit
transaction stack maps disclose and rewrite live spill slots. After a poll,
generated code must use the repaired/reloaded value; a pre-poll Rust argument
or compiler register cannot silently survive spill rewriting.

At a poll or host/suspend/trap exit:

1. Complete all mapping callbacks and temporary operation borrows.
2. Invalidate all receiver capabilities. If actual maintenance is to be serviced,
   obtain its complete supported root authority before exposing a maintenance
   opportunity. Inventory includes transaction stack/spills, host and instance
   roots, workspace/staged fields, pending publication references, temporary
   reference results and retained-E dependencies. An empty handoff performs no
   traversal and grants no such authority.
3. Release collective admission while the mutator stays stopped. Any escaping
   strict pins remain registered.
4. Run maintenance only with actual root authority and current eligibility.
   Existing sole-Store, retained-E, snapshot, publication, capture and recovery
   exclusions still apply. This implementation has no new poll GC service.
5. Reacquire admission, fresh geometry and a new segment nonce before rebuilding
   facts and forming arguments for the next physical operation.

Long-running guest loops need the proposed loop-header JIT hook; ordinary calls
and host exits also require hooks. Internal builtins do not trigger the ordinary
CallHook, so a segment can bridge an existing permission cast and field getter.
No moving collection may be started from a getter after its raw argument was
copied: rewriting its Wasm spill would not update the Rust argument.

A native forward/backward slow walk or bulk copy can itself be unbounded in
history/payload length. A claimed bound requires polls/chunks there too, or a
strict independently pinned slow path that does not retain the collective
segment. The Poll model counts abstract bounded work units; it does not prove
that the real compiler/runtime emits sufficiently frequent polls, or bound
mutex, page-fault, I/O or scheduler latency.

The first implementation gate is limited to Scalar/Len capability hits and a
bounded number of admission/navigation units. Bulk Payload and long walks use
the existing strict leased path after invalidating the State segment. Clearing
State's Arc while a local scope borrows another Arc is not an actual handoff:
the local borrow must finish before admission can become zero. Do not start
moving GC from that raw-argument helper during fallback. The existing slow path
can still have a long walk; no new constant worst-case bound is claimed for it.

An initial JIT poll may perform an empty handoff and immediate protected resume.
It must do so only while the mutator is stopped and must reacquire before Wasm
runs. Such a poll establishes admission intervals, not newly implemented GC
work or a physical-GC latency guarantee. Invoking an eligible GC tick at a poll
requires the actual root adapter and existing eligibility checks; it is not an
assumption smuggled into this implementation gate.

Unsupported frame/continuation inventories remain fail-closed for relocation.
Root publication here is an abstract inventory obligation, not a proof of the
native stack walker. Snapshot context remains registered across a segment yield.
In particular `MvccCoordinator::begin_gc_barrier` still rejects active snapshots.
This candidate does not enable previously unsupported mid-snapshot relocation.
It must not make existing progress worse by holding admission across a whole
transaction or arbitrary host wait.

The inspected empty-poll implementation holds the exclusive mutable Store
borrow. `StoreOpaque::ensure_persistent_transaction_gc_ready` rejects live Wasm
frames and checks `can_service_persistent_gc`; State's ordinary/moving collector
admissions reject active/suspended workspaces. Moving also retains its existing
MVCC barrier, and a second attached Store defeats sole-Store admission. A cloned
runtime can obtain the lower-level `gc_active` flag at zero users; that flag alone
is not complete root/collection authority. No production route was found that
can use that flag to move/reclaim the active Store's objects without the checked
State/Store callback. This is an explicit native-call-graph assumption, not a
property of `UserTransactionRegionPermit` alone. Adding background maintenance
or a poll GC tick requires rechecking it and supplying actual root authority.

`segment_safe_empty_handoff` grants no root authority (`RootsSupported=FALSE`),
so its physical Move transition is disabled while protected resumption remains
reachable. The named empty-handoff mutant removes that authority requirement
and must violate `MoveHasRootAuthority`. The root-published branch is a separate
future/otherwise-eligible maintenance obligation, not a claim that the current
empty poll traverses transaction stacks.

## Visibility, mutation and recovery

For MVCC, snapshot acquisition captures the coordinator's published timestamp;
later publications receive later timestamps. A selected terminal committed body
can be reused for that fixed snapshot, while local staged writes and context
changes invalidate the selection. In single-version mode the policy's current
version/conflict validation remains required; a stable GC epoch cannot justify
a stale selected body. A permission capability never suppresses a conflict.

Slow-path forward cells and pending/shared decisions are sampled dynamically.
The small Visibility model uses an independent two-version/body oracle at each
sampling point; changes after that point do not retroactively invalidate a
copied immutable observation. It does not establish full graph MVCC correctness
or a new permission policy. Terminal outcomes, initial/backward chain identity,
canonical ancestry/rank and current/E separation remain existing obligations.

Mapping growth can occur independently of GC. Keep current per-copy mapped-byte
and mapping locks. Do not hold a backing byte read lock across the segment:
append and hint writes need its write lock, including the mutator's own writes.
The mutable 8-byte forward cell can be only 4-byte aligned. No AtomicU64 or
lock-free mmap access is inferred from this candidate. A later mapping-lifetime
guard/stable-address design is a separate change and proof.

New allocation becomes usable only after initialized framing, membership and
publication authority are established. Uncertain publication closes admission;
new acquisition/segment entry must honor that latch. Recovery reconstructs and
repairs selected topology before opening admission and discards all process-local
facts. Normalized moves preserve their existing authenticated root/topology
protocol rather than rebinding members merely by matching logical identity.

## Focused models and gate status

The models are separate finite obligations, not an unbounded product,
refinement/composition proof, durable crash theorem or Rust memory-model proof.

- `Segment.tla`: collective admission, private capability stamps, two receivers,
  two segments, root-class inventory, post-poll argument formation, physical
  reuse/epoch change, same-owner backend rebinding, remap locks, strict escaping
  pins, trace while admitted and existing active-snapshot relocation refusal.
  It also checks existing-intent refusal and another active mutator's exclusion.
- `Visibility.tla`: independent committed-version/local-overlay oracle,
  concurrent append/commit/abort, permission sampling, single-version read
  version checks, snapshot/transaction/workspace binding and capability reuse.
- `Poll.tla`: a two-work-unit segment, bounded logical budget and eventual
  handoff under explicitly stated weak fairness; no physical-GC liveness claim
  when maintenance remains ineligible.

Run `python3 tests/transaction_gc_tla/offset_mutator_view/check.py`.
Each safe check must finish exhaustively. Negative controls and reachability
witnesses must fail their exact configured invariant; the temporal control has
one configured property and must produce TLC's temporal counterexample exit.
Raw logs, configs, source/runner hashes, jar hash and Java version are retained
under that directory's `evidence/`. Partial runs use a separate receipt.

## Executed result and scoped implementation gate

All **52 expected checks passed** on the frozen sources/configs: **14 exhaustive
safe checks, 21 negative controls and 17 reachability witnesses**. The negative
total includes the one-property temporal counterexample for omitted handoff.
The safe cases explored these distinct-state counts:

| Case | Distinct states |
|---|---:|
| segment_safe | 3,286 |
| segment_safe_mvcc_snapshot | 1,158 |
| segment_safe_host | 3,286 |
| segment_safe_suspend | 3,286 |
| segment_safe_trap | 334 |
| segment_safe_escaping_pin | 5,318 |
| segment_safe_unsupported_roots | 1,158 |
| segment_safe_other_mutator | 4,444 |
| segment_safe_source_intent | 6,576 |
| segment_safe_empty_handoff | 1,158 |
| visibility_safe_single | 2,894 |
| visibility_safe_mvcc | 3,083 |
| visibility_safe_single_no_local_write | 570 |
| poll_safe (including temporal handoff) | 4 |

The final `evidence/checks.json` SHA-256 is
`b64066ad25c5b0cfc958545bfba17b6b2d756e5c6b382974eed3d1712ea37173`.
The runner verified source stability during the complete run. A separate
read-only pass verified every recorded source/config/log hash after completion.
The jar SHA-256 is
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.

**Scoped model gate: GO** for the selected opaque core API, bounded segment
ownership and standalone no-reference-argument polls described above. Production
code review must verify the actual poll/root/admission seams against these
assumptions before adoption; the gate supplies no unimplemented GC service.
These results do not prove actual generated poll coverage, real-time GC latency, full native
root inventory, all CC algorithms, concurrent moving collection during active
MVCC snapshots, lock-free mapped reads, or an unbounded GC/recovery protocol.
No production edits, Cargo runs, benchmarks, SSH or commits were performed by
this model workstream.

## Integration review assumptions

The scoped review confirmed the once-per-entry intent check under the admission
interlock, exact Weak/Arc guard binding, and mapped-copy lock retention. The
latest State integration also invalidates the segment before bulk/long-walk
fallback and validates a fresh post-selection CC version before caching a
selected body. These observations are code review, not native qualification.

The suspend/handoff model requires **all** blocking or async-suspension boundaries
to drop segment admission. Ordinary CallingHost/ReturningFromWasm hooks alone
do not cover internal builtins: fuel/epoch yielding (including YieldCustom),
debug-handler waits, atomic waits and continuation suspension require explicit
coverage or exclusion from collective mode. No claim of bounded admission is
valid for an execution mode that can retain the segment through an arbitrary
such wait. Poll-insertion and boundary coverage remain native review/test duties.

Removing per-operation `validate_user_admission` is not part of this gate. The
live permit proves physical lifetime exclusion but does not itself prove that
publication quarantine has not closed admission since segment entry. A later
mutex-free admission-latch/revision design needs a model of that dynamic closure
and a specified ordering; it cannot inherit that claim from these models.
