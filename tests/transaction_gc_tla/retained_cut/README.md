# Retained-cut and admission-progress TLA+ checks

These are three small component models for the retained-view protocol. They are
not a runtime implementation, a refinement proof, or a proof about arbitrary
storage corruption. No Rust or native WasmGC code changes.

Run with Python, Java and the existing cached TLC jar:

    python3 tests/transaction_gc_tla/retained_cut/check.py --output-dir /tmp/retained-cut-review

Use a fresh output directory. The --jar option overrides the cached jar path.
The runner copies itself, models, configs and manifest once, hashes and executes
those captured inputs, and records commands, return codes, invariant names,
counterexample events, state counts, log hashes and temporal outcomes.
Unexpected failures, parser errors and timeouts cannot satisfy a control.

## Storage-cut component

RetainedCut.tla has two object IDs, five immutable record identities, two log
streams and three transaction attempts. Begin, body preparation, durable commit,
acknowledgement and abort are separate actions. Record 5 can only be abandoned,
never committed. A process crash loses private work and RAM view state; recovery
selects E records again from retained committed evidence, and later transactions
can still begin. Committed record metadata is ghost publication history;
physical is the separate set of retained body, proof and layout dependencies.
Reclamation decisions never consult the safety assertions.

The E cut is a vector of closed stream positions. Positions abstract an actual
generation-qualified ReplayPosition; they are not the existing application
commit-count telemetry. Highest committed object version chooses the winner
within the selected cut. A zero cut for a stream created after E classifies all
its publications as later than E. Current reads use the latest accepted winner,
while E reads retain their original winner. Aborted bodies are ineligible.

DeltaMatchesPublications additionally checks that comparing current semantic versions against E identifies the same changed IDs as the complete committed publication history. This relies on monotonic committed versions and no identity deletion/reuse during the modeled cycle. The lifecycle model checks the corresponding allocation/promotion cases.

Pins protect E dependencies as well as the current winner. The model permits
removing unneeded intermediate bodies/proofs, without requiring such an
optimization in the first implementation. A shared layout is retained when any
protected version needs it. The replacement seal is a durable authority; copies
and relocation addresses are abstracted, and this component seals only after
its three attempts finish. It makes no scheduling claim about that restriction.

CarriedBaseline explicitly starts with no original LP for its two baseline records. A shared certified C resource proves those records; both E suffix cuts are zero. Later ordinary publications use their own LPs. This represents streams with no post-C commit, rather than fabricating an original LP that may already have been retired.

Initial records stand for a certified replay baseline. Proofs abstract required
commit/carry authority, not just an arbitrary LP byte. Stream identity, storage
incarnation/generation validation, group LP atomicity, torn-write handling and
source retention are implementation obligations. In particular, the starting
baseline and stream descriptors must not be forgotten while needed for
reconstructing E. Roots and graph traversal belong to the lifecycle model.

| Check | Expected result / revision |
| --- | --- |
| Safe | All cut, availability, visibility, recovery and current-seal invariants pass. |
| TotalCut | SnapshotSelection fails after a cross-stream commit; use each stream's cut rather than their sum. |
| LatestOnly | ViewAvailable fails when a new winner lets pruning delete an E body; retain E dependencies. |
| BodyOnly | ViewAvailable fails when the old body survives but its commit proof is reclaimed; retain the dependency closure. |
| RawBody | PrivateInvisible fails after a prepared write aborts; classify accepted publications using commit evidence. |
| Progress | The finite-attempt storage protocol eventually seals under stated weak fairness. |
| RestartWriter | Negated witness fails only when a commit after recovery leads to a completed seal; later writers are represented. |
| FreshStream | E selection remains correct when a stream's first accepted publication is after E. |
| CarriedBaseline | Recover from certified C when original baseline LPs are absent and E has no post-C suffix. |

## Reference-origin component

ReferenceClosure.tla enumerates all nine initial one-field graphs on two old objects, plus a fresh identity. It then explores unrestricted repetitions of typed reads, handle releases, committed field writes, fresh allocation and persistent-root handoff. There is no commit counter or fixed transaction script. Targets come from held references; no guard requires membership in the collector's protected set. ClosedProtection independently checks that current reachability stays within the starting root closure plus committed changed/new identities.

AllReferenceMoves checks this property over the complete finite graph. UnregisteredReference allows an arbitrary allocated ID to become a held reference and produces a real ClosedProtection counterexample. This makes root/API coverage a prerequisite: the no-universal-read-log argument assumes closed reference provenance, rather than granting resurrection of arbitrary IDs. Versions, abort/recovery and array cursors remain in the other components.

## Recurring-transaction progress component

RetainedProgress.tla allows arbitrarily many Begin/Commit/Abort transitions
using a finite two-value abstraction. There is no transaction quota. It checks
scheduling only: three units of finite marking work, a retained E body, and an
exclusive final seal of the current value.

InfiniteArrivals verifies completion under weak fairness for maintenance
requests, completion of an active transaction, GC work and final sealing. A
maintenance request may be queued while an application call is active. It prevents
another host application interval, allows the current call to return, runs one increment,
and reopens admission. Once marking completes, the latch remains closed until
the final seal. The active transaction abstracts one such mutator interval. Return to the host is an assumption, not a promise to interrupt a guest that never returns. The latch must not block a nested transaction inside a live guest frame and thereby prevent that frame from returning.

NoLatch permits new Begin actions despite a pending request. TLC finds an
actual fair cycle of repeatedly arriving transactions that starves the final
marking increment. Ordinary weak fairness of GC alone cannot exclude this:
GC is enabled only intermittently between transactions. The correction is an
admission latch (or an explicitly stronger scheduling contract), not a finite
writer budget.

The component results do not constitute a machine-checked composition with
graph liveness, recovery, repeated cycles, unbounded allocation or finite-device
capacity. Storage pressure must block further admission or reserve maintenance
space instead of silently discarding retained dependencies.

## Single-version application and retained GC view

`SingleVersionGc.tla` models one Store with current-value application reads,
two finite commit opportunities, one prepared abort and one possible crash.
There are no application snapshot leases. Ordinary calls and maintenance steps
alternate at host boundaries. The collector retains immutable E bodies while
application commits select current records. Partial GC work is checkpointed;
recovery restores accepted application state and the committed GC cursor.

Pre-marker RAM installation is represented explicitly. A definite abort restores
its predecessor before application admission. Durable commit precedes current
visibility installation; a crash in between reconstructs from accepted history.
Closing excludes transactions, selects latest values, and only then authorizes
retirement. This is a small logical component model: it does not model byte-level
undo, runtime allocation failures, growth, physical I/O or the full CC algorithms.
Those are implementation/test obligations, alongside the existing lifecycle,
reference-origin and admission-progress models.

| Check | Expected outcome |
| --- | --- |
| SingleVersionSafe | All type, current-read, fixed-E, retained-body, final-value and exclusion invariants pass. |
| SingleVersionProgress | The finite protocol completes under its stated weak fairness. |
| OverwriteE | `RetainedE` fails when a commit overwrites its retained predecessor body. |
| GcReadsCurrent | `GraphReadsE` fails when marking follows the current version. |
| AppReadsE | `ApplicationReadsCurrent` fails when ordinary reads use E. |
| StaleSingleVersionSeal | `LatestFinal` fails when F installs old E values. |
| LostAbortUndo | `IdleCurrentMatchesAccepted` fails when an aborted pre-marker RAM install survives. |
| SingleVersionWriterWitness | The negated witness fails only after an abort, crash/recovery, later committed writer and completed collection are reachable. |

No assertion is used as a reclamation guard. As in the other models, capability
and publication preconditions are assumptions to discharge in the adapter; the
model is not a refinement proof of the Rust implementation.
