# Transactions during persistent GC finalization

The source audit below records the pre-implementation baseline at
`c8f69772c1`. Subsequent work admits transactions through private F preparation,
removes repeated root/rebase work, bounds pressure probes, and changes volatile
collection to nonmoving sweep. Native publication/retirement remains exclusive.
See [the current implementation and evidence](../pause-reduction/README.md).

The proposed protocol allows application transactions between finalization
increments for object-table addressing and nonmoving offsets. It replaces the
cycle-wide admission closure with coordinated publication and source
retirement. Individual commits can still wait for publication serialization,
object locks or storage. Establishing native latency requires implementation
and measurement.

## Why the current implementation closes admission

`RetainedClosing::capture` freezes the F inventory, changed versions, cut,
frontier, root IDs and handles. Reconciliation requires each captured version
to match the current directory. Subsequent root traversal, control capture and
physical retirement all rely on exclusive admission.

The runtime currently requires one attached Store and zero active user
permits for durable maintenance. The scheduler runs maintenance at host
boundaries. Its worker threads trace E, while the Store thread performs closing
and publication. Existing MVCC maintenance also excludes active snapshots.

These facts make opening the admission flag alone unsafe. They also identify
the contracts a concurrent coordinator must supply.

## Other sources of application delay

A follow-up source audit at `fcd6d0e803` identified additional work needed for
low application latency beyond concurrent finalization.

| Source | Current behavior | Implementation direction |
| --- | --- | --- |
| Initial E capture | Admission stays closed while roots and the retained source view are established and published. Handle/global/table/passive-element enumeration runs before the slice counter. Snapshot preparation also uses synchronous recovery metadata discovery. | Establish root coverage, prepare immutable input away from the Store thread, and bound root registration and enumeration. |
| Store-thread maintenance | The scheduler invokes maintenance before or after application calls. Background workers perform E tracing. Other maintenance still occupies the same Store until the invocation returns. | Move eligible preparation and I/O to workers and keep bounded handoffs on the Store thread. |
| MVCC admission and rebasing | Every maintenance admission requires zero active snapshots and pending commits. It then prepares, validates and completes a full rebase. Refusal can prevent GC progress; the barrier excludes new MVCC work while held. | Protect active snapshot dependencies with a horizon and incrementally prune history. |
| Synchronous I/O and record work | Copy validation, metadata discovery/encoding, durable publication, flushes and fences can run synchronously. A bounded byte/work count supplies no maximum I/O duration. | Separate preparation and durability completion from guest execution, retain batching, and measure each synchronous boundary. |
| Moving direct offsets | The optional moving collector performs full-graph preparation, publication and physical-reference repair while execution is stopped. This phase is explicitly outside `max_slices`. Direct-reference publication also has a safepoint for frame, host and workspace fixups. | Model concurrent movement and old-pointer lifetime, then supply barriers/forwarding or reduce the stopped publication interval. |
| Volatile transactional collection | When invoked, the transactional heap collector traces reachable objects and compacts surviving records synchronously at a quiescent boundary. | Give this collector its own incremental protocol and roots/mutation coverage. |
| Pressure observation and admission | When a watermark is configured, sampling scans all native blocks on the Store thread. Low space can refuse application entry until collection or a change in storage availability permits it. | Maintain allocation/retirement counters or sample incrementally, and provide collector headroom. Capacity shortages still require admission control. |
| Recovery and uncertain publication | Storage scanning, reconstruction and pending maintenance can delay application admission after reopen or an uncertain write. | Measure restart and repair work separately from steady-state collection, preserving proof validation before reuse. |

The automatic scheduler currently defaults `interleave_transactions` to false
for offset builds. An explicitly configured offset collector can interleave
marking. The default therefore also requires a deliberate policy decision when
the concurrent path is qualified. Manual GC configuration defaults to
`interleave_transactions = false` and `max_slices = None`.

Relevant source paths include the
[scheduler and pressure scan](../../../../crates/wasmtime/src/runtime/store/transaction_gc_schedule.rs),
[root enumeration and moving dispatch](../../../../crates/wasmtime/src/runtime/store/gc.rs),
[configuration and capture](../../../../crates/wasmtime/src/runtime/transaction/state.rs),
[MVCC admission and rebase](../../../../crates/wasmtime/src/runtime/transaction/state/gc_admission_mvcc.rs),
[direct-reference safepoints](../../../../crates/wasmtime/src/runtime/store/transaction_stack_roots.rs),
and [volatile collection](../../../../crates/wasmtime/src/runtime/transaction/object_table.rs).

The native audit used optimization baseline `40c385d142` and examined
[admission and conditional relocation](../../../../crates/wasmtime/src/runtime/transaction/region_runtime.rs),
[F capture and reconciliation](../../../../crates/wasmtime/src/runtime/transaction/state/retained_closing.rs),
[control finalization](../../../../crates/wasmtime/src/runtime/transaction/state/control_capture/finalization.rs),
[physical retirement](../../../../crates/wasmtime/src/runtime/transaction/persist/gc_retirement.rs),
[direct read protection](../../../../crates/wasmtime/src/runtime/transaction/persist/direct_address.rs),
and [MVCC maintenance admission](../../../../crates/wasmtime/src/runtime/transaction/mvcc/coordinator.rs).

## Proposed protocol

1. Establish an immutable checkpoint cut and fixed eligible source generations.
   Separate the cut's F view from the mutable current object state. Seal or
   rotate candidate chunks so later appends cannot land inside the set being
   retired. Identity birth frontiers alone cannot identify physical eligibility.
2. Establish root and reference coverage before application execution overlaps
   construction of F. Cover host handles, volatile bridges, Wasm references,
   workspaces and active snapshots. A newly exposed reference must already
   belong to the protected closure or extend that protection before exposure.
   Protection must cover its descendants. Whole-source retention can defer
   reclamation while that closure is being prepared.
3. Send later application publications to protected storage. Preserve their
   exact committed positions, newly born streams, layouts and allocation
   metadata as replayable suffixes after the checkpoint. Classify a transaction
   by its final committed position. A transaction that started before the cut
   can commit after it.
4. Build the checkpoint and liveness pages incrementally from immutable data.
   Publish the selected control authority through a coordinator that orders
   this decision with application commits. Define how existing append bindings
   finish while the authority changes. Include linear-memory and undo
   reconciliation and uncertain acknowledgments in that protocol.
5. Retire an eligible physical source only after durable authority permits it
   and a retirement claim excludes new readers or publications that could
   depend on it. Existing readers and snapshots keep their sources protected.
   Busy sources can remain for a later collection. Generation checks detect
   stale access, while protection prevents valid references becoming stale.
6. On recovery, reconstruct the selected checkpoint and every accepted suffix
   before authorizing another retirement. Rebuild protection from durable
   application data. Process-local readers and guards disappear with the
   process. Preserve all log dependencies until another durable authority
   explicitly supersedes them.

Application commits and retirement claims need an enforced native ordering.
The TLA+ model treats those decisions as atomic actions. A native design must
supply that ordering, including the data flushes and durable decision. Holding
one global mutex across all closing work would retain the original admission
problem.

## Addressing variants

| Variant | Additional obligations |
| --- | --- |
| Object table with evacuation | Copy immutable source bytes, then publish relocation only if the expected object version and physical source still match at the durable decision. Installation also compares current state so it cannot overwrite a later application update. Keep old sources until all readers, local caches, workspaces and history consumers release them. |
| Direct offsets with in-place survivors | Preserve survivor offsets. Reclaim eligible whole-dead storage with generation and reader protection. Keep every required physical version. This path avoids relocation and pointer healing. |
| Direct offsets with moving survivors | Add a read barrier and forwarding/reference-repair protocol, or a coordinated safe-point protocol. Publish recoverable movement before exposing its destination. Keep old sources or durable forwarding while any usable raw offset can still name them. Healing active frames alone does not cover long-lived host or persistent references. |

The first two rows are candidates for the next implementation stage. The
moving-offset row needs its own model and native design. A temporary forwarding
structure must have a defined lookup, durability and reclamation lifecycle.
A grace period for currently executing readers alone cannot discharge every
stored raw reference.

## Shared component contracts

Both collectors can supply immutable graph and liveness evidence to a common
coordinator. That coordinator owns application publication, root/reference
coverage, checkpoint ordering, and generation-qualified retirement.
Addressing-specific relocation is an optional operation. An in-place collector
can finish without requesting a pointer rewrite. Version visibility supplies
active snapshot/source retention for MVCC and the corresponding reader
protection for single-version operation.

Concurrent MVCC needs active snapshots and their version dependencies retained
through an explicit horizon or protection protocol. The current maintenance
barrier drains those snapshots. Reusing that barrier for the entire cycle
would continue to obstruct application progress.

The first native stage can let one Store alternate transactions and finalization
increments. Removing the long synchronous F scan also requires preparing its
immutable input outside the Store's guest execution path. Simultaneous execution
in multiple Stores additionally needs roots, workspaces and readers registered
across all attached Stores. The current one-Store invariant cannot qualify that
mode.

## Model checking

`ConcurrentFinalization.tla` covers one E-live source, one old retirement
candidate, one post-cut application version, and one table relocation copy.
The candidate's protection closure contains itself and the E-live source.
The application protects that closure, commits, then exposes its result.
A reader can hold an old table source while relocation changes the current
mapping. One crash discards volatile guards, then recovery rebuilds protection
and current state from the selected seal and application suffix.

All 20 expected TLC outcomes matched. The table model explored 856 distinct
states and the nonmoving-offset model explored 125. Two safe configurations
check retirement authorization, reader and root safety, current versions,
copy durability, and exclusion of post-cut storage from reclamation. Seven
witnesses reach commits during closing, recovery followed by completion,
reclamation, and a pinned old source during table relocation. Eleven negative
configurations detect missing protection, resurrection after retirement, early free,
ignored readers, an unflushed copy, a stale durable decision, unconditional
installation over a newer value, and dropped recovery suffixes.
The final model extends the initial 17-case review with reader acquisition of
the old retirement candidate and three explicit offset negative controls.
[Exact results and traces](evidence/report.json)

The model assumes complete protection closure, correct source generations,
fixed physical candidates, valid publication data and atomic decision ordering.
It abstracts native control formats, append revision changes, born-stream
recovery, MVCC history, root enumeration and real device writes. It models a
finite transaction and one reader. It checks safety and reachability witnesses.
It does not prove progress under an unbounded writer workload or a latency
bound. These are refinement obligations for the native implementation.

Reproduce into a fresh output directory using the recorded JAR identity.

```sh
python3 experiments/transaction-components/concurrent-gc/concurrent-finalization/check.py \
  --jar /path/to/tla2tools.jar \
  --output-dir /path/to/fresh-evidence
```

The runner freezes its inputs, saves generated configurations, keeps raw TLC
logs and validates exact expected invariant violations. Each JVM gets a private
temporary directory for extraction of its standard TLA+ modules.
