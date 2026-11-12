# Late timestamp assignment for nonobject-only publications

**Conditional GO.** Reserve a timestamp before writing metadata only when the
transaction emits persistent physical object versions. Nonobject-only commits
can certify and prepare/install concurrently, then obtain a timestamp in the
existing final `PendingCommitRegistration::publish` operation. That operation
must continue waiting while another registration owns an object timestamp
reservation. Do not bypass the reservation in order to recover overlap.

This distinguishes useful preparation/terminal overlap from serialized visibility
publication. It addresses the native overlap-test regression caused by reserving
for every `has_native_direct_storage()` transaction.

## Bounded model

`PublicationOverlap.tla` models one object-bearing writer (object + nonobject X),
one nonobject-only writer of X, and another of Y. Complete-footprint certification
excludes conflicts but permits disjoint preparations. Object reservations precede
installation; nonobject-only publications assign timestamps at final visibility.
A registered reader captures an oracle value for all three domains. Safety checks
unique timestamps, snapshot stability, current visibility and publication order.

All six expected results matched:

| Case | Exit | Generated | Distinct | Queue | Meaning |
| --- | ---: | ---: | ---: | ---: | --- |
| [mutant-bypass-reservation](mutant-bypass-reservation.log) | 12 | 1216 | 339 | 83 | UniqueStamp |
| [old-no-overlap](old-no-overlap.log) | 0 | 2813 | 728 | 0 | exhausted |
| [safe](safe.log) | 0 | 2793 | 712 | 0 | exhausted |
| [witness-later-nonobject](witness-later-nonobject.log) | 12 | 1138 | 326 | 78 | WitnessAbsent |
| [witness-overlap](witness-overlap.log) | 12 | 136 | 57 | 29 | WitnessAbsent |
| [witness-wait-object](witness-wait-object.log) | 12 | 207 | 77 | 35 | WitnessAbsent |

`safe` exhausts the new protocol. `witness-overlap` reaches both nonobject writers
ready before either publishes. `old-no-overlap` retains early reservation for
all writers and exhaustively satisfies `WitnessAbsent`: this overlap is
unreachable under that serialized protocol. The other witnesses show a sealed
nonobject publication waiting behind the object reservation and publishing at
a later timestamp. Bypassing the reservation violates `UniqueStamp`.

This checks bounded safety/reachability, not unbounded progress or native
mutex/condition-variable implementation. Certification is modeled as atomic
complete-footprint acquisition, matching the observed all-or-wait reservation
logic; no partial latch ownership is introduced. No crash action is included.
The separate recovery-floor model supplies the post-crash contract: selected
native LPs recover current nonobject values at a new baseline, and old application
snapshots die. A nonobject LP may precede the object LP while its RAM visibility
waits; overlapping certification prevents conflicting footprints from making
that inversion a dependency cycle. Native LP/undo recovery remains an independent
implementation obligation.

Run `python3 run.py` here. Exact commands, source/config/log/jar hashes and counts
are in [receipt.json](receipt.json). No runtime edits or Cargo runs by the reviewer.

## Concrete native changes recommended

- In `vm/libcalls.rs`, replace the unconditional native-offset early reservation
  near `pending.reserve_timestamp()` with a predicate on actual persistent
  object publications. Draft construction may precede reservation; serialization
  of object timestamps and durable effects may not. Root-only publications are
  not persistent object-version members.
- `state/direct_refs.rs::prepare_direct_chain_plan` must not manufacture a
  separate timestamp/pending outcome for the unreserved VM MVCC root-only path.
  Build any needed root target map without an object decision context. Persistent
  VM object members must retain the actual externally supplied shared outcome.
- Keep the coordinator reservation exclusion in final `publish()` for every
  participant, including nonobject-only and markerless commits. Late assignment
  saves unnecessary overlap loss; deleting final exclusion is unsafe.

## Read-only failure-path review findings

At review time, `region_runtime.rs::begin_direct_chain_publication` waited only
on `direct_chain_publication_active`. Quarantine retained the owner guard, while
`state.rs::quarantine_active_publication_for_recovery` and
`OwnedAppendLease::mark_recovery_required` did not signal that condition variable.
A waiting Store can therefore stay blocked holding its user permit while the
owner requires recovery and cannot ordinarily retry. Dropping the owner may
release the wait, but retaining it for recovery does not return an error to the
waiter. This is a source-derived availability defect, not a claimed native
reproduction.

Add a shared recovery-required/cancellation state and wake/recheck it in the
publication-gate wait. Apply the same treatment to timestamp-reservation and
certification waiters retained behind a quarantined terminal owner. A waiter
must unwind its own permits on that error, while the uncertain owner's outcome
and exclusion remain protected. Ordinary retryable terminal completion must
remain distinguishable from recovery-required quarantine. Test a retained
quarantined owner plus an already-waiting second Store; the waiter should return
a recovery-required error without requiring destruction of the first Store.

The observed normal order is graph gate -> certification -> object reservation
-> preparation/install -> LP -> shared outcome. NativeNoMove nonobject paths
skip the graph gate and do not subsequently acquire it. No normal ABBA cycle
was established in those viewed paths; quarantine wait cancellation is the
concrete defect identified.

The later `owns_decision` refinement correctly distinguishes who publishes the
Arc, but it is not an independent clock authority. Internally owned State/NI
publications sharing an MVCC runtime must use its coordinator or be confined to
an enforced standalone bootstrap/recovery regime without competing registered
snapshots/VM publications. Otherwise `DirectChain::next_timestamp()` can lag
nonobject/volatile-only MVCC commits and assign a timestamp at/below an existing
snapshot. The unreserved root-only VM path must not silently take this owned
fallback. Tests should distinguish ownership routing from timeline admission.
