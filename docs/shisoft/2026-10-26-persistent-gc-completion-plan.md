# Persistent transactional GC completion plan

Date: 2026-10-26; completed 2026-10-27 for the revised scan-based prototype.

Working location: `.worktrees/persistent-gc`.
Progress and executed evidence: [execution ledger](2026-10-26-gc-execution-ledger.md).

## Current user decisions

This revision supersedes the earlier cached-object-table/radix-directory plan.
The user explicitly requested:

- Drop object-table caching and the radix directory.
- Reconstruct object and GC state by scanning durable storage during recovery.
- Provide no backward compatibility: no legacy format readers, migration paths,
  or fallback to older authority. Reject unsupported old storage explicitly.
- Keep the object table fully resident in RAM; consider caching only if actual
  measurements later show that it is needed.
- Do not introduce fixed-size GC/recovery buffer caps or overflow-spilling
  machinery now. Establish simple, efficient, correct behavior first, test it
  broadly, and use measurements to decide whether bounds are necessary.

The directory subsystem is removed. Full RAM object tables and scan recovery
are active. The current runtime also produces complete v4 control captures,
reconciles linear undo, restores selected cohort authority, installs it atomically,
and physically retires covered application, relocation, PGC and prior control
history. Source pins, exact generations and retained dependencies protect reuse.

The remaining revised plan is complete for the current scan-based prototype.
Default: **1,952 passed, zero failed, 13 ignored**.
MVCC: **2,094 passed, zero failed, 13 ignored**.
Both non-test library checks pass. Opt-in measurements run separately from the
ignored library-test counts: **556 measured rounds across 54 scenarios** on
ext4, with exact commands, source inputs, binary hashes and raw-ledger hashes in
[completion evidence](gc-evidence/2026-10-27-gc-completion-runtime.json).

Final production-source qualification includes 160 same-Store rounds in default/MVCC,
240 default physical reuse/reopen rounds at 32/128/512 live objects on one/two
regions, the original seven-workload matrices in both modes, twelve independent
allocation-profile cells, and compact/sparse numeric-ID recovery. Earlier
MVCC scale results remain a separately identified pre-retention-fix baseline.

The final sparse fixture correction uses the live Store's owned mapping for
its additional scan, preserving the real cold reopen in every round. Both
sparse targets pass after correction. This changed only an ignored test helper;
all production input hashes match the full suites and cost runs. The evidence
records both binary/source variants and retains the initial fixture failure.

Actual same-Store tests exposed obsolete record cells, dead sparse entries and
dead-object version entries accumulating at a fixed live population. The fixes
reuse identical admitted mapped records, finish a quiescent resident sweep on
both optional-forget paths, and remove only completed-mark dead metadata while
preserving allocation and unrelated reservation floors. Across forty rounds,
current records and version entries stay at 32/128; cell pools stay at 96/384,
with 64/256 reusable free cells. Stable ObjectIds and aliases need no stack-frame
rewriting.

The [memory report](2026-10-27-gc-memory-costs.md) separates requested allocation
origins, phase activity, window peaks, retained data and Store-drop checkpoints.
The [write audit](2026-10-27-gc-write-cost-audit.md) records actual append,
visibility, allocator and retirement writes. A narrow fresh-copy optimization
removes six redundant flush/fence pairs in its three-collection comparison,
with unchanged mapping writes. These measurements do not equate requested heap
bytes or repeated flush coverage with physical RAM or device traffic.

## Objective and scope

Keep the original Wasmtime WasmGC collectors unchanged. Changes are limited to
our transactional/persistent GC, its storage/recovery code, and necessary store
integration. Do not alter native WasmGC collector algorithms or ownership.

Finish the durable, crash-resumable transactional collector while preserving
stable object identity, aliases, transaction permissions, versions and recovery
correctness. Keep exclusive/quiescent collection and batched GC records in the
existing physical main log. Reconstruct derivable state rather than persist a
second complete ObjectId-to-location mapping. Favor sequential writes and avoid
unnecessary forced writes.

The initial implementation may use growing in-memory GC/recovery structures.
Report actual memory use, including temporary/old-new overlap, instead of claiming
heap-independent memory bounds. The object table intentionally uses RAM
proportional to its resident objects. Allocation/length overflow, invalid format,
address-space and generation-exhaustion checks remain correctness requirements.
Configured experimental limits may remain for tests, but new fixed policy caps
must not become the default architecture without evidence and a later decision.
Incremental maintenance and committed progress remain useful for latency and
crash recovery; removing memory caps does not waive their correctness.

## 1. Preserve and measure the baseline

- Preserve the tested starting implementation and its models/reports in commits.
- Record exact sources, commands, features, seeds, environment and evidence hashes.
- Measure current behavior on unchanged heaps, updates, root removal, churn,
  sparse IDs, large root sets, arrays/records, cycles and shared references.
- Separate resident object-table/application data from temporary GC/recovery
  allocations, mapped data, allocator overhead and peak overlap.
- Distinguish metadata/object payload writes, backend writes, flush coverage,
  filesystem allocation and device observations. Do not substitute one for another.
- Treat the earlier directory measurements as historical comparison evidence,
  not a requirement to retain that design.

Acceptance: reproducible baseline and honest comparable measurements. Unsupported
metrics are explicitly labelled rather than estimated or substituted.

## 2. Recover object and GC state from a storage scan

- Specify durable recovery authority without an ObjectId-to-location checkpoint
  or a radix tree. Rebuild the final resident object table from accepted records.
- Identify committed application records from commit evidence. Raw data headers,
  highest version alone, and unfinished copy bytes are not commit proof.
- Make committed GC copy/replacement evidence sufficient after the old source
  and its original commit history have been safely reclaimed.
- Preserve canonical provenance so equal-version copies are distinguishable from
  conflicting ordinary publications. Ignore incomplete/unpublished copies.
- Reconstruct current versions, locations, layouts, persistent roots, allocation
  frontiers, GC epoch/phase, marking/copying/retirement progress and any required
  reservation facts. Distinguish recorded facts from process-local state lost
  at crash; do not invent stronger restart guarantees.
- Recompute liveness from a consistent recovered root/graph view, or retain the
  exact semantic deletion evidence needed while older accepted records survive.
  No resurrection of obsolete/uncommitted objects is permitted.
- Preserve transaction boundaries and root/layout/linear-memory/undo dependencies
  when reclaiming history. An object-only proof cannot discard mixed records.
- Check the replacement protocol in TLA+ with named fault controls before
  dependent runtime changes, then implement scan/replay and remove the mapping
  checkpoint publication/retention dependency.
- Remove legacy directory-backed and GCRL1 format support when activating the
  new format. No compatibility reader, migration, or old-authority fallback is
  required or allowed. Reject unsupported old storage explicitly; missing or
  corrupt authority must never produce an empty object table.

Acceptance: recovery succeeds after physical removal/reuse of obsolete source
and history, preserves all committed live objects and aliases, rejects corrupt or
ambiguous authority, and needs no separately persisted lookup mapping. Startup
scan cost is measured and may scale with storage. Scan-recovery correctness, physical-reuse qualification and the final cost/scaling
evidence are recorded in the completion reports.

## 3. Keep the resident table and runtime lifetimes correct

- Keep the existing object table fully resident; no cache misses, eviction policy
  or lazy loading is required by this revision.
- Reclaim obsolete resident record metadata/body allocations when no current
  slot, transaction, snapshot or view needs them. Avoid growth with discarded
  history at a fixed live population.
- Preserve generation-checked internal handles, stable external ObjectIds,
  type bindings, aliases, volatile bridges, promotion, abort and later persistence.
- Preserve needed active/MVCC versions and pins. Validate encoded lengths before
  allocating; never turn a lookup/I/O error into absence.
- Retain only necessary state and avoid gratuitous full-payload copies, full-map
  duplication and repeated decoding. Measure costs before adding architectural
  complexity or a memory-bound framework.
- Remove/defer the rejected cache-specific scaffolding and default metadata caps
  that would prevent normal fully resident recovery.

Acceptance: broad lifetime/identity tests pass in default and MVCC; sustained
volatile churn reuses released storage; all memory classifications and remaining
retention are reported. Cache/heap-independent RAM claims are out of scope.

## 4. Reclaim storage under sustained workloads

- Use the scan-recovery authority from milestone 2 before discarding original
  commit records, relocation intermediates or current records.
- New relocations must not indefinitely retain unrelated obsolete copies.
- Protect roots, layouts, linear-memory/undo state, active views and transaction
  boundaries until sufficient replacement evidence is durable.
- Preserve safe reserves/backpressure before running out of physical space;
  this is storage safety, not a new GC working-buffer cap.
- Test long update/delete/relocate loops with actual physical retirement,
  generation reuse and periodic reopen. Report obsolete/live/free bytes.

Acceptance: meaningful reclamation progress and a measured storage envelope
under the stated workload, with stalled pins/dependencies and unsupported
record classes visible. Do not claim disk bounds while unbounded retained
history remains.

## 5. Complete crash-resumable incremental cleanup

- Persist only essential progress; derive the rest from accepted storage records.
- Batch GC progress in the main log and resolve lost acknowledgements exactly.
- Bind resumed work to source/destination generations and logical versions.
- Make repeated recovery/cleanup idempotent. Work after the last committed batch
  may be repeated; it must not lose live objects or resurrect dead ones.
- Support records above the current 64 KiB cleaner limit through range operations
  where beneficial; test large arrays/records and more than region zero.
- Expose cleanup progress and pending work. Measure call latency/repeated work;
  do not hide a full collection inside a small maintenance operation.

Acceptance: crashes across copying, publication, reclamation and reuse preserve
semantics, and recovery reconstructs every relevant object/GC state. Supported
record sizes/regions and remaining limits are explicit.

## 6. Measure and improve efficiency

- Audit all application-controlled persistent writes: object/GC records,
  allocator metadata, generations, tails, commit visibility, retirement and
  bootstrap state. Preserve necessary durability ordering.
- Minimize redundant persistent state and favor batched sequential appends.
- Measure replay/read costs as well as saved writes; do not equate fewer page
  writes with universally faster recovery or execution.
- Measure peak RAM, allocations/copies, object-table bytes, GC/recovery workspace,
  temporary disk usage if any, I/O, flushes and latency across increasing sizes.
- Only propose object-table caching, buffer caps or spill structures if these
  results justify them and the user elects to revisit the decision.

Acceptance: simple implementation, complete cost ledger, explained regressions
and reproducible results; no unsupported bounded-memory or performance claims.

## 7. Run a wide correctness and recovery matrix

Required dimensions:

- Empty heaps, cycles, shared children, sparse IDs, large roots, arrays/records.
- Host aliases, detached/volatile objects, bridge roots, later promotion, aborts.
- Unchanged heaps, hot/broad updates, insert/delete churn and repeated moves.
- Crashes before/after every durable transition, lost acknowledgements, partial
  batches, copy failure, partial reclamation and repeated restart.
- Missing/corrupt records, stale generations, malformed lengths, conflicting
  equal-version origins, missing commit proof and incomplete copies.
- Default and MVCC under the quiescent protocol, retained versions and pins.
- Actual file-backed storage, physical source/history deletion and reuse,
  reopen, supported regions and large records.
- Recovery from scan alone: compare recovered object state and GC state to a
  small trusted oracle. Include negative controls for missing proof and false
  liveness/commit assumptions.

Keep deterministic seeds, a per-case result ledger, ignored-test counts and
minimized failure reproductions. Run focused tests then both full library suites
for coherent runtime changes. Validate models independently and preserve hashes.
Scale workloads progressively; small synthetic cases do not prove terabyte
performance. Report actual live bytes, object counts and environment.

Acceptance: all supported configurations meet the revised correctness/recovery
requirements, tests and measurements are recorded, and every remaining limitation
is explicit. The final qualification and its measured scope are recorded in the linked completion evidence.

## Coordination and policy

Use Sol workers for disjoint work; coordinator owns protocol integration and
verification. Do not publish upstream Wasmtime PRs/comments/reviews. Do not add
agent/tool co-author trailers. Existing checked implementations may remain as
transitional safety paths until their replacements are verified, but that is
unfinished work, not completion of the requested removal.
