# Toggle Tree integration decision

## Selected first experiment

Batch child discoveries in the parallel collector before publishing them to its
existing work queue. Retain sparse logical IDs and the current durable import
protocol. A full Toggle Tree remains a separate experiment if measurements show
that frontier coordination still limits traversal after batching.

This is the integration candidate selected by the requested Astra design review.
Runtime adoption follows focused model checks and measurements; this work does
not change production GC code or establish a speedup.

The paper's useful insight is that frontier representation and publication can
consume substantial traversal time. Our parallel collector has a concrete
opportunity: every discovery, including a duplicate, acquires the same mutex
used for claims and completion. Batching reduces acquisitions and removes
duplicates within a batch before entering that critical section.

## Paper constraints

Section 3.1, on PDF page 3, specifies batch concurrency. Traversal and reduction
must run in isolation on an instance; concurrent point updates must have the
same operation type. The artifact's `consume_each` clears words with ordinary
writes. A single Toggle Tree therefore cannot replace our asynchronous queue
while workers both consume work and insert newly found children into it.

The paper uses compact vertex indices in a fixed universe. Our logical IDs can
be sparse after allocation and reclamation. A bitmap sized by the largest ID or
physical storage offset would waste space. A dense mapping scoped to E avoids
that waste but adds setup, translation and export costs.

For example, with 100 million E members and 64-bit words, two Toggle Trees plus
a plain visited bitmap occupy 37,896,864 bytes. An additional `u64` vector mapping
ordinals back to IDs alone occupies 800,000,000 bytes, excluding the forward
lookup. These are layout calculations, not measured resident-memory results.
Existing retained-inventory metadata might reduce duplication, but the current
`BTreeMap` does not provide constant-time ordinal rank.

## Queue changes

Keep whole-object claims, the existing two to four workers, `VecDeque<u64>`,
`BTreeSet<u64>`, the mutex, and the condition variable. Give each worker a reusable
buffer with an initial capacity limit of 64 logical IDs. Keep the existing
`previous_target` shortcut. Flush when the buffer fills, after 256 edge-read
items, or when the object finishes. These are starting values to measure.

Sort and deduplicate the buffer outside the mutex. Under one lock, insert each
ID into the global seen set and enqueue only first discoveries. Wake waiting
workers when work was added. Also wake all waiters when the active count reaches
zero or cancellation is set, preserving the existing terminal wakeup rule. Seed
roots in batches before workers start.

The proposed private queue operations are:

```rust
discover_batch(&self, sorted_unique: &[u64]);
finish_with_batch(&self, sorted_unique: &[u64]);
claim(&self) -> Option<u64>;
cancel(&self);
```

`finish_with_batch` publishes the final children and decrements the active-worker
count in the same critical section. A worker remains active while reading its
object or holding unpublished children. Successful completion requires roots to
be seeded, an empty queue, zero active workers, no error or cancellation, and
successful joins of every worker. Cancellation may discard buffers only because
the entire speculative result is rejected; workers must join before source
protection is released.

## Identity and recovery

Continue reading edges through the exact captured E view. Schedule and deduplicate
logical IDs, preserving the existing validation of selected physical members for
offset addressing. Do not substitute current object versions for E members.

Return the existing sorted `BTreeSet<u64>` and preserve the sliced durable import
and its `imported_through` bound. Partial imports do not establish completed
liveness or authorize reclamation. Recovery can discard volatile buffers and
retrace durable E. Completed-result reuse still requires the matching selected
completed-E manifest.

The persistent paged frontier already has a sparse hierarchy and pending
summaries, plus discovery/completion flags and per-object scan cursors. It serves
a different purpose from a temporary worker frontier and remains unchanged.
The proposed batch buffer creates no persistent bitmap writes, directory, ABI,
or durable-format change. Application admission and source-retention rules also
remain unchanged. In particular, the existing exclusion of ParallelSnapshot from
offset-moving builds is not removed by this optimization.

## Conditional Toggle Tree experiment

If queue coordination remains material, use dense ordinals scoped to exact E,
a monotone visited bitmap, and separate current and next Toggle Tree frontiers.
Workers enumerate current and publish discoveries only into next. A successful
visited-bit claim creates an obligation to publish that ordinal before phase
completion. Wait for all workers and ancestor propagation before checking
emptiness, clearing old storage or swapping frontiers. Cancellation must wake
peers rather than strand them at a barrier.

These phase barriers coordinate marker workers. They must not introduce new
exclusive admission for application transactions. Preserve sorted logical-ID
export and the same durable import boundary. Compare separate implementations
before adding an adaptive queue/tree policy or a segmented ID directory.

## Validation and measurement

First model buffered publication, final flush with completion, termination and
cancellation. Check independent reachability of captured E, ownership of every
unpublished discovery, and absence of successful export with hidden work. Known
bad variants should fail for finishing before flush, dropping buffer entries and
ignoring active workers. Broader integration checks must also cover source
protection, commits during tracing, incomplete imports and crashes. A small
abstract model does not verify Rust memory ordering or establish GC recovery
correctness by itself.

The [focused model](../../tests/transaction_gc_tla/parallel_mark_batching/README.md)
has now passed all 14 expected checks. Four exhaustive safety configurations
explored 620, 774, 774 and 774 distinct states with different buffer and read
thresholds. Three broken variants produced the required counterexamples; seven
other checks witnessed parallel ownership, duplicates, flushes, completion,
partial import, cancellation and error joins. The fixture includes a cycle,
duplicate edges and an unreachable E member. An independent parent rerun of the
underfilled-flush configuration also passed all 774 states.

These checks support the abstract batching publication rule. They do not model
sleeping workers, condition-variable notifications, fairness, changing application
graphs, recovery, physical membership or Rust memory ordering. Before runtime
adoption, retain the terminal wakeup rule and test cancellation, join and shutdown
behavior, E version selection under commits, and crash/recovery imports through
the real API. Full Toggle Tree publication is not modeled by this experiment.

Before attributing performance gains, measure queue lock wait/hold, batch sizes,
discovery attempts versus unique publications, worker idle time, source preparation
and edge reads, trace wall time, result handling, and durable import. Worker
durations overlap and cannot be summed into wall time. The current benchmark
explicitly lacks worker source-preparation totals.

Compare broad layered graphs, deep chains, diamonds, duplicate-heavy graphs,
cycles and sparse IDs after churn. Count actual reachable nodes and edges: the
existing alias fixtures contain only two unique nodes. Include setup and mapping
costs, peak memory and total cycle time. One huge object still has one scanning
worker with this design; batching does not parallelize its edge scan. Accept a
candidate only if total costs improve without meaningful regressions.

The existing Optane campaign uses frozen source `19e61eb2c9`. It remains separate
from this experiment; new measurements must not compete with it on that server.

## Sources and baseline

- Local paper: `/home/shisoft/Downloads/ppopp27ae/papers/ae27_ppopp27ae-paper18.pdf`;
  SHA-256 `2a60a32601e2f6e46b42fe60f3585820ba4af6c41a761ff23bd19ab069b7d6ca`.
- [Paper artifact](https://github.com/ucrparlay/toggle-tree-paper-artifact),
  commit `10bf9b2eaced3b811b156006477b16fe0b447678`, especially
  `include/toggle/data_structures/index_set.h` and `benchmarks/BFS/Ours/BFS.h`.
- [Archival library](https://doi.org/10.5281/zenodo.24042824).
- Runtime baseline: `75394fa3c1d69b50834d0f3b9425f2e1c538652a`;
  `state/parallel_snapshot.rs`, `retained_view.rs`, and
  `durable_gc/paged/completed_import.rs` under
  `crates/wasmtime/src/runtime/transaction`.
