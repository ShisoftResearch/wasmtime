# Parallel marker batching: bounded protocol check

Run `python3 check.py` here. Requires Java and the supplied tla2tools.jar;
`TLA_JAR` overrides its default cache path. The runner requires successful
exhaustive safe checks and exit 12 with the exact named invariant violation for
each negative control and reachability witness. Other failures fail the runner.
Logs and generated/distinct/queued counts, Java version, jar hash, and source
SHA-256 hashes are recorded in evidence/. TLC state files use temporary storage.

Scope: two workers; four logical nodes; roots {1}; immutable E edges
1 -> [2,2,3], 2 -> [1], 3 -> [2], 4 -> [2]. Node 4 is an E
inventory member unreachable from root 1; the oracle is {1,2,3}, not the
universe {1,2,3,4}. Exact mark equality checks both missing reachable nodes
and inclusion of unreachable node 4. This is one fixed graph, not exhaustive
enumeration of graph shapes. This exercises duplicate references, fanout,
a cycle, and concurrent ownership. Roots are globally seen/queued before any
worker action. Buffer capacity is 2, abstracting production capacity 64. The
edge-item threshold abstracts 256. Exhaustive (capacity, threshold) checks are
(2,2), (2,1), (3,1), and (1,2). The middle two force underfilled threshold
flushes independently of capacity; the last forces capacity flushing first.
All graph slots here are reference slots. This is not a production-size bound.

Read appends to a worker-owned sequence while that worker remains active.
Prepare snapshots/deduplicates it outside the queue lock; reads cannot overlap
that worker's prepared snapshot. Publish is one atomic critical section merging
with global seen and enqueueing only unseen IDs. Object completion flushes even
an empty batch and decrements active in that same action. Seen persists across
consumption and is separate from transient buffers and the pending frontier.
Sets abstract sorting, queue representation, and exact global dedup semantics;
this does not verify a concrete VecDeque/BTreeSet implementation or sort code.
The two same-target reads are retained in the buffer until local deduplication.

Quiescence requires empty pending work and no active worker. Worker joins are
separate actions; export requires all joins and no cancellation/error. Imported
IDs accumulate only after export; completion requires the complete mark set.
The independent E oracle intersects all edge-closed supersets of the roots; it
never reads queue, seen, done, or imported state. Exported marks and completed
import must equal that oracle. Invariants also check ownership of all previously
read targets, no idle worker with buffered work, unique queued/active/completed
ownership, and the seen partition. These ownership checks apply while running;
cancellation/error may abandon work but cannot export it.

Negative controls:
- FinishBeforeFlush releases active ownership with a nonempty buffer.
  NoFinishedHidden must fail.
- DropBuffer clears a prepared batch without publishing its targets.
  ReadObligationsOwned must fail.
- IgnoreActive declares quiescence on an empty queue with an active worker.
  NoFalseCompletion must fail.

Witness checks intentionally negate reachable states: full-buffer flush,
duplicate batch, simultaneous active workers, completed import, partial import
without completion, and joined cancellation/error. They guard against vacuous
safe results; they do not prove eventual progress. Safe runs are finite safety
explorations with no state constraint or symmetry reduction. Deadlock checking
is disabled because completed and aborted terminal states are intentional.
Sleeping, condition-variable notifications, and scheduling fairness are not
modeled. These checks validate neither wakeups nor termination; witness
reachability is not a fairness or temporal progress proof.

Not modeled: changing current application graphs or commit overlap, recovery
retrace, E capture/semantic identity, physical membership, durability/flush
acknowledgments, reclamation, source leases, machine memory ordering, lock
implementation, sparse-ID memory behavior, performance, or full Toggle Tree publication. The imported set
and diskComplete flag are logical protocol abstractions, not durable
publication, acknowledgment, or crash proofs. No durable page format is modeled. No runtime or
external design documentation is changed by this experiment.
