# Persistent transactional GC completion plan

Date: 2026-10-26.

Status: implementation active. The complete scope below remains the acceptance
contract; progress and execution evidence are tracked in the
[execution ledger](2026-10-26-gc-execution-ledger.md).

Working location: `.worktrees/persistent-gc`.

## Objective and scope

Finish the scalable quiescent collector while preserving object identity,
transaction semantics, and recovery correctness. The priorities are:

1. Minimize persistent writes by reusing unchanged metadata and reconstructing
   information already available from authoritative durable records.
2. Bound collector and recovery working memory, temporary storage, and the work
   performed in each maintenance step.
3. Reclaim obsolete history and copies predictably under a sustained workload.
4. Resume interrupted maintenance safely with bounded repeated work.
5. Keep GC persistence batched and in the existing physical main log, and audit
   the complete write path for sequential access.

This plan keeps exclusive/quiescent collection. Transactions remain excluded
through pending maintenance. Online collection, concurrent root barriers, and
nonexclusive MVCC snapshot collection are later milestones. Existing Kotlin
syntax and Wasm transaction opcodes do not need changes for this plan.

The resource claims must distinguish GC/recovery working state from application
memory, live host roots, and pinned object data. A fixed cache budget cannot by
itself bound an unrestricted application's entire working set. Every claimed
bound must identify what it includes, what remains pinned, and how exhaustion
is handled.

## Starting point

The current implementation has paged durable marking, batched publication,
directory checkpoints, recovery from a directory plus newer log records,
conditional physical relocation, and covered-history retirement. A replacement
directory commits before physical reclamation. Failed publication is resolved
against the exact previous and attempted heads before deciding whether runtime
state needs rebasing.

The last completed validation reported:

| Check | Recorded result |
| --- | --- |
| Default Wasmtime library suite | 1,395 passed; zero failed; nine ignored |
| MVCC Wasmtime library suite | 1,534 passed; zero failed; nine ignored |
| Directory-focused tests | 44 passed; zero failed |
| TLA+ protocol checks | 51 expected outcomes matched: 14 positive checks and 37 negative controls |
| Formatting | 44 changed/new Rust files passed the selective check |

These are recorded results from the preceding implementation work, not new
runs performed while writing this plan. The implementation remains uncommitted
at plan creation.

Sources of truth:

- [Current implementation and validation](2026-10-24-directory-checkpoint-validation.md).
- [Directory checkpoint protocol](2026-10-24-directory-checkpoint-contract.md).
- [Overall GC design](2026-10-21-transactional-gc-meeting-design.md).
- [Earlier paged collector validation](2026-10-23-paged-gc-validation.md).
- [Formal models and reproduction instructions](../../tests/transaction_gc_tla/README.md).

The main remaining limitations are full-directory checkpoint rewrites, eager
object-slot loading, resident legacy/nonobject recovery state, conservative
copy retention when newer relocation records exist, process-local physical
cleanup cursors, and an incomplete audit of allocator/block-metadata writes.
The mixed cleaner currently limits encoded records to 64 KiB, source chunks to
16 blocks, and its controller to source region zero.

## Execution order

| Milestone | Main result | Dependencies |
| --- | --- | --- |
| 1. Preserve and measure the baseline | Reviewable commits and reproducible measurements | Current implementation |
| 2. Incremental directory checkpoints | Writes proportional to changed directory pages | 1 |
| 3. Bounded runtime metadata and recovery | Demand-loaded slots and bounded reconstruction | 2's directory/read contracts |
| 4. Sustained storage reclamation | Precise retention and bounded obsolete history | 2 and 3 |
| 5. Complete the resumable cleaner | Bounded recovery of physical cleanup; larger records/regions | 4 |
| 6. Sequential-write audit and optimization | Measured reduction of random and duplicate writes | Instrumentation begins in 1; finish after 2–5 |
| 7. End-to-end qualification | Evidence for stated correctness and resource bounds | 1–6 |

Implementation proceeds in this order. Read-only audits, instrumentation design,
and independent model review can run in parallel. A later milestone must not
silently assume a resource bound that an earlier milestone has not established.

## 1. Preserve and measure the baseline

### Work

- Inventory tracked and untracked changes in the worktree and distinguish the
  preceding implementation from new milestone work.
- Preserve the tested implementation, models, and reports in coherent commits.
  Split commits where dependencies remain understandable and buildable; document
  tightly coupled changes together when artificial splitting would obscure them.
- Record commit IDs, build features, test commands, tool versions, configuration,
  workload seed, and model/configuration hashes with validation evidence.
- Add or consolidate counters for directory/mark/cut bytes, copied bytes,
  retired bytes, retained obsolete bytes, page reads, flushes, replay records,
  per-call work, and peak working memory. Distinguish payload from framing and
  total backend/device traffic.
- Establish repeatable workloads: unchanged heap, a few updated objects, root
  removal, sparse IDs, a large root set, large arrays, and repeated collection
  under a stable live-object population.
- Begin the write-path inventory now so later format choices account for
  allocator, commit, and retirement costs.

### Acceptance

- A clean checkout of the recorded baseline reproduces the documented build and
  tests; unsupported environmental assumptions are listed.
- Measurement output separates required live data from obsolete retained data,
  and reports active/pinned memory separately from evictable metadata.
- Results and regressions can be compared using the same workloads and budgets.

Repository policy applies: no automated upstream Wasmtime pull requests,
comments, or reviews, and no agent/tool co-author annotations in commits.

## 2. Make directory checkpoints incremental

### Design and implementation

1. Specify a directory tree keyed by stable object identities or identity ranges.
   Choose its page layout and index structure before changing the format.
   Insertion/deletion must not shift unrelated entries between positional pages.
2. Define the authoritative change inputs: committed object publications,
   relocations, and deletions justified by completed liveness. Use existing logs
   and marking information where sufficient. Avoid a second durable journal of
   facts already available from those sources.
3. Track changed pages in a bounded working set. Flush incrementally when its
   reservation is exhausted; do not introduce a dirty-ID set proportional to
   the entire heap or an unrestricted replay interval.
4. Append changed immutable leaves and ancestor paths, reusing unchanged page
   references. Coalesce repeated updates within a batch where possible.
5. Publish the new directory root, exact covered cuts, and identity/version
   frontiers only after all referenced dependencies are durable.
6. Extend exact metadata membership and retirement to shared pages across
   checkpoints. Keep the old root authoritative until publication is resolved.
7. Version the format explicitly. Document how existing checkpoint fixtures are
   read, migrated, or rejected; unsupported/corrupt data must never look empty.

Tracing can still read the retained graph. This milestone specifically reduces
directory write volume; it does not claim to eliminate whole-graph tracing.

### Formal and runtime checks

- Model shared pages across several generations, replacements, deletions,
  aborted construction, lost acknowledgements, and retirement after publication.
- Include negative controls that delete a shared page early or publish a root
  before one of its dependencies is durable.
- Test changes at page boundaries, sparse IDs, repeated updates to one object,
  empty/nonempty transitions, and crash recovery after obsolete pages are
  physically removed.
- Retain the failed-before-publication regression that preserves newer runtime
  directory versions when the durable head has not changed.

### Acceptance

- An unchanged directory writes no replacement directory leaves or paths.
  Necessary new manifests/cut pages are measured separately.
- Updating a fixed small set of objects changes a bounded number of leaves and
  paths as unrelated heap size grows. Record the measured amplification.
- Builder, cache, index traversal, and consolidation respect declared budgets.
- Reopening and identity/alias/version tests remain green in both configurations.

Primary areas: `transaction/durable_gc/directory.rs`, `durable_gc/context.rs`,
`transaction/persist/gc_directory.rs`, `transaction/state/directory_gc.rs`, and
the directory recovery modules.

## 3. Bound runtime metadata and recovery memory

### Design and implementation

- Inventory every allocation that grows with object count, historical IDs,
  number of streams, retained versions, or replay length. Include temporary
  buffers, index merges, root capture, and failure paths.
- Replace eager startup installation of every object slot with demand loading
  through the authoritative directory and a bounded evictable cache.
- Preserve stable object identity independently of whether its metadata or
  backing is cached. Audit all direct slot lookups, type binding, aliases,
  promotion, and volatile-to-persistent references.
- Define pinning and eviction rules for host roots, active transactions,
  workspace objects, and mapped sources. Exceeding a budget must have an explicit
  backpressure/error policy that cannot evict a required object or admit an
  unsafe transaction.
- Bound mutable directory overlays and version bookkeeping while preserving
  allocation high-water marks and burned version reservations.
- Extend bounded reconstruction to remaining nonobject and compatibility
  recovery structures. Resolve whether older formats receive bounded migration
  or a documented compatibility limit.
- Validate encoded lengths before allocating read buffers, including corrupt
  references and interrupted-recovery error paths.

### Acceptance

- With a fixed active/pinned working set, larger stored heaps do not cause
  proportional growth in idle object metadata or recovery working RAM.
- Measured peak memory includes transient allocations and stays within the
  declared cache/buffer reservations plus separately reported fixed/pinned state.
- Eviction/reload preserves aliases, layouts, identities, and logical versions.
- Small-cache, sparse-ID, malformed-record, and repeated-recovery tests pass.

Primary areas: `transaction/object_table.rs`, `object_heap.rs`,
`region_runtime.rs`, `runtime/store.rs`, and `tmemory/recovery/`.

## 4. Make storage reclamation progress under sustained updates

### Design and implementation

1. Replace the rule that protects every raw-copy chunk whenever a newer
   relocation tail exists. Build a bounded, exact representation of the sources
   and endpoints still required by the current directory and protected tail.
2. Define when intermediate relocation locations can be discarded while the
   final mapping and its committed origin remain recoverable. Preserve ordinary
   conflicting equal-version publication checks.
3. Specify checkpoints for remaining recovery dependencies, including persistent
   roots, layouts, and relevant linear-memory/undo state. Retire their source
   records only after replacement information is durable and sufficient.
4. Preserve complete transaction boundaries and cross-stream dependencies when
   advancing retention positions. An object-only cut cannot authorize removal
   of unrelated records from a mixed transaction.
5. Introduce cleaning reserves and watermarks. Account for replacement object
   bytes, metadata pages, publication space, and recovery/retirement work.
6. Apply maintenance scheduling or allocation backpressure before reserve
   exhaustion. A fixed live population with bounded pins and a sustainable write
   rate is the workload assumption for bounded obsolete storage.

### Formal and runtime checks

- Check tail compaction, replacement dependency publication, generation reuse,
  partial retirement, and near-full storage with explicit progress assumptions.
- Inject crashes between durable replacement, source retirement, and address
  reuse. Test missing dependencies and stalled pins.
- Run long update/delete/relocate loops that physically retire storage and reopen
  periodically; checking an in-memory retention predicate alone is insufficient.

### Acceptance

- Obsolete storage reaches a measured bounded envelope under the declared steady
  workload, instead of growing with the number of completed collections.
- New relocation activity does not indefinitely prevent reclaiming unrelated
  obsolete copies.
- Required pins and unsupported dependencies remain protected and visible in
  accounting. Unsustainable allocation produces defined backpressure.
- Remaining unretirable record classes are explicitly listed; no claim of total
  disk bounds is made while an unbounded class remains.

Primary areas: `persist/gc_directory_retirement.rs`, `persist/gc_retirement.rs`,
`persist/gc_copy.rs`, `tmemory/recovery/relocations.rs`, and block-region storage.

## 5. Complete the bounded, crash-resumable cleaner

### Design and implementation

- Define which physical cleanup progress must be persisted and which can be
  reconstructed from committed relocation/retirement records and generations.
  Persist only the state needed to avoid unsafe or unbounded repeated work.
- Batch progress with the main-log publication machinery. Do not turn each small
  copy or scan step into a separate forced durable write.
- Bind resumed work to its source/destination generations, expected logical
  version, and committed progress boundary. Make repeated replay idempotent.
- Replace whole-record copying/validation assumptions with bounded range
  operations for records above the current 64 KiB cleaner limit.
- Generalize chunk traversal beyond the current fixed span where appropriate,
  then extend region selection and recovery addressing beyond region zero.
- Expose pending work and progress counters rather than draining an entire
  cleanup phase inside a nominally bounded call.

### Acceptance

- Crashes during copying, publication, dependency release, retirement, and reuse
  neither lose live objects nor change identities or logical versions.
- Interrupted cleanup resumes or reconstructs its next safe position with a
  stated bound on repeated work. A new whole-heap trace is not the routine
  recovery mechanism for every physical cleanup interruption.
- Large records and multiple regions pass the same relocation and recovery
  invariants as the initial supported cases.
- Copy, validation, metadata, and retirement work obey their respective budgets;
  limits still in force are enforced before destructive work.

Primary areas: `durable_gc/cleaner.rs`, `state/directory_gc.rs`, `persist/gc_copy.rs`,
`persist_region_set.rs`, and `tmemory/block_region/`.

## 6. Audit and minimize physical writes

### Work

- Complete the inventory begun in milestone 1: object/metadata appends, allocator
  state, block descriptors, generations, stream tails, commit visibility,
  retirement, bootstrap/superblock state, and flush/fence operations.
- Measure offsets, sizes, ordering, and flush frequency at the application
  backend boundary. Record filesystem/device observations separately where
  available; application-level append order alone does not establish media-level
  write behavior.
- Convert avoidable random metadata updates to batched append records with
  replayable checkpoints. Reconstruct redundant state instead of logging it twice.
- Coalesce repeated updates and tune batching against explicit byte, memory, and
  replay-work thresholds. Preserve the required dependency durability order.
- Measure the added read/replay cost of every write-saving optimization. Keep
  consolidation bounded so reducing writes does not create unlimited recovery.

### Acceptance

- A write ledger accounts for all application-controlled persistent write paths.
- Measurements demonstrate fewer duplicate writes and lower random-write traffic
  against the baseline on identical workloads.
- Remaining nonsequential application writes remain an open requirement until
  resolved or the design constraint is explicitly revised; they are not hidden
  behind an append-only GC-payload claim.
- Reduced flushes and batching do not weaken crash or uncertain-commit tests.

## 7. Qualify the complete collector

### Test matrix

| Dimension | Required cases |
| --- | --- |
| Heap shape | Empty, cycles, shared children, sparse IDs, large roots, large arrays/records |
| Lifetime/identity | Host aliases, volatile bridges, detached objects, later promotion, root removal, aborts |
| Workload | No changes, hot-object updates, broad updates, insert/delete churn, repeated moves, steady live population |
| Failure | Before/after each publication boundary, lost acknowledgement, copy failure, partial retirement, repeated crashes |
| Integrity | Missing/corrupt pages, incorrect cuts, stale generations, conflicting versions, malformed lengths |
| Resources | Minimum supported cache, bounded pinned set, near-full storage, temporary-file pressure, reserve exhaustion |
| Runtime | Default and MVCC configurations under the quiescent protocol |
| Storage | Current supported regions and record sizes, then each newly enabled scope |

Use the quiescent reachability oracle for comparison on small exhaustive graphs
and generated histories. Maintain named negative controls for the formal models.
Use deterministic seeds and retain minimized reproductions of failures.

Run small correctness workloads first, then progressively larger synthetic and
real-file workloads. Sparse files and billion-ID ranges test specific scaling
properties; they do not establish terabyte deployment performance. Record the
actual live bytes, object counts, hardware, filesystem, and cache conditions.

### Measurements and final acceptance

- Peak memory by component, including temporary allocations and pinned state.
- Directory/mark metadata bytes, object-copy bytes, total backend writes, flushes,
  and random/sequential write distribution.
- Maximum work per call, page rereads, consolidation work, replay records, and
  recovery latency.
- Required live bytes, obsolete retained bytes by dependency, free reserves, and
  copy-to-reclaim ratio over repeated cycles.
- Restart work after faults at each protocol boundary.

The milestone is complete when supported configurations meet explicitly stated
correctness and resource bounds, measured regressions have explanations, and
remaining limits are documented alongside the results. Do not label the
collector end-to-end bounded solely because its mark cache is bounded.

## Validation and coordination for every milestone

1. Update the design contract and state its assumptions, persistence boundaries,
   dependencies, resource accounting, and failure behavior.
2. For protocol changes, update the relevant TLA+ model and pass positive checks
   and named negative controls before dependent runtime implementation. Preserve
   source hashes and commands. Model success is not a Rust refinement proof.
3. Divide implementation into disjoint worker ownership. Use Sol workers for
   parallel implementation/review; the coordinator owns integration, cross-module
   invariants, public regression tests, and the final report.
4. Add meaningful focused tests for the changed behavior. Reproduce discovered
   bugs before fixing them when practical; preserve the regression afterward.
5. Run the appropriate focused tests, then the default and MVCC library suites
   for the completed implementation milestone. Broaden testing when changed
   surfaces or unresolved failures justify it.
6. Check formatting and diffs, record results and measured limitations, and save
   the milestone in reviewable commits. Do not mix speculative later work into
   a completed milestone's validation claim.

Acceptance reports must distinguish executed tests from planned coverage and
ignored tests from passes. Performance claims require measurements; correctness
tests and finite models alone do not supply them.

## Immediate next actions

- [x] Preserve the existing tested baseline and validation evidence in commits.
- [x] Establish the measurement ledger and repeatable baseline workloads (full
  component/pin accounting remains open in the execution ledger).
- [x] Specify stable-key directory pages, change inputs, sharing, and format handling.
- [x] Check incremental-directory publication and shared-page retirement in TLA+.
- [x] Implement milestone 2 with focused recovery and write-amplification tests.
- [x] Report the results and remaining limits before advancing to milestone 3.

There are no calendar estimates yet. Estimate each milestone after its format,
resource contract, and acceptance workload are concrete; the immediate delivery
is the preserved baseline followed by incremental directory checkpoints.
