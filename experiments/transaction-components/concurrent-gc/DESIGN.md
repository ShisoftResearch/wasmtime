# ParallelSnapshot persistent GC

Astra designed the collector against the shared coordinator at `a06362b090`.
The TLA+ safety cases and intentional faults ran before implementation.
The checked proof assumes one Store, complete quiescent capture, and valid
reference provenance. [Model and results](RESULTS.md)

## Shared lifecycle

| Responsibility | RetainedGraph | ParallelSnapshot |
| --- | --- | --- |
| Capture | Shared durable E descriptor, roots, application frontier, and immutable inventory | Same |
| Trace | Host advances the paged queue and checkpoints cursors | Two to four background workers traverse E with a volatile frontier |
| Record liveness | The last trace checkpoint certifies complete E | Bounded host calls import joined workers' marks and durably certify complete E |
| Close and reclaim | Shared exclusive F seal, resident cleanup, copy and retirement | Same |
| Recover incomplete E | Resume durable cursors | Retrace E and idempotently reimport marks |

Both implementations use the same Store configuration, manual collection,
automatic scheduler, report and slice budgets. Their trace step tells the
coordinator whether it is waiting, has prepared a source, or has advanced
marking. The coordinator alone can publish liveness and authorize retirement.
Offset relocation remains a capability of the retained collector with the
moving-offset feature.

The tracing drivers live in `transaction/state/retained_graph.rs` and
`transaction/state/parallel_snapshot.rs`. Their paged marking operations live
in the matching feature-gated submodules under `transaction/durable_gc/paged/`.
The shared page format, E capture, F close and reclamation remain available
when either collector is compiled alone.

## Worker protocol

1. Capture E under exclusive admission. The root manifest includes durable
   roots, host/bridge handles, and persistent targets of volatile roots.
   Publish the captured context before starting workers.
2. Each worker gets a reference-counted immutable E inventory and layout
   registry, with its own validation state. Workers read only E record versions
   and validate physical source spans and generations. Retained admission
   prevents retirement of the captured backing until F is sealed.
3. Seed the queue from all captured roots before starting worker claims. A
   worker stays active from claim through validation, edge reads, and child
   publication. Under the queue mutex, discovered identities are enqueued once.
   Termination requires both an empty queue and zero active workers.
4. In a bounded call with workers still running, return without taking
   exclusive admission, gathering roots, or rebasing MVCC. Workers read through
   owned mappings with bounded read operations. They hold no Store, transaction
   state, or mutable log writer. A worker error or panic cancels the session.
   Store teardown joins readers before releasing its storage owner.
5. Import sorted, complete worker marks with the existing page budget.
   Each partial import stays incomplete. Only a joined result with all marks
   imported can publish complete E. Until that publication the bounded path
   can still admit transactions between calls.
6. Close admission for F. Seal the current survivor set before permitting
   reclamation. With exclusive collection, E remains the current cut and its
   completed checkpoint supplies liveness. The existing coordinator owns
   control publication and reuse.

## Transactions during tracing

Let `L_E` be the closure of all captured roots. An admitted transaction can
obtain old references by following an accessible field or by using a captured
handle. Any old target of such a reference is in `L_E`. With no transaction
or snapshot older than E at capture, the same rule applies to MVCC reads.
References newly published after E can only point to these accessible old
objects or to other new objects. This is why the existing commit path needs
no new marking barrier.

At F, let `D` contain identities whose accepted current record is absent or
has a different version at E. Every newly published identity is in `D`.
The reachable closure at F is therefore contained in `L_E ∪ D`.
A nonmoving direct-offset commit can republish the whole inventory, making
`D` large enough to retain unreachable objects for that cycle. Workers still
read the original E versions.

This argument depends on excluding forged or uncaptured old references and
additional mutator Stores. A modeled foreign reference reaches a changed
object with an unchanged, unmarked descendant. Keeping the changed object
alone loses the descendant. Supporting that access would require a barrier
for its closure or a new capture.

## Recovery

| Durable cut | Recovery |
| --- | --- |
| Before the E manifest | Recover application state and capture a new E |
| Incomplete E with any imported marks | Preserve committed marks, retrace all E, and reimport idempotently |
| Complete E without F | Use the durable E liveness set and rebuild F closing |
| F preparation without a durable seal | Recover complete E and derive F again |
| Selected F or interrupted reclamation | Use the shared durable authority and recovery path |

The checked manifest uses separate tags for the parallel collector under
object-table and in-place offset addressing. The mark pages retain the
shared format and the durable cycle context identifies the mark policy.
Unavailable or mismatched collector choices fail before opening the log.
The context check also detects a mismatched sidecar before interpreting marks. Background progress uses volatile memory proportional to
the discovered set and work queue. A crash can repeat this tracing work.

Background marking removes tracing work from application entry and exit.
E capture, final F inventory and seal, and reclamation can still close
admission. A step budget limits scheduled work per call, while synchronous
metadata work and storage fences determine the actual pause. [Runtime verification and measured latency](README.md)
